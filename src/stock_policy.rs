//! Safety stock, reorder point and amount figures from registered replenishment terms.
//!
//! Terms are registered with the scenario; nothing here is inferred from past deliveries.
//! Every figure that lacks a term, history or a complete ledger stays null with a status.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::ensure;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::inventory_operations::{consumption_milli, daily_demand, time_weighted_average};
use crate::scenario::identifier;
use crate::warehouse::{OperationFact, QuantityAbcThresholds};

const VERSION: &str = "stock_policy@1";
const AMOUNT_ABC_VERSION: &str = "amount_abc@1";
const DAY_MINUTES: u64 = 1440;
const MINUTES_PER_DAY: f64 = DAY_MINUTES as f64;
const MAX_LEAD_MINUTES: u32 = 366 * 1440;
/// Fewer full days than this cannot support a deviation worth planning on.
const MIN_DAYS: usize = 5;
/// Only currencies with two decimals, so minor units convert the same way everywhere.
const CURRENCIES: [&str; 5] = ["CAD", "CNY", "EUR", "GBP", "USD"];
/// Cycle service level in basis points and its standard normal quantile.
const SERVICE: [(u32, f64); 6] = [
    (9000, 1.281_552),
    (9500, 1.644_854),
    (9750, 1.959_964),
    (9800, 2.053_749),
    (9900, 2.326_348),
    (9990, 3.090_232),
];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StockPolicy {
    currency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    amount_abc: Option<QuantityAbcThresholds>,
    items: BTreeMap<String, Terms>,
}

impl StockPolicy {
    /// The unit the scenario declares for an item.
    pub(crate) fn unit(&self, item: &str) -> Option<&str> {
        self.items.get(item).map(|terms| terms.unit.as_str())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Terms {
    unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replenishment: Option<Replenishment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unit_cost_minor: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Replenishment {
    lead_minutes: u32,
    #[serde(default)]
    lead_deviation_minutes: u32,
    service_level_bp: u32,
}

impl Replenishment {
    fn z(self) -> Option<f64> {
        SERVICE
            .iter()
            .find(|(level, _)| *level == self.service_level_bp)
            .map(|(_, z)| *z)
    }
}

impl StockPolicy {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            CURRENCIES.contains(&self.currency.as_str()) && !self.items.is_empty(),
            "stock policy requires items and a supported currency"
        );
        if let Some(abc) = self.amount_abc {
            ensure!(abc.valid(), "invalid amount ABC thresholds");
        }
        for (item, terms) in &self.items {
            ensure!(
                identifier(item)
                    && identifier(&terms.unit)
                    && (terms.replenishment.is_some() || terms.unit_cost_minor.is_some())
                    && terms.unit_cost_minor != Some(0)
                    && terms.replenishment.is_none_or(|r| {
                        (1..=MAX_LEAD_MINUTES).contains(&r.lead_minutes)
                            && r.lead_deviation_minutes <= r.lead_minutes
                            && r.z().is_some()
                    }),
                "invalid stock policy item: {item}"
            );
        }
        Ok(())
    }
}

/// Per-item view over every revision and location in the read.
struct Item<'a> {
    rows: Vec<&'a OperationFact>,
    complete: bool,
    /// Net consumption in the window, in pieces.
    consumption: f64,
}

fn round(value: f64, places: i32) -> f64 {
    let scale = 10_f64.powi(places);
    (value * scale).round() / scale
}

/// Rounds up to whole pieces, or to a thousandth for other units, ignoring float noise.
fn order_up(value: f64, unit: &str) -> f64 {
    let scale = if unit == "each" { 1.0 } else { 1000.0 };
    (value * scale - 1e-9).ceil().max(0.0) / scale
}

/// Mean daily demand and its sample deviation, or why neither can be used.
fn demand(item: &Item<'_>, from: u64, to: u64) -> Result<(f64, f64, usize), &'static str> {
    if !item.complete {
        return Err("incomplete_ledger");
    }
    // Whole days ending at the window end; an opening part-day would read as low demand.
    let from = to - (to - from) / DAY_MINUTES * DAY_MINUTES;
    let mut total: Vec<f64> = Vec::new();
    for fact in &item.rows {
        let (days, missing) = daily_demand(fact, from, to);
        if missing {
            return Err("incomplete_ledger");
        }
        total.resize(days.len().max(total.len()), 0.0);
        for (sum, day) in total.iter_mut().zip(days) {
            *sum += day;
        }
    }
    if total.len() < MIN_DAYS {
        return Err("insufficient_history");
    }
    let count = total.len() as f64;
    let mean = total.iter().sum::<f64>() / count;
    if mean <= 0.0 {
        return Err("no_demand");
    }
    // A normal model does not describe demand that is absent on half of the days.
    if total.iter().filter(|day| **day == 0.0).count() * 2 >= total.len() {
        return Err("intermittent");
    }
    let variance = total.iter().map(|day| (day - mean).powi(2)).sum::<f64>() / (count - 1.0);
    Ok((mean, variance.sqrt(), total.len()))
}

fn levels(mean: f64, deviation: f64, terms: Replenishment, unit: &str) -> Option<(f64, f64)> {
    let lead = f64::from(terms.lead_minutes) / MINUTES_PER_DAY;
    let lead_deviation = f64::from(terms.lead_deviation_minutes) / MINUTES_PER_DAY;
    let safety = terms.z()? * (lead * deviation.powi(2) + (mean * lead_deviation).powi(2)).sqrt();
    Some((order_up(safety, unit), order_up(mean * lead + safety, unit)))
}

/// Adds the policy to an `inventory_operations` answer. Without a registered policy the
/// answer keeps its null figures and existing statuses.
pub(crate) fn apply(
    result: &mut Value,
    facts: &[OperationFact],
    policy: Option<&StockPolicy>,
    (from, to): (u64, u64),
    (item_id, location): (Option<&str>, Option<&str>),
) {
    result["stock_policy"] = Value::Null;
    let Some(policy) = policy else {
        return;
    };
    let mut items: BTreeMap<(&str, &str), Item<'_>> = BTreeMap::new();
    for fact in facts.iter().filter(|fact| {
        item_id.is_none_or(|item| item == fact.item_id)
            && location.is_none_or(|location| location == fact.location)
    }) {
        let item = items
            .entry((&fact.item_id, &fact.unit))
            .or_insert_with(|| Item {
                rows: Vec::new(),
                complete: true,
                consumption: 0.0,
            });
        item.rows.push(fact);
        item.complete &= fact.complete && fact.consumption_known;
        item.consumption += consumption_milli(fact, from, to) as f64 / 1000.0;
    }
    let rows: Vec<Value> = policy
        .items
        .iter()
        .filter(|(item, _)| item_id.is_none_or(|id| id == item.as_str()))
        .filter_map(|(item, terms)| Some((item, terms, terms.replenishment?)))
        .map(|(id, terms, replenishment)| {
            let mut row = json!({
                "item_id": id, "unit": terms.unit,
                "lead_minutes": replenishment.lead_minutes,
                "lead_deviation_minutes": replenishment.lead_deviation_minutes,
                "service_level": f64::from(replenishment.service_level_bp) / 10_000.0,
                "daily_demand": null, "daily_deviation": null, "history_days": null,
                "available": null, "confirmed_in_transit": null, "days_of_cover": null,
                "safety_stock": null, "reorder_point": null, "below_reorder_point": null,
            });
            // Demand and stock at one location do not describe the item as a whole.
            let found = match (location, items.get(&(id.as_str(), terms.unit.as_str()))) {
                (Some(_), _) => Err("not_scoped_to_location"),
                (None, None) => Err("no_stock_record"),
                (None, Some(item)) => demand(item, from, to).map(|demand| (item, demand)),
            };
            let status = match found {
                Err(status) => status,
                Ok((item, (mean, deviation, days))) => {
                    row["daily_demand"] = json!(round(mean, 3));
                    row["daily_deviation"] = json!(round(deviation, 3));
                    row["history_days"] = json!(days);
                    let available = item
                        .rows
                        .iter()
                        .map(|fact| fact.available)
                        .sum::<Option<i64>>()
                        .map(|milli| milli as f64 / 1000.0);
                    let transit = in_transit(result, id, &terms.unit);
                    row["available"] = json!(available);
                    row["confirmed_in_transit"] = json!(transit);
                    row["days_of_cover"] =
                        json!(available.map(|value| round((value / mean).max(0.0), 1)));
                    if let Some((safety, reorder)) =
                        levels(mean, deviation, replenishment, &terms.unit)
                    {
                        row["safety_stock"] = json!(safety);
                        row["reorder_point"] = json!(reorder);
                        // Unrecorded transit is shown as null and not assumed to be on its way.
                        row["below_reorder_point"] =
                            json!(available.map(|value| value + transit.unwrap_or(0.0) <= reorder));
                    }
                    "calculated"
                }
            };
            row["status"] = json!(status);
            row
        })
        .collect();
    fill_locations(result, &rows);
    let amounts = amounts(&items, policy, (from, to));
    let amount_known = amounts["status"] == "classified";
    for row in result["items"].as_array_mut().into_iter().flatten() {
        let (Some(id), Some(unit)) = (row["item_id"].as_str(), row["unit"].as_str()) else {
            continue;
        };
        let cost = policy
            .items
            .get(id)
            .filter(|terms| terms.unit == unit)
            .and_then(|terms| terms.unit_cost_minor);
        if cost.is_some() {
            row["cost_status"] = json!("registered_unit_cost");
            // One registered cost per item, so quantity and amount turn at the same rate.
            row["amount_turnover"] = row["physical_turnover"].clone();
        }
        row["amount_abc"] = amounts["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|line| line["item_id"] == row["item_id"] && line["unit"] == row["unit"])
            .map_or(Value::Null, |line| line["class"].clone());
    }
    result["amount_abc"] = amounts;
    result["stock_policy"] = json!({
        "version": VERSION,
        "formula": "z*sqrt(lead_days*daily_deviation^2+daily_demand^2*lead_deviation_days^2)",
        "service_level_basis": "cycle_service_level_normal_demand",
        "window": {"from_minute": from, "to_minute": to},
        "items": rows,
    });
    if amount_known && let Some(gaps) = result["gaps"].as_array_mut() {
        gaps.retain(|gap| gap != "amount_turnover_requires_same_currency_cost");
    }
}

/// Transit recorded for the item across the answer's rows; null when no commitment is on file.
fn in_transit(result: &Value, item: &str, unit: &str) -> Option<f64> {
    result["items"]
        .as_array()?
        .iter()
        .filter(|row| row["item_id"] == item && row["unit"] == unit)
        .filter_map(|row| row["confirmed_in_transit"].as_str()?.parse::<f64>().ok())
        .reduce(|left, right| left + right)
}

/// The policy belongs to the item. A location row repeats it only when it is the only row.
fn fill_locations(result: &mut Value, policy: &[Value]) {
    let Some(rows) = result["items"].as_array_mut() else {
        return;
    };
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for row in rows.iter() {
        *seen.entry(row["item_id"].to_string()).or_default() += 1;
    }
    for row in rows {
        let Some(line) = policy
            .iter()
            .find(|line| line["item_id"] == row["item_id"] && line["unit"] == row["unit"])
        else {
            continue;
        };
        let single = seen.get(&row["item_id"].to_string()) == Some(&1);
        for field in ["safety_stock", "reorder_point"] {
            row[field] = if single {
                json!({"value": line[field], "status": line["status"]})
            } else {
                json!({"value": null, "status": "multiple_locations"})
            };
        }
    }
}

/// Amounts share a currency, so items of different categories and units are ranked together.
/// One item without a cost or a complete ledger would shift every share, so none is ranked.
fn amounts(
    items: &BTreeMap<(&str, &str), Item<'_>>,
    policy: &StockPolicy,
    (from, to): (u64, u64),
) -> Value {
    let thresholds = policy.amount_abc.unwrap_or(QuantityAbcThresholds {
        a_through: 0.8,
        b_through: 0.95,
    });
    let mut lines = Vec::new();
    let mut unknown = Vec::new();
    let mut stock = Some(0.0);
    let mut unpriced = BTreeSet::new();
    for ((id, unit), item) in items {
        let cost = policy
            .items
            .get(*id)
            .filter(|terms| terms.unit == *unit)
            .and_then(|terms| terms.unit_cost_minor)
            .map(|minor| f64::from(minor) / 100.0);
        let status = if !item.complete {
            "missing_consumption"
        } else if item.consumption < 0.0 {
            "negative_net_consumption"
        } else if cost.is_none() {
            unpriced.insert(*id);
            "missing_cost_basis"
        } else {
            let cost = cost.unwrap_or_default();
            let average = item
                .rows
                .iter()
                .map(|fact| time_weighted_average(fact.opening?, &fact.movements, from, to))
                .sum::<Option<f64>>();
            stock = stock.zip(average).map(|(sum, value)| sum + value * cost);
            lines.push((*id, *unit, item.consumption * cost));
            continue;
        };
        unknown.push(json!({"item_id":id,"unit":unit,"class":null,"status":status}));
    }
    let total: f64 = lines.iter().map(|(_, _, amount)| amount).sum();
    lines.sort_by(|left, right| right.2.total_cmp(&left.2).then_with(|| left.0.cmp(right.0)));
    let ranked = unknown.is_empty() && total > 0.0;
    let mut before = 0.0;
    let mut rows: Vec<Value> = lines
        .into_iter()
        .map(|(id, unit, amount)| {
            let mut row = json!({"item_id":id,"unit":unit,"amount":round(amount, 2),
                "class":null,"cumulative_share":null,"status":"not_ranked"});
            if ranked {
                let class = if before / total < thresholds.a_through {
                    "A"
                } else if before / total < thresholds.b_through {
                    "B"
                } else {
                    "C"
                };
                before += amount;
                row["class"] = json!(class);
                row["cumulative_share"] = json!(round(before / total, 6));
                row["status"] = json!("classified");
            }
            row
        })
        .collect();
    let status = if ranked {
        "classified"
    } else if !unpriced.is_empty() {
        "missing_cost_basis"
    } else if !unknown.is_empty() {
        "missing_consumption"
    } else {
        "unclassified_zero_total"
    };
    rows.extend(unknown);
    let turnover = stock
        .filter(|value| ranked && *value > 0.0)
        .map(|value| round(total / value, 6));
    json!({
        "version": AMOUNT_ABC_VERSION, "currency": policy.currency, "status": status,
        "basis": "net_consumption_at_registered_unit_cost",
        "window": {"from_minute": from, "to_minute": to},
        "thresholds": {"a_through":thresholds.a_through,"b_through":thresholds.b_through,
            "boundary":"earlier_class"},
        "total_amount": ranked.then(|| round(total, 2)),
        "average_inventory_amount": stock.filter(|_| ranked).map(|value| round(value, 2)),
        "amount_turnover": turnover,
        "rows": rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 1440;

    /// Stock of 100 pieces with one issue in the middle of each day.
    fn fact(item: &str, daily: &[i64]) -> OperationFact {
        let used: i64 = daily.iter().sum();
        OperationFact {
            item_id: item.into(),
            revision: 1,
            unit: "each".into(),
            location: "RAW-01".into(),
            category: None,
            consumption_known: true,
            complete: true,
            opening: Some(100_000),
            closing: Some((100 - used) * 1000),
            on_hand: (100 - used) * 1000,
            reserved: 0,
            quality_held: 0,
            available: Some((100 - used) * 1000),
            received: 0,
            issued: used * 1000,
            returned: 0,
            transferred_in: 0,
            transferred_out: 0,
            adjustments: 0,
            book_variance: None,
            movements: daily
                .iter()
                .enumerate()
                .map(|(day, n)| (Some(day as u64 * DAY + 720), -n * 1000, "issue"))
                .collect(),
            last_consumption_minute: None,
        }
    }

    fn policy(value: Value) -> StockPolicy {
        let policy: StockPolicy = serde_json::from_value(value).unwrap();
        policy.validate().unwrap();
        policy
    }

    fn read(
        facts: &[OperationFact],
        policy: Option<&StockPolicy>,
        days: u64,
        location: Option<&str>,
    ) -> Value {
        let to = days * DAY;
        let mut result = crate::inventory_operations::compose(
            facts,
            &json!({"items":[]}),
            &json!({"items":[]}),
            0,
            to,
            to,
            None,
            location,
        );
        apply(&mut result, facts, policy, (0, to), (None, location));
        result
    }

    fn terms() -> Value {
        json!({"currency":"CNY","items":{"A":{"unit":"each","unit_cost_minor":250,
            "replenishment":{"lead_minutes":5760,"lead_deviation_minutes":1440,"service_level_bp":9500}}}})
    }

    #[test]
    fn hand_calculated_levels_cover_demand_and_lead_deviation() {
        // Mean 10, sample variance 2, lead 4 days with deviation 1 day:
        // 1.644854 * sqrt(4*2 + 100*1) = 17.09 -> 18, and 10*4 + 17.09 = 57.09 -> 58.
        let facts = [fact("A", &[10, 12, 8, 10, 10])];
        let result = read(&facts, Some(&policy(terms())), 5, None);
        let row = &result["stock_policy"]["items"][0];
        assert_eq!(row["status"], "calculated", "{result}");
        assert_eq!(row["daily_demand"], 10.0);
        assert_eq!(row["daily_deviation"], 1.414);
        assert_eq!(row["safety_stock"], 18.0);
        assert_eq!(row["reorder_point"], 58.0);
        assert_eq!(row["days_of_cover"], 5.0);
        assert_eq!(row["below_reorder_point"], true);
        assert_eq!(
            result["items"][0]["safety_stock"],
            json!({"value":18.0,"status":"calculated"})
        );
    }

    #[test]
    fn a_window_that_is_not_whole_days_uses_the_latest_whole_days() {
        // Five days and 500 minutes: the first 500 minutes are outside the five whole days.
        let mut steady = fact("A", &[10, 12, 8, 10, 10]);
        for movement in &mut steady.movements {
            movement.0 = movement.0.map(|minute| minute + 500);
        }
        steady.movements.push((Some(100), -40_000, "issue"));
        let to = 5 * DAY + 500;
        let facts = [steady];
        let mut result = json!({"items":[],"gaps":[]});
        apply(
            &mut result,
            &facts,
            Some(&policy(terms())),
            (0, to),
            (None, None),
        );
        let row = &result["stock_policy"]["items"][0];
        assert_eq!(row["status"], "calculated", "{row}");
        assert_eq!(
            (&row["history_days"], &row["daily_demand"]),
            (&json!(5), &json!(10.0))
        );
        assert_eq!(row["safety_stock"], 18.0);
    }

    #[test]
    fn figures_without_basis_stay_null_with_a_reason() {
        let registered = policy(terms());
        let status = |facts: &[OperationFact], days, location| {
            let result = read(facts, Some(&registered), days, location);
            let row = &result["stock_policy"]["items"][0];
            assert!(
                row["safety_stock"].is_null() && row["reorder_point"].is_null(),
                "{row}"
            );
            row["status"].as_str().unwrap().to_owned()
        };
        let steady = fact("A", &[10, 12, 8, 10, 10]);
        assert_eq!(
            status(&[fact("A", &[10, 10, 10, 10])], 4, None),
            "insufficient_history"
        );
        assert_eq!(
            status(&[fact("A", &[0, 0, 30, 0, 10])], 5, None),
            "intermittent"
        );
        assert_eq!(status(&[fact("A", &[0, 0, 0, 0, 0])], 5, None), "no_demand");
        assert_eq!(
            status(&[fact("B", &[1, 1, 1, 1, 1])], 5, None),
            "no_stock_record"
        );
        assert_eq!(
            status(&[steady], 5, Some("RAW-01")),
            "not_scoped_to_location"
        );
        let mut partial = fact("A", &[10, 12, 8, 10, 10]);
        partial.complete = false;
        assert_eq!(status(&[partial], 5, None), "incomplete_ledger");

        // Without registration the earlier answer is kept.
        let plain = read(&[fact("A", &[10, 12, 8, 10, 10])], None, 5, None);
        assert!(plain["stock_policy"].is_null() && plain["amount_abc"].is_null());
        assert_eq!(
            plain["items"][0]["safety_stock"]["status"],
            "missing_service_target"
        );
    }

    #[test]
    fn an_item_held_in_two_places_is_planned_once() {
        let mut other = fact("A", &[5, 5, 5, 5, 5]);
        other.location = "RAW-02".into();
        let result = read(
            &[fact("A", &[5, 7, 3, 5, 5]), other],
            Some(&policy(terms())),
            5,
            None,
        );
        let rows = result["stock_policy"]["items"].as_array().unwrap();
        assert_eq!((rows.len(), &rows[0]["safety_stock"]), (1, &json!(18.0)));
        assert_eq!(
            result["items"][0]["safety_stock"]["status"],
            "multiple_locations"
        );
    }

    #[test]
    fn amounts_rank_across_categories_only_when_every_item_has_a_cost() {
        let facts = [fact("A", &[4; 5]), fact("B", &[2; 5]), fact("C", &[10; 5])];
        let mut costs = json!({"currency":"CNY","amount_abc":{"a_through":0.7,"b_through":0.9},
            "items":{"A":{"unit":"each","unit_cost_minor":350},"B":{"unit":"each","unit_cost_minor":200},
                "C":{"unit":"each","unit_cost_minor":20}}});
        // A 20*3.5=70, B 10*2=20, C 50*0.2=10: the largest quantity is the smallest amount.
        let ranked = read(&facts, Some(&policy(costs.clone())), 5, None);
        let abc = &ranked["amount_abc"];
        let classes: Vec<_> = abc["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["item_id"].as_str().unwrap(),
                    row["class"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(classes, [("A", "A"), ("B", "B"), ("C", "C")]);
        assert_eq!(
            (&abc["total_amount"], &abc["currency"]),
            (&json!(100.0), &json!("CNY"))
        );
        assert!(!ranked["gaps"].to_string().contains("same_currency_cost"));

        costs["items"].as_object_mut().unwrap().remove("C");
        let partial = read(&facts, Some(&policy(costs)), 5, None);
        assert_eq!(partial["amount_abc"]["status"], "missing_cost_basis");
        assert!(
            partial["amount_abc"]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["class"].is_null())
        );
        assert!(partial["amount_abc"]["amount_turnover"].is_null());
        assert!(partial["gaps"].to_string().contains("same_currency_cost"));
    }

    #[test]
    fn registration_rejects_unsupported_terms() {
        let reject = |change: &dyn Fn(&mut Value)| {
            let mut value = terms();
            change(&mut value);
            serde_json::from_value::<StockPolicy>(value)
                .map_or(true, |policy| policy.validate().is_err())
        };
        assert!(reject(&|v| v["currency"] = json!("JPY")));
        assert!(reject(&|v| v["items"] = json!({})));
        assert!(reject(&|v| v["items"]["A"]["unit_cost_minor"] = json!(0)));
        assert!(reject(
            &|v| v["items"]["A"]["replenishment"]["service_level_bp"] = json!(9400)
        ));
        assert!(reject(
            &|v| v["items"]["A"]["replenishment"]["lead_minutes"] = json!(0)
        ));
        assert!(reject(
            &|v| v["items"]["A"]["replenishment"]["lead_deviation_minutes"] = json!(9999)
        ));
        assert!(!reject(&|_| ()));
    }
}
