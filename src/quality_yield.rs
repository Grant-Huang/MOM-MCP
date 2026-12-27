//! Defect Pareto, DPU, DPMO and comparable-route rolled throughput yield.

use std::collections::{BTreeMap, BTreeSet};

use mom_des::Event;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::production_settings::RunSettings;
use crate::quality_facts::{INSPECTION, REWORK_COMPLETED, REWORK_STARTED};

pub(crate) use mom_mcp::mes_world::{
    QUALITY_YIELD as OPERATION, QUALITY_YIELD_CONTRACT as CONTRACT,
};

pub(crate) const LABEL: &str = mom_mcp::mes_world::QUALITY_YIELD_LABEL;
const OPPORTUNITY_DEFINITION: &str = "recorded_applicable_opportunities";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub from_minute: Option<u64>,
    pub to_minute: Option<u64>,
    pub operation: Option<String>,
    pub equipment_id: Option<String>,
    pub work_order: Option<String>,
}

#[derive(Clone)]
struct Inspection {
    minute: u64,
    work_order: String,
    inspection_id: Option<String>,
    operation: Option<String>,
    equipment_id: Option<String>,
    material_batch_id: Option<String>,
    work_center_id: Option<String>,
    item_id: Option<String>,
    shift_id: Option<String>,
    quantity: Option<u64>,
    result: Option<String>,
    characteristics: Vec<String>,
    /// Absent when the scenario registered no dictionary.
    phenomena: Option<Phenomena>,
    opportunities: Option<u64>,
    stage: String,
}

#[derive(Clone, Deserialize)]
struct Phenomena {
    catalog_version: String,
    items: Vec<Phenomenon>,
}

#[derive(Clone, Deserialize)]
struct Phenomenon {
    code: String,
    name: String,
}

pub(crate) struct Context<'a> {
    pub finished_item: Option<&'a str>,
    pub product_mix: Option<&'a crate::product_mix::ProductMix>,
    pub equipment_centers: &'a BTreeMap<String, String>,
    pub settings: Option<&'a RunSettings>,
    pub clock: u64,
}

impl Context<'_> {
    fn none(clock: u64) -> Self {
        Self {
            finished_item: None,
            product_mix: None,
            equipment_centers: &EMPTY_CENTERS,
            settings: None,
            clock,
        }
    }
}

static EMPTY_CENTERS: BTreeMap<String, String> = BTreeMap::new();

pub(crate) fn dpu(defects: u64, inspected: u64) -> Option<f64> {
    (inspected > 0).then_some(defects as f64 / inspected as f64)
}

pub(crate) fn dpmo(defects: u64, opportunities: u64) -> Option<f64> {
    (opportunities > 0).then_some(defects as f64 * 1_000_000.0 / opportunities as f64)
}

pub(crate) fn rty(first_pass_yields: &[f64]) -> Option<f64> {
    (!first_pass_yields.is_empty()).then(|| first_pass_yields.iter().product())
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn characteristics(payload: &Value) -> Vec<String> {
    payload["failed_characteristics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn in_window(minute: u64, from: u64, to: u64) -> bool {
    (from..to).contains(&minute)
}

fn matches_filters(row: &Inspection, selection: &Selection) -> bool {
    selection
        .operation
        .as_deref()
        .is_none_or(|value| row.operation.as_deref() == Some(value))
        && selection
            .equipment_id
            .as_deref()
            .is_none_or(|value| row.equipment_id.as_deref() == Some(value))
        && selection
            .work_order
            .as_deref()
            .is_none_or(|value| row.work_order == value)
}

fn inspection_from(event: &Event) -> Option<Inspection> {
    if event.kind != INSPECTION {
        return None;
    }
    let payload = &event.payload;
    Some(Inspection {
        minute: event.minute,
        work_order: text(&payload["work_order"])?,
        inspection_id: text(&payload["inspection_id"]),
        operation: text(&payload["operation"]),
        equipment_id: text(&payload["equipment_id"]),
        material_batch_id: text(&payload["material_batch_id"]),
        work_center_id: text(&payload["work_center_id"]).or_else(|| text(&payload["work_center"])),
        item_id: text(&payload["item_id"]),
        shift_id: text(&payload["shift_id"]),
        quantity: payload["quantity"].as_u64(),
        result: text(&payload["result"]),
        characteristics: characteristics(payload),
        phenomena: Phenomena::deserialize(&payload["defect_phenomena"]).ok(),
        opportunities: payload["measurement"]["opportunities"].as_u64(),
        stage: text(&payload["stage"]).unwrap_or_else(|| "first".into()),
    })
}

fn enrich(row: &mut Inspection, context: &Context<'_>) {
    if row.item_id.is_none() {
        row.item_id = context
            .product_mix
            .and_then(|mix| mix.of(&row.work_order))
            .map(|(item, _)| item)
            .or(context.finished_item)
            .map(str::to_owned);
    }
    if row.work_center_id.is_none()
        && let Some(equipment) = row.equipment_id.as_deref()
    {
        row.work_center_id = context.equipment_centers.get(equipment).cloned();
    }
    if row.shift_id.is_none()
        && let (Some(settings), Some(center)) = (context.settings, row.work_center_id.as_deref())
    {
        row.shift_id = settings
            .work_center_shift(center, row.minute)
            .ok()
            .flatten()
            .and_then(|shift| shift.shift_id.map(str::to_owned));
    }
}

fn disposition_aging(events: &[Event], first: &[&Inspection], clock: u64) -> Value {
    let mut started = BTreeSet::new();
    let mut completed = BTreeSet::new();
    for event in events {
        let Some(first_id) = event.payload["first_inspection_id"].as_str() else {
            continue;
        };
        if event.kind == REWORK_STARTED {
            started.insert(first_id);
        } else if event.kind == REWORK_COMPLETED {
            completed.insert(first_id);
        }
    }
    let mut items = Vec::new();
    for row in first {
        if row.result.as_deref() != Some("fail") {
            continue;
        }
        let Some(inspection_id) = row.inspection_id.as_deref() else {
            continue;
        };
        if completed.contains(inspection_id) {
            continue;
        }
        let open_status = if started.contains(inspection_id) {
            "awaiting_reinspection"
        } else {
            "awaiting_disposition"
        };
        items.push(json!({
            "work_order": row.work_order,
            "inspection_id": inspection_id,
            "open_status": open_status,
            "first_minute": row.minute,
            "age_minutes": clock.saturating_sub(row.minute),
        }));
    }
    items.sort_by(|left, right| {
        right["age_minutes"]
            .as_u64()
            .cmp(&left["age_minutes"].as_u64())
            .then(
                left["work_order"]
                    .as_str()
                    .cmp(&right["work_order"].as_str()),
            )
    });
    let oldest = items.first().and_then(|row| row["age_minutes"].as_u64());
    json!({
        "as_of_minute": clock,
        "outstanding_count": items.len(),
        "oldest_age_minutes": oldest,
        "items": items,
    })
}

fn ratio(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then_some(part as f64 / whole as f64)
}

fn pareto(counts: &BTreeMap<String, u64>) -> Vec<Value> {
    let total: u64 = counts.values().sum();
    let mut rows: Vec<_> = counts.iter().collect();
    rows.sort_by(|left, right| right.1.cmp(left.1).then(left.0.cmp(right.0)));
    let mut cumulative = 0;
    rows.into_iter()
        .map(|(code, count)| {
            cumulative += *count;
            json!({
                "defect_code": code,
                "defect_count": count,
                "share": ratio(*count, total),
                "cumulative_share": ratio(cumulative, total),
            })
        })
        .collect()
}

/// Phenomena of the first inspections, or null when any of them has no dictionary to go by.
/// An empty ranking therefore always means that every inspection looked and found none.
fn phenomena(rows: &[&Inspection]) -> Value {
    let Some(records) = rows
        .iter()
        .map(|row| row.phenomena.as_ref().map(|found| (*row, found)))
        .collect::<Option<Vec<_>>>()
        .filter(|records| !records.is_empty())
    else {
        return Value::Null;
    };
    let ranked = |records: &[(&Inspection, &Phenomena)]| {
        let mut counts = BTreeMap::new();
        let mut names = BTreeMap::new();
        for item in records.iter().flat_map(|(_, found)| &found.items) {
            *counts.entry(item.code.clone()).or_insert(0) += 1;
            names.insert(item.code.as_str(), item.name.as_str());
        }
        let mut rows = pareto(&counts);
        for row in &mut rows {
            let row = row.as_object_mut().expect("pareto row");
            let code = row.remove("defect_code").expect("ranked code");
            let name = code.as_str().and_then(|code| names.get(code)).copied();
            row.insert("phenomenon_name".into(), json!(name));
            row.insert("phenomenon_code".into(), code);
        }
        rows
    };
    let layer = |key: fn(&Inspection) -> Option<&String>| -> Vec<Value> {
        let mut groups = BTreeMap::<&String, Vec<_>>::new();
        for (row, found) in &records {
            if let Some(name) = key(row) {
                groups.entry(name).or_default().push((*row, *found));
            }
        }
        groups
            .into_iter()
            .map(|(name, members)| {
                json!({"key":name,"first_inspections":members.len(),"pareto":ranked(&members)})
            })
            .collect()
    };
    let versions: BTreeSet<_> = records
        .iter()
        .map(|(_, found)| found.catalog_version.as_str())
        .collect();
    json!({
        "catalog_versions": versions,
        "first_inspections": records.len(),
        "pareto": ranked(&records),
        "layers": {
            "product": layer(|row| row.item_id.as_ref()),
            "equipment": layer(|row| row.equipment_id.as_ref()),
            "shift": layer(|row| row.shift_id.as_ref()),
        },
    })
}

fn layer_rows(rows: &[&Inspection], key: impl Fn(&Inspection) -> Option<String>) -> Vec<Value> {
    let mut groups: BTreeMap<String, Vec<&Inspection>> = BTreeMap::new();
    for row in rows {
        if let Some(name) = key(row) {
            groups.entry(name).or_default().push(*row);
        }
    }
    groups
        .into_iter()
        .map(|(name, members)| {
            let inspected = members.iter().filter_map(|row| row.quantity).sum::<u64>();
            let defects = members
                .iter()
                .map(|row| row.characteristics.len() as u64)
                .sum::<u64>();
            let defective = members
                .iter()
                .filter(|row| row.result.as_deref() == Some("fail"))
                .filter_map(|row| row.quantity)
                .sum::<u64>();
            json!({
                "key": name,
                "inspected_quantity": inspected,
                "defect_count": defects,
                "defective_quantity": defective,
                "dpu": dpu(defects, inspected),
            })
        })
        .collect()
}

fn route_rty(first: &[&Inspection]) -> (Value, Value, Vec<&'static str>) {
    let mut gaps = Vec::new();
    let mut by_order: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut yields: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for row in first {
        let Some(operation) = row.operation.as_deref() else {
            gaps.push("operation");
            continue;
        };
        by_order
            .entry(row.work_order.as_str())
            .or_default()
            .insert(operation);
        if let (Some(quantity), Some(result)) = (row.quantity, row.result.as_deref()) {
            let entry = yields.entry(operation).or_default();
            entry.1 += quantity;
            if result == "pass" {
                entry.0 += quantity;
            }
        }
    }
    let signatures: BTreeSet<_> = by_order.values().cloned().collect();
    let comparable = signatures.len() == 1
        && signatures
            .iter()
            .next()
            .is_some_and(|operations| operations.len() >= 2)
        && yields.len() >= 2
        && yields.values().all(|(_, known)| *known > 0);
    if !comparable {
        gaps.push("comparable_linear_route");
        return (Value::Null, json!({"status": "unavailable"}), gaps);
    }
    let ordered: Vec<f64> = yields
        .values()
        .map(|(passed, known)| *passed as f64 / *known as f64)
        .collect();
    let value = rty(&ordered);
    let mut piece_passed = 0;
    let mut piece_known = 0;
    for (order, operations) in &by_order {
        let rows: Vec<_> = first
            .iter()
            .copied()
            .filter(|row| row.work_order == *order)
            .collect();
        if rows.len() != operations.len()
            || rows
                .iter()
                .any(|row| row.result.is_none() || row.quantity.is_none())
        {
            continue;
        }
        piece_known += 1;
        if rows.iter().all(|row| row.result.as_deref() == Some("pass")) {
            piece_passed += 1;
        }
    }
    (
        json!(value),
        json!({
            "status": "measured",
            "operations": yields.keys().copied().collect::<Vec<_>>(),
            "piece_first_pass_rate": ratio(piece_passed, piece_known),
            "traced_orders": piece_known,
            "orders_in_scope": by_order.len(),
        }),
        gaps,
    )
}

pub(crate) fn compose(events: &[Event], from: u64, to: u64, selection: &Selection) -> Value {
    compose_with(
        events,
        from,
        to,
        selection,
        &Context::none(to.saturating_sub(1)),
    )
}

pub(crate) fn compose_with(
    events: &[Event],
    from: u64,
    to: u64,
    selection: &Selection,
    context: &Context<'_>,
) -> Value {
    let mut inspections: Vec<Inspection> = events.iter().filter_map(inspection_from).collect();
    for row in &mut inspections {
        enrich(row, context);
    }
    let first: Vec<&Inspection> = inspections
        .iter()
        .filter(|row| row.stage != "reinspection" && in_window(row.minute, from, to))
        .filter(|row| matches_filters(row, selection))
        .collect();
    let reinspections: Vec<&Inspection> = inspections
        .iter()
        .filter(|row| row.stage == "reinspection" && in_window(row.minute, from, to))
        .filter(|row| matches_filters(row, selection))
        .collect();

    let mut gaps = Vec::new();
    let unknown_quantity = first.iter().filter(|row| row.quantity.is_none()).count();
    if unknown_quantity > 0 {
        gaps.push("quantity");
    }
    let inspected = first.iter().filter_map(|row| row.quantity).sum::<u64>();
    let defective = first
        .iter()
        .filter(|row| row.result.as_deref() == Some("fail"))
        .filter_map(|row| row.quantity)
        .sum::<u64>();
    let passed = first
        .iter()
        .filter(|row| row.result.as_deref() == Some("pass"))
        .filter_map(|row| row.quantity)
        .sum::<u64>();
    let failed_inspections = first
        .iter()
        .filter(|row| row.result.as_deref() == Some("fail"))
        .count();
    let failed_without_characteristics = first
        .iter()
        .filter(|row| row.result.as_deref() == Some("fail") && row.characteristics.is_empty())
        .count();
    if failed_without_characteristics > 0 {
        gaps.push("failed_characteristics");
    }
    let defect_count = first
        .iter()
        .map(|row| row.characteristics.len() as u64)
        .sum::<u64>();
    let mut pareto_counts = BTreeMap::new();
    for row in &first {
        for code in &row.characteristics {
            *pareto_counts.entry(code.clone()).or_insert(0) += 1;
        }
    }
    let missing_opportunities = first.iter().any(|row| row.opportunities.is_none());
    let opportunities = if missing_opportunities {
        gaps.push("opportunities");
        None
    } else {
        Some(
            first
                .iter()
                .filter_map(|row| row.opportunities)
                .sum::<u64>(),
        )
    };
    if first.iter().any(|row| row.material_batch_id.is_none()) {
        gaps.push("material_batch");
    }
    if first.iter().any(|row| row.item_id.is_none()) {
        gaps.push("product");
    }
    if first.iter().any(|row| row.shift_id.is_none()) {
        gaps.push("shift");
    }
    gaps.push("sigma_level");
    let phenomena = phenomena(&first);
    if phenomena.is_null() {
        gaps.push("defect_phenomena");
    }

    let (rty_value, rty_detail, rty_gaps) = route_rty(&first);
    gaps.extend(rty_gaps);

    let first_ids: BTreeSet<_> = first
        .iter()
        .filter_map(|row| row.inspection_id.as_deref())
        .collect();
    let mut rework_quantity = 0;
    let mut rework_seen = false;
    let mut scrap_quantity = 0;
    let mut scrap_seen = false;
    let mut final_passed = passed;
    for event in events {
        if !in_window(event.minute, from, to) {
            continue;
        }
        if event.kind == REWORK_STARTED
            && event.payload["first_inspection_id"]
                .as_str()
                .is_some_and(|id| first_ids.contains(id))
        {
            rework_seen = true;
            rework_quantity += event.payload["quantity"].as_u64().unwrap_or(0);
        }
        if event.kind == REWORK_COMPLETED
            && event.payload["first_inspection_id"]
                .as_str()
                .is_some_and(|id| first_ids.contains(id))
        {
            match event.payload["disposition"].as_str() {
                Some("scrap") => {
                    scrap_seen = true;
                    scrap_quantity += event.payload["quantity"].as_u64().unwrap_or(0);
                }
                Some("pass") => {
                    final_passed += event.payload["quantity"].as_u64().unwrap_or(0);
                }
                _ => {}
            }
        }
    }
    if !rework_seen && failed_inspections > 0 {
        gaps.push("rework_facts");
    }

    json!({
        "from_minute": from,
        "to_minute": to,
        "opportunity_definition": OPPORTUNITY_DEFINITION,
        "inspected_quantity": inspected,
        "unknown_quantity_inspections": unknown_quantity,
        "defective_quantity": defective,
        "failed_inspections": failed_inspections,
        "failed_without_characteristics": failed_without_characteristics,
        "defect_count": defect_count,
        "opportunities": opportunities,
        "dpu": dpu(defect_count, inspected),
        "dpmo": opportunities.and_then(|value| dpmo(defect_count, value)),
        "defective_rate": ratio(defective, inspected),
        "sigma_level": Value::Null,
        "rty": rty_value,
        "rty_detail": rty_detail,
        "pareto": pareto(&pareto_counts),
        "phenomena": phenomena,
        "funnel": {
            "first_inspected_quantity": inspected,
            "first_passed_quantity": passed,
            "rework_quantity": if rework_seen { json!(rework_quantity) } else { Value::Null },
            "scrap_quantity": if scrap_seen { json!(scrap_quantity) } else { Value::Null },
            "final_passed_quantity": final_passed,
        },
        "reinspection_count": reinspections.len(),
        "layers": {
            "operation": layer_rows(&first, |row| row.operation.clone()),
            "equipment": layer_rows(&first, |row| row.equipment_id.clone()),
            "material_batch": layer_rows(&first, |row| row.material_batch_id.clone()),
            "product": layer_rows(&first, |row| row.item_id.clone()),
            "shift": layer_rows(&first, |row| row.shift_id.clone()),
        },
        "disposition_aging": disposition_aging(events, &first, context.clock),
        "gaps": gaps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(minute: u64, kind: &str, payload: Value) -> Event {
        Event {
            cursor: minute as usize,
            minute,
            kind: kind.into(),
            payload,
        }
    }

    fn inspection(
        minute: u64,
        order: &str,
        stage: &str,
        result: &str,
        quantity: u64,
        characteristics: &[&str],
        opportunities: Option<u64>,
        operation: &str,
    ) -> Event {
        let mut payload = json!({
            "work_order": order,
            "inspection_id": format!("QI-{minute}-{order}-{operation}"),
            "operation": operation,
            "equipment_id": "VMC-01",
            "material_batch_id": "MB-1",
            "quantity": quantity,
            "stage": stage,
            "result": result,
            "failed_characteristics": characteristics,
        });
        if let Some(opportunities) = opportunities {
            payload["measurement"] = json!({"opportunities": opportunities});
        }
        event(minute, INSPECTION, payload)
    }

    fn blank() -> Selection {
        Selection {
            from_minute: Some(0),
            to_minute: Some(200),
            operation: None,
            equipment_id: None,
            work_order: None,
        }
    }

    #[test]
    fn phenomena_are_ranked_apart_from_characteristics() {
        let record = |minute, result, failed: &[&str], found: Option<&[(&str, &str)]>| {
            let mut row = inspection(minute, "WO", "first", result, 1, failed, Some(5), "final");
            if let Some(found) = found {
                let items: Vec<_> = found
                    .iter()
                    .map(|(code, name)| json!({"code":code,"name":name}))
                    .collect();
                row.payload["defect_phenomena"] = json!({"catalog_version":"SIM-1","items":items});
            }
            row
        };
        let scratch = ("SCRATCH", "划伤");
        let burr = ("BURR", "毛刺");
        let mut events = vec![
            record(1, "pass", &[], Some(&[scratch])),
            record(2, "fail", &["width"], Some(&[burr, scratch])),
            record(3, "pass", &[], Some(&[])),
        ];
        let result = compose(&events, 0, 200, &blank());
        // Only the failed dimension counts as a defect.
        assert_eq!(result["defect_count"], 1);
        assert_eq!(result["pareto"][0]["defect_code"], "width");
        let found = &result["phenomena"];
        assert_eq!(found["catalog_versions"], json!(["SIM-1"]));
        assert_eq!(found["first_inspections"], 3);
        assert_eq!(found["pareto"][0]["phenomenon_code"], "SCRATCH");
        assert_eq!(found["pareto"][0]["phenomenon_name"], "划伤");
        assert_eq!(found["pareto"][0]["defect_count"], 2);
        assert_eq!(found["pareto"][1]["phenomenon_code"], "BURR");
        assert_eq!(found["layers"]["equipment"][0]["key"], "VMC-01");
        assert_eq!(found["layers"]["equipment"][0]["pareto"], found["pareto"]);

        // Looked and found none is an empty ranking. No dictionary is a gap.
        let clean = compose(&events[2..], 0, 200, &blank());
        assert_eq!(clean["phenomena"]["pareto"], json!([]));
        events.push(record(4, "pass", &[], None));
        let unknown = compose(&events, 0, 200, &blank());
        assert!(unknown["phenomena"].is_null());
        assert!(
            unknown["gaps"]
                .as_array()
                .unwrap()
                .contains(&json!("defect_phenomena"))
        );
    }

    #[test]
    fn fixed_sample_matches_dpu_dpmo_and_defective_rate() {
        let mut events = Vec::new();
        for index in 1..=97 {
            events.push(inspection(
                index,
                &format!("WO-{index}"),
                "first",
                "pass",
                1,
                &[],
                Some(5),
                "inspection",
            ));
        }
        events.push(inspection(
            98,
            "WO-98",
            "first",
            "fail",
            1,
            &["diameter", "width"],
            Some(5),
            "inspection",
        ));
        events.push(inspection(
            99,
            "WO-99",
            "first",
            "fail",
            1,
            &["diameter"],
            Some(5),
            "inspection",
        ));
        events.push(inspection(
            100,
            "WO-100",
            "first",
            "fail",
            1,
            &["length"],
            Some(5),
            "inspection",
        ));
        events.push(inspection(
            101,
            "WO-98",
            "reinspection",
            "fail",
            1,
            &["diameter"],
            Some(0),
            "inspection",
        ));
        let result = compose(&events, 0, 200, &blank());
        assert_eq!(result["inspected_quantity"], 100);
        assert_eq!(result["defect_count"], 4);
        assert_eq!(result["opportunities"], 500);
        assert_eq!(result["defective_quantity"], 3);
        assert!((result["dpu"].as_f64().unwrap() - 0.04).abs() < 1e-12);
        assert!((result["dpmo"].as_f64().unwrap() - 8000.0).abs() < 1e-9);
        assert!((result["defective_rate"].as_f64().unwrap() - 0.03).abs() < 1e-12);
        assert!(result["sigma_level"].is_null());
        assert_eq!(result["reinspection_count"], 1);
        let pareto_total: u64 = result["pareto"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["defect_count"].as_u64().unwrap())
            .sum();
        assert_eq!(pareto_total, 4);
    }

    #[test]
    fn two_comparable_operations_multiply_to_seventy_two_percent() {
        let events = vec![
            inspection(1, "WO-1", "first", "pass", 9, &[], Some(5), "machining"),
            inspection(
                2,
                "WO-2",
                "first",
                "fail",
                1,
                &["width"],
                Some(5),
                "machining",
            ),
            inspection(3, "WO-1", "first", "pass", 8, &[], Some(5), "inspection"),
            inspection(
                4,
                "WO-2",
                "first",
                "fail",
                2,
                &["width"],
                Some(5),
                "inspection",
            ),
        ];
        let result = compose(&events, 0, 10, &blank());
        assert!((result["rty"].as_f64().unwrap() - 0.72).abs() < 1e-12);
        assert_eq!(result["rty_detail"]["traced_orders"], 2);
    }

    #[test]
    fn split_routes_and_missing_opportunities_stay_uncomputed() {
        let events = vec![
            inspection(1, "WO-1", "first", "pass", 9, &[], Some(5), "machining"),
            inspection(2, "WO-1", "first", "pass", 9, &[], Some(5), "inspection"),
            inspection(3, "WO-2", "first", "pass", 8, &[], None, "inspection"),
        ];
        let result = compose(&events, 0, 10, &blank());
        assert!(result["rty"].is_null());
        assert!(result["dpmo"].is_null());
        assert!(result["opportunities"].is_null());
        assert!(
            result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "comparable_linear_route")
        );
        assert!(
            result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "opportunities")
        );
    }

    #[test]
    fn zero_defects_are_measured_and_empty_windows_stay_null() {
        let events = vec![inspection(
            4,
            "WO-1",
            "first",
            "pass",
            10,
            &[],
            Some(5),
            "inspection",
        )];
        let measured = compose(&events, 0, 10, &blank());
        assert_eq!(measured["defect_count"], 0);
        assert_eq!(measured["dpu"], 0.0);
        assert_eq!(measured["dpmo"], 0.0);
        let empty = compose(&events, 0, 4, &blank());
        assert_eq!(empty["inspected_quantity"], 0);
        assert!(empty["dpu"].is_null());
        assert!(empty["dpmo"].is_null());
    }

    #[test]
    fn failed_inspection_without_characteristics_is_counted_separately() {
        let events = vec![inspection(
            2,
            "WO-1",
            "first",
            "fail",
            4,
            &[],
            Some(5),
            "inspection",
        )];
        let result = compose(&events, 0, 5, &blank());
        assert_eq!(result["failed_inspections"], 1);
        assert_eq!(result["failed_without_characteristics"], 1);
        assert_eq!(result["defect_count"], 0);
        assert_eq!(result["defective_quantity"], 4);
        assert_eq!(result["dpu"], 0.0);
    }

    fn with_product(mut event: Event, item_id: &str, shift_id: &str) -> Event {
        event.payload["item_id"] = json!(item_id);
        event.payload["shift_id"] = json!(shift_id);
        event.payload["work_center_id"] = json!("WA-QA");
        event
    }

    #[test]
    fn product_and_shift_layers_keep_independent_denominators() {
        let events = vec![
            with_product(
                inspection(1, "WO-1", "first", "pass", 8, &[], Some(5), "inspection"),
                "WA-PART",
                "SHIFT-5",
            ),
            with_product(
                inspection(
                    2,
                    "WO-2",
                    "first",
                    "fail",
                    2,
                    &["diameter"],
                    Some(5),
                    "inspection",
                ),
                "WA-PART",
                "SHIFT-5",
            ),
            with_product(
                inspection(3, "WO-3", "first", "pass", 10, &[], Some(5), "inspection"),
                "WA-HOUSING",
                "SHIFT-1",
            ),
        ];
        let result = compose(&events, 0, 10, &blank());
        let products = result["layers"]["product"].as_array().unwrap();
        assert_eq!(products.len(), 2);
        let part = products.iter().find(|row| row["key"] == "WA-PART").unwrap();
        let housing = products
            .iter()
            .find(|row| row["key"] == "WA-HOUSING")
            .unwrap();
        assert_eq!(part["inspected_quantity"], 10);
        assert_eq!(part["defect_count"], 1);
        assert!((part["dpu"].as_f64().unwrap() - 0.1).abs() < 1e-12);
        assert_eq!(housing["inspected_quantity"], 10);
        assert_eq!(housing["defect_count"], 0);
        assert_eq!(housing["dpu"], 0.0);
        let shifts = result["layers"]["shift"].as_array().unwrap();
        assert_eq!(shifts.len(), 2);
        assert!(
            !result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "product" || gap == "shift")
        );
    }

    #[test]
    fn missing_product_or_shift_stays_a_gap() {
        let events = vec![inspection(
            1,
            "WO-1",
            "first",
            "pass",
            4,
            &[],
            Some(5),
            "inspection",
        )];
        let result = compose(&events, 0, 5, &blank());
        assert!(
            result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "product")
        );
        assert!(
            result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "shift")
        );
        assert!(result["layers"]["product"].as_array().unwrap().is_empty());
        assert!(result["layers"]["shift"].as_array().unwrap().is_empty());
    }

    #[test]
    fn frozen_finished_item_fills_product_without_guessing_shift() {
        let events = vec![inspection(
            4,
            "WO-1",
            "first",
            "fail",
            2,
            &["width"],
            Some(5),
            "inspection",
        )];
        let centers = BTreeMap::new();
        let result = compose_with(
            &events,
            0,
            10,
            &blank(),
            &Context {
                finished_item: Some("WA-PART"),
                product_mix: None,
                equipment_centers: &centers,
                settings: None,
                clock: 9,
            },
        );
        assert_eq!(result["layers"]["product"][0]["key"], "WA-PART");
        assert!(
            result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "shift")
        );
        assert_eq!(result["disposition_aging"]["outstanding_count"], 1);
        assert_eq!(result["disposition_aging"]["oldest_age_minutes"], 5);
        assert_eq!(
            result["disposition_aging"]["items"][0]["open_status"],
            "awaiting_disposition"
        );
    }

    #[test]
    fn completed_rework_leaves_the_disposition_queue() {
        let first = with_product(
            inspection(
                2,
                "WO-1",
                "first",
                "fail",
                1,
                &["width"],
                Some(5),
                "inspection",
            ),
            "WA-PART",
            "SHIFT-5",
        );
        let first_id = first.payload["inspection_id"].as_str().unwrap().to_owned();
        let events = vec![
            first,
            event(
                3,
                REWORK_STARTED,
                json!({"work_order":"WO-1","first_inspection_id": first_id, "quantity": 1}),
            ),
            event(
                6,
                REWORK_COMPLETED,
                json!({
                    "work_order":"WO-1",
                    "first_inspection_id": first_id,
                    "quantity": 1,
                    "disposition": "pass"
                }),
            ),
        ];
        let open = compose(&events[..2], 0, 10, &blank());
        assert_eq!(open["disposition_aging"]["outstanding_count"], 1);
        assert_eq!(
            open["disposition_aging"]["items"][0]["open_status"],
            "awaiting_reinspection"
        );
        assert_eq!(open["disposition_aging"]["oldest_age_minutes"], 7);
        let closed = compose(&events, 0, 10, &blank());
        assert_eq!(closed["disposition_aging"]["outstanding_count"], 0);
        assert!(closed["disposition_aging"]["oldest_age_minutes"].is_null());
    }
}
