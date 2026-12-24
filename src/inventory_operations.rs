//! Inventory turnover, ABC/XYZ, idle stock and shortage warnings from warehouse ledgers.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::warehouse::OperationFact;

pub(crate) use mom_mcp::mes_world::{
    INVENTORY_OPERATIONS as OPERATION, INVENTORY_OPERATIONS_CONTRACT as CONTRACT,
};

pub(crate) const LABEL: &str = mom_mcp::mes_world::INVENTORY_OPERATIONS_LABEL;
const ABC_VERSION: &str = "quantity_abc@2";
const ABC_A_THROUGH: f64 = 0.8;
const ABC_B_THROUGH: f64 = 0.95;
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

pub(crate) fn consumption_milli(fact: &OperationFact, from: u64, to: u64) -> i64 {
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

pub(crate) fn daily_demand(fact: &OperationFact, from: u64, to: u64) -> (Vec<f64>, bool) {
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

#[cfg_attr(not(test), allow(dead_code))]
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
    compose_with(
        facts,
        readiness,
        counts,
        from,
        to,
        clock,
        item_id,
        location,
        &[],
        None,
        None,
        ABC_A_THROUGH,
        ABC_B_THROUGH,
    )
}

fn schedule_of(lot_id: &str) -> Option<&str> {
    let rest = lot_id.strip_prefix("IN-")?;
    let (schedule, day) = rest.rsplit_once("-D")?;
    let day = day.split('-').next()?;
    day.parse::<u32>().ok()?;
    Some(schedule)
}

fn lot_matches(lot_id: &str, supplier_lot: &str) -> bool {
    lot_id == supplier_lot
        || lot_id == format!("{supplier_lot}-B")
        || lot_id == format!("{supplier_lot}-H")
}

#[derive(Clone, Debug)]
pub(crate) struct PostedReceipt {
    pub(crate) lot: String,
    pub(crate) item: String,
    pub(crate) unit: String,
    pub(crate) quantity: i64,
}

fn posted_arrived(
    posted: &[PostedReceipt],
    lot: &str,
    item: &str,
    unit: Option<&str>,
    split: bool,
) -> i64 {
    posted
        .iter()
        .filter(|row| {
            row.item == item
                && unit.is_none_or(|unit| row.unit == unit)
                && if split {
                    lot_matches(&row.lot, lot)
                } else {
                    row.lot == lot
                }
        })
        .map(|row| row.quantity)
        .sum()
}

struct Transit {
    item_id: String,
    location: String,
    expected_minute: u64,
    remaining: i64,
    basis: &'static str,
}

fn confirmed_transit(
    events: &[mom_des::Event],
    calendar: Option<&crate::warehouse_calendar::Calendar>,
    clock: u64,
    posted: Option<&[PostedReceipt]>,
) -> Vec<Transit> {
    let mut received: BTreeMap<String, i64> = BTreeMap::new();
    let mut commitments = Vec::new();
    let mut delays = Vec::new();
    for event in events
        .iter()
        .filter(|event| event.kind == crate::warehouse_calendar::EVENT && event.minute <= clock)
    {
        if posted.is_none()
            && let Some(rows) = event.payload["receipts"].as_array()
        {
            for row in rows {
                let Some(lot) = row["lot_id"].as_str() else {
                    continue;
                };
                let Some(quantity) = row["quantity"]
                    .as_str()
                    .and_then(crate::inventory::parse_quantity)
                else {
                    continue;
                };
                *received.entry(lot.to_owned()).or_default() += quantity;
            }
        }
        if let Some(rows) = event.payload["commitments"].as_array() {
            for row in rows {
                commitments.push((event.minute, row.clone()));
            }
        }
        if let Some(rows) = event.payload["receipt_adjustments"].as_array() {
            for row in rows {
                if row["action"] == "delayed" {
                    delays.push(row.clone());
                }
            }
        }
    }
    let mut lines = Vec::new();
    for (_, row) in commitments {
        let (Some(item), Some(unit), Some(lot), Some(quantity), Some(due)) = (
            row["item_id"].as_str(),
            row["unit"].as_str(),
            row["supplier_lot"].as_str(),
            row["quantity"]
                .as_str()
                .and_then(crate::inventory::parse_quantity),
            row["due_minute"].as_u64(),
        ) else {
            continue;
        };
        let Some(schedule) = schedule_of(lot) else {
            continue;
        };
        let Some((place_item, place_unit, location)) =
            calendar.and_then(|calendar| calendar.receipt_place(schedule))
        else {
            continue;
        };
        if place_item != item || place_unit != unit {
            continue;
        }
        let arrived = if let Some(posted) = posted {
            posted_arrived(posted, lot, item, Some(unit), true)
        } else {
            received
                .iter()
                .filter(|(posted, _)| lot_matches(posted, lot))
                .map(|(_, quantity)| *quantity)
                .sum::<i64>()
        };
        lines.push(Transit {
            item_id: item.to_owned(),
            location: location.to_owned(),
            expected_minute: due,
            remaining: (quantity - arrived).max(0),
            basis: "purchase_commitment",
        });
    }
    for row in delays {
        let (Some(item), Some(location), Some(lot), Some(quantity), Some(revised)) = (
            row["item_id"].as_str(),
            row["location"].as_str(),
            row["lot_id"].as_str(),
            row["quantity"]
                .as_str()
                .and_then(crate::inventory::parse_quantity),
            row["revised_minute"].as_u64(),
        ) else {
            continue;
        };
        let arrived = if let Some(posted) = posted {
            posted_arrived(posted, lot, item, row["unit"].as_str(), false)
        } else {
            received.get(lot).copied().unwrap_or(0)
        };
        lines.push(Transit {
            item_id: item.to_owned(),
            location: location.to_owned(),
            expected_minute: revised,
            remaining: (quantity - arrived).max(0),
            basis: "delayed_receipt",
        });
    }
    lines
}

fn parse_qty(value: &Value) -> Option<i64> {
    let text = value.as_str()?;
    if text == "0" {
        Some(0)
    } else {
        crate::inventory::parse_quantity(text)
    }
}

struct Demand {
    minute: u64,
    item_id: String,
    uncovered: i64,
    work_order: String,
}

fn demand_lines(readiness: &Value, item_id: Option<&str>) -> (Vec<Demand>, bool) {
    let mut lines = Vec::new();
    let mut missing_due = false;
    let Some(orders) = readiness["items"].as_array() else {
        return (lines, true);
    };
    for order in orders {
        let Some(work_order) = order["work_order"].as_str() else {
            missing_due = true;
            continue;
        };
        let Some(requirements) = order["requirements"].as_array() else {
            continue;
        };
        for line in requirements {
            let Some(item) = line["item_id"].as_str() else {
                continue;
            };
            if item_id.is_some_and(|wanted| wanted != item) {
                continue;
            }
            let uncovered = match (
                parse_qty(&line["required"]),
                parse_qty(&line["issued"]),
                parse_qty(&line["reserved"]),
            ) {
                (Some(required), Some(issued), Some(reserved)) => {
                    (required - issued - reserved).max(0)
                }
                _ => {
                    missing_due = true;
                    continue;
                }
            };
            if uncovered == 0 {
                continue;
            }
            let Some(minute) = order["due_minute"].as_u64() else {
                missing_due = true;
                continue;
            };
            lines.push(Demand {
                minute,
                item_id: item.to_owned(),
                uncovered,
                work_order: work_order.to_owned(),
            });
        }
    }
    (lines, missing_due)
}

pub(crate) fn compose_with(
    facts: &[OperationFact],
    readiness: &Value,
    counts: &Value,
    from: u64,
    to: u64,
    clock: u64,
    item_id: Option<&str>,
    location: Option<&str>,
    events: &[mom_des::Event],
    calendar: Option<&crate::warehouse_calendar::Calendar>,
    posted: Option<&[PostedReceipt]>,
    a_through: f64,
    b_through: f64,
) -> Value {
    let transit = confirmed_transit(events, calendar, clock, posted);
    let transit_known = !transit.is_empty();
    let (demands, demand_incomplete) = demand_lines(readiness, item_id);
    let demand_known = location.is_none() && !demand_incomplete && readiness["items"].is_array();
    let mut items = Vec::new();
    let mut by_group: BTreeMap<(String, String, String), f64> = BTreeMap::new();
    let mut missing_groups: BTreeMap<(String, String), bool> = BTreeMap::new();
    let mut zero_groups: BTreeMap<(String, String), bool> = BTreeMap::new();
    let mut unmapped_units = BTreeSet::new();
    let mut unmapped_missing = BTreeSet::new();
    let mut negative_rows = Vec::new();
    let mut available_by_item: BTreeMap<String, Option<i64>> = BTreeMap::new();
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
        if let Some(category) = fact.category.as_deref() {
            let group = (category.to_owned(), fact.unit.clone());
            if !fact.complete || !fact.consumption_known {
                missing_groups.insert(group, true);
            } else {
                zero_groups.entry(group.clone()).or_insert(true);
                if consumption > 0 {
                    zero_groups.insert(group.clone(), false);
                    *by_group
                        .entry((fact.item_id.clone(), category.to_owned(), fact.unit.clone()))
                        .or_default() += pieces(consumption);
                } else if consumption < 0 {
                    zero_groups.insert(group, false);
                    negative_rows.push(json!({
                        "item_id": fact.item_id,
                        "category": category,
                        "unit": fact.unit,
                        "consumption": pieces(consumption),
                        "class": null,
                        "status": "negative_net_consumption"
                    }));
                }
            }
        } else if !fact.complete || !fact.consumption_known {
            unmapped_missing.insert(fact.unit.clone());
        } else {
            unmapped_units.insert(fact.unit.clone());
        }
        let row_transit = transit
            .iter()
            .filter(|line| line.item_id == fact.item_id && line.location == fact.location)
            .map(|line| line.remaining)
            .sum::<i64>();
        let confirmed = transit
            .iter()
            .any(|line| line.item_id == fact.item_id && line.location == fact.location)
            .then(|| qty(row_transit));
        let receipt_reversals: i64 = -fact
            .movements
            .iter()
            .filter(|(minute, _, kind)| {
                *kind == "receipt_reversal"
                    && minute.is_some_and(|minute| from < minute && minute <= to)
            })
            .map(|(_, amount, _)| *amount)
            .sum::<i64>();
        available_by_item
            .entry(fact.item_id.clone())
            .and_modify(|total| {
                *total = total.zip(fact.available).map(|(left, right)| left + right);
            })
            .or_insert(fact.available);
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
            "receipt_reversals": fact.complete.then(|| qty(receipt_reversals)),
            "net_received": fact.complete.then(|| qty(fact.received - receipt_reversals)),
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
            "confirmed_in_transit": confirmed,
            "projected_available": null,
            "safety_stock": {"value":null,"status":"missing_service_target"},
            "reorder_point": {"value":null,"status":"missing_lead_time_basis"},
            "ledger_complete": fact.complete
        }));
    }
    let mut abc_rows: Vec<_> = by_group.into_iter().collect();
    abc_rows.sort_by(|left, right| {
        left.0
            .1
            .cmp(&right.0.1)
            .then_with(|| left.0.2.cmp(&right.0.2))
            .then_with(|| {
                right
                    .1
                    .partial_cmp(&left.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| left.0.0.cmp(&right.0.0))
    });
    let mut totals: BTreeMap<(String, String), f64> = BTreeMap::new();
    for ((_, category, unit), consumption) in &abc_rows {
        *totals.entry((category.clone(), unit.clone())).or_default() += consumption.max(0.0);
    }
    let mut cumulative: BTreeMap<(String, String), f64> = BTreeMap::new();
    let mut abc = Vec::new();
    for ((item_id, category, unit), consumption) in abc_rows {
        let group = (category.clone(), unit.clone());
        if missing_groups.get(&group).copied().unwrap_or(false) {
            continue;
        }
        let share_base = totals.get(&group).copied().unwrap_or(0.0);
        if share_base <= 0.0 {
            continue;
        }
        let running = cumulative.entry(group).or_default();
        let prior_share = *running / share_base;
        *running += consumption;
        let share = *running / share_base;
        let class = if prior_share < a_through {
            "A"
        } else if prior_share < b_through {
            "B"
        } else {
            "C"
        };
        abc.push(json!({
            "item_id": item_id,
            "category": category,
            "unit": unit,
            "consumption": consumption,
            "cumulative_share": share,
            "class": class,
            "status": "classified"
        }));
    }
    for ((category, unit), missing) in &missing_groups {
        if *missing {
            abc.push(json!({
                "category": category,
                "unit": unit,
                "class": null,
                "status": "missing_consumption"
            }));
        }
    }
    for ((category, unit), zero) in &zero_groups {
        if *zero && !missing_groups.contains_key(&(category.clone(), unit.clone())) {
            abc.push(json!({
                "category": category,
                "unit": unit,
                "class": null,
                "status": "unclassified_zero_total"
            }));
        }
    }
    for unit in &unmapped_missing {
        abc.push(json!({
            "category": null,
            "unit": unit,
            "class": null,
            "status": "missing_consumption"
        }));
    }
    for unit in &unmapped_units {
        abc.push(json!({
            "category": null,
            "unit": unit,
            "class": null,
            "status": "category_unmapped"
        }));
    }
    abc.extend(negative_rows);
    let mut demand_buckets = Vec::new();
    let mut projections = Vec::new();
    let mut first_warning = Value::Null;
    if demand_known && transit_known {
        let mut item_ids: Vec<_> = available_by_item.keys().cloned().collect();
        item_ids.sort();
        for item in item_ids {
            let Some(available) = available_by_item.get(&item).copied().flatten() else {
                continue;
            };
            let mut minutes: Vec<u64> = demands
                .iter()
                .filter(|line| line.item_id == item)
                .map(|line| line.minute.max(clock))
                .chain(
                    transit
                        .iter()
                        .filter(|line| line.item_id == item && line.remaining > 0)
                        .map(|line| line.expected_minute.max(clock)),
                )
                .collect();
            minutes.sort_unstable();
            minutes.dedup();
            if minutes.is_empty() {
                minutes.push(clock);
            }
            let mut balance = available;
            let mut item_warning = None;
            for minute in minutes {
                let incoming = transit
                    .iter()
                    .filter(|line| {
                        line.item_id == item
                            && line.remaining > 0
                            && line.expected_minute.max(clock) == minute
                    })
                    .map(|line| line.remaining)
                    .sum::<i64>();
                let due: Vec<_> = demands
                    .iter()
                    .filter(|line| line.item_id == item && line.minute.max(clock) == minute)
                    .collect();
                let uncovered = due.iter().map(|line| line.uncovered).sum::<i64>();
                balance += incoming;
                balance -= uncovered;
                let work_orders: Vec<_> = due.iter().map(|line| line.work_order.clone()).collect();
                demand_buckets.push(json!({
                    "minute": minute,
                    "item_id": item,
                    "available_before": qty(balance - incoming + uncovered),
                    "confirmed_in_transit": qty(incoming),
                    "uncovered_demand": qty(uncovered),
                    "projected_available": qty(balance),
                    "work_orders": work_orders,
                    "delayed": transit.iter().any(|line| {
                        line.item_id == item
                            && line.remaining > 0
                            && line.expected_minute < clock
                            && line.expected_minute.max(clock) == minute
                    }),
                    "basis": transit
                        .iter()
                        .filter(|line| {
                            line.item_id == item
                                && line.remaining > 0
                                && line.expected_minute.max(clock) == minute
                        })
                        .map(|line| line.basis)
                        .collect::<Vec<_>>()
                }));
                if balance < 0 && item_warning.is_none() {
                    item_warning = Some(json!({
                        "minute": minute,
                        "item_id": item,
                        "projected_available": qty(balance),
                        "work_orders": work_orders
                    }));
                }
            }
            projections.push(json!({
                "item_id": item,
                "projected_available": qty(balance)
            }));
            if let Some(warning) = item_warning {
                let earlier = first_warning["minute"]
                    .as_u64()
                    .is_none_or(|minute| warning["minute"].as_u64() < Some(minute));
                if earlier {
                    first_warning = warning;
                }
            }
        }
        let mut location_counts: BTreeMap<String, usize> = BTreeMap::new();
        for row in &items {
            if let Some(item) = row["item_id"].as_str() {
                *location_counts.entry(item.to_owned()).or_default() += 1;
            }
        }
        for row in &mut items {
            let Some(item) = row["item_id"].as_str().map(str::to_owned) else {
                continue;
            };
            if location_counts.get(&item) == Some(&1)
                && let Some(projection) = projections.iter().find(|row| row["item_id"] == item)
            {
                row["projected_available"] = projection["projected_available"].clone();
            }
        }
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
    let mut gaps = vec!["amount_turnover_requires_same_currency_cost"];
    if items
        .iter()
        .any(|row| row["confirmed_in_transit"].is_null())
    {
        gaps.push("confirmed_in_transit_not_recorded");
    }
    if !(demand_known && transit_known) {
        gaps.push("future_demand_buckets_unavailable");
    }
    if demand_incomplete {
        gaps.push("future_demand_missing_due");
    }
    if location.is_some() {
        gaps.push("future_demand_not_scoped_to_location");
    }
    if !unmapped_units.is_empty() || !unmapped_missing.is_empty() {
        gaps.push("quantity_abc_category_unmapped");
    }
    json!({
        "from_minute": from,
        "to_minute": to,
        "endpoint_policy": "inclusive_end",
        "items": items,
        "quantity_abc": {
            "version": ABC_VERSION,
            "basis": "same_category_same_unit_net_consumption",
            "window": {"from_minute": from, "to_minute": to},
            "thresholds": {"a_through": a_through, "b_through": b_through, "boundary": "earlier_class"},
            "rows": abc
        },
        "amount_abc": null,
        "cycle_counts": counts["items"].clone(),
        "shortages": shortages,
        "first_shortage": first_shortage,
        "demand_buckets": if demand_known && transit_known {
            json!(demand_buckets)
        } else {
            Value::Null
        },
        "projections": if demand_known && transit_known {
            json!(projections)
        } else {
            Value::Null
        },
        "first_warning": first_warning,
        "gaps": gaps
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
            category: Some("raw".into()),
            consumption_known: true,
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
        assert_eq!(result["quantity_abc"]["rows"][0]["cumulative_share"], 1.0);
    }

    #[test]
    fn reservation_is_not_subtracted_twice_and_transfers_stay_separate() {
        let held = OperationFact {
            item_id: "WA-RAW".into(),
            revision: 1,
            unit: "each".into(),
            location: "RAW-01".into(),
            category: Some("raw".into()),
            consumption_known: true,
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
        assert_eq!(
            result["quantity_abc"]["rows"][0]["status"],
            "negative_net_consumption"
        );
        assert!(result["quantity_abc"]["rows"][0]["class"].is_null());
    }

    #[test]
    fn cross_location_transfer_does_not_count_as_consumption() {
        let origin = OperationFact {
            item_id: "WA-RAW".into(),
            revision: 1,
            unit: "each".into(),
            location: "RAW-01".into(),
            category: Some("raw".into()),
            consumption_known: true,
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
            category: Some("raw".into()),
            consumption_known: true,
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

    #[test]
    fn net_received_deducts_window_receipt_reversals_only() {
        let mut posted = held_fact();
        posted.received = 2_000;
        posted.movements = vec![
            (Some(8), 2_000, "receipt"),
            (Some(9), -2_000, "receipt_reversal"),
        ];
        let result = compose_with(
            &[posted],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            9,
            9,
            None,
            None,
            &[],
            None,
            None,
            0.8,
            0.95,
        );
        let row = &result["items"][0];
        assert_eq!(row["received"], "2", "{row}");
        assert_eq!(row["receipt_reversals"], "2", "{row}");
        assert_eq!(row["net_received"], "0", "{row}");

        let mut only_reversal = held_fact();
        only_reversal.received = 0;
        only_reversal.adjustments = -2_000;
        only_reversal.movements = vec![(Some(9), -2_000, "receipt_reversal")];
        let result = compose_with(
            &[only_reversal],
            &json!({"items":[]}),
            &json!({"items":[]}),
            8,
            9,
            9,
            None,
            None,
            &[],
            None,
            None,
            0.8,
            0.95,
        );
        let row = &result["items"][0];
        assert_eq!(row["received"], "0", "{row}");
        assert_eq!(row["adjustments"], "-2", "{row}");
        assert_eq!(row["receipt_reversals"], "2", "{row}");
        assert_eq!(row["net_received"], "-2", "{row}");

        let mut incomplete = held_fact();
        incomplete.complete = false;
        incomplete.movements = vec![(Some(9), -2_000, "receipt_reversal")];
        let result = compose_with(
            &[incomplete],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            9,
            9,
            None,
            None,
            &[],
            None,
            None,
            0.8,
            0.95,
        );
        let row = &result["items"][0];
        assert!(row["received"].is_null(), "{row}");
        assert!(row["receipt_reversals"].is_null(), "{row}");
        assert!(row["net_received"].is_null(), "{row}");
    }

    fn held_fact() -> OperationFact {
        OperationFact {
            item_id: "WA-RAW".into(),
            revision: 1,
            unit: "each".into(),
            location: "RAW-01".into(),
            category: Some("raw".into()),
            consumption_known: true,
            complete: true,
            opening: Some(10_000),
            closing: Some(10_000),
            on_hand: 10_000,
            reserved: 4_000,
            quality_held: 0,
            available: Some(6_000),
            received: 0,
            issued: 0,
            returned: 0,
            transferred_in: 0,
            transferred_out: 0,
            adjustments: 0,
            book_variance: Some(0),
            movements: vec![],
            last_consumption_minute: None,
        }
    }

    fn posted_lot(lot: &str, item: &str, unit: &str, quantity: i64) -> PostedReceipt {
        PostedReceipt {
            lot: lot.into(),
            item: item.into(),
            unit: unit.into(),
            quantity,
        }
    }

    fn purchase_calendar() -> crate::warehouse_calendar::Calendar {
        serde_json::from_value(json!({
            "receipts": {
                "RAW": {
                    "item_id": "WA-RAW",
                    "quantity": "6",
                    "unit": "each",
                    "location": "RAW-01",
                    "first_day": 0,
                    "last_day": 0,
                    "minute_of_day": 8,
                    "purchase": {
                        "supplier": "SUP-A",
                        "lead_minutes": 3,
                        "first_each": 2,
                        "balance_delay": 4,
                        "defective_each": 0
                    }
                }
            }
        }))
        .unwrap()
    }

    #[test]
    fn confirmed_transit_and_uncovered_demand_net_without_double_reserving() {
        let events = [mom_des::Event {
            cursor: 1,
            minute: 5,
            kind: crate::warehouse_calendar::EVENT.into(),
            payload: json!({
                "commitments": [{
                    "supplier": "SUP-A",
                    "supplier_lot": "IN-RAW-D0",
                    "item_id": "WA-RAW",
                    "quantity": "6",
                    "unit": "each",
                    "due_minute": 8
                }]
            }),
        }];
        let calendar = purchase_calendar();
        let readiness = json!({"items":[{
            "work_order":"WO-1",
            "due_minute":8,
            "requirements":[{
                "item_id":"WA-RAW",
                "required":"12",
                "issued":"0",
                "reserved":"4",
                "shortage":"2"
            }]
        }]});
        let result = compose_with(
            &[held_fact()],
            &readiness,
            &json!({"items":[]}),
            0,
            5,
            5,
            None,
            None,
            &events,
            Some(&calendar),
            None,
            ABC_A_THROUGH,
            ABC_B_THROUGH,
        );
        assert_eq!(result["items"][0]["available"], "6");
        assert_eq!(result["items"][0]["confirmed_in_transit"], "6");
        assert_eq!(result["items"][0]["projected_available"], "4");
        assert_eq!(result["demand_buckets"][0]["minute"], 8);
        assert_eq!(result["demand_buckets"][0]["uncovered_demand"], "8");
        assert_eq!(result["demand_buckets"][0]["confirmed_in_transit"], "6");
        assert_eq!(result["demand_buckets"][0]["projected_available"], "4");
        assert_eq!(result["demand_buckets"][0]["work_orders"][0], "WO-1");
        assert!(result["first_warning"].is_null());
        let gaps = result["gaps"].as_array().unwrap();
        assert!(
            !gaps
                .iter()
                .any(|gap| gap == "confirmed_in_transit_not_recorded")
        );
        assert!(
            !gaps
                .iter()
                .any(|gap| gap == "future_demand_buckets_unavailable")
        );
    }

    #[test]
    fn delayed_receipt_stays_in_transit_until_posted_and_warns_on_the_due_bucket() {
        let events = [mom_des::Event {
            cursor: 1,
            minute: 6,
            kind: crate::warehouse_calendar::EVENT.into(),
            payload: json!({
                "receipt_adjustments": [{
                    "schedule_id": "RAW",
                    "item_id": "WA-RAW",
                    "lot_id": "IN-RAW-D0",
                    "quantity": "3",
                    "unit": "each",
                    "location": "RAW-01",
                    "planned_minute": 6,
                    "action": "delayed",
                    "revised_minute": 12
                }]
            }),
        }];
        let readiness = json!({"items":[{
            "work_order":"WO-2",
            "due_minute":9,
            "requirements":[{
                "item_id":"WA-RAW",
                "required":"10",
                "issued":"0",
                "reserved":"0",
                "shortage":"4"
            }]
        }]});
        let mut fact = held_fact();
        fact.reserved = 0;
        fact.available = Some(6_000);
        let result = compose_with(
            &[fact],
            &readiness,
            &json!({"items":[]}),
            0,
            7,
            7,
            None,
            None,
            &events,
            None,
            None,
            ABC_A_THROUGH,
            ABC_B_THROUGH,
        );
        assert_eq!(result["items"][0]["confirmed_in_transit"], "3");
        assert_eq!(result["demand_buckets"][0]["minute"], 9);
        assert_eq!(result["demand_buckets"][0]["projected_available"], "-4");
        assert_eq!(result["demand_buckets"][1]["minute"], 12);
        assert_eq!(result["demand_buckets"][1]["confirmed_in_transit"], "3");
        assert_eq!(result["demand_buckets"][1]["projected_available"], "-1");
        assert_eq!(result["first_warning"]["minute"], 9);
        assert_eq!(result["first_warning"]["work_orders"][0], "WO-2");
    }

    #[test]
    fn rejected_receipt_event_stays_in_transit_until_posted() {
        let events = [
            mom_des::Event {
                cursor: 1,
                minute: 5,
                kind: crate::warehouse_calendar::EVENT.into(),
                payload: json!({
                    "commitments": [{
                        "supplier": "SUP-A",
                        "supplier_lot": "IN-RAW-D0",
                        "item_id": "WA-RAW",
                        "quantity": "6",
                        "unit": "each",
                        "due_minute": 8
                    }]
                }),
            },
            mom_des::Event {
                cursor: 2,
                minute: 8,
                kind: crate::warehouse_calendar::EVENT.into(),
                payload: json!({
                    "receipts": [{
                        "schedule_id": "RAW",
                        "item_id": "WA-RAW",
                        "lot_id": "IN-RAW-D0",
                        "quantity": "2",
                        "unit": "each",
                        "location": "RAW-01"
                    }]
                }),
            },
        ];
        let calendar = purchase_calendar();
        let posted = Vec::new();
        let result = compose_with(
            &[held_fact()],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            8,
            8,
            None,
            None,
            &events,
            Some(&calendar),
            Some(&posted),
            ABC_A_THROUGH,
            ABC_B_THROUGH,
        );
        assert_eq!(result["items"][0]["confirmed_in_transit"], "6");
        assert_eq!(result["items"][0]["received"], "0");
        let posted = vec![posted_lot("IN-RAW-D0", "WA-RAW", "each", 2_000)];
        let posted_result = compose_with(
            &[held_fact()],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            8,
            8,
            None,
            None,
            &events,
            Some(&calendar),
            Some(&posted),
            ABC_A_THROUGH,
            ABC_B_THROUGH,
        );
        assert_eq!(posted_result["items"][0]["confirmed_in_transit"], "4");
    }

    #[test]
    fn posted_receipt_deducts_only_its_own_purchase_commitment() {
        let split_events = [mom_des::Event {
            cursor: 1,
            minute: 5,
            kind: crate::warehouse_calendar::EVENT.into(),
            payload: json!({
                "commitments": [{
                    "supplier": "SUP-A",
                    "supplier_lot": "IN-RAW-D0",
                    "item_id": "WA-RAW",
                    "quantity": "6",
                    "unit": "each",
                    "due_minute": 8
                }]
            }),
        }];
        let split_posted = vec![
            posted_lot("IN-RAW-D0", "WA-RAW", "each", 2_000),
            posted_lot("IN-RAW-D0-B", "WA-RAW", "each", 4_000),
        ];
        let split = compose_with(
            &[held_fact()],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            8,
            8,
            None,
            None,
            &split_events,
            Some(&purchase_calendar()),
            Some(&split_posted),
            ABC_A_THROUGH,
            ABC_B_THROUGH,
        );
        assert_eq!(split["items"][0]["confirmed_in_transit"], "0");

        let calendar: crate::warehouse_calendar::Calendar = serde_json::from_value(json!({
            "receipts": {
                "RAW": {
                    "item_id": "WA-RAW",
                    "quantity": "6",
                    "unit": "each",
                    "location": "RAW-01",
                    "first_day": 0,
                    "last_day": 0,
                    "minute_of_day": 8,
                    "purchase": {
                        "supplier": "SUP-A",
                        "lead_minutes": 3,
                        "first_each": 2,
                        "balance_delay": 4,
                        "defective_each": 0
                    }
                },
                "RAW-D0": {
                    "item_id": "WA-RAW",
                    "quantity": "6",
                    "unit": "each",
                    "location": "RAW-01",
                    "first_day": 0,
                    "last_day": 0,
                    "minute_of_day": 8,
                    "purchase": {
                        "supplier": "SUP-A",
                        "lead_minutes": 3,
                        "first_each": 2,
                        "balance_delay": 4,
                        "defective_each": 0
                    }
                }
            }
        }))
        .unwrap();
        let events = [mom_des::Event {
            cursor: 1,
            minute: 5,
            kind: crate::warehouse_calendar::EVENT.into(),
            payload: json!({
                "commitments": [
                    {
                        "supplier": "SUP-A",
                        "supplier_lot": "IN-RAW-D0",
                        "item_id": "WA-RAW",
                        "quantity": "6",
                        "unit": "each",
                        "due_minute": 8
                    },
                    {
                        "supplier": "SUP-A",
                        "supplier_lot": "IN-RAW-D0-D0",
                        "item_id": "WA-RAW",
                        "quantity": "6",
                        "unit": "each",
                        "due_minute": 8
                    }
                ]
            }),
        }];
        let posted = vec![posted_lot("IN-RAW-D0-D0", "WA-RAW", "each", 2_000)];
        let result = compose_with(
            &[held_fact()],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            8,
            8,
            None,
            None,
            &events,
            Some(&calendar),
            Some(&posted),
            ABC_A_THROUGH,
            ABC_B_THROUGH,
        );
        assert_eq!(result["items"][0]["confirmed_in_transit"], "10");
    }

    #[test]
    fn posted_receipt_matches_commitment_item_and_unit() {
        let events = [mom_des::Event {
            cursor: 1,
            minute: 5,
            kind: crate::warehouse_calendar::EVENT.into(),
            payload: json!({
                "commitments": [{
                    "supplier": "SUP-A",
                    "supplier_lot": "IN-RAW-D0",
                    "item_id": "WA-RAW",
                    "quantity": "6",
                    "unit": "each",
                    "due_minute": 8
                }]
            }),
        }];
        let calendar = purchase_calendar();
        let other_item = vec![posted_lot("IN-RAW-D0", "WA-OTHER", "each", 2_000)];
        let other = compose_with(
            &[held_fact()],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            8,
            8,
            None,
            None,
            &events,
            Some(&calendar),
            Some(&other_item),
            0.8,
            0.95,
        );
        assert_eq!(other["items"][0]["confirmed_in_transit"], "6");
        let other_unit = vec![posted_lot("IN-RAW-D0", "WA-RAW", "m", 2_000)];
        let unit = compose_with(
            &[held_fact()],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            8,
            8,
            None,
            None,
            &events,
            Some(&calendar),
            Some(&other_unit),
            0.8,
            0.95,
        );
        assert_eq!(unit["items"][0]["confirmed_in_transit"], "6");
        let same = vec![posted_lot("IN-RAW-D0", "WA-RAW", "each", 2_000)];
        let matched = compose_with(
            &[held_fact()],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            8,
            8,
            None,
            None,
            &events,
            Some(&calendar),
            Some(&same),
            0.8,
            0.95,
        );
        assert_eq!(matched["items"][0]["confirmed_in_transit"], "4");
    }

    #[test]
    fn rejected_delayed_receipt_stays_in_transit_until_posted() {
        let events = [mom_des::Event {
            cursor: 1,
            minute: 6,
            kind: crate::warehouse_calendar::EVENT.into(),
            payload: json!({
                "receipt_adjustments": [{
                    "schedule_id": "RAW",
                    "item_id": "WA-RAW",
                    "lot_id": "IN-RAW-D0",
                    "quantity": "3",
                    "unit": "each",
                    "location": "RAW-01",
                    "planned_minute": 6,
                    "action": "delayed",
                    "revised_minute": 12
                }]
            }),
        }];
        let rejected = Vec::new();
        let result = compose_with(
            &[held_fact()],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            7,
            7,
            None,
            None,
            &events,
            None,
            Some(&rejected),
            0.8,
            0.95,
        );
        assert_eq!(result["items"][0]["confirmed_in_transit"], "3");
        let other_item = vec![posted_lot("IN-RAW-D0", "WA-OTHER", "each", 3_000)];
        let mismatched = compose_with(
            &[held_fact()],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            7,
            7,
            None,
            None,
            &events,
            None,
            Some(&other_item),
            0.8,
            0.95,
        );
        assert_eq!(mismatched["items"][0]["confirmed_in_transit"], "3");
        let posted = vec![posted_lot("IN-RAW-D0", "WA-RAW", "each", 3_000)];
        let received = compose_with(
            &[held_fact()],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            7,
            7,
            None,
            None,
            &events,
            None,
            Some(&posted),
            0.8,
            0.95,
        );
        assert_eq!(received["items"][0]["confirmed_in_transit"], "0");
    }

    #[test]
    fn missing_due_or_uncommitted_schedule_keeps_projection_unknown() {
        let readiness = json!({"items":[{
            "work_order":"WO-3",
            "requirements":[{
                "item_id":"WA-RAW",
                "required":"4",
                "issued":"0",
                "reserved":"0",
                "shortage":"0"
            }]
        }]});
        let result = compose(
            &[held_fact()],
            &readiness,
            &json!({"items":[]}),
            0,
            5,
            5,
            None,
            None,
        );
        assert!(result["items"][0]["confirmed_in_transit"].is_null());
        assert!(result["items"][0]["projected_available"].is_null());
        assert!(result["demand_buckets"].is_null());
        let gaps = result["gaps"].as_array().unwrap();
        assert!(gaps.iter().any(|gap| gap == "future_demand_missing_due"));
        assert!(
            gaps.iter()
                .any(|gap| gap == "confirmed_in_transit_not_recorded")
        );
    }

    fn consumed(item: &str, category: Option<&str>, unit: &str, pieces_qty: i64) -> OperationFact {
        let mut row = fact();
        row.item_id = item.into();
        row.category = category.map(str::to_owned);
        row.unit = unit.into();
        row.movements = vec![(Some(8), -pieces_qty * 1000, "issue")];
        row.issued = pieces_qty * 1000;
        row
    }

    #[test]
    fn quantity_abc_uses_comparable_groups_and_earlier_boundary() {
        let rows = [
            consumed("ITEM-A", Some("raw"), "each", 70),
            consumed("ITEM-B", Some("raw"), "each", 20),
            consumed("ITEM-C", Some("raw"), "each", 10),
        ];
        let classified = compose_with(
            &rows,
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            20,
            20,
            None,
            None,
            &[],
            None,
            None,
            0.7,
            0.9,
        );
        let abc = classified["quantity_abc"]["rows"].as_array().unwrap();
        assert_eq!(classified["quantity_abc"]["version"], "quantity_abc@2");
        assert_eq!(
            classified["quantity_abc"]["basis"],
            "same_category_same_unit_net_consumption"
        );
        assert_eq!(classified["quantity_abc"]["thresholds"]["a_through"], 0.7);
        assert_eq!(abc[0]["item_id"], "ITEM-A");
        assert_eq!(abc[0]["class"], "A");
        assert_eq!(abc[0]["cumulative_share"], 0.7);
        assert_eq!(abc[1]["class"], "B");
        assert_eq!(abc[1]["cumulative_share"], 0.9);
        assert_eq!(abc[2]["class"], "C");
        assert_eq!(abc[2]["cumulative_share"], 1.0);
        assert!(classified["amount_abc"].is_null());

        let sole = compose(
            &[consumed("ITEM-SOLE", Some("raw"), "each", 100)],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            20,
            20,
            None,
            None,
        );
        assert_eq!(sole["quantity_abc"]["rows"][0]["cumulative_share"], 1.0);
        assert_eq!(sole["quantity_abc"]["rows"][0]["class"], "A");

        let cases = [
            (vec![100], vec!["A"], vec![1.0]),
            (vec![96, 4], vec!["A", "C"], vec![0.96, 1.0]),
            (vec![60, 25, 15], vec!["A", "A", "B"], vec![0.60, 0.85, 1.0]),
            (
                vec![50, 30, 15, 5],
                vec!["A", "A", "B", "C"],
                vec![0.50, 0.80, 0.95, 1.0],
            ),
        ];
        for (quantities, classes, shares) in cases {
            let facts: Vec<_> = quantities
                .iter()
                .enumerate()
                .map(|(index, quantity)| {
                    consumed(&format!("ITEM-{index}"), Some("raw"), "each", *quantity)
                })
                .collect();
            let result = compose(
                &facts,
                &json!({"items":[]}),
                &json!({"items":[]}),
                0,
                20,
                20,
                None,
                None,
            );
            let rows = result["quantity_abc"]["rows"].as_array().unwrap();
            assert_eq!(rows.len(), classes.len(), "{result}");
            for (index, class) in classes.iter().enumerate() {
                assert_eq!(rows[index]["class"], *class, "{result}");
                assert_eq!(rows[index]["cumulative_share"], shares[index], "{result}");
            }
        }

        let tied = [
            consumed("ITEM-B", Some("raw"), "each", 40),
            consumed("ITEM-A", Some("raw"), "each", 40),
            consumed("ITEM-C", Some("raw"), "each", 20),
        ];
        let tied_result = compose(
            &tied,
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            20,
            20,
            None,
            None,
        );
        let tied_rows = tied_result["quantity_abc"]["rows"].as_array().unwrap();
        assert_eq!(tied_rows[0]["item_id"], "ITEM-A");
        assert_eq!(tied_rows[1]["item_id"], "ITEM-B");
        assert_eq!(tied_rows[2]["item_id"], "ITEM-C");
        assert_eq!(tied_rows[0]["class"], "A");
        assert_eq!(tied_rows[1]["class"], "A");
        assert_eq!(tied_rows[2]["class"], "B");

        let mixed = [
            consumed("ITEM-A", Some("raw"), "each", 70),
            consumed("ITEM-B", Some("raw"), "each", 20),
            consumed("ITEM-C", Some("raw"), "each", 10),
            consumed("ITEM-M", Some("wire"), "m", 1000),
            consumed("ITEM-U", Some("raw"), "m", 1000),
        ];
        let mixed_result = compose_with(
            &mixed,
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            20,
            20,
            None,
            None,
            &[],
            None,
            None,
            0.7,
            0.9,
        );
        let original: Vec<_> = mixed_result["quantity_abc"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["category"] == "raw" && row["unit"] == "each")
            .map(|row| (row["item_id"].clone(), row["class"].clone()))
            .collect();
        assert_eq!(
            original,
            vec![
                (json!("ITEM-A"), json!("A")),
                (json!("ITEM-B"), json!("B")),
                (json!("ITEM-C"), json!("C"))
            ]
        );

        let zero = compose_with(
            &[consumed("ITEM-Z", Some("raw"), "each", 0)],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            20,
            20,
            None,
            None,
            &[],
            None,
            None,
            0.7,
            0.9,
        );
        assert_eq!(
            zero["quantity_abc"]["rows"][0]["status"],
            "unclassified_zero_total"
        );
        assert!(zero["quantity_abc"]["rows"][0]["class"].is_null());

        let mut missing = consumed("ITEM-M", Some("raw"), "each", 5);
        missing.complete = false;
        missing.consumption_known = false;
        let missing_result = compose(
            &[missing],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            20,
            20,
            None,
            None,
        );
        assert_eq!(
            missing_result["quantity_abc"]["rows"][0]["status"],
            "missing_consumption"
        );
        assert!(missing_result["quantity_abc"]["rows"][0]["class"].is_null());
        assert_ne!(missing_result["items"][0]["consumption"], "0");

        let unmapped = compose(
            &[
                consumed("ITEM-A", None, "each", 70),
                consumed("ITEM-B", None, "each", 30),
            ],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            20,
            20,
            None,
            None,
        );
        let unmapped_rows = unmapped["quantity_abc"]["rows"].as_array().unwrap();
        assert_eq!(unmapped_rows.len(), 1, "{unmapped}");
        assert_eq!(unmapped_rows[0]["status"], "category_unmapped");
        assert!(unmapped_rows[0]["class"].is_null());
        assert_eq!(unmapped_rows[0]["unit"], "each");
        assert!(
            unmapped["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "quantity_abc_category_unmapped")
        );

        let mut returned = consumed("ITEM-N", Some("raw"), "each", 0);
        returned.movements = vec![(Some(8), 4000, "return")];
        returned.returned = 4000;
        let negative = compose(
            &[returned],
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            20,
            20,
            None,
            None,
        );
        assert_eq!(
            negative["quantity_abc"]["rows"][0]["status"],
            "negative_net_consumption"
        );
        assert!(negative["quantity_abc"]["rows"][0]["class"].is_null());
        assert_eq!(negative["quantity_abc"]["rows"][0]["item_id"], "ITEM-N");
    }
}
