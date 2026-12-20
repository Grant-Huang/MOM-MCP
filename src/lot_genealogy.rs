//! Bidirectional lot genealogy, affected scope and incoming quality from committed facts.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, Transaction};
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
    pub after_edge_id: Option<String>,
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
            "sample_denominator": null,
            "batch_quantity": "0",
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
            "sample_denominator": null,
            "batch_quantity": crate::inventory::quantity(received),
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
            "sample_denominator": null,
            "batch_quantity": crate::inventory::quantity(received),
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
        "sample_denominator": null,
        "batch_quantity": crate::inventory::quantity(received),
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
    if depth == 0 || depth > MAX_DEPTH || limit < 2 || limit > MAX_NODES as u64 {
        return Ok(json!({"error":"INVALID_ARGUMENT"}));
    }
    if selection
        .lot_id
        .as_deref()
        .is_some_and(|lot| lot.is_empty() || lot.len() > 128)
        || selection
            .after_edge_id
            .as_deref()
            .is_some_and(|edge| edge.is_empty() || edge.len() > 128)
    {
        return Ok(json!({"error":"INVALID_ARGUMENT"}));
    }
    let listed = list_all_edges(tx, run, reports)?;
    if listed["code"] == "INVALID_ARGUMENT" {
        return Ok(json!({"error":"INVALID_ARGUMENT"}));
    }
    let mut edges = public_edges(&listed);
    edges.extend(rework_edges(tx, run)?);
    let returns = return_edges(tx, run)?;
    edges.extend(returns.edges);
    let mut visible = dedup_edges(edges);
    if let Some(lot) = selection.lot_id.as_deref() {
        visible = within_depth(&visible, lot, depth);
    }
    visible.sort_by(|left, right| {
        left["edge_id"]
            .as_str()
            .unwrap_or("")
            .cmp(right["edge_id"].as_str().unwrap_or(""))
    });
    let (edges, next_after_edge_id) =
        page_by_nodes(&visible, selection.after_edge_id.as_deref(), limit as usize);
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
    let visible_nodes = node_ids(&visible);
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
        json!({
            "ppm": null,
            "status": "mixed_units",
            "basis": "mixed_units",
            "sample_denominator": null,
            "denominator": null
        })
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
    if selection.lot_id.is_some() && matched.is_empty() && visible.is_empty() {
        gaps.push("lot_not_visible");
    }
    if ppm["status"] == "sample_denominator_required" {
        gaps.push("sample_denominator_unavailable");
    }
    if !next_after_edge_id.is_null() || visible_nodes.len() as u64 > limit {
        gaps.push("node_limit_reached");
    }
    if !returns.table_present {
        gaps.push("material_return_records_unavailable");
    }
    if returns.history_unverified {
        gaps.push("material_return_history_unverified");
    }
    if returns.minute_missing {
        gaps.push("material_return_minute_unavailable");
    }
    if returns.location_missing {
        gaps.push("material_return_location_unavailable");
    }
    Ok(json!({
        "committed_minute": clock,
        "lot_id": selection.lot_id,
        "depth": depth,
        "lots": lot_rows,
        "edges": edges,
        "edge_count": visible.len(),
        "next_after_edge_id": next_after_edge_id,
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

fn list_all_edges(tx: &Transaction<'_>, run: &str, reports: &[Report]) -> anyhow::Result<Value> {
    let mut edges = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut args = Map::new();
        args.insert("limit".into(), json!(MAX_NODES as u64));
        if let Some(cursor) = after.as_deref() {
            args.insert("after_edge_id".into(), json!(cursor));
        }
        let listed = crate::genealogy::read(
            tx,
            run,
            Action::ListGenealogyEdges,
            reports,
            &args,
            crate::genealogy::Detail::MaterialSplits,
        )?;
        if listed["code"] == "INVALID_ARGUMENT" {
            return Ok(listed);
        }
        edges.extend(public_edges(&listed));
        let next = listed["next_after_edge_id"].as_str().map(str::to_owned);
        if next.is_none() || next == after {
            break;
        }
        after = next;
        if edges.len() > 10_000 {
            break;
        }
    }
    Ok(json!({"edges": edges, "next_after_edge_id": null}))
}

fn rework_edges(tx: &Transaction<'_>, run: &str) -> anyhow::Result<Vec<Value>> {
    let stored: Option<String> = tx
        .query_row("SELECT state FROM des_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(stored) = stored else {
        return Ok(Vec::new());
    };
    let simulation: crate::simulation::Simulation = serde_json::from_str(&stored)?;
    let mut started = BTreeMap::new();
    let mut edges = Vec::new();
    for event in &simulation.timeline.events {
        let inspection = event.payload["first_inspection_id"]
            .as_str()
            .or_else(|| event.payload["inspection_id"].as_str())
            .unwrap_or("");
        if !crate::scenario::identifier(inspection) {
            continue;
        }
        let batch = event.payload["material_batch_id"]
            .as_str()
            .filter(|id| crate::scenario::identifier(id));
        let order = event.payload["work_order"]
            .as_str()
            .filter(|id| crate::scenario::identifier(id))
            .unwrap_or("");
        let anchor = batch.unwrap_or(order);
        if anchor.is_empty() {
            continue;
        }
        let node = format!("RW-{inspection}");
        if !crate::scenario::identifier(&node) {
            continue;
        }
        let anchor_kind = if batch.is_some() {
            "material_lot"
        } else {
            "work_order"
        };
        match event.kind.as_str() {
            crate::quality_facts::REWORK_STARTED => {
                started.insert(inspection.to_owned(), (anchor.to_owned(), order.to_owned()));
                edges.push(json!({
                    "edge_id": format!("{node}-entry"),
                    "kind": "rework_entry",
                    "work_order": order,
                    "source": {"kind": anchor_kind, "id": anchor},
                    "target": {"kind": "rework", "id": node},
                    "status": "active",
                    "operation": "rework"
                }));
            }
            crate::quality_facts::REWORK_COMPLETED => {
                let (source, work_order) = started
                    .get(inspection)
                    .cloned()
                    .unwrap_or_else(|| (anchor.to_owned(), order.to_owned()));
                let source_kind = if batch.is_some() || source != work_order {
                    "material_lot"
                } else {
                    "work_order"
                };
                edges.push(json!({
                    "edge_id": format!("{node}-return"),
                    "kind": "rework_return",
                    "work_order": work_order,
                    "source": {"kind": "rework", "id": node},
                    "target": {"kind": source_kind, "id": source},
                    "status": "active",
                    "operation": "rework"
                }));
            }
            _ => {}
        }
    }
    Ok(edges)
}

struct ReturnEdges {
    edges: Vec<Value>,
    table_present: bool,
    history_unverified: bool,
    minute_missing: bool,
    location_missing: bool,
}

fn table_present(tx: &Transaction<'_>, name: &str) -> anyhow::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn return_commit_minute(
    tx: &Transaction<'_>,
    run: &str,
    cursor: i64,
) -> anyhow::Result<Option<i64>> {
    if !table_present(tx, "warehouse_commit_minutes")? {
        return Ok(None);
    }
    tx.query_row(
        "SELECT m.minute FROM warehouse_commit_minutes m
         WHERE m.run=?1 AND m.through_cursor>=?2
         ORDER BY m.through_cursor LIMIT 1",
        rusqlite::params![run, cursor],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn return_history_unverified(tx: &Transaction<'_>, run: &str) -> anyhow::Result<bool> {
    if !table_present(tx, "stock_operation_return_recording")? {
        return Ok(false);
    }
    let recorded: Option<i64> = tx
        .query_row(
            "SELECT recorded FROM stock_operation_return_recording WHERE run=?1",
            [run],
            |row| row.get(0),
        )
        .optional()?;
    Ok(recorded != Some(1))
}

fn return_edges(tx: &Transaction<'_>, run: &str) -> anyhow::Result<ReturnEdges> {
    if !table_present(tx, "stock_operation_returns")? {
        return Ok(ReturnEdges {
            edges: Vec::new(),
            table_present: false,
            history_unverified: false,
            minute_missing: false,
            location_missing: false,
        });
    }
    let history_unverified = return_history_unverified(tx, run)?;
    let mut query = tx.prepare(
        "SELECT t.movement, r.work_order, i.operation, r.lot, r.reservation, t.quantity, s.unit,
                COALESCE((SELECT m.destination FROM stock_whole_transfers m
                          WHERE m.run=r.run AND m.lot=r.lot AND m.posted_cursor<i.issued_cursor
                          ORDER BY m.posted_cursor DESC LIMIT 1), s.location) AS issue_location,
                t.returned_cursor
         FROM stock_operation_returns t
         JOIN stock_reservations r ON r.run=t.run AND r.reservation=t.reservation
         JOIN stock_operation_issues i ON i.run=r.run AND i.reservation=r.reservation
         JOIN stock_lot_origins s ON s.run=r.run AND s.lot=r.lot
         WHERE t.run=?1
           AND NOT EXISTS(
             SELECT 1 FROM stock_operation_reversals x
             WHERE x.run=t.run AND x.kind='return' AND x.original=t.movement
           )
         ORDER BY t.movement",
    )?;
    let rows = query.query_map([run], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, Option<String>>(7)?,
            row.get::<_, i64>(8)?,
        ))
    })?;
    let mut edges = Vec::new();
    let mut minute_missing = false;
    let mut location_missing = false;
    for row in rows {
        let (
            movement,
            work_order,
            operation,
            lot,
            reservation,
            quantity,
            unit,
            location,
            returned_cursor,
        ) = row?;
        if !crate::scenario::identifier(&movement)
            || !crate::scenario::identifier(&work_order)
            || !crate::scenario::identifier(&lot)
        {
            continue;
        }
        let occurred_minute = return_commit_minute(tx, run, returned_cursor)?;
        if occurred_minute.is_none() {
            minute_missing = true;
        }
        let location = location.filter(|value| crate::scenario::identifier(value));
        if location.is_none() {
            location_missing = true;
        }
        edges.push(json!({
            "edge_id": format!("return-{movement}"),
            "kind": "material_return",
            "work_order": work_order,
            "source": {"kind": "work_order", "id": work_order},
            "target": {"kind": "material_lot", "id": lot},
            "status": "active",
            "quantity": crate::inventory::quantity(quantity),
            "unit": unit,
            "reservation_id": reservation,
            "operation": operation,
            "movement_id": movement,
            "location": location,
            "occurred_minute": occurred_minute
        }));
    }
    Ok(ReturnEdges {
        edges,
        table_present: true,
        history_unverified,
        minute_missing,
        location_missing,
    })
}

fn node_ids(edges: &[Value]) -> BTreeSet<String> {
    let mut nodes = BTreeSet::new();
    for edge in edges {
        for side in ["source", "target"] {
            if let Some(id) = edge[side]["id"].as_str() {
                nodes.insert(id.to_owned());
            }
        }
    }
    nodes
}

fn page_by_nodes(edges: &[Value], after: Option<&str>, budget: usize) -> (Vec<Value>, Value) {
    let mut page = Vec::new();
    let mut nodes = BTreeSet::new();
    for edge in edges {
        let Some(edge_id) = edge["edge_id"].as_str() else {
            continue;
        };
        if after.is_some_and(|cursor| edge_id <= cursor) {
            continue;
        }
        let mut trial = nodes.clone();
        for side in ["source", "target"] {
            if let Some(id) = edge[side]["id"].as_str() {
                trial.insert(id.to_owned());
            }
        }
        if !page.is_empty() && trial.len() > budget {
            let cursor = page
                .last()
                .and_then(|item: &Value| item["edge_id"].as_str())
                .map(str::to_owned);
            return (page, json!(cursor));
        }
        nodes = trial;
        page.push(edge.clone());
    }
    (page, Value::Null)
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
        assert_eq!(result["denominator"], "1000");
        assert!(result["sample_denominator"].is_null());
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
    fn namespaced_return_edge_survives_input_id_collision() {
        let edges = dedup_edges(vec![
            json!({"edge_id":"RPT-1-input-0","kind":"material_input","quantity":"0.5"}),
            json!({"edge_id":"return-RPT-1-input-0","kind":"material_return","quantity":"1"}),
        ]);
        assert_eq!(edges.len(), 2);
        assert_eq!(edges[1]["kind"], "material_return");
    }

    #[test]
    fn sample_lots_do_not_publish_full_batch_ppm() {
        let result = incoming_ppm(&[lot(1_000_000, 2_000, 0, false)]);
        assert!(result["ppm"].is_null());
        assert_eq!(result["basis"], "sample_or_uninspected");
        assert!(result["denominator"].is_null());
        assert!(result["sample_denominator"].is_null());
        assert_eq!(result["batch_quantity"], "1000");
        assert_eq!(result["received"], "1000");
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

    fn edge(id: &str, source: &str, target: &str) -> Value {
        json!({
            "edge_id": id,
            "kind": "material_split",
            "quantity": "1",
            "source": {"id": source},
            "target": {"id": target}
        })
    }

    #[test]
    fn target_lot_is_found_before_node_budget_pages() {
        let edges = vec![
            edge("e1", "OTHER", "FAR"),
            edge("e2", "RAW", "WIP"),
            edge("e3", "WIP", "FG"),
        ];
        let visible = within_depth(&dedup_edges(edges), "WIP", 1);
        let ids: Vec<_> = visible
            .iter()
            .map(|item| item["edge_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["e2", "e3"]);
        let (first, next) = page_by_nodes(&visible, None, 2);
        assert_eq!(first[0]["edge_id"], "e2");
        assert_eq!(next, "e2");
        let (second, done) = page_by_nodes(&visible, Some("e2"), 2);
        assert_eq!(second[0]["edge_id"], "e3");
        assert!(done.is_null());
    }

    #[test]
    fn pages_do_not_repeat_edges_or_double_count() {
        let edges = vec![
            edge("e1", "RAW", "WIP"),
            edge("e1", "RAW", "WIP"),
            edge("e2", "WIP", "FG"),
            edge("e3", "FG", "SHIP"),
        ];
        let unique = dedup_edges(edges);
        let mut combined = Vec::new();
        let mut cursor = None;
        let mut seen = BTreeSet::new();
        loop {
            let (page, next) = page_by_nodes(&unique, cursor.as_deref(), 2);
            for item in &page {
                assert!(seen.insert(item["edge_id"].as_str().unwrap().to_owned()));
            }
            combined.extend(page);
            match next.as_str() {
                Some(value) => cursor = Some(value.to_owned()),
                None => break,
            }
        }
        assert_eq!(seen.len(), 3);
        assert_eq!(dedup_quantity(&combined)["material_split"], 3000);
        assert_eq!(dedup_quantity(&unique)["material_split"], 3000);
    }

    #[test]
    fn node_budget_stops_before_unrelated_truncation_looks_empty() {
        let edges = vec![
            edge("e1", "RAW", "WIP"),
            edge("e2", "WIP", "FG"),
            edge("e3", "FG", "SHIP"),
        ];
        let (page, next) = page_by_nodes(&edges, None, 2);
        assert_eq!(page.len(), 1);
        assert_eq!(node_ids(&page).len(), 2);
        assert_eq!(next, "e1");
        let (rest, done) = page_by_nodes(&edges, Some("e1"), 2);
        assert!(!rest.is_empty());
        assert!(done.is_null() || rest[0]["edge_id"] == "e2");
    }
}
