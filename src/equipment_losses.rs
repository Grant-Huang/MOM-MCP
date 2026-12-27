//! OEE factors, classified losses and unrecovered equipment evidence.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) use mom_mcp::mes_world::{
    EQUIPMENT_LOSSES as OPERATION, EQUIPMENT_LOSSES_CONTRACT as CONTRACT,
};

pub(crate) const LABEL: &str = mom_mcp::mes_world::EQUIPMENT_LOSSES_LABEL;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub from_minute: Option<u64>,
    pub to_minute: Option<u64>,
    pub equipment_id: Option<String>,
    pub micro_stop_threshold_minutes: Option<u64>,
    pub threshold_version: Option<String>,
}

pub(crate) fn oee(availability: f64, performance: f64, quality: f64) -> f64 {
    availability * performance * quality
}

pub(crate) fn clip_minutes(start: u64, end: u64, from: u64, to: u64) -> u64 {
    end.min(to).saturating_sub(start.max(from))
}

pub(crate) fn start_in_window(start: u64, from: u64, to: u64) -> bool {
    (from..to).contains(&start)
}

pub(crate) fn weighted_ideal_seconds(parts: &Value) -> Option<f64> {
    let parts = parts.as_array()?;
    let mut total = 0.0;
    for part in parts {
        let quantity = part["quantity"].as_u64()? as f64;
        let seconds = part["standard_seconds_per_unit"].as_f64()?;
        total += quantity * seconds;
    }
    Some(total)
}

/// Idle stretches no longer than the threshold. All null without complete state history. A
/// missing calendar leaves them known, only the losses against planned time are not.
#[derive(Default)]
struct MicroStops {
    minutes: Option<u64>,
    starts: Option<u64>,
    in_plan: Option<u64>,
}

impl MicroStops {
    /// The whole stretch decides whether it was short, so a long stop cut by the window edge
    /// never counts. A device that is still idle has no known length yet.
    fn of(stretches: Option<&Vec<Value>>, from: u64, to: u64, threshold: u64) -> Self {
        let Some(stretches) = stretches else {
            return Self::default();
        };
        let (mut minutes, mut starts, mut in_plan) = (0, 0, 0);
        for stretch in stretches {
            let (Some(start), Some(end)) = (stretch["start"].as_u64(), stretch["end"].as_u64())
            else {
                continue;
            };
            if end - start > threshold {
                continue;
            }
            minutes += stretch["minutes"].as_u64().unwrap_or(0);
            in_plan += stretch["in_plan"].as_u64().unwrap_or(0);
            starts += u64::from(start_in_window(start, from, to));
        }
        Self {
            minutes: Some(minutes),
            starts: Some(starts),
            in_plan: Some(in_plan),
        }
    }
}

pub(crate) fn compose_device(
    item: &Value,
    from: u64,
    to: u64,
    micro_stop_threshold: Option<u64>,
    threshold_version: Option<&str>,
) -> Value {
    let efficiency = &item["efficiency"];
    let availability = efficiency["availability"].as_f64();
    let performance = efficiency["performance"].as_f64();
    let quality = efficiency["quality"].as_f64();
    let oee = match (availability, performance, quality) {
        (Some(a), Some(p), Some(q)) => json!(oee(a, p, q)),
        _ => Value::Null,
    };
    let planned = efficiency["planned_minutes"].as_u64();
    let operating = efficiency["operating_minutes"].as_u64();
    let standard_time_parts = efficiency["standard_time_parts"].clone();
    let ideal_seconds = weighted_ideal_seconds(&standard_time_parts)
        .or_else(|| efficiency["ideal_production_seconds"].as_f64());
    let inspected = efficiency["inspected_quantity"].as_u64();
    let passed = efficiency["first_pass_quantity"].as_u64();
    let states = &item["states"]["minutes"];
    let fault = states["fault"].as_u64();
    let repair = states["repair"].as_u64();
    let changeover = states["changeover"].as_u64();
    let planned_stop = states["planned_stop"].as_u64();
    let speed_loss_minutes = match (operating, ideal_seconds) {
        (Some(operating), Some(ideal)) => {
            let ideal_minutes = ideal / 60.0;
            Some((operating as f64 - ideal_minutes).max(0.0))
        }
        _ => None,
    };
    let quality_loss_quantity = match (inspected, passed) {
        (Some(inspected), Some(passed)) => Some(inspected.saturating_sub(passed)),
        _ => None,
    };
    let availability_loss = match (planned, operating) {
        (Some(planned), Some(operating)) => Some(planned.saturating_sub(operating)),
        _ => None,
    };
    // Planned time already leaves out planned stops, so they are not part of the loss.
    // Only faults, repairs and changeovers inside planned time explain it.
    let classified = item["states"]["classified_in_plan_minutes"]
        .as_u64()
        .unwrap_or_else(|| [fault, repair, changeover].into_iter().flatten().sum());
    let micro_stops = micro_stop_threshold.map(|threshold| {
        let known = item["states"]["idle_stretches"].as_array();
        MicroStops::of(known, from, to, threshold)
    });
    let micro_in_plan = micro_stops
        .as_ref()
        .and_then(|stops| stops.in_plan)
        .unwrap_or(0);
    let explained = classified + micro_in_plan;
    let residual = availability_loss.map(|loss| loss.saturating_sub(explained));
    // Every lost minute once: the recorded states, then what no state covers. Micro stops are
    // short idle minutes seen by length, so they stay out of this split.
    let by_cause = availability_loss.map(|loss| {
        let causes = item["states"]["lost_in_plan"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let recorded: u64 = causes
            .iter()
            .filter_map(|cause| cause["minutes"].as_u64())
            .sum();
        json!({"items":causes,"unrecorded_minutes":loss.saturating_sub(recorded)})
    });
    let faults = item["reliability"]["faults"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut starts = 0u64;
    let mut overlap_minutes = 0u64;
    let mut unrecovered = Vec::new();
    let mut recovered = Vec::new();
    for fault in &faults {
        let Some(start) = fault["start_minute"].as_u64() else {
            continue;
        };
        let end = fault["end_minute"].as_u64().unwrap_or(to);
        overlap_minutes += clip_minutes(start, end, from, to);
        if start_in_window(start, from, to) {
            starts += 1;
        }
        if fault["end_minute"].is_null() || fault["end_minute"].as_u64().is_some_and(|end| end > to)
        {
            unrecovered.push(fault.clone());
        } else if let Some(end) = fault["end_minute"].as_u64()
            && end > from
            && end <= to
        {
            recovered.push(json!({
                "start_minute": start,
                "end_minute": end,
                "recovery_minutes": end.saturating_sub(start),
                "repair_labor_minutes": Value::Null,
            }));
        }
    }
    let micro_stop = micro_stops.map(|stops| {
        json!({
            "threshold_minutes": micro_stop_threshold,
            "threshold_version": threshold_version,
            "minutes": stops.minutes,
            "starts": stops.starts,
        })
    });
    let mut gaps = vec!["predictive_maintenance", "repair_labor_minutes"];
    if micro_stop_threshold.is_none() {
        gaps.push("micro_stop_threshold");
    }
    if availability.is_none() || performance.is_none() || quality.is_none() {
        gaps.push("oee_factors");
    }
    json!({
        "equipment_id": item["equipment_id"],
        "from_minute": from,
        "to_minute": to,
        "availability": {
            "value": availability,
            "operating_minutes": operating,
            "planned_minutes": planned,
        },
        "performance": {
            "value": performance,
            "ideal_production_seconds": ideal_seconds,
            "operating_minutes": operating,
            "standard_time_parts": standard_time_parts,
        },
        "quality": {
            "value": quality,
            "first_pass_quantity": passed,
            "inspected_quantity": inspected,
        },
        "oee": oee,
        "weighting": "standard_time",
        "standard_time_parts": standard_time_parts,
        "losses": {
            "fault_minutes": fault,
            "repair_minutes": repair,
            "changeover_minutes": changeover,
            "planned_stop_minutes": planned_stop,
            "micro_stop": micro_stop,
            "speed_loss_minutes": speed_loss_minutes,
            "quality_loss_quantity": quality_loss_quantity,
            "startup_quality_loss": Value::Null,
            "stable_quality_loss": Value::Null,
            "unallocated_minutes": residual,
            "by_cause": by_cause,
        },
        "availability_loss_minutes": availability_loss,
        "classified_stop_minutes": classified,
        "fault_starts": starts,
        "fault_overlap_minutes": overlap_minutes,
        "planned_fault_overlap_minutes": item["reliability"]["planned_fault_overlap_minutes"],
        "unrecovered": unrecovered,
        "recovered": recovered,
        "mtbf_minutes": item["reliability"]["mtbf_minutes"],
        "mttr_minutes": item["reliability"]["mttr_minutes"],
        "predictive_maintenance": {
            "status": "unavailable",
            "reason": "no_sensor_or_life_model_conclusion",
        },
        "gaps": gaps,
    })
}

/// Pooled OEE over the devices whose evidence is complete, with what was left out and why.
/// A monitored device that made nothing stays in with zero output: dropping it would
/// overstate the result. This is never the figure for the whole site or line.
fn measured<'a>(devices: impl Iterator<Item = &'a Value>) -> Value {
    let (mut planned, mut operating, mut inspected, mut passed) = (0, 0, 0, 0);
    let (mut ideal, mut count, mut all) = (0.0, 0_u64, 0_u64);
    let mut every_planned = Some(0);
    let mut excluded = BTreeMap::<&str, u64>::new();
    for device in devices {
        all += 1;
        let figures = &device["efficiency"];
        let device_planned = figures["planned_minutes"].as_u64();
        every_planned = every_planned
            .zip(device_planned)
            .map(|(sum, minutes)| sum + minutes);
        let nothing_made = device["output"]["completed_quantity"] == 0;
        let seconds = figures["ideal_production_seconds"]
            .as_f64()
            .or_else(|| nothing_made.then_some(0.0));
        let (device_planned, device_operating, seconds) = match (
            device_planned,
            figures["operating_minutes"].as_u64(),
            seconds,
        ) {
            (None, _, _) => {
                *excluded.entry("no_planned_calendar").or_default() += 1;
                continue;
            }
            (_, None, _) => {
                *excluded.entry("no_state_history").or_default() += 1;
                continue;
            }
            (_, _, None) => {
                *excluded.entry("no_standard_time").or_default() += 1;
                continue;
            }
            (Some(planned), Some(operating), Some(seconds)) => (planned, operating, seconds),
        };
        count += 1;
        planned += device_planned;
        operating += device_operating;
        ideal += seconds;
        inspected += figures["inspected_quantity"].as_u64().unwrap_or(0);
        passed += figures["first_pass_quantity"].as_u64().unwrap_or(0);
    }
    let ratio = |top: f64, bottom: f64| (bottom > 0.0).then(|| top / bottom);
    let availability = ratio(operating as f64, planned as f64);
    let performance = ratio(ideal, operating as f64 * 60.0);
    let quality = ratio(passed as f64, inspected as f64);
    json!({
        "basis": "pooled_devices_with_complete_evidence",
        "equipment_count": count,
        "total_equipment_count": all,
        "planned_minutes_share": every_planned
            .and_then(|minutes| ratio(planned as f64, minutes as f64)),
        "excluded": excluded.iter()
            .map(|(reason, count)| json!({"reason": reason, "equipment_count": count}))
            .collect::<Vec<_>>(),
        "planned_minutes": planned,
        "operating_minutes": operating,
        "ideal_production_seconds": ideal,
        "inspected_quantity": inspected,
        "first_pass_quantity": passed,
        "availability": availability,
        "performance": performance,
        "quality": quality,
        "oee": availability.zip(performance).zip(quality).map(|((a, p), q)| oee(a, p, q)),
    })
}

pub(crate) fn compose(
    overview: &Value,
    from: u64,
    to: u64,
    equipment_id: Option<&str>,
    micro_stop_threshold: Option<u64>,
    threshold_version: Option<&str>,
) -> Value {
    let selected = || {
        overview["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| equipment_id.is_none_or(|id| item["equipment_id"] == id))
    };
    let items = selected()
        .map(|item| compose_device(item, from, to, micro_stop_threshold, threshold_version))
        .collect::<Vec<_>>();
    json!({
        "from_minute": from,
        "to_minute": to,
        // A partial device page cannot support a pooled figure or a device total.
        "measured": overview["next_cursor"].is_null().then(|| measured(selected())),
        "items": items,
        "weighting": "standard_time",
        "predictive_maintenance": {
            "status": "unavailable",
            "reason": "no_sensor_or_life_model_conclusion",
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_oee_keeps_idle_devices_and_accounts_for_every_other_one() {
        let device = |completed: u64, planned: Value, operating: Value, ideal: Value| {
            json!({"efficiency":{"planned_minutes":planned,"operating_minutes":operating,
                "ideal_production_seconds":ideal,"inspected_quantity":completed,
                "first_pass_quantity":completed * 9 / 10},"output":{"completed_quantity":completed}})
        };
        let devices = [
            device(10, json!(100), json!(80), json!(3600.0)),
            device(0, json!(100), json!(0), Value::Null),
            device(0, json!(100), Value::Null, Value::Null),
            device(10, json!(100), json!(50), Value::Null),
        ];
        // Availability 80/200, performance 3600/4800, quality 9/10.
        let result = measured(devices.iter());
        assert!(
            (result["oee"].as_f64().unwrap() - 0.27).abs() < 1e-12,
            "{result}"
        );
        assert_eq!(result["equipment_count"], 2);
        assert_eq!(result["total_equipment_count"], 4);
        assert_eq!(result["planned_minutes_share"], 0.5);
        assert_eq!(
            result["excluded"],
            json!([{"reason":"no_standard_time","equipment_count":1},
                {"reason":"no_state_history","equipment_count":1}])
        );
        let unplanned = [device(1, Value::Null, json!(5), json!(1.0))];
        let result = measured(unplanned.iter());
        assert_eq!(result["excluded"][0]["reason"], "no_planned_calendar");
        assert!(result["oee"].is_null() && result["planned_minutes_share"].is_null());
    }

    #[test]
    fn oee_multiplies_ninety_eighty_ninety_five() {
        let value = oee(0.9, 0.8, 0.95);
        assert!((value - 0.684).abs() < 1e-12);
    }

    #[test]
    fn cross_shift_overlap_counts_minutes_once_and_starts_once() {
        assert_eq!(clip_minutes(10, 40, 20, 50), 20);
        assert_eq!(clip_minutes(10, 40, 0, 20), 10);
        assert!(start_in_window(10, 0, 20));
        assert!(!start_in_window(10, 20, 50));
        assert_eq!(
            clip_minutes(10, 40, 0, 20) + clip_minutes(10, 40, 20, 50),
            30
        );
    }

    #[test]
    fn missing_factors_stay_null_and_unknown_loss_is_kept() {
        let item = json!({
            "equipment_id": "VMC-01",
            "efficiency": {
                "availability": 0.9,
                "performance": null,
                "quality": 0.95,
                "planned_minutes": 100,
                "operating_minutes": 90,
                "ideal_production_seconds": null,
                "inspected_quantity": 20,
                "first_pass_quantity": 19
            },
            "states": {"minutes": {
                "fault": 4,
                "repair": 2,
                "changeover": 1,
                "planned_stop": 0,
                "idle": 3
            }},
            "reliability": {
                "faults": [
                    {"start_minute": 10, "end_minute": null},
                    {"start_minute": 80, "end_minute": 84}
                ],
                "planned_fault_overlap_minutes": 1,
                "mtbf_minutes": 40.0,
                "mttr_minutes": 4.0
            }
        });
        let result = compose_device(&item, 0, 100, None, None);
        assert!(result["oee"].is_null());
        assert!(result["performance"]["value"].is_null());
        assert_eq!(result["availability_loss_minutes"], 10);
        assert_eq!(result["classified_stop_minutes"], 7);
        assert_eq!(result["losses"]["unallocated_minutes"], 3);
        assert_eq!(result["fault_starts"], 2);
        assert_eq!(result["unrecovered"].as_array().unwrap().len(), 1);
        assert!(result["losses"]["micro_stop"].is_null());
        assert_eq!(result["predictive_maintenance"]["status"], "unavailable");
        assert!(
            result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "micro_stop_threshold")
        );
    }

    #[test]
    fn planned_stop_overlap_and_threshold_boundary_stay_explicit() {
        let item = json!({
            "equipment_id": "VMC-01",
            "efficiency": {
                "availability": 0.9,
                "performance": 0.8,
                "quality": 0.95,
                "planned_minutes": 100,
                "operating_minutes": 90,
                "ideal_production_seconds": 4320.0,
                "inspected_quantity": 20,
                "first_pass_quantity": 19
            },
            "states": {"minutes": {
                "fault": 5,
                "repair": 0,
                "changeover": 0,
                "planned_stop": 5,
                "idle": 2
            }, "idle_stretches": [{"start": 30, "end": 32, "minutes": 2, "in_plan": 2}],
            "lost_in_plan": [
                {"state": "changeover", "idle_reason": null, "reason_missing": false, "minutes": 5},
                {"state": "idle", "idle_reason": "no_dispatchable_order", "reason_missing": false, "minutes": 2}
            ]},
            "reliability": {
                "faults": [{"start_minute": 12, "end_minute": 17}],
                "planned_fault_overlap_minutes": 2,
                "mtbf_minutes": null,
                "mttr_minutes": 5.0
            }
        });
        let below = compose_device(&item, 0, 100, Some(2), Some("v1"));
        assert_eq!(below["oee"], 0.684);
        assert_eq!(below["planned_fault_overlap_minutes"], 2);
        assert_eq!(below["losses"]["micro_stop"]["minutes"], 2);
        // Two fault minutes fall inside the planned stop; three explain the ten lost minutes.
        let mut in_plan = item.clone();
        in_plan["states"]["classified_in_plan_minutes"] = json!(3);
        let split = compose_device(&in_plan, 0, 100, None, None);
        assert_eq!(split["classified_stop_minutes"], 3);
        assert_eq!(split["losses"]["unallocated_minutes"], 7);
        let above = compose_device(&item, 0, 100, Some(1), Some("v1"));
        assert_eq!(above["losses"]["micro_stop"]["minutes"], 0);
        let causes = &above["losses"]["by_cause"];
        let split: u64 = causes["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|cause| cause["minutes"].as_u64().unwrap())
            .sum();
        assert_eq!(
            above["availability_loss_minutes"],
            split + causes["unrecorded_minutes"].as_u64().unwrap()
        );
        // Short stops leave the residual, longer ones stay in it.
        assert_eq!(below["losses"]["unallocated_minutes"], 3);
        assert_eq!(above["losses"]["unallocated_minutes"], 5);
        assert_eq!(below["recovered"][0]["repair_labor_minutes"], Value::Null);
    }

    #[test]
    fn micro_stops_are_judged_one_stretch_at_a_time() {
        // Window [100, 200). Together the stretches far exceed the threshold.
        let item = json!({
            "efficiency": {"planned_minutes": 100, "operating_minutes": 60},
            "states": {"minutes": {"idle": 38}, "idle_stretches": [
                {"start": 98, "end": 102, "minutes": 2, "in_plan": 2},
                {"start": 110, "end": 115, "minutes": 5, "in_plan": 5},
                {"start": 120, "end": 126, "minutes": 6, "in_plan": 6},
                {"start": 140, "end": 143, "minutes": 3, "in_plan": 0},
                {"start": 180, "end": 240, "minutes": 20, "in_plan": 20},
                {"start": 198, "end": null, "minutes": 2, "in_plan": 2}
            ]}
        });
        let stops = |value: &Value| value["losses"]["micro_stop"].clone();
        let result = compose_device(&item, 100, 200, Some(5), Some("v1"));
        // 2 + 5 + 3; the first started before the window and the last has not ended.
        assert_eq!(stops(&result)["minutes"], 10);
        assert_eq!(stops(&result)["starts"], 2);
        // 40 lost minutes, 7 of them short stops inside planned time.
        assert_eq!(result["losses"]["unallocated_minutes"], 33);
        assert!(stops(&compose_device(&item, 100, 200, None, None)).is_null());

        // No calendar: the stops stay known, the loss against planned time does not.
        let mut unplanned = item.clone();
        unplanned["efficiency"] = json!({});
        let result = compose_device(&unplanned, 100, 200, Some(5), None);
        assert_eq!(stops(&result)["minutes"], 10);
        assert_eq!(stops(&result)["starts"], 2);
        assert!(result["availability_loss_minutes"].is_null());
        assert!(result["losses"]["unallocated_minutes"].is_null());

        let mut unobserved = item.clone();
        unobserved["states"]["idle_stretches"] = Value::Null;
        let result = compose_device(&unobserved, 100, 200, Some(5), None);
        assert!(stops(&result)["minutes"].is_null() && stops(&result)["starts"].is_null());
    }

    #[test]
    fn mixed_route_standard_seconds_weight_speed_loss_and_residual() {
        let parts = json!([
            {
                "route_version": "route-1",
                "quantity": 10,
                "standard_seconds_per_unit": 30.0,
                "ideal_seconds": 300.0
            },
            {
                "route_version": "route-2",
                "quantity": 5,
                "standard_seconds_per_unit": 60.0,
                "ideal_seconds": 300.0
            }
        ]);
        let ideal = 10.0 * 30.0 + 5.0 * 60.0;
        assert_eq!(weighted_ideal_seconds(&parts), Some(ideal));
        let operating = 15_u64;
        let planned = 20_u64;
        let performance = ideal / (operating as f64 * 60.0);
        let item = json!({
            "equipment_id": "VMC-01",
            "efficiency": {
                "availability": operating as f64 / planned as f64,
                "performance": performance,
                "quality": 0.95,
                "planned_minutes": planned,
                "operating_minutes": operating,
                "ideal_production_seconds": ideal,
                "standard_time_parts": parts,
                "inspected_quantity": 20,
                "first_pass_quantity": 19
            },
            "states": {"minutes": {
                "fault": 2,
                "repair": 1,
                "changeover": 0,
                "planned_stop": 0,
                "idle": 2
            }},
            "reliability": {
                "faults": [],
                "planned_fault_overlap_minutes": 0,
                "mtbf_minutes": null,
                "mttr_minutes": null
            }
        });
        let result = compose_device(&item, 0, 20, None, None);
        assert_eq!(result["weighting"], "standard_time");
        assert_eq!(result["performance"]["ideal_production_seconds"], ideal);
        assert_eq!(
            result["standard_time_parts"][0]["ideal_seconds"]
                .as_f64()
                .unwrap()
                + result["standard_time_parts"][1]["ideal_seconds"]
                    .as_f64()
                    .unwrap(),
            ideal
        );
        assert!((result["performance"]["value"].as_f64().unwrap() - performance).abs() < 1e-12);
        assert_eq!(result["losses"]["speed_loss_minutes"], 5.0);
        assert_eq!(result["availability_loss_minutes"], 5);
        assert_eq!(result["classified_stop_minutes"], 3);
        assert_eq!(result["losses"]["unallocated_minutes"], 2);
        let expected_oee = (operating as f64 / planned as f64) * performance * 0.95;
        assert!((result["oee"].as_f64().unwrap() - expected_oee).abs() < 1e-12);
    }
}
