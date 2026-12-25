//! Continuous measurement series, specification segments and balanced crossed Gage R&R.

use std::collections::{BTreeMap, BTreeSet};

use mom_des::Event;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::quality_facts::INSPECTION;

pub(crate) use mom_mcp::mes_world::{
    QUALITY_MEASUREMENTS as OPERATION, QUALITY_MEASUREMENTS_CONTRACT as CONTRACT,
};

pub(crate) const LABEL: &str = mom_mcp::mes_world::QUALITY_MEASUREMENTS_LABEL;
const METHOD: &str = "anova_crossed";
const PAGE_LIMIT: u64 = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub from_minute: Option<u64>,
    pub to_minute: Option<u64>,
    pub characteristic: Option<String>,
    pub operation: Option<String>,
    pub equipment_id: Option<String>,
    pub work_order: Option<String>,
    pub unit: Option<String>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
}

#[derive(Clone)]
struct Row {
    minute: u64,
    sample_id: String,
    inspection_id: String,
    work_order: String,
    operation: Option<String>,
    equipment_id: Option<String>,
    characteristic: String,
    subgroup: Option<u64>,
    stage: String,
    value: f64,
    unit: Option<String>,
    resolution: Option<f64>,
    spec_revision: Option<u64>,
    lower: Option<f64>,
    upper: Option<f64>,
    target: Option<f64>,
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_i64().map(|n| n as f64))
}

fn in_window(minute: u64, from: u64, to: u64) -> bool {
    (from..to).contains(&minute)
}

fn micrometers(unit: &str) -> Option<f64> {
    match unit {
        "um" | "µm" => Some(1.0),
        "mm" => Some(1000.0),
        "cm" => Some(10_000.0),
        _ => None,
    }
}

pub(crate) fn known_unit(unit: &str) -> bool {
    micrometers(unit).is_some()
}

fn convert(value: f64, from: &str, to: &str) -> Option<f64> {
    Some(value * micrometers(from)? / micrometers(to)?)
}

fn matches(row: &Row, selection: &Selection) -> bool {
    selection
        .characteristic
        .as_deref()
        .is_none_or(|value| row.characteristic == value)
        && selection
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

fn rows_from(event: &Event) -> Vec<Row> {
    if event.kind != INSPECTION {
        return Vec::new();
    }
    let payload = &event.payload;
    let Some(work_order) = text(&payload["work_order"]) else {
        return Vec::new();
    };
    let measurement = &payload["measurement"];
    let Some(values) = measurement["values"].as_object() else {
        return Vec::new();
    };
    let sample_id = text(&measurement["sample_id"]).unwrap_or_default();
    let inspection_id = text(&payload["inspection_id"]).unwrap_or_default();
    let stage = text(&payload["stage"]).unwrap_or_else(|| "first".into());
    values
        .iter()
        .filter_map(|(characteristic, value)| {
            Some(Row {
                minute: event.minute,
                sample_id: sample_id.clone(),
                inspection_id: inspection_id.clone(),
                work_order: work_order.clone(),
                operation: text(&payload["operation"]),
                equipment_id: text(&payload["equipment_id"]),
                characteristic: characteristic.clone(),
                subgroup: measurement["subgroup"].as_u64(),
                stage: stage.clone(),
                value: number(value)?,
                unit: text(&measurement["unit"]),
                resolution: number(&measurement["resolution"]),
                spec_revision: measurement["spec_revision"].as_u64(),
                lower: number(&measurement["lower"]),
                upper: number(&measurement["upper"]),
                target: number(&measurement["target"]),
            })
        })
        .collect()
}

fn display_value(row: &Row, unit: Option<&str>) -> Option<f64> {
    match (unit, row.unit.as_deref()) {
        (None, _) => Some(row.value),
        (Some(target), Some(from)) => convert(row.value, from, target),
        (Some(_), None) => None,
    }
}

fn series_item(row: &Row, unit: Option<&str>) -> Value {
    json!({
        "minute": row.minute,
        "sample_id": row.sample_id,
        "inspection_id": row.inspection_id,
        "work_order": row.work_order,
        "operation": row.operation,
        "equipment_id": row.equipment_id,
        "characteristic": row.characteristic,
        "subgroup": row.subgroup,
        "stage": row.stage,
        "value": display_value(row, unit),
        "recorded_value": row.value,
        "recorded_unit": row.unit,
        "unit": unit.or(row.unit.as_deref()),
        "resolution": row.resolution,
        "spec_revision": row.spec_revision,
        "lower": row.lower,
        "upper": row.upper,
        "target": row.target,
        "missing_reason": if row.unit.is_none() { json!("missing_unit") } else { Value::Null },
    })
}

fn specs(rows: &[Row]) -> Vec<Value> {
    let mut groups: BTreeMap<(String, Option<u64>, Option<String>), Vec<&Row>> = BTreeMap::new();
    for row in rows {
        groups
            .entry((
                row.characteristic.clone(),
                row.spec_revision,
                row.unit.clone(),
            ))
            .or_default()
            .push(row);
    }
    groups
        .into_iter()
        .map(|((characteristic, spec_revision, unit), items)| {
            json!({
                "characteristic": characteristic,
                "spec_revision": spec_revision,
                "unit": unit,
                "lower": items[0].lower,
                "upper": items[0].upper,
                "target": items[0].target,
                "limit_side": match (items[0].lower, items[0].upper) {
                    (Some(_), Some(_)) => "bilateral",
                    (Some(_), None) => "lower",
                    (None, Some(_)) => "upper",
                    (None, None) => "unknown",
                },
                "count": items.len(),
                "from_minute": items.iter().map(|row| row.minute).min(),
                "to_minute": items.iter().map(|row| row.minute).max(),
            })
        })
        .collect()
}

fn merged(rows: &[Row], unit: Option<&str>) -> (Value, Vec<&'static str>) {
    let mut gaps = Vec::new();
    if rows.is_empty() {
        return (Value::Null, gaps);
    }
    if rows.iter().any(|row| row.unit.is_none()) {
        gaps.push("missing_unit");
        return (Value::Null, gaps);
    }
    let units: BTreeSet<_> = rows.iter().filter_map(|row| row.unit.clone()).collect();
    let target = unit
        .map(str::to_owned)
        .or_else(|| (units.len() == 1).then(|| units.iter().next().unwrap().clone()));
    let Some(target) = target else {
        gaps.push("mixed_units");
        return (Value::Null, gaps);
    };
    let mut values = Vec::new();
    for row in rows {
        let Some(value) = convert(row.value, row.unit.as_deref().unwrap(), &target) else {
            gaps.push("unit_conversion_unavailable");
            return (Value::Null, gaps);
        };
        values.push(value);
    }
    let count = values.len() as f64;
    let mean = values.iter().sum::<f64>() / count;
    (
        json!({
            "unit": target,
            "count": values.len(),
            "mean": mean,
            "conversion": units.iter().map(|from| json!({
                "from": from,
                "to": target,
                "factor": micrometers(from).unwrap() / micrometers(&target).unwrap(),
            })).collect::<Vec<_>>(),
        }),
        gaps,
    )
}

fn histogram(rows: &[Row], selection: &Selection) -> Value {
    let Some(characteristic) = selection.characteristic.as_deref() else {
        return Value::Null;
    };
    let unit = selection.unit.as_deref();
    let values: Vec<f64> = rows
        .iter()
        .filter(|row| row.characteristic == characteristic)
        .filter_map(|row| display_value(row, unit))
        .collect();
    if values.is_empty() {
        return Value::Null;
    }
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let width = rows
        .iter()
        .find_map(|row| row.resolution)
        .filter(|width| *width > 0.0)
        .unwrap_or(1.0);
    let start = (min / width).floor() * width;
    let bins = (((max - start) / width).floor() as i64 + 1).max(1) as usize;
    let mut counts = vec![0u64; bins.min(64)];
    for value in &values {
        let index = (((value - start) / width).floor() as usize).min(counts.len() - 1);
        counts[index] += 1;
    }
    json!({
        "characteristic": characteristic,
        "unit": unit.or(rows.first().and_then(|row| row.unit.as_deref())),
        "bin_width": width,
        "bins": counts.iter().enumerate().map(|(index, count)| json!({
            "from": start + index as f64 * width,
            "count": count,
        })).collect::<Vec<_>>(),
    })
}

fn study_from(events: &[Event], from: u64, to: u64) -> Option<(u64, Value)> {
    events.iter().find_map(|event| {
        (event.kind == INSPECTION && in_window(event.minute, from, to))
            .then(|| event.payload.get("gauge_study").cloned())
            .flatten()
            .filter(|study| study.is_object())
            .map(|study| (event.minute, study))
    })
}

/// The gauge study that supports a window: a study stays usable after it was done, so take
/// the latest eligible one before `to`. A newer failed study is disclosed, not hidden.
pub(crate) fn supporting_study(events: &[Event], from: u64, to: u64) -> Option<Value> {
    let mut later_ineligible = None;
    for event in events.iter().rev().filter(|event| event.minute < to) {
        let Some((minute, study)) =
            study_from(std::slice::from_ref(event), event.minute, event.minute + 1)
        else {
            continue;
        };
        let view = study_view(minute, &study);
        if view["eligible"] == true {
            return Some(json!({
                "minute": minute,
                "characteristic": view["characteristic"],
                "in_window": minute >= from,
                "later_ineligible_minute": later_ineligible,
            }));
        }
        later_ineligible.get_or_insert(minute);
    }
    None
}

fn anova(records: &[(u64, u64, u64, f64)]) -> Option<Value> {
    let parts: BTreeSet<_> = records.iter().map(|row| row.0).collect();
    let appraisers: BTreeSet<_> = records.iter().map(|row| row.1).collect();
    let trials: BTreeSet<_> = records.iter().map(|row| row.2).collect();
    let p = parts.len();
    let a = appraisers.len();
    let r = trials.len();
    if p < 2 || a < 2 || r < 2 || records.len() != p * a * r {
        return None;
    }
    let mut cells = BTreeMap::new();
    for &(part, appraiser, trial, value) in records {
        if cells.insert((part, appraiser, trial), value).is_some() {
            return None;
        }
    }
    if cells.len() != p * a * r {
        return None;
    }
    let n = records.len() as f64;
    let grand = records.iter().map(|row| row.3).sum::<f64>() / n;
    let part_mean = |part| {
        records
            .iter()
            .filter(|row| row.0 == part)
            .map(|row| row.3)
            .sum::<f64>()
            / (a * r) as f64
    };
    let app_mean = |appraiser| {
        records
            .iter()
            .filter(|row| row.1 == appraiser)
            .map(|row| row.3)
            .sum::<f64>()
            / (p * r) as f64
    };
    let cell_mean = |part, appraiser| {
        records
            .iter()
            .filter(|row| row.0 == part && row.1 == appraiser)
            .map(|row| row.3)
            .sum::<f64>()
            / r as f64
    };
    let ss_part = (a * r) as f64
        * parts
            .iter()
            .map(|part| (part_mean(*part) - grand).powi(2))
            .sum::<f64>();
    let ss_app = (p * r) as f64
        * appraisers
            .iter()
            .map(|appraiser| (app_mean(*appraiser) - grand).powi(2))
            .sum::<f64>();
    let ss_int = r as f64
        * parts
            .iter()
            .flat_map(|part| {
                appraisers.iter().map(move |appraiser| {
                    (cell_mean(*part, *appraiser) - part_mean(*part) - app_mean(*appraiser) + grand)
                        .powi(2)
                })
            })
            .sum::<f64>();
    let ss_rep = records
        .iter()
        .map(|row| (row.3 - cell_mean(row.0, row.1)).powi(2))
        .sum::<f64>();
    let ms_part = ss_part / (p - 1) as f64;
    let ms_app = ss_app / (a - 1) as f64;
    let ms_int = ss_int / ((p - 1) * (a - 1)) as f64;
    let ms_rep = ss_rep / (p * a * (r - 1)) as f64;
    let repeatability = ms_rep;
    let interaction = ((ms_int - ms_rep) / r as f64).max(0.0);
    let reproducibility = ((ms_app - ms_int) / (p * r) as f64).max(0.0) + interaction;
    let part = ((ms_part - ms_int) / (a * r) as f64).max(0.0);
    Some(json!({
        "repeatability_variance": repeatability,
        "reproducibility_variance": reproducibility,
        "interaction_variance": interaction,
        "part_variance": part,
        "repeatability_denominator": p * a * (r - 1),
        "parts": p,
        "appraisers": a,
        "trials": r,
    }))
}

fn msa(events: &[Event], from: u64, to: u64) -> (Value, Vec<&'static str>) {
    let Some((minute, study)) = study_from(events, from, to) else {
        let recorded = events
            .iter()
            .any(|event| event.kind == INSPECTION && event.payload.get("gauge_study").is_some());
        return (
            Value::Null,
            if recorded {
                vec!["study_outside_window"]
            } else {
                vec!["gauge_study"]
            },
        );
    };
    (study_view(minute, &study), Vec::new())
}

fn study_view(minute: u64, study: &Value) -> Value {
    let mut limitations = Vec::new();
    if study["calibrated"] != true {
        limitations.push("uncalibrated");
    }
    if study["missing_trial"] == true {
        limitations.push("missing_trial");
    }
    let mut records = Vec::new();
    let mut incomplete = false;
    for record in study["records"].as_array().into_iter().flatten() {
        let (Some(part), Some(appraiser), Some(trial), Some(value)) = (
            record["part"].as_u64(),
            record["appraiser"].as_u64(),
            record["trial"].as_u64(),
            number(&record["value"]),
        ) else {
            incomplete = true;
            continue;
        };
        records.push((part, appraiser, trial, value));
    }
    if incomplete || records.iter().any(|row| row.1 == 0) {
        limitations.push("missing_appraiser");
    }
    records.sort_by_key(|row| (row.0, row.1, row.2));
    let balanced = anova(&records);
    if balanced.is_none() {
        limitations.push("unbalanced_or_nested");
    }
    let eligible = limitations.is_empty() && study["eligible"] == true;
    let components = if eligible { balanced } else { None };
    let public_records: Vec<Value> = records
        .iter()
        .map(|(part, appraiser, trial, value)| {
            json!({
                "part": part,
                "appraiser": appraiser,
                "trial": trial,
                "value": value,
            })
        })
        .collect();
    json!({
        "minute": minute,
        "characteristic": study["characteristic"],
        "unit": study["unit"],
        "method": METHOD,
        "design": "balanced_crossed",
        "record_count": public_records.len(),
        "records": public_records,
        "components": components,
        "eligible": eligible,
        "limitations": limitations,
    })
}

pub(crate) fn compose(events: &[Event], from: u64, to: u64, selection: &Selection) -> Value {
    let continuous = events.iter().any(|event| {
        event.kind == INSPECTION && event.payload["measurement"]["values"].is_object()
    });
    let mut rows: Vec<Row> = events
        .iter()
        .filter(|event| in_window(event.minute, from, to))
        .flat_map(rows_from)
        .filter(|row| matches(row, selection))
        .collect();
    rows.sort_by(|left, right| {
        left.minute
            .cmp(&right.minute)
            .then(left.sample_id.cmp(&right.sample_id))
            .then(left.characteristic.cmp(&right.characteristic))
            .then(left.inspection_id.cmp(&right.inspection_id))
            .then(left.stage.cmp(&right.stage))
    });
    let limit = selection.limit.unwrap_or(20).min(PAGE_LIMIT) as usize;
    let offset = selection.offset.unwrap_or(0) as usize;
    let page: Vec<Value> = rows
        .iter()
        .skip(offset)
        .take(limit)
        .map(|row| series_item(row, selection.unit.as_deref()))
        .collect();
    let next_offset = (offset + page.len() < rows.len()).then_some(offset + page.len());
    let (merged, mut gaps) = merged(&rows, selection.unit.as_deref());
    let (msa, msa_gaps) = msa(events, from, to);
    gaps.extend(msa_gaps);
    if !continuous {
        gaps.push("continuous_measurement");
    }
    let measurement_count = if continuous {
        json!(rows.len())
    } else {
        Value::Null
    };
    json!({
        "contract": CONTRACT,
        "from_minute": from,
        "to_minute": to,
        "measurement_count": measurement_count,
        "series": page,
        "next_offset": next_offset,
        "specs": specs(&rows),
        "merged": merged,
        "histogram": histogram(&rows, selection),
        "msa": msa,
        "coverage": if continuous {
            if rows.is_empty() { "NO_MEASUREMENT_IN_WINDOW" } else { "CONTINUOUS_MEASUREMENT" }
        } else {
            "BINARY_INSPECTION_ONLY"
        },
        "gaps": gaps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality_facts::sampling::Plan;

    fn event(minute: u64, payload: Value) -> Event {
        Event {
            cursor: minute as usize,
            minute,
            kind: INSPECTION.into(),
            payload,
        }
    }

    fn sample_event(
        minute: u64,
        order: &str,
        sample: &crate::quality_facts::sampling::Sample,
    ) -> Event {
        event(
            minute,
            json!({
                "work_order": order,
                "inspection_id": format!("QI-{minute}"),
                "operation": "inspection",
                "equipment_id": "VMC-01",
                "stage": "first",
                "result": "pass",
                "measurement": sample.evidence,
            }),
        )
    }

    fn blank() -> Selection {
        Selection {
            from_minute: Some(0),
            to_minute: Some(200),
            characteristic: Some("diameter".into()),
            operation: None,
            equipment_id: None,
            work_order: None,
            unit: None,
            limit: Some(50),
            offset: None,
        }
    }

    fn plan() -> Plan {
        Plan {
            seed: 42,
            disturbed_start: false,
            calibrated: true,
            missing_trial: false,
            recurring_causes: Vec::new(),
        }
    }

    #[test]
    fn two_spec_revisions_stay_segmented_and_units_convert() {
        let plan = plan();
        let events = vec![
            sample_event(1, "WO-80", &plan.measure(80, None)),
            sample_event(2, "WO-81", &plan.measure(81, None)),
        ];
        let result = compose(&events, 0, 3, &blank());
        let specs = result["specs"].as_array().unwrap();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0]["spec_revision"], 1);
        assert_eq!(specs[0]["upper"], 10020.0);
        assert_eq!(specs[1]["spec_revision"], 2);
        assert_eq!(specs[1]["upper"], 10018.0);
        let recorded = result["series"][0]["recorded_value"].as_f64().unwrap();
        let mut converted = blank();
        converted.unit = Some("mm".into());
        let mm = compose(&events, 0, 3, &converted);
        assert!((mm["series"][0]["value"].as_f64().unwrap() - recorded / 1000.0).abs() < 1e-12);
        assert_eq!(mm["merged"]["unit"], "mm");
        assert_eq!(mm["merged"]["conversion"][0]["factor"], 0.001);
        assert_eq!(result["series"][0]["sample_id"], "LOT-80");
        assert_eq!(compose(&events, 0, 3, &blank())["series"], result["series"]);
    }

    #[test]
    fn missing_unit_refuses_merge_and_binary_rows_are_not_inferred() {
        let plan = plan();
        let mut missing = plan.measure(1, None);
        missing.evidence["unit"] = Value::Null;
        let events = vec![
            sample_event(1, "WO-1", &missing),
            event(
                2,
                json!({
                    "work_order": "WO-2",
                    "inspection_id": "QI-2",
                    "stage": "first",
                    "result": "fail",
                    "failed_characteristics": ["diameter"],
                }),
            ),
        ];
        let result = compose(&events, 0, 3, &blank());
        assert!(result["merged"].is_null());
        assert!(
            result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "missing_unit")
        );
        assert_eq!(result["measurement_count"], 1);
        assert_eq!(result["series"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn mixed_known_units_merge_only_after_traceable_conversion() {
        let plan = plan();
        let first = plan.measure(1, None);
        let mut second = plan.measure(2, None);
        let diameter = second.evidence["values"]["diameter"].as_f64().unwrap();
        second.evidence["unit"] = json!("mm");
        second.evidence["values"]["diameter"] = json!(diameter / 1000.0);
        let events = vec![
            sample_event(1, "WO-1", &first),
            sample_event(2, "WO-2", &second),
        ];
        let refused = compose(&events, 0, 3, &blank());
        assert!(refused["merged"].is_null());
        assert!(
            refused["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "mixed_units")
        );
        let mut selection = blank();
        selection.unit = Some("um".into());
        let merged = compose(&events, 0, 3, &selection);
        assert_eq!(merged["merged"]["count"], 2);
        assert_eq!(merged["merged"]["unit"], "um");
        let factors: Vec<_> = merged["merged"]["conversion"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["from"].as_str().unwrap().to_owned(),
                    row["factor"].as_f64(),
                )
            })
            .collect();
        assert!(
            factors
                .iter()
                .any(|(unit, factor)| unit == "mm" && *factor == Some(1000.0))
        );
    }

    #[test]
    fn balanced_study_matches_independent_variance_reference() {
        let plan = plan();
        let mut payload = json!({
            "work_order": "WO-1",
            "inspection_id": "QI-1",
            "operation": "inspection",
            "stage": "first",
            "measurement": plan.measure(1, None).evidence,
            "gauge_study": plan.study(),
        });
        let events = vec![event(4, payload.clone())];
        let result = compose(&events, 0, 5, &blank());
        let components = &result["msa"]["components"];
        assert_eq!(result["msa"]["method"], METHOD);
        assert_eq!(result["msa"]["record_count"], 60);
        assert!((components["repeatability_variance"].as_f64().unwrap() - 1.95).abs() < 1e-9);
        assert!(
            (components["reproducibility_variance"].as_f64().unwrap() - 0.5240740740739771).abs()
                < 1e-9
        );
        assert_eq!(components["repeatability_denominator"], 30);
        let again = compose(&events, 0, 5, &blank());
        assert_eq!(again["msa"], result["msa"]);

        payload["gauge_study"]["calibrated"] = json!(false);
        payload["gauge_study"]["eligible"] = json!(false);
        let limited = compose(&[event(4, payload)], 0, 5, &blank());
        assert!(limited["msa"]["components"].is_null());
        assert!(
            limited["msa"]["limitations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item == "uncalibrated")
        );
        assert_eq!(limited["msa"]["record_count"], 60);
    }

    #[test]
    fn missing_trial_keeps_raw_records_and_scope_hides_other_orders() {
        let mut plan = plan();
        plan.missing_trial = true;
        let events = vec![
            event(
                1,
                json!({
                    "work_order": "WO-1",
                    "inspection_id": "QI-1",
                    "measurement": plan.measure(1, None).evidence,
                    "gauge_study": plan.study(),
                }),
            ),
            sample_event(2, "WO-2", &plan.measure(2, None)),
        ];
        let mut selection = blank();
        selection.work_order = Some("WO-1".into());
        let result = compose(&events, 0, 3, &selection);
        assert_eq!(result["measurement_count"], 1);
        assert!(
            result["series"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["work_order"] == "WO-1")
        );
        assert!(result["msa"]["components"].is_null());
        assert_eq!(result["msa"]["record_count"], 59);
        assert!(
            result["msa"]["limitations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item == "missing_trial")
        );
    }

    #[test]
    fn empty_window_is_zero_only_when_continuous_facts_exist() {
        let plan = plan();
        let events = vec![sample_event(5, "WO-1", &plan.measure(1, None))];
        let empty = compose(&events, 0, 5, &blank());
        assert_eq!(empty["measurement_count"], 0);
        assert_eq!(empty["coverage"], "NO_MEASUREMENT_IN_WINDOW");
        let binary = compose(
            &[event(
                1,
                json!({"work_order":"WO-1","result":"pass","failed_characteristics":[]}),
            )],
            0,
            2,
            &blank(),
        );
        assert!(binary["measurement_count"].is_null());
        assert_eq!(binary["coverage"], "BINARY_INSPECTION_ONLY");
    }
}
