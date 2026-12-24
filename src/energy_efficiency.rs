//! Window energy, peak load, good-piece intensity and cost boundary.

use std::collections::BTreeSet;

use mom_des::Event;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{process_sampling::Config, quality_facts::INSPECTION};

pub(crate) use mom_mcp::mes_world::{
    ENERGY_EFFICIENCY as OPERATION, ENERGY_EFFICIENCY_CONTRACT as CONTRACT,
};

pub(crate) const LABEL: &str = mom_mcp::mes_world::ENERGY_EFFICIENCY_LABEL;
const WATT_MINUTES_PER_KWH: f64 = 60_000.0;
pub(crate) const MAX_WINDOW: u64 = 1440;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub from_minute: Option<u64>,
    pub to_minute: Option<u64>,
    pub output_from_minute: Option<u64>,
    pub output_to_minute: Option<u64>,
    pub equipment_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct MeterMinute {
    pub meter_id: String,
    pub minute: u64,
    pub consumed_watt_minutes: i64,
    pub register_watt_minutes: i64,
}

#[derive(Clone)]
pub(crate) struct Sample {
    pub point_id: String,
    pub minute: u64,
    pub value: Option<f64>,
    pub quality: String,
    pub activity: Option<String>,
}

pub(crate) fn window_ok(from: u64, to: u64, clock: u64) -> bool {
    from < to && to <= clock + 1 && to - from <= MAX_WINDOW
}

fn kwh(watt_minutes: i64) -> f64 {
    watt_minutes as f64 / WATT_MINUTES_PER_KWH
}

fn activity_split(samples: &[&Sample], interval_minutes: u64) -> Option<(f64, f64, f64, f64)> {
    let mut running = 0.0;
    let mut idle = 0.0;
    let mut stopped = 0.0;
    let mut unallocated = 0.0;
    let mut known = false;
    for sample in samples {
        if sample.quality != "good" {
            continue;
        }
        let Some(kw) = sample.value else {
            continue;
        };
        let energy = kw * interval_minutes as f64 / 60.0;
        match sample.activity.as_deref() {
            Some("running") => {
                running += energy;
                known = true;
            }
            Some("idle" | "waiting_material" | "blocked" | "changeover") => {
                idle += energy;
                known = true;
            }
            Some("fault" | "repair" | "planned_stop") => {
                stopped += energy;
                known = true;
            }
            _ => unallocated += energy,
        }
    }
    known.then_some((running, idle, stopped, unallocated))
}

fn last_consumed(rows: &[MeterMinute], meter: &str, before: u64) -> i64 {
    rows.iter()
        .filter(|row| row.meter_id == meter && row.minute < before)
        .max_by_key(|row| row.minute)
        .map(|row| row.consumed_watt_minutes)
        .unwrap_or(0)
}

fn meter_delta(rows: &[MeterMinute], meter: &str, from: u64, to: u64) -> Option<i64> {
    if !rows
        .iter()
        .any(|row| row.meter_id == meter && (from..to).contains(&row.minute))
    {
        return None;
    }
    let start = last_consumed(rows, meter, from.max(1));
    let end = last_consumed(rows, meter, to);
    let mut previous = start;
    let mut ordered: Vec<_> = rows
        .iter()
        .filter(|row| row.meter_id == meter && (from..to).contains(&row.minute))
        .collect();
    ordered.sort_by_key(|row| row.minute);
    for row in ordered {
        if row.consumed_watt_minutes < previous {
            return None;
        }
        previous = row.consumed_watt_minutes;
    }
    (end >= start).then_some(end - start)
}

fn register_reset(rows: &[MeterMinute], meter: &str, from: u64, to: u64) -> bool {
    let mut previous = rows
        .iter()
        .filter(|row| row.meter_id == meter && row.minute < from.max(1))
        .max_by_key(|row| row.minute)
        .map(|row| row.register_watt_minutes);
    let mut ordered: Vec<_> = rows
        .iter()
        .filter(|row| row.meter_id == meter && (from..to).contains(&row.minute))
        .collect();
    ordered.sort_by_key(|row| row.minute);
    for row in ordered {
        if previous.is_some_and(|value| row.register_watt_minutes < value) {
            return true;
        }
        previous = Some(row.register_watt_minutes);
    }
    false
}

fn good_pieces(events: &[Event], from: u64, to: u64, equipment: Option<&str>) -> Option<i64> {
    let mut total = 0_i64;
    for event in events {
        if event.kind != INSPECTION || !(from..to).contains(&event.minute) {
            continue;
        }
        if event.payload["stage"].as_str() == Some("reinspection") {
            continue;
        }
        if equipment.is_some_and(|id| event.payload["equipment_id"].as_str() != Some(id)) {
            continue;
        }
        let passed = event.payload["result"].as_str() == Some("pass")
            || event.payload["passed"].as_bool() == Some(true);
        if !passed {
            continue;
        }
        total += event.payload["quantity"].as_u64()? as i64;
    }
    Some(total)
}

pub(crate) fn compose(
    config: &Config,
    meters: &[MeterMinute],
    samples: &[Sample],
    events: &[Event],
    from: u64,
    to: u64,
    selection: &Selection,
) -> Value {
    let output_from = selection.output_from_minute.unwrap_or(from);
    let output_to = selection.output_to_minute.unwrap_or(to);
    let scope_matches = output_from == from && output_to == to;
    let equipment = selection.equipment_id.as_deref();
    if equipment.is_some_and(|id| {
        id.is_empty()
            || id.len() > 128
            || !config.points.iter().any(|point| point.equipment_id == id)
    }) {
        return json!({"error":"INVALID_ARGUMENT"});
    }
    if selection
        .output_from_minute
        .zip(selection.output_to_minute)
        .is_some_and(|(start, end)| start >= end)
    {
        return json!({"error":"INVALID_ARGUMENT"});
    }
    let point_ids: BTreeSet<_> = config
        .points
        .iter()
        .filter(|point| equipment.is_none_or(|id| point.equipment_id == id))
        .map(|point| point.id.as_str())
        .collect();
    let mut gaps = BTreeSet::new();
    let mut counted_points = BTreeSet::new();
    let mut site = 0_i64;
    let mut child = 0_i64;
    let mut negative = false;
    let mut meter_rows = Vec::new();
    for meter in &config.meters {
        if !point_ids.contains(meter.point_id.as_str()) {
            continue;
        }
        match meter_delta(meters, &meter.id, from, to) {
            None if meters
                .iter()
                .any(|row| row.meter_id == meter.id && (from..to).contains(&row.minute)) =>
            {
                negative = true;
                gaps.insert("negative_consumption");
                meter_rows.push(json!({
                    "meter_id": meter.id,
                    "parent": meter.parent,
                    "consumed_kwh": Value::Null,
                    "register_reset": register_reset(meters, &meter.id, from, to),
                    "basis": "meter"
                }));
            }
            None => {
                gaps.insert("meter_without_samples");
                meter_rows.push(json!({
                    "meter_id": meter.id,
                    "parent": meter.parent,
                    "consumed_kwh": Value::Null,
                    "register_reset": false,
                    "basis": "unknown"
                }));
            }
            Some(delta) => {
                meter_rows.push(json!({
                    "meter_id": meter.id,
                    "parent": meter.parent,
                    "consumed_kwh": kwh(delta),
                    "register_reset": register_reset(meters, &meter.id, from, to),
                    "basis": "meter"
                }));
                if meter.parent.is_some() {
                    child += delta;
                } else if counted_points.insert(meter.point_id.as_str()) {
                    site += delta;
                } else {
                    gaps.insert("shared_meter_unallocated");
                }
            }
        }
    }
    let window_samples: Vec<_> = samples
        .iter()
        .filter(|sample| {
            point_ids.contains(sample.point_id.as_str()) && (from..to).contains(&sample.minute)
        })
        .collect();
    if window_samples.iter().any(|sample| sample.quality != "good") {
        gaps.insert("missing_samples");
    }
    let peak = window_samples
        .iter()
        .filter(|sample| sample.quality == "good")
        .filter_map(|sample| sample.value)
        .reduce(f64::max);
    if counted_points.is_empty() && !config.meters.is_empty() {
        gaps.insert("missing_root_meter_in_scope");
    }
    let energy = if counted_points.is_empty() || negative {
        None
    } else if meter_rows
        .iter()
        .any(|row| row["parent"].is_null() && row["consumed_kwh"].is_null())
    {
        None
    } else {
        Some(kwh(site))
    };
    let estimated = if config.meters.is_empty() {
        let watt_minutes: f64 = window_samples
            .iter()
            .filter(|sample| sample.quality == "good")
            .filter_map(|sample| sample.value)
            .map(|kw| kw * 1000.0 * config.interval_minutes as f64)
            .sum();
        gaps.insert("estimated_without_meter");
        window_samples
            .iter()
            .any(|s| s.quality == "good" && s.value.is_some())
            .then_some(watt_minutes / WATT_MINUTES_PER_KWH)
    } else {
        None
    };
    let pieces = good_pieces(events, output_from, output_to, equipment);
    let intensity = match (energy, pieces, scope_matches) {
        (Some(energy), Some(count), true) => crate::process_sampling::intensity(energy, count),
        _ => None,
    };
    if !scope_matches {
        gaps.insert("output_scope_mismatch");
    }
    if pieces == Some(0) {
        gaps.insert("zero_good_output");
    }
    if pieces.is_none() {
        gaps.insert("good_output_unknown");
    }
    gaps.insert("missing_tariff");
    let split = activity_split(&window_samples, config.interval_minutes);
    if split.is_none()
        || window_samples.iter().any(|sample| {
            sample.quality == "good" && sample.value.is_some() && sample.activity.is_none()
        })
    {
        gaps.insert("activity_split_unavailable");
    }
    let missing_minutes = window_samples
        .iter()
        .filter(|sample| sample.quality != "good")
        .count();
    let (running_kwh, idle_kwh, stopped_kwh, unallocated_activity_kwh) = match split {
        Some(split) => (
            json!(split.0),
            json!(split.1),
            json!(split.2),
            json!(split.3),
        ),
        None => (Value::Null, Value::Null, Value::Null, Value::Null),
    };
    json!({
        "from_minute": from,
        "to_minute": to,
        "output_from_minute": output_from,
        "output_to_minute": output_to,
        "energy_unit": "kWh",
        "power_unit": "kW",
        "energy_kwh": energy,
        "estimated_kwh": estimated,
        "peak_kw": peak,
        "unallocated_child_kwh": kwh(child),
        "good_pieces": pieces,
        "kwh_per_good_piece": intensity,
        "running_kwh": running_kwh,
        "idle_kwh": idle_kwh,
        "stopped_kwh": stopped_kwh,
        "unallocated_activity_kwh": unallocated_activity_kwh,
        "cost": Value::Null,
        "currency": Value::Null,
        "meters": meter_rows,
        "coverage": {
            "sampled_points": point_ids.len(),
            "sample_rows": window_samples.len(),
            "missing_minutes": missing_minutes
        },
        "gaps": gaps.into_iter().collect::<Vec<_>>(),
        "basis": if energy.is_some() { "meter" } else if estimated.is_some() { "estimate" } else { "unknown" }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process_sampling::{Meter, Point};

    fn config(with_meter: bool, shared_root: bool) -> Config {
        Config {
            interval_minutes: 1,
            points: vec![Point {
                id: "LOAD".into(),
                equipment_id: "VMC-01".into(),
                unit: "kW".into(),
                running_kw: 60.0,
                idle_kw: 5.0,
                fault_kw: 0.0,
                high_limit: 80.0,
                hysteresis: 2.0,
                diameter_shift_um: None,
            }],
            meters: if with_meter {
                let mut meters = vec![
                    Meter {
                        id: "M-MAIN".into(),
                        point_id: "LOAD".into(),
                        parent: None,
                    },
                    Meter {
                        id: "M-SUB".into(),
                        point_id: "LOAD".into(),
                        parent: Some("M-MAIN".into()),
                    },
                ];
                if shared_root {
                    meters.push(Meter {
                        id: "M-SHARE".into(),
                        point_id: "LOAD".into(),
                        parent: None,
                    });
                }
                meters
            } else {
                vec![]
            },
            interventions: vec![],
        }
    }

    fn selection() -> Selection {
        Selection {
            from_minute: Some(1),
            to_minute: Some(121),
            output_from_minute: None,
            output_to_minute: None,
            equipment_id: None,
        }
    }

    fn meters_for(minutes: u64, names: &[&str]) -> Vec<MeterMinute> {
        let mut rows = Vec::new();
        for minute in 1..=minutes {
            let consumed = (minute as i64) * 60_000;
            for meter in names {
                rows.push(MeterMinute {
                    meter_id: (*meter).into(),
                    minute,
                    consumed_watt_minutes: consumed,
                    register_watt_minutes: if minute == 40 { 0 } else { consumed },
                });
            }
        }
        rows
    }

    fn passed(quantity: u64, minute: u64) -> Event {
        Event {
            cursor: 1,
            minute,
            kind: INSPECTION.into(),
            payload: json!({"quantity":quantity,"result":"pass","stage":"first","equipment_id":"VMC-01"}),
        }
    }

    #[test]
    fn one_hundred_twenty_kwh_and_sixty_pieces_is_two_kwh_each() {
        let result = compose(
            &config(true, false),
            &meters_for(120, &["M-MAIN", "M-SUB"]),
            &[],
            &[passed(60, 120)],
            1,
            121,
            &selection(),
        );
        assert_eq!(result["energy_kwh"], 120.0);
        assert_eq!(result["good_pieces"], 60);
        assert_eq!(result["kwh_per_good_piece"], 2.0);
        assert_eq!(result["unallocated_child_kwh"], 120.0);
        assert!(result["cost"].is_null());
        assert!(
            result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "missing_tariff")
        );
    }

    #[test]
    fn zero_output_reports_total_only_and_scope_mismatch_blocks_division() {
        let result = compose(
            &config(true, false),
            &meters_for(120, &["M-MAIN", "M-SUB"]),
            &[],
            &[],
            1,
            121,
            &selection(),
        );
        assert_eq!(result["energy_kwh"], 120.0);
        assert_eq!(result["good_pieces"], 0);
        assert!(result["kwh_per_good_piece"].is_null());
        let mut mismatched = selection();
        mismatched.output_from_minute = Some(1);
        mismatched.output_to_minute = Some(60);
        let blocked = compose(
            &config(true, false),
            &meters_for(120, &["M-MAIN", "M-SUB"]),
            &[],
            &[passed(60, 30)],
            1,
            121,
            &mismatched,
        );
        assert!(blocked["kwh_per_good_piece"].is_null());
        assert!(
            blocked["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "output_scope_mismatch")
        );
    }

    #[test]
    fn later_window_excludes_history_and_empty_scope_is_unknown() {
        let rows = meters_for(120, &["M-MAIN", "M-SUB"]);
        assert_eq!(meter_delta(&rows, "M-MAIN", 61, 121), Some(60 * 60_000));
        let mut c = config(true, false);
        let mut point = config(false, false).points.remove(0);
        point.id = "AUX".into();
        point.equipment_id = "VMC-02".into();
        c.points.push(point);
        let mut scope = selection();
        scope.equipment_id = Some("VMC-02".into());
        assert!(compose(&c, &rows, &[], &[], 61, 121, &scope)["energy_kwh"].is_null());
        assert!(compose(&c, &rows, &[], &[], 121, 125, &selection())["energy_kwh"].is_null());
        assert!(
            compose(&config(false, false), &[], &[], &[], 1, 5, &selection())["estimated_kwh"]
                .is_null()
        );
    }

    #[test]
    fn reset_shared_meter_negative_drop_and_missing_meter_stay_separate() {
        let reset = compose(
            &config(true, false),
            &meters_for(45, &["M-MAIN", "M-SUB"]),
            &[],
            &[],
            1,
            46,
            &selection(),
        );
        assert_eq!(reset["energy_kwh"], 45.0);
        assert!(
            reset["meters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["register_reset"] == true)
        );
        let shared = compose(
            &config(true, true),
            &meters_for(10, &["M-MAIN", "M-SUB", "M-SHARE"]),
            &[],
            &[],
            1,
            11,
            &selection(),
        );
        assert_eq!(shared["energy_kwh"], 10.0);
        assert!(
            shared["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "shared_meter_unallocated")
        );
        let mut dropped = meters_for(3, &["M-MAIN"]);
        dropped[2].consumed_watt_minutes = 1;
        let negative = compose(&config(true, false), &dropped, &[], &[], 1, 4, &selection());
        assert!(negative["energy_kwh"].is_null());
        assert!(
            negative["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "negative_consumption")
        );
        let samples = [Sample {
            point_id: "LOAD".into(),
            minute: 1,
            value: Some(60.0),
            quality: "good".into(),
            activity: None,
        }];
        let estimated = compose(
            &config(false, false),
            &[],
            &samples,
            &[],
            1,
            2,
            &selection(),
        );
        assert!(estimated["energy_kwh"].is_null());
        assert_eq!(estimated["estimated_kwh"], 1.0);
        assert_eq!(estimated["basis"], "estimate");
    }

    #[test]
    fn activity_split_conserves_running_idle_and_stopped_energy() {
        let samples = [
            Sample {
                point_id: "LOAD".into(),
                minute: 1,
                value: Some(60.0),
                quality: "good".into(),
                activity: Some("running".into()),
            },
            Sample {
                point_id: "LOAD".into(),
                minute: 2,
                value: Some(5.0),
                quality: "good".into(),
                activity: Some("idle".into()),
            },
            Sample {
                point_id: "LOAD".into(),
                minute: 3,
                value: Some(0.0),
                quality: "good".into(),
                activity: Some("fault".into()),
            },
        ];
        let mut meters = Vec::new();
        let mut consumed = 0;
        for (minute, kw) in [(1, 60_000), (2, 5_000), (3, 0)] {
            consumed += kw;
            meters.push(MeterMinute {
                meter_id: "M-MAIN".into(),
                minute,
                consumed_watt_minutes: consumed,
                register_watt_minutes: consumed,
            });
        }
        let mut scope = selection();
        scope.from_minute = Some(1);
        scope.to_minute = Some(4);
        let result = compose(&config(true, false), &meters, &samples, &[], 1, 4, &scope);
        assert_eq!(result["energy_kwh"], 65.0 / 60.0);
        assert_eq!(result["running_kwh"], 1.0);
        assert_eq!(result["idle_kwh"], 5.0 / 60.0);
        assert_eq!(result["stopped_kwh"], 0.0);
        assert_eq!(result["unallocated_activity_kwh"], 0.0);
        assert!(
            !result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "activity_split_unavailable")
        );
    }
}
