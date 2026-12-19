//! Defect Pareto, DPU, DPMO and comparable-route rolled throughput yield.

use std::collections::{BTreeMap, BTreeSet};

use mom_des::Event;
use serde::Deserialize;
use serde_json::{Value, json};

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
    quantity: Option<u64>,
    result: Option<String>,
    characteristics: Vec<String>,
    opportunities: Option<u64>,
    stage: String,
}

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
        quantity: payload["quantity"].as_u64(),
        result: text(&payload["result"]),
        characteristics: characteristics(payload),
        opportunities: payload["measurement"]["opportunities"].as_u64(),
        stage: text(&payload["stage"]).unwrap_or_else(|| "first".into()),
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
    let inspections: Vec<Inspection> = events.iter().filter_map(inspection_from).collect();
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
    gaps.push("product");
    gaps.push("shift");
    gaps.push("sigma_level");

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
        },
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
}
