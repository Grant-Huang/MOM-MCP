//! OEE factors, classified losses and unrecovered equipment evidence.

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
    let idle = states["idle"].as_u64();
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
    let classified = [fault, repair, changeover, planned_stop]
        .into_iter()
        .flatten()
        .sum::<u64>();
    let residual = availability_loss.map(|loss| loss.saturating_sub(classified.min(loss)));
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
    let micro_stop = micro_stop_threshold.map(|threshold| {
        json!({
            "threshold_minutes": threshold,
            "threshold_version": threshold_version,
            "minutes": idle.filter(|minutes| *minutes > 0 && *minutes <= threshold),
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

pub(crate) fn compose(
    overview: &Value,
    from: u64,
    to: u64,
    equipment_id: Option<&str>,
    micro_stop_threshold: Option<u64>,
    threshold_version: Option<&str>,
) -> Value {
    let items = overview["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| equipment_id.is_none_or(|id| item["equipment_id"] == id))
        .map(|item| compose_device(item, from, to, micro_stop_threshold, threshold_version))
        .collect::<Vec<_>>();
    json!({
        "from_minute": from,
        "to_minute": to,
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
            }},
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
        let above = compose_device(&item, 0, 100, Some(1), Some("v1"));
        assert!(above["losses"]["micro_stop"]["minutes"].is_null());
        assert_eq!(below["recovered"][0]["repair_labor_minutes"], Value::Null);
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
