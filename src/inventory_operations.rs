//! Inventory turnover, ABC/XYZ, idle stock and shortage warnings from warehouse ledgers.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::warehouse::OperationFact;

pub(crate) use mom_mcp::mes_world::{
    INVENTORY_OPERATIONS as OPERATION, INVENTORY_OPERATIONS_CONTRACT as CONTRACT,
};

pub(crate) const LABEL: &str = mom_mcp::mes_world::INVENTORY_OPERATIONS_LABEL;
const ABC_VERSION: &str = "quantity_abc@1";
const XYZ_VERSION: &str = "demand_cv@1";
const MINUTES_PER_DAY: u64 = 1440;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub from_minute: Option<u64>,
    pub to_minute: Option<u64>,
    pub item_id: Option<String>,
    pub location: Option<String>,
}

pub(crate) fn physical_turnover(consumption: f64, average_inventory: f64) -> Option<f64> {
    (average_inventory > 0.0).then_some(consumption / average_inventory)
}

pub(crate) fn time_weighted_average(
    opening: i64,
    movements: &[(Option<u64>, i64, &str)],
    from: u64,
    to: u64,
) -> Option<f64> {
    if to <= from {
        return None;
    }
    let mut balance = opening;
    let mut cursor = from;
    let mut area = 0_i128;
    let mut dated: Vec<_> = movements
        .iter()
        .filter_map(|(minute, amount, _)| {
            minute
                .filter(|minute| from < *minute && *minute <= to)
                .map(|minute| (minute, *amount))
        })
        .collect();
    dated.sort_by_key(|(minute, _)| *minute);
    for (minute, amount) in dated {
        area += i128::from(balance) * i128::from(minute - cursor);
        balance += amount;
        cursor = minute;
    }
    area += i128::from(balance) * i128::from(to - cursor);
    Some(area as f64 / (to - from) as f64 / 1000.0)
}

fn pieces(milli: i64) -> f64 {
    milli as f64 / 1000.0
}

fn qty(milli: i64) -> String {
    if milli < 0 {
        format!("-{}", crate::inventory::quantity(-milli))
    } else if milli == 0 {
        "0".to_owned()
    } else {
        crate::inventory::quantity(milli)
    }
}

fn consumption_milli(fact: &OperationFact, from: u64, to: u64) -> i64 {
    fact.movements
        .iter()
        .filter(|(minute, _, kind)| {
            minute.is_some_and(|minute| from < minute && minute <= to)
                && matches!(
                    *kind,
                    "issue" | "return" | "issue_reversal" | "return_reversal"
                )
        })
        .map(|(_, amount, _)| -amount)
        .sum()
}

fn xyz(daily: &[f64], missing_day: bool) -> Value {
    if missing_day {
        return json!({"class":null,"status":"missing_day","version":XYZ_VERSION});
    }
    if daily.len() < 3 {
        return json!({"class":null,"status":"insufficient_history","version":XYZ_VERSION});
    }
    let mean = daily.iter().sum::<f64>() / daily.len() as f64;
    if mean == 0.0 {
        return json!({"class":null,"status":"zero_mean","version":XYZ_VERSION,"coefficient_of_variation":null});
    }
    if mean < 0.0 {
        return json!({"class":null,"status":"net_returns","version":XYZ_VERSION,"coefficient_of_variation":null});
    }
    let zeros = daily.iter().filter(|value| **value == 0.0).count();
    if zeros * 2 >= daily.len() {
        return json!({"class":null,"status":"intermittent","version":XYZ_VERSION});
    }
    let variance = daily
        .iter()
        .map(|value| {
            let delta = value - mean;
            delta * delta
        })
        .sum::<f64>()
        / daily.len() as f64;
    let cv = variance.sqrt() / mean;
    let class = if cv < 0.5 {
        "X"
    } else if cv < 1.0 {
        "Y"
    } else {
        "Z"
    };
    json!({"class":class,"status":"classified","version":XYZ_VERSION,"coefficient_of_variation":cv,
        "thresholds":{"x_below":0.5,"y_below":1.0}})
}

fn daily_demand(fact: &OperationFact, from: u64, to: u64) -> (Vec<f64>, bool) {
    if !fact.complete || fact.opening.is_none() {
        return (Vec::new(), true);
    }
    let mut days = Vec::new();
    let mut start = from;
    let mut missing = false;
    while start < to {
        let end = (start + MINUTES_PER_DAY).min(to);
        if end - start < MINUTES_PER_DAY && to - from >= MINUTES_PER_DAY {
            missing = true;
        }
        days.push(pieces(consumption_milli(fact, start, end)));
        start = end;
    }
    (days, missing)
}

pub(crate) fn compose(
    facts: &[OperationFact],
    readiness: &Value,
    counts: &Value,
    from: u64,
    to: u64,
    clock: u64,
    item_id: Option<&str>,
    location: Option<&str>,
) -> Value {
    let mut items = Vec::new();
    let mut by_unit: BTreeMap<(String, String), f64> = BTreeMap::new();
    for fact in facts.iter().filter(|fact| {
        item_id.is_none_or(|item| item == fact.item_id)
            && location.is_none_or(|location| location == fact.location)
    }) {
        let consumption = consumption_milli(fact, from, to);
        let average = fact.opening.and_then(|opening| {
            fact.complete
                .then(|| time_weighted_average(opening, &fact.movements, from, to))
                .flatten()
        });
        let turnover = average.and_then(|average| physical_turnover(pieces(consumption), average));
        let (daily, missing_day) = daily_demand(fact, from, to);
        let idle_days = fact
            .last_consumption_minute
            .map(|minute| clock.saturating_sub(minute) as f64 / MINUTES_PER_DAY as f64);
        let reconciled = match (fact.opening, fact.closing) {
            (Some(opening), Some(closing)) if fact.complete => Some(
                opening + fact.received - fact.issued + fact.returned + fact.transferred_in
                    - fact.transferred_out
                    + fact.adjustments
                    == closing,
            ),
            _ => None,
        };
        if fact.complete && consumption > 0 {
            *by_unit
                .entry((fact.item_id.clone(), fact.unit.clone()))
                .or_default() += pieces(consumption);
        }
        items.push(json!({
            "item_id": fact.item_id,
            "revision": fact.revision,
            "unit": fact.unit,
            "location": fact.location,
            "opening": fact.opening.map(qty),
            "closing": fact.closing.map(qty),
            "received": fact.complete.then(|| qty(fact.received)),
            "issued": fact.complete.then(|| qty(fact.issued)),
            "returned": fact.complete.then(|| qty(fact.returned)),
            "transferred_in": fact.complete.then(|| qty(fact.transferred_in)),
            "transferred_out": fact.complete.then(|| qty(fact.transferred_out)),
            "adjustments": fact.complete.then(|| qty(fact.adjustments)),
            "book_reconciled": reconciled,
            "book_variance": fact.book_variance.map(qty),
            "on_hand": fact.complete.then(|| qty(fact.on_hand)),
            "reserved": fact.complete.then(|| qty(fact.reserved)),
            "quality_held": fact.complete.then(|| qty(fact.quality_held)),
            "available": fact.available.map(qty),
            "consumption": fact.complete.then(|| qty(consumption)),
            "average_inventory": average,
            "physical_turnover": turnover,
            "amount_turnover": null,
            "amount_abc": null,
            "cost_status": "missing_cost_basis",
            "idle_days": idle_days,
            "xyz": xyz(&daily, missing_day || !fact.complete),
            "confirmed_in_transit": null,
            "projected_available": null,
            "safety_stock": {"value":null,"status":"missing_service_target"},
            "reorder_point": {"value":null,"status":"missing_lead_time_basis"},
            "ledger_complete": fact.complete
        }));
    }
    let mut abc_rows: Vec<_> = by_unit.into_iter().collect();
    abc_rows.sort_by(|left, right| {
        right
            .1
            .partial_cmp(&left.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.0.cmp(&right.0))
    });
    let mut totals: BTreeMap<String, f64> = BTreeMap::new();
    for ((_, unit), consumption) in &abc_rows {
        *totals.entry(unit.clone()).or_default() += consumption.max(0.0);
    }
    let mut cumulative: BTreeMap<String, f64> = BTreeMap::new();
    let mut abc = Vec::new();
    for ((item_id, unit), consumption) in abc_rows {
        let share_base = totals.get(&unit).copied().unwrap_or(0.0);
        let running = cumulative.entry(unit.clone()).or_default();
        let prior = if share_base > 0.0 {
            *running / share_base
        } else {
            0.0
        };
        if consumption > 0.0 {
            *running += consumption;
        }
        let share = if share_base > 0.0 {
            *running / share_base
        } else {
            0.0
        };
        let class = if prior < 0.8 {
            "A"
        } else if prior < 0.95 {
            "B"
        } else {
            "C"
        };
        abc.push(json!({
            "item_id": item_id,
            "unit": unit,
            "consumption": consumption,
            "cumulative_share": share,
            "class": class
        }));
    }
    let shortages = readiness["items"].as_array().cloned().unwrap_or_default();
    let first_shortage = shortages.iter().find_map(|order| {
        order["requirements"].as_array().and_then(|lines| {
            lines.iter().find_map(|line| {
                line["shortage"]
                    .as_str()
                    .filter(|value| *value != "0")
                    .map(|shortage| {
                        json!({
                            "work_order": order["work_order"],
                            "item_id": line["item_id"],
                            "shortage": shortage,
                            "minute": clock,
                            "basis": "committed_readiness"
                        })
                    })
            })
        })
    });
    json!({
        "from_minute": from,
        "to_minute": to,
        "endpoint_policy": "inclusive_end",
        "items": items,
        "quantity_abc": {
            "version": ABC_VERSION,
            "basis": "same_unit_consumption",
            "thresholds": {"a_through": 0.8, "b_through": 0.95},
            "rows": abc
        },
        "amount_abc": null,
        "cycle_counts": counts["items"].clone(),
        "shortages": shortages,
        "first_shortage": first_shortage,
        "gaps": [
            "amount_turnover_requires_same_currency_cost",
            "confirmed_in_transit_not_recorded",
            "future_demand_buckets_unavailable"
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact() -> OperationFact {
        OperationFact {
            item_id: "WA-RAW".into(),
            revision: 1,
            unit: "each".into(),
            location: "RAW-01".into(),
            complete: true,
            opening: Some(50_000),
            closing: Some(50_000),
            on_hand: 50_000,
            reserved: 0,
            quality_held: 0,
            available: Some(50_000),
            received: 100_000,
            issued: 100_000,
            returned: 0,
            transferred_in: 0,
            transferred_out: 0,
            adjustments: 0,
            book_variance: Some(0),
            movements: vec![(Some(4), 100_000, "receipt"), (Some(8), -100_000, "issue")],
            last_consumption_minute: Some(8),
        }
    }

    #[test]
    fn average_fifty_and_consumption_one_hundred_turn_twice() {
        let flat = time_weighted_average(50_000, &[], 0, 20).unwrap();
        assert!((flat - 50.0).abs() < 1e-9);
        assert_eq!(physical_turnover(100.0, 50.0), Some(2.0));
        assert_eq!(physical_turnover(0.0, 50.0), Some(0.0));
        assert_eq!(physical_turnover(10.0, 0.0), None);
    }

    #[test]
    fn missing_cost_keeps_quantity_and_drops_amount() {
        let result = compose(
            &[fact()],
            &json!({"items":[]}),
            &json!({"items":[{"count_id":"RAW-COUNT"}]}),
            0,
            20,
            20,
            None,
            None,
        );
        assert_eq!(result["items"][0]["consumption"], "100");
        assert!(result["items"][0]["average_inventory"].as_f64().is_some());
        assert!(result["items"][0]["physical_turnover"].as_f64().is_some());
        assert!(result["items"][0]["amount_turnover"].is_null());
        assert!(result["amount_abc"].is_null());
        assert_eq!(result["items"][0]["book_reconciled"], true);
        assert_eq!(result["cycle_counts"][0]["count_id"], "RAW-COUNT");
        assert_eq!(result["quantity_abc"]["rows"][0]["class"], "A");
    }

    #[test]
    fn reservation_is_not_subtracted_twice_and_transfers_stay_separate() {
        let held = OperationFact {
            item_id: "WA-RAW".into(),
            revision: 1,
            unit: "each".into(),
            location: "RAW-01".into(),
            complete: true,
            opening: Some(20_000),
            closing: Some(15_000),
            on_hand: 15_000,
            reserved: 4_000,
            quality_held: 1_000,
            available: Some(10_000),
            received: 0,
            issued: 0,
            returned: 2_000,
            transferred_in: 0,
            transferred_out: 7_000,
            adjustments: 0,
            book_variance: Some(0),
            movements: vec![
                (Some(3), 2_000, "return"),
                (Some(6), -7_000, "transfer_out"),
            ],
            last_consumption_minute: Some(3),
        };
        let result = compose(
            &[held],
            &json!({"items":[{"work_order":"WO-1","requirements":[{"item_id":"WA-RAW","shortage":"3"}]}]}),
            &json!({"items":[]}),
            0,
            10,
            10,
            None,
            None,
        );
        assert_eq!(result["items"][0]["available"], "10");
        assert_eq!(result["items"][0]["consumption"], "-2");
        assert_eq!(result["items"][0]["transferred_out"], "7");
        assert!(result["items"][0]["projected_available"].is_null());
        assert_eq!(result["first_shortage"]["shortage"], "3");
        assert!(
            result["quantity_abc"]["rows"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn cross_location_transfer_does_not_count_as_consumption() {
        let origin = OperationFact {
            item_id: "WA-RAW".into(),
            revision: 1,
            unit: "each".into(),
            location: "RAW-01".into(),
            complete: true,
            opening: Some(20_000),
            closing: Some(13_000),
            on_hand: 13_000,
            reserved: 0,
            quality_held: 0,
            available: Some(13_000),
            received: 0,
            issued: 0,
            returned: 0,
            transferred_in: 0,
            transferred_out: 7_000,
            adjustments: 0,
            book_variance: Some(0),
            movements: vec![(Some(4), -7_000, "transfer_out")],
            last_consumption_minute: None,
        };
        let destination = OperationFact {
            item_id: "WA-RAW".into(),
            revision: 1,
            unit: "each".into(),
            location: "LINE-01".into(),
            complete: true,
            opening: Some(0),
            closing: Some(3_000),
            on_hand: 3_000,
            reserved: 0,
            quality_held: 0,
            available: Some(3_000),
            received: 0,
            issued: 4_000,
            returned: 0,
            transferred_in: 7_000,
            transferred_out: 0,
            adjustments: 0,
            book_variance: Some(0),
            movements: vec![(Some(4), 7_000, "transfer_in"), (Some(6), -4_000, "issue")],
            last_consumption_minute: Some(6),
        };
        let result = compose(
            &[origin, destination],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            10,
            10,
            None,
            None,
        );
        let rows = result["items"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["transferred_out"], "7");
        assert_eq!(rows[1]["transferred_in"], "7");
        assert_eq!(rows[0]["consumption"], "0");
        assert_eq!(rows[1]["consumption"], "4");
        assert_eq!(rows[0]["book_reconciled"], true);
        assert_eq!(rows[1]["book_reconciled"], true);
        assert_eq!(result["quantity_abc"]["rows"][0]["consumption"], 4.0);
        assert!(result["amount_abc"].is_null());
        assert!(rows.iter().all(|row| row["amount_turnover"].is_null()
            && row["cost_status"] == "missing_cost_basis"
            && row["confirmed_in_transit"].is_null()
            && row["projected_available"].is_null()));
        let gaps = result["gaps"].as_array().unwrap();
        for gap in [
            "amount_turnover_requires_same_currency_cost",
            "confirmed_in_transit_not_recorded",
            "future_demand_buckets_unavailable",
        ] {
            assert!(gaps.iter().any(|item| item == gap), "{gaps:?}");
        }
    }

    #[test]
    fn incomplete_ledger_keeps_turnover_unknown() {
        let mut incomplete = fact();
        incomplete.complete = false;
        incomplete.opening = None;
        incomplete.closing = None;
        incomplete.available = None;
        let result = compose(
            &[incomplete],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            20,
            20,
            None,
            None,
        );
        assert_eq!(result["items"][0]["ledger_complete"], false);
        assert!(result["items"][0]["average_inventory"].is_null());
        assert!(result["items"][0]["physical_turnover"].is_null());
        assert!(result["items"][0]["consumption"].is_null());
        assert_eq!(result["items"][0]["xyz"]["status"], "missing_day");
    }

    #[test]
    fn xyz_does_not_treat_gaps_as_low_variation() {
        assert_eq!(xyz(&[-10.0, 1.0, 2.0], false)["status"], "net_returns");
        assert_eq!(xyz(&[0.0, 0.0, 0.0], false)["status"], "zero_mean");
        assert_eq!(xyz(&[1.0, 0.0, 1.0, 0.0], false)["status"], "intermittent");
        assert_eq!(xyz(&[1.0, 1.0], false)["status"], "insufficient_history");
        assert_eq!(xyz(&[1.0, 1.1, 0.9], true)["status"], "missing_day");
        assert_eq!(xyz(&[1.0, 1.0, 1.0], false)["class"], "X");
    }
}
