//! Bidirectional lot genealogy, affected scope and incoming quality from committed facts.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Transaction;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::catalog::Action;
use crate::mes::Report;

pub(crate) use mom_mcp::mes_world::{
    LOT_GENEALOGY as OPERATION, LOT_GENEALOGY_CONTRACT as CONTRACT,
};

pub(crate) const LABEL: &str = mom_mcp::mes_world::LOT_GENEALOGY_LABEL;
const MAX_DEPTH: u64 = 8;
const MAX_NODES: usize = 100;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub lot_id: Option<String>,
    pub depth: Option<u64>,
    pub limit: Option<u64>,
}

pub(crate) struct IncomingLot {
    pub lot_id: String,
    pub supplier_lot: Option<String>,
    pub unit: String,
    pub quantity: i64,
    pub rejected: i64,
    pub pending: i64,
    pub requires_inspection: bool,
    pub held: bool,
}

pub(crate) fn incoming_ppm(lots: &[IncomingLot]) -> Value {
    let received: i64 = lots.iter().map(|lot| lot.quantity).sum();
    let rejected: i64 = lots.iter().map(|lot| lot.rejected).sum();
    let pending: i64 = lots.iter().map(|lot| lot.pending).sum();
    let sampled = lots
        .iter()
        .any(|lot| lot.requires_inspection && lot.pending > 0);
    if received <= 0 {
        return json!({
            "received": "0",
            "nonconforming": crate::inventory::quantity(rejected.max(0)),
            "denominator": null,
            "basis": "empty",
            "ppm": null,
            "status": "empty"
        });
    }
    if pending > 0 || sampled {
        return json!({
            "received": crate::inventory::quantity(received),
            "nonconforming": crate::inventory::quantity(rejected.max(0)),
            "denominator": null,
            "basis": "inspection_incomplete",
            "ppm": null,
            "status": "inspection_incomplete"
        });
    }
    if lots.iter().any(|lot| !lot.requires_inspection) {
        return json!({
            "received": crate::inventory::quantity(received),
            "nonconforming": crate::inventory::quantity(rejected.max(0)),
            "denominator": null,
            "basis": "sample_or_uninspected",
            "ppm": null,
            "status": "sample_denominator_required"
        });
    }
    let ppm = rejected as f64 * 1_000_000.0 / received as f64;
    json!({
        "received": crate::inventory::quantity(received),
        "nonconforming": crate::inventory::quantity(rejected.max(0)),
        "denominator": crate::inventory::quantity(received),
        "basis": "full_inspection",
        "ppm": ppm,
        "status": if rejected == 0 { "measured_zero" } else { "computed" }
    })
}

fn public_edges(value: &Value) -> Vec<Value> {
    value["edges"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut edge| {
            if let Some(object) = edge.as_object_mut() {
                object.remove("run_id");
            }
            edge
        })
        .collect()
}

pub(crate) fn compose(
    tx: &Transaction<'_>,
    run: &str,
    reports: &[Report],
    lots: &[IncomingLot],
    selection: &Selection,
    clock: u64,
) -> anyhow::Result<Value> {
    let depth = selection.depth.unwrap_or(4);
    let limit = selection.limit.unwrap_or(50);
    if depth == 0 || depth > MAX_DEPTH || limit == 0 || limit > MAX_NODES as u64 {
        return Ok(json!({"error":"INVALID_ARGUMENT"}));
    }
    if selection
        .lot_id
        .as_deref()
        .is_some_and(|lot| lot.is_empty() || lot.len() > 128)
    {
        return Ok(json!({"error":"INVALID_ARGUMENT"}));
    }
    let listed = list_edges(tx, run, reports, limit)?;
    if listed["code"] == "INVALID_ARGUMENT" {
        return Ok(json!({"error":"INVALID_ARGUMENT"}));
    }
    let mut edges = dedup_edges(public_edges(&listed));
    if let Some(lot) = selection.lot_id.as_deref() {
        edges = within_depth(&edges, lot, depth);
    }
    edges.truncate(limit as usize);
    let unique_quantities = dedup_quantity(&edges);
    let mut nodes = BTreeSet::new();
    let mut affected = BTreeSet::new();
    for edge in &edges {
        if let Some(id) = edge["source"]["id"].as_str() {
            nodes.insert(id.to_owned());
        }
        if let Some(id) = edge["target"]["id"].as_str() {
            nodes.insert(id.to_owned());
        }
        if let Some(order) = edge["work_order"].as_str() {
            affected.insert(order.to_owned());
        }
    }
    let selected = selection.lot_id.as_deref();
    let matched: Vec<_> = lots
        .iter()
        .filter(|lot| {
            selected.is_none_or(|selected| {
                lot.lot_id == selected || lot.supplier_lot.as_deref() == Some(selected)
            })
        })
        .collect();
    let incoming: Vec<_> = if selected.is_some() {
        matched
            .iter()
            .map(|lot| IncomingLot {
                lot_id: lot.lot_id.clone(),
                supplier_lot: lot.supplier_lot.clone(),
                unit: lot.unit.clone(),
                quantity: lot.quantity,
                rejected: lot.rejected,
                pending: lot.pending,
                requires_inspection: lot.requires_inspection,
                held: lot.held,
            })
            .collect()
    } else {
        lots.iter()
            .map(|lot| IncomingLot {
                lot_id: lot.lot_id.clone(),
                supplier_lot: lot.supplier_lot.clone(),
                unit: lot.unit.clone(),
                quantity: lot.quantity,
                rejected: lot.rejected,
                pending: lot.pending,
                requires_inspection: lot.requires_inspection,
                held: lot.held,
            })
            .collect()
    };
    let units: BTreeSet<_> = incoming.iter().map(|lot| lot.unit.as_str()).collect();
    let ppm = if units.len() > 1 {
        json!({"ppm":null,"status":"mixed_units","basis":"mixed_units"})
    } else {
        incoming_ppm(&incoming)
    };
    let lot_rows: Vec<_> = matched
        .iter()
        .take(limit as usize)
        .map(|lot| {
            json!({
                "lot_id": lot.lot_id,
                "supplier_lot": lot.supplier_lot,
                "unit": lot.unit,
                "quantity": crate::inventory::quantity(lot.quantity),
                "rejected": crate::inventory::quantity(lot.rejected.max(0)),
                "pending_inspection": crate::inventory::quantity(lot.pending.max(0)),
                "held": lot.held,
                "impact": if lot.held || lot.rejected > 0 { "confirmed" } else { "potential" },
                "shipment_status": "unknown"
            })
        })
        .collect();
    let mut gaps = vec![
        "shipment_records_unavailable",
        "supplier_master_unmapped",
        "on_time_delivery_baseline_unavailable",
    ];
    if selection.lot_id.is_some() && matched.is_empty() && edges.is_empty() {
        gaps.push("lot_not_visible");
    }
    if nodes.len() as u64 >= limit {
        gaps.push("node_limit_reached");
    }
    Ok(json!({
        "committed_minute": clock,
        "lot_id": selection.lot_id,
        "depth": depth,
        "lots": lot_rows,
        "edges": edges,
        "next_after_edge_id": listed.get("next_after_edge_id").cloned().unwrap_or(Value::Null),
        "affected_work_orders": affected.into_iter().collect::<Vec<_>>(),
        "node_count": nodes.len(),
        "deduplicated_quantities": unique_quantities
            .into_iter()
            .map(|(kind, milli)| json!({"kind": kind, "quantity": crate::inventory::quantity(milli)}))
            .collect::<Vec<_>>(),
        "incoming": ppm,
        "batch_reject_rate": null,
        "on_time_delivery_rate": null,
        "gaps": gaps
    }))
}

pub(crate) fn load_incoming(tx: &Transaction<'_>, run: &str) -> anyhow::Result<Vec<IncomingLot>> {
    let mut holds = BTreeSet::new();
    let mut hold_query = tx.prepare("SELECT batch FROM stock_effective_lot_holds WHERE run=?1")?;
    for batch in hold_query.query_map([run], |row| row.get::<_, String>(0))? {
        holds.insert(batch?);
    }
    let mut query = tx.prepare(
        "SELECT lot, supplier_lot, unit, quantity, rejected, pending, requires_inspection
         FROM stock_inspected_lots
         WHERE run=?1 AND posted_cursor IS NOT NULL AND parent_lot IS NULL AND lot IS NOT NULL",
    )?;
    let rows = query.query_map([run], |row| {
        let lot_id: String = row.get(0)?;
        Ok(IncomingLot {
            held: holds.contains(&lot_id),
            lot_id,
            supplier_lot: row.get(1)?,
            unit: row.get(2)?,
            quantity: row.get(3)?,
            rejected: row.get(4)?,
            pending: row.get(5)?,
            requires_inspection: row.get::<_, i64>(6)? != 0,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

fn list_edges(
    tx: &Transaction<'_>,
    run: &str,
    reports: &[Report],
    limit: u64,
) -> anyhow::Result<Value> {
    let mut args = Map::new();
    args.insert("limit".into(), json!(limit.min(MAX_NODES as u64)));
    crate::genealogy::read(
        tx,
        run,
        Action::ListGenealogyEdges,
        reports,
        &args,
        crate::genealogy::Detail::MaterialSplits,
    )
}

fn dedup_edges(edges: Vec<Value>) -> Vec<Value> {
    let mut seen = BTreeSet::new();
    edges
        .into_iter()
        .filter(|edge| {
            edge["edge_id"]
                .as_str()
                .is_some_and(|id| seen.insert(id.to_owned()))
        })
        .collect()
}

fn within_depth(edges: &[Value], lot: &str, depth: u64) -> Vec<Value> {
    let mut frontier = BTreeSet::from([lot.to_owned()]);
    let mut seen_nodes = frontier.clone();
    let mut kept = Vec::new();
    let mut seen_edges = BTreeSet::new();
    for _ in 0..depth {
        let mut next = BTreeSet::new();
        for edge in edges {
            let Some(edge_id) = edge["edge_id"].as_str() else {
                continue;
            };
            let source = edge["source"]["id"].as_str().unwrap_or("");
            let target = edge["target"]["id"].as_str().unwrap_or("");
            if !(frontier.contains(source) || frontier.contains(target)) {
                continue;
            }
            if seen_edges.insert(edge_id.to_owned()) {
                kept.push(edge.clone());
            }
            for node in [source, target] {
                if !node.is_empty() && seen_nodes.insert(node.to_owned()) {
                    next.insert(node.to_owned());
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    kept
}

pub(crate) fn dedup_quantity(edges: &[Value]) -> BTreeMap<String, i64> {
    let mut seen = BTreeSet::new();
    let mut totals = BTreeMap::new();
    for edge in edges {
        let Some(edge_id) = edge["edge_id"].as_str() else {
            continue;
        };
        if !seen.insert(edge_id.to_owned()) {
            continue;
        }
        let Some(quantity) = edge["quantity"].as_str() else {
            continue;
        };
        let Some(milli) = crate::inventory::parse_quantity(quantity) else {
            continue;
        };
        *totals
            .entry(edge["kind"].as_str().unwrap_or("unknown").to_owned())
            .or_default() += milli;
    }
    totals
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lot(quantity: i64, rejected: i64, pending: i64, inspection: bool) -> IncomingLot {
        IncomingLot {
            lot_id: "IN-1".into(),
            supplier_lot: Some("SUP-1".into()),
            unit: "each".into(),
            quantity,
            rejected,
            pending,
            requires_inspection: inspection,
            held: rejected > 0,
        }
    }

    #[test]
    fn full_inspection_two_of_one_thousand_is_two_thousand_ppm() {
        let result = incoming_ppm(&[lot(1_000_000, 2_000, 0, true)]);
        assert_eq!(result["ppm"], 2000.0);
        assert_eq!(result["basis"], "full_inspection");
        assert_eq!(result["status"], "computed");
    }

    #[test]
    fn pending_inspection_does_not_publish_ppm() {
        let result = incoming_ppm(&[lot(1_000_000, 0, 2_000, true)]);
        assert!(result["ppm"].is_null());
        assert_eq!(result["status"], "inspection_incomplete");
    }

    #[test]
    fn zero_rejects_are_measured_zero() {
        let result = incoming_ppm(&[lot(1_000_000, 0, 0, true)]);
        assert_eq!(result["ppm"], 0.0);
        assert_eq!(result["status"], "measured_zero");
    }

    #[test]
    fn duplicate_edges_are_counted_once() {
        let edge = json!({"edge_id":"e1","kind":"material_split","quantity":"2"});
        let totals = dedup_quantity(&[edge.clone(), edge]);
        assert_eq!(totals["material_split"], 2000);
    }

    #[test]
    fn sample_lots_do_not_publish_full_batch_ppm() {
        let result = incoming_ppm(&[lot(1_000_000, 2_000, 0, false)]);
        assert!(result["ppm"].is_null());
        assert_eq!(result["basis"], "sample_or_uninspected");
        assert!(result["denominator"].is_null());
    }

    #[test]
    fn depth_walk_keeps_both_directions_and_drops_repeats() {
        let edges = vec![
            json!({"edge_id":"e1","source":{"id":"RAW"},"target":{"id":"WIP"}}),
            json!({"edge_id":"e1","source":{"id":"RAW"},"target":{"id":"WIP"}}),
            json!({"edge_id":"e2","source":{"id":"WIP"},"target":{"id":"FG"}}),
            json!({"edge_id":"e3","source":{"id":"OTHER"},"target":{"id":"FAR"}}),
        ];
        let unique = dedup_edges(edges);
        assert_eq!(unique.len(), 3);
        let near = within_depth(&unique, "WIP", 1);
        let ids: Vec<_> = near
            .iter()
            .map(|edge| edge["edge_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["e1", "e2"]);
    }
}
