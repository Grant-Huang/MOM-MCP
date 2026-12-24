//! Lean value-stream, takt and bottleneck reads from committed stage evidence.

use std::collections::{BTreeMap, BTreeSet};

use mom_des::Event;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::equipment_facts;

pub(crate) use mom_mcp::mes_world::{
    LEAN_VALUE_STREAM as OPERATION, LEAN_VALUE_STREAM_CONTRACT as CONTRACT,
};

pub(crate) const LABEL: &str = mom_mcp::mes_world::LEAN_VALUE_STREAM_LABEL;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub from_minute: Option<u64>,
    pub to_minute: Option<u64>,
    pub net_available_minutes: Option<f64>,
    pub demand_quantity: Option<f64>,
    pub value_add_stages: Option<Vec<String>>,
    pub product_family: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Segment {
    pub work_order: String,
    pub stage: Option<String>,
    pub work_center: Option<String>,
    pub from: u64,
    pub until: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct Changeover {
    pub equipment_id: String,
    pub from_part: Option<String>,
    pub to_part: Option<String>,
    pub start: u64,
    pub end: u64,
    pub minutes: u64,
    /// Registered external work; absent unless the whole changeover ran as planned in the window.
    pub external: Option<u64>,
    pub previous_work_order: Option<String>,
    pub next_work_order: Option<String>,
}

fn clip(segment: &Segment, from: u64, to: u64) -> Option<(u64, u64)> {
    let start = segment.from.max(from);
    let end = segment.until.min(to);
    (start < end).then_some((start, end))
}

fn union_minutes(ranges: &[(u64, u64)]) -> u64 {
    let mut ranges = ranges.to_vec();
    ranges.sort_unstable();
    let mut total = 0;
    let mut current: Option<(u64, u64)> = None;
    for (start, end) in ranges {
        match current {
            Some((open, close)) if start <= close => current = Some((open, close.max(end))),
            Some((open, close)) => {
                total += close - open;
                current = Some((start, end));
            }
            None => current = Some((start, end)),
        }
    }
    if let Some((open, close)) = current {
        total += close - open;
    }
    total
}

pub(crate) fn compose(
    segments: &[Segment],
    changeovers: &[Changeover],
    from: u64,
    to: u64,
    available: Option<f64>,
    demand: Option<f64>,
    value_add_stages: Option<&[String]>,
    stage_facts_present: bool,
) -> Value {
    let takt = match (available, demand) {
        (Some(available), Some(demand)) if demand > 0.0 && available >= 0.0 => {
            json!(available / demand)
        }
        _ => Value::Null,
    };
    if !stage_facts_present {
        return json!({
            "from_minute": from,
            "to_minute": to,
            "stage_facts": "unavailable",
            "processing_minutes": Value::Null,
            "queue_minutes": Value::Null,
            "rework_minutes": Value::Null,
            "handling_minutes": Value::Null,
            "changeover_minutes": Value::Null,
            "changeover_internal_minutes": Value::Null,
            "changeover_external_minutes": Value::Null,
            "unclassified_minutes": Value::Null,
            "flow_minutes": Value::Null,
            "work_minutes": Value::Null,
            "value_add_minutes": Value::Null,
            "value_add_ratio": Value::Null,
            "coverage_ratio": Value::Null,
            "takt_minutes": takt,
            "takt_status": if demand == Some(0.0) { "undefined_zero_demand" } else if demand.is_none() || available.is_none() { "missing_input" } else { "computed" },
            "bottleneck": Value::Null,
            "changeovers": changeovers.iter().map(changeover_row).collect::<Vec<_>>(),
            "steps": [],
            "orders": [],
            "wip_age": Value::Null,
            "cycle_quantiles": Value::Null,
            "little_law": {"status":"not_used","reason":"flow_not_stable_enough_for_prediction"},
            "gaps": ["stage_facts", "handling_minutes", "changeover_internal_external", "product_family"],
        });
    }
    let mut by_stage = BTreeMap::<String, u64>::new();
    let mut by_center = BTreeMap::<String, u64>::new();
    let mut orders = BTreeMap::<String, Vec<(u64, u64)>>::new();
    let mut work_minutes = 0u64;
    let mut classified = 0u64;
    for segment in segments {
        let Some((start, end)) = clip(segment, from, to) else {
            continue;
        };
        let Some(stage) = &segment.stage else {
            continue;
        };
        let minutes = end - start;
        orders
            .entry(segment.work_order.clone())
            .or_default()
            .push((start, end));
        work_minutes += minutes;
        *by_stage.entry(stage.clone()).or_default() += minutes;
        classified += minutes;
        if matches!(
            stage.as_str(),
            "waiting_material" | "waiting_equipment" | "waiting_quality"
        ) && let Some(center) = &segment.work_center
        {
            *by_center.entry(center.clone()).or_default() += minutes;
        }
    }
    let flow_minutes = orders
        .values()
        .map(|ranges| union_minutes(ranges))
        .sum::<u64>();
    let unclassified = flow_minutes.saturating_sub(classified.min(flow_minutes));
    let queue = ["waiting_material", "waiting_equipment", "waiting_quality"]
        .into_iter()
        .map(|stage| by_stage.get(stage).copied().unwrap_or(0))
        .sum::<u64>();
    let processing = by_stage.get("processing").copied().unwrap_or(0);
    let rework = by_stage.get("rework").copied().unwrap_or(0);
    let changeover_minutes = changeovers.iter().map(|row| row.minutes).sum::<u64>();
    // One unregistered changeover makes the split unknown for the whole window.
    let external_minutes = (!changeovers.is_empty())
        .then(|| {
            changeovers
                .iter()
                .map(|row| row.external)
                .sum::<Option<u64>>()
        })
        .flatten();
    let wip_age = wip_age(segments, from, to);
    let cycle_quantiles = cycle_quantiles(segments, from, to);
    let value_add = value_add_stages.map(|stages| {
        stages
            .iter()
            .map(|stage| by_stage.get(stage).copied().unwrap_or(0))
            .sum::<u64>()
    });
    let fully_classified = unclassified == 0 && flow_minutes > 0;
    let value_add_ratio = match (value_add, fully_classified, flow_minutes) {
        (Some(minutes), true, flow) if flow > 0 => json!(minutes as f64 / flow as f64),
        _ => Value::Null,
    };
    let coverage = if flow_minutes == 0 {
        Value::Null
    } else {
        json!(classified.min(flow_minutes) as f64 / flow_minutes as f64)
    };
    let bottleneck = by_center
        .iter()
        .max_by_key(|(_, minutes)| *minutes)
        .map(|(center, minutes)| {
            json!({"work_center": center, "waiting_minutes": minutes, "basis":"stage_waiting"})
        })
        .unwrap_or(Value::Null);
    let order_rows = orders
        .iter()
        .map(|(id, ranges)| {
            json!({
                "work_order": id,
                "flow_minutes": union_minutes(ranges),
                "work_minutes": ranges.iter().map(|(start, end)| end - start).sum::<u64>(),
            })
        })
        .collect::<Vec<_>>();
    let mut gaps = vec!["handling_minutes"];
    if external_minutes.is_none() {
        gaps.push("changeover_internal_external");
    }
    gaps.push("product_family");
    if value_add_stages.is_none() {
        gaps.push("value_add_rule");
    }
    if changeovers
        .iter()
        .any(|row| row.previous_work_order.is_none() || row.next_work_order.is_none())
    {
        gaps.push("changeover_work_order_pair");
    }
    json!({
        "from_minute": from,
        "to_minute": to,
        "stage_facts": "available",
        "processing_minutes": processing,
        "queue_minutes": queue,
        "rework_minutes": rework,
        "handling_minutes": Value::Null,
        "changeover_minutes": changeover_minutes,
        "changeover_internal_minutes": external_minutes.map(|external| changeover_minutes - external),
        "changeover_external_minutes": external_minutes,
        "unclassified_minutes": unclassified,
        "flow_minutes": flow_minutes,
        "work_minutes": work_minutes,
        "value_add_minutes": value_add,
        "value_add_ratio": value_add_ratio,
        "coverage_ratio": coverage,
        "takt_minutes": takt,
        "takt_status": match (available, demand) {
            (_, Some(0.0)) => "undefined_zero_demand",
            (Some(_), Some(_)) => "computed",
            _ => "missing_input",
        },
        "bottleneck": bottleneck,
        "by_stage_minutes": by_stage,
        "changeovers": changeovers.iter().map(changeover_row).collect::<Vec<_>>(),
        "steps": steps(segments, from, to),
        "orders": order_rows,
        "wip_age": wip_age,
        "cycle_quantiles": cycle_quantiles,
        "little_law": {"status":"not_used","reason":"flow_not_stable_enough_for_prediction"},
        "gaps": gaps,
    })
}

#[derive(Default)]
struct Step {
    processing: u64,
    waiting: u64,
    rework: u64,
    handling: u64,
    orders: BTreeSet<String>,
    waiting_orders: BTreeSet<String>,
    offsets: Vec<u64>,
}

/// One row per work centre in the order material was observed to reach them.
/// Only committed stage evidence is used. A stage without a work centre stays in
/// the totals and is not assigned to a neighbouring step.
fn steps(segments: &[Segment], from: u64, to: u64) -> Vec<Value> {
    let mut released = BTreeMap::<&str, u64>::new();
    for segment in segments {
        let first = released.entry(&segment.work_order).or_insert(segment.from);
        *first = (*first).min(segment.from);
    }
    // Each order's latest stage is still open: its end is only the committed minute, which
    // falls short of a default window ending one minute later.
    let mut latest = BTreeMap::<&str, usize>::new();
    for (index, segment) in segments.iter().enumerate() {
        let last = latest.entry(&segment.work_order).or_insert(index);
        if segment.from >= segments[*last].from {
            *last = index;
        }
    }
    let mut wip = BTreeMap::<&str, BTreeSet<&str>>::new();
    for (index, segment) in segments.iter().enumerate() {
        if let (Some(center), Some(_)) = (segment.work_center.as_deref(), &segment.stage)
            && segment.from < to
            && (segment.until >= to || latest[segment.work_order.as_str()] == index)
        {
            wip.entry(center).or_default().insert(&segment.work_order);
        }
    }
    let mut steps = BTreeMap::<&str, Step>::new();
    for segment in segments {
        let (Some(center), Some(stage), Some((start, end))) = (
            segment.work_center.as_deref(),
            segment.stage.as_deref(),
            clip(segment, from, to),
        ) else {
            continue;
        };
        let step = steps.entry(center).or_default();
        let minutes = end - start;
        match stage {
            "processing" => step.processing += minutes,
            "rework" => step.rework += minutes,
            "handling" => step.handling += minutes,
            "waiting_material" | "waiting_equipment" | "waiting_quality" => {
                step.waiting += minutes;
                step.waiting_orders.insert(segment.work_order.clone());
            }
            _ => continue,
        }
        step.orders.insert(segment.work_order.clone());
        step.offsets
            .push(segment.from - released[segment.work_order.as_str()]);
    }
    let mut rows: Vec<_> = steps
        .into_iter()
        .map(|(center, mut step)| {
            step.offsets.sort_unstable();
            (step.offsets[(step.offsets.len() - 1) / 2], center, step)
        })
        .collect();
    rows.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    rows.into_iter()
        .enumerate()
        .map(|(index, (_, center, step))| {
            let count = step.orders.len() as f64;
            json!({
                "sequence": index + 1,
                "work_center": center,
                "order_count": step.orders.len(),
                "processing_minutes": step.processing,
                "waiting_minutes": step.waiting,
                "rework_minutes": step.rework,
                "processing_minutes_per_order": step.processing as f64 / count,
                "waiting_minutes_per_order": step.waiting as f64 / count,
                "handling_minutes": step.handling,
                "handling_minutes_per_order": step.handling as f64 / count,
                "waiting_order_count": step.waiting_orders.len(),
                "wip_order_count": wip.get(center).map_or(0, BTreeSet::len),
            })
        })
        .collect()
}

/// Handling is known only when the scenario registers it. Otherwise the minutes would read
/// as "carried in no time", so they stay null and the gap remains.
pub(crate) fn disclose_handling(result: &mut Value, registered: bool) {
    if registered {
        let minutes = result["by_stage_minutes"]["handling"].as_u64();
        result["handling_minutes"] = json!(minutes.unwrap_or(0));
        if let Some(gaps) = result["gaps"].as_array_mut() {
            gaps.retain(|gap| gap != "handling_minutes");
        }
        return;
    }
    for rows in ["steps", "product_families"] {
        for row in result[rows].as_array_mut().into_iter().flatten() {
            row["handling_minutes"] = Value::Null;
            row["handling_minutes_per_order"] = Value::Null;
        }
    }
}

/// One row per registered family over the same window, whatever family the reader selected.
/// The second value tells whether every order in the window belongs to a family.
pub(crate) fn families(
    segments: &[Segment],
    mix: &crate::product_mix::ProductMix,
    from: u64,
    to: u64,
) -> (Vec<Value>, bool) {
    let known = segments
        .iter()
        .filter(|segment| segment.stage.is_some() && clip(segment, from, to).is_some())
        .all(|segment| mix.of(&segment.work_order).is_some());
    let rows = mix
        .families()
        .into_iter()
        .map(|(family, items)| {
            let own = of_family(segments, mix, family);
            let mut orders = BTreeSet::new();
            let (mut processing, mut waiting, mut rework, mut handling) = (0u64, 0u64, 0u64, 0u64);
            for segment in &own {
                let (Some(stage), Some((start, end))) =
                    (segment.stage.as_deref(), clip(segment, from, to))
                else {
                    continue;
                };
                orders.insert(segment.work_order.as_str());
                match stage {
                    "processing" => processing += end - start,
                    "rework" => rework += end - start,
                    "handling" => handling += end - start,
                    _ => waiting += end - start,
                }
            }
            let per_order =
                |minutes: u64| (!orders.is_empty()).then(|| minutes as f64 / orders.len() as f64);
            let cycle = cycle_quantiles(&own, from, to);
            json!({
                "family": family,
                "products": items,
                "order_count": orders.len(),
                "processing_minutes": processing,
                "waiting_minutes": waiting,
                "rework_minutes": rework,
                "processing_minutes_per_order": per_order(processing),
                "waiting_minutes_per_order": per_order(waiting),
                "handling_minutes": handling,
                "handling_minutes_per_order": per_order(handling),
                "completed_order_count": cycle["completed_order_count"],
                "cycle_p50_minutes": cycle["p50_minutes"],
                "cycle_p90_minutes": cycle["p90_minutes"],
            })
        })
        .collect();
    (rows, known)
}

pub(crate) fn of_family(
    segments: &[Segment],
    mix: &crate::product_mix::ProductMix,
    family: &str,
) -> Vec<Segment> {
    segments
        .iter()
        .filter(|segment| {
            mix.of(&segment.work_order)
                .is_some_and(|(_, product)| product.family == family)
        })
        .cloned()
        .collect()
}

fn wip_age(segments: &[Segment], from: u64, to: u64) -> Value {
    let mut open = BTreeMap::<String, (u64, bool)>::new();
    for segment in segments {
        let entry = open
            .entry(segment.work_order.clone())
            .or_insert((segment.from, false));
        entry.0 = entry.0.min(segment.from);
        if segment.stage.is_none() && segment.from < to {
            entry.1 = true;
        }
    }
    let mut ages = Vec::new();
    for (released, completed) in open.into_values() {
        if completed || released >= to {
            continue;
        }
        ages.push(to.saturating_sub(released.max(from)));
    }
    ages.sort_unstable();
    json!({
        "open_order_count": ages.len(),
        "ages_minutes": ages,
        "p50_minutes": percentile(&ages, 50),
        "p90_minutes": percentile(&ages, 90),
    })
}

fn cycle_quantiles(segments: &[Segment], from: u64, to: u64) -> Value {
    let mut by_order = BTreeMap::<String, Vec<&Segment>>::new();
    for segment in segments {
        by_order
            .entry(segment.work_order.clone())
            .or_default()
            .push(segment);
    }
    let mut cycles = Vec::new();
    for rows in by_order.values() {
        let released = rows.iter().map(|row| row.from).min().unwrap_or(0);
        let completed = rows
            .iter()
            .filter(|row| row.stage.is_none())
            .map(|row| row.from)
            .min();
        let Some(completed) = completed else {
            continue;
        };
        if completed <= from || released >= to {
            continue;
        }
        cycles.push(completed.saturating_sub(released));
    }
    cycles.sort_unstable();
    json!({
        "completed_order_count": cycles.len(),
        "p50_minutes": percentile(&cycles, 50),
        "p90_minutes": percentile(&cycles, 90),
    })
}

fn percentile(sorted: &[u64], pct: u64) -> Value {
    if sorted.is_empty() {
        return Value::Null;
    }
    let index = ((sorted.len() as u64 - 1) * pct / 100) as usize;
    json!(sorted[index])
}

fn changeover_row(row: &Changeover) -> Value {
    let mut value = json!({
        "equipment_id": row.equipment_id,
        "from_part_number": row.from_part,
        "to_part_number": row.to_part,
        "minutes": row.minutes,
        "previous_work_order": row.previous_work_order,
        "next_work_order": row.next_work_order,
    });
    if let Some(external) = row.external {
        value["internal_minutes"] = json!(row.minutes - external);
        value["external_minutes"] = json!(external);
    }
    value
}

pub(crate) fn segments_from_events(events: &[Event], clock: u64) -> Vec<Segment> {
    let mut open = BTreeMap::<String, Segment>::new();
    let mut segments = Vec::new();
    for event in events {
        if event.kind != crate::work_order_stage_facts::CHANGED {
            continue;
        }
        let Some(order) = event.payload["work_order"].as_str() else {
            continue;
        };
        if let Some(mut current) = open.remove(order) {
            current.until = event.minute;
            segments.push(current);
        }
        open.insert(
            order.to_owned(),
            Segment {
                work_order: order.to_owned(),
                stage: event.payload["stage"].as_str().map(str::to_owned),
                work_center: event.payload["work_center"].as_str().map(str::to_owned),
                from: event.minute,
                until: clock,
            },
        );
    }
    segments.extend(open.into_values());
    segments
}

pub(crate) fn changeovers_from_events(
    events: &[Event],
    from: u64,
    to: u64,
    registered: Option<&equipment_facts::Config>,
) -> Vec<Changeover> {
    let mut open = BTreeMap::<String, (u64, Changeover)>::new();
    let mut rows = Vec::new();
    for event in events {
        match event.kind.as_str() {
            kind if kind == equipment_facts::CHANGEOVER_STARTED => {
                let Some(id) = event.payload["changeover_id"].as_str() else {
                    continue;
                };
                open.insert(
                    id.to_owned(),
                    (
                        event.minute,
                        Changeover {
                            equipment_id: event.payload["equipment_id"]
                                .as_str()
                                .unwrap_or("")
                                .to_owned(),
                            from_part: event.payload["from_part_number"]
                                .as_str()
                                .map(str::to_owned),
                            to_part: event.payload["to_part_number"].as_str().map(str::to_owned),
                            start: event.minute,
                            end: event.minute,
                            minutes: 0,
                            external: None,
                            previous_work_order: None,
                            next_work_order: None,
                        },
                    ),
                );
            }
            kind if kind == equipment_facts::CHANGEOVER_COMPLETED => {
                let Some(id) = event.payload["changeover_id"].as_str() else {
                    continue;
                };
                if let Some((start, mut row)) = open.remove(id) {
                    row.start = start;
                    row.end = event.minute;
                    let clipped_start = start.max(from);
                    let clipped_end = event.minute.min(to);
                    row.minutes = clipped_end.saturating_sub(clipped_start);
                    if row.minutes == row.end - row.start {
                        row.external = registered.and_then(|config| {
                            config.external_minutes(&row.equipment_id, row.start, row.end)
                        });
                    }
                    if row.minutes > 0 {
                        rows.push(row);
                    }
                }
            }
            _ => {}
        }
    }
    for (start, mut row) in open.into_values() {
        row.start = start;
        row.end = to;
        let clipped_start = start.max(from);
        row.minutes = to.saturating_sub(clipped_start);
        if row.minutes > 0 {
            rows.push(row);
        }
    }
    rows
}

pub(crate) fn pair_changeovers(
    changeovers: &mut [Changeover],
    segments: &[Segment],
    equipment_centers: &BTreeMap<String, String>,
) {
    for row in changeovers {
        let Some(center) = equipment_centers.get(&row.equipment_id) else {
            continue;
        };
        row.previous_work_order = segments
            .iter()
            .filter(|segment| {
                segment.stage.as_deref() == Some("processing")
                    && segment.work_center.as_deref() == Some(center)
                    && segment.until <= row.start
            })
            .max_by_key(|segment| segment.until)
            .map(|segment| segment.work_order.clone());
        row.next_work_order = segments
            .iter()
            .filter(|segment| {
                segment.stage.as_deref() == Some("processing")
                    && segment.work_center.as_deref() == Some(center)
                    && segment.from >= row.end
            })
            .min_by_key(|segment| segment.from)
            .map(|segment| segment.work_order.clone());
    }
}

pub(crate) fn has_stage_facts(events: &[Event]) -> bool {
    events
        .iter()
        .any(|event| event.kind == crate::work_order_stage_facts::CHANGED)
}

pub(crate) fn known_stages() -> BTreeSet<&'static str> {
    crate::work_order_stage_facts::Stage::ALL
        .iter()
        .map(|stage| stage.as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(order: &str, stage: &str, center: &str, from: u64, until: u64) -> Segment {
        Segment {
            work_order: order.into(),
            stage: Some(stage.into()),
            work_center: Some(center.into()),
            from,
            until,
        }
    }

    #[test]
    fn open_orders_count_as_wip_whether_or_not_the_window_passes_the_clock() {
        // Committed minute 100. A and B are open, B arrived this minute, C moved on and finished.
        let done = Segment {
            work_order: "C".into(),
            stage: None,
            work_center: None,
            from: 60,
            until: 100,
        };
        let segments = [
            segment("A", "processing", "MILL", 10, 100),
            segment("B", "processing", "MILL", 5, 100),
            segment("B", "waiting_quality", "QA", 100, 100),
            segment("C", "processing", "MILL", 20, 60),
            done,
        ];
        let count = |to| {
            let result = compose(&segments, &[], 0, to, None, None, None, true);
            let steps = result["steps"].as_array().unwrap();
            (steps[0]["wip_order_count"].clone(), steps.len())
        };
        // The default window ends one minute after the committed minute.
        assert_eq!(count(101), (json!(1), 1));
        // At minute 50 all three orders were on the mill.
        assert_eq!(count(50), (json!(3), 1));
    }

    #[test]
    fn an_order_without_a_product_is_disclosed_and_left_out_of_every_family() {
        let mix: crate::product_mix::ProductMix = serde_json::from_value(json!({
            "products":{"P-A":{"family":"SHAFT"},"P-B":{"family":"HOUSING"}},
            "sequence":["P-A","P-B"]
        }))
        .unwrap();
        let arrivals = [
            segment("ARRIVAL-1", "processing", "MILL", 0, 30),
            segment("ARRIVAL-2", "waiting_equipment", "MILL", 0, 20),
        ];
        let (rows, known) = families(&arrivals, &mix, 0, 40);
        assert!(known);
        assert_eq!(rows[0]["family"], "HOUSING");
        assert_eq!(rows[0]["waiting_minutes_per_order"], 20.0);
        assert_eq!(rows[1]["processing_minutes_per_order"], 30.0);
        let mut mixed = arrivals.to_vec();
        mixed.push(segment("WO-1", "waiting_material", "MILL", 0, 40));
        let (rows, known) = families(&mixed, &mix, 0, 40);
        assert!(!known);
        assert_eq!(rows[0]["order_count"], 1);
        assert_eq!(rows[1]["order_count"], 1);
    }

    #[test]
    fn takt_uses_net_available_over_demand_and_rejects_zero_demand() {
        let result = compose(&[], &[], 0, 420, Some(420.0), Some(210.0), None, true);
        assert_eq!(result["takt_minutes"], 2.0);
        assert_eq!(result["takt_status"], "computed");
        let zero = compose(&[], &[], 0, 420, Some(420.0), Some(0.0), None, true);
        assert!(zero["takt_minutes"].is_null());
        assert_eq!(zero["takt_status"], "undefined_zero_demand");
    }

    #[test]
    fn complete_classification_reports_thirty_percent_value_add() {
        let segments = [
            segment("WO-1", "processing", "WA-VMC", 0, 30),
            segment("WO-1", "waiting_equipment", "WA-VMC", 30, 100),
        ];
        let stages = vec!["processing".into()];
        let result = compose(
            &segments,
            &[],
            0,
            100,
            Some(420.0),
            Some(210.0),
            Some(&stages),
            true,
        );
        assert_eq!(result["flow_minutes"], 100);
        assert_eq!(result["value_add_minutes"], 30);
        assert_eq!(result["value_add_ratio"], 0.3);
        assert_eq!(result["coverage_ratio"], 1.0);
        assert_eq!(result["unclassified_minutes"], 0);
    }

    #[test]
    fn overlapping_segments_keep_work_sum_and_wall_clock_apart() {
        let segments = [
            segment("WO-1", "processing", "WA-VMC", 0, 40),
            segment("WO-1", "waiting_quality", "WA-QA", 30, 50),
        ];
        let result = compose(&segments, &[], 0, 50, None, None, None, true);
        assert_eq!(result["orders"][0]["work_minutes"], 60);
        assert_eq!(result["orders"][0]["flow_minutes"], 50);
        assert_eq!(result["flow_minutes"], 50);
        assert_eq!(result["work_minutes"], 60);
    }

    #[test]
    fn bottleneck_follows_waiting_evidence_across_windows() {
        let first = [
            segment("WO-1", "waiting_equipment", "WA-VMC", 0, 30),
            segment("WO-2", "waiting_equipment", "WA-HMC", 0, 10),
        ];
        let second = [
            segment("WO-1", "waiting_equipment", "WA-VMC", 30, 40),
            segment("WO-2", "waiting_equipment", "WA-HMC", 30, 70),
        ];
        let left = compose(&first, &[], 0, 30, None, None, None, true);
        let right = compose(&second, &[], 30, 70, None, None, None, true);
        assert_eq!(left["bottleneck"]["work_center"], "WA-VMC");
        assert_eq!(right["bottleneck"]["work_center"], "WA-HMC");
    }

    #[test]
    fn missing_stage_facts_are_not_reported_as_zero() {
        let result = compose(&[], &[], 0, 10, Some(420.0), Some(210.0), None, false);
        assert!(result["processing_minutes"].is_null());
        assert!(result["queue_minutes"].is_null());
        assert_eq!(result["stage_facts"], "unavailable");
        assert_eq!(result["takt_minutes"], 2.0);
    }

    #[test]
    fn changeover_keeps_part_pair_when_work_orders_are_absent() {
        let changeovers = [Changeover {
            equipment_id: "VMC-01".into(),
            from_part: Some("A".into()),
            to_part: Some("B".into()),
            start: 4,
            end: 16,
            minutes: 12,
            external: None,
            previous_work_order: None,
            next_work_order: None,
        }];
        let result = compose(&[], &changeovers, 0, 20, None, None, None, true);
        assert_eq!(result["changeover_minutes"], 12);
        assert_eq!(result["changeovers"][0]["from_part_number"], "A");
        assert_eq!(result["changeovers"][0]["to_part_number"], "B");
        assert!(
            result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap == "changeover_work_order_pair")
        );
        assert!(result["handling_minutes"].is_null());
    }

    #[test]
    fn changeover_pairs_follow_processing_on_the_same_work_center() {
        let segments = [
            segment("WO-1", "processing", "WA-VMC", 0, 4),
            segment("WO-2", "processing", "WA-VMC", 16, 24),
        ];
        let mut changeovers = [Changeover {
            equipment_id: "VMC-01".into(),
            from_part: Some("A".into()),
            to_part: Some("B".into()),
            start: 4,
            end: 16,
            minutes: 12,
            external: None,
            previous_work_order: None,
            next_work_order: None,
        }];
        let mut centers = BTreeMap::new();
        centers.insert("VMC-01".into(), "WA-VMC".into());
        pair_changeovers(&mut changeovers, &segments, &centers);
        assert_eq!(changeovers[0].previous_work_order.as_deref(), Some("WO-1"));
        assert_eq!(changeovers[0].next_work_order.as_deref(), Some("WO-2"));
        let result = compose(&segments, &changeovers, 0, 24, None, None, None, true);
        assert!(
            result["gaps"]
                .as_array()
                .unwrap()
                .iter()
                .all(|gap| gap != "changeover_work_order_pair")
        );
    }

    #[test]
    fn steps_follow_observed_flow_and_reconcile_with_totals() {
        let segments = [
            segment("WO-1", "waiting_equipment", "WA-VMC", 0, 10),
            segment("WO-1", "processing", "WA-VMC", 10, 40),
            segment("WO-1", "waiting_equipment", "WA-ASM", 40, 60),
            segment("WO-1", "processing", "WA-ASM", 60, 70),
            segment("WO-2", "processing", "WA-VMC", 20, 60),
            segment("WO-2", "waiting_equipment", "WA-ASM", 60, 100),
            Segment {
                work_order: "WO-1".into(),
                stage: None,
                work_center: None,
                from: 70,
                until: 100,
            },
        ];
        let result = compose(&segments, &[], 0, 100, None, None, None, true);
        let steps = result["steps"].as_array().unwrap();
        // Alphabetical order would put assembly first.
        assert_eq!(steps[0]["work_center"], "WA-VMC");
        assert_eq!(steps[1]["work_center"], "WA-ASM");
        assert_eq!(steps[0]["processing_minutes_per_order"], 35.0);
        assert_eq!(steps[1]["waiting_minutes"], 60);
        assert_eq!(steps[1]["waiting_order_count"], 2);
        // Only the order still waiting at the cut-off counts as work in process.
        assert_eq!(steps[0]["wip_order_count"], 0);
        assert_eq!(steps[1]["wip_order_count"], 1);
        let total = |key: &str| -> u64 { steps.iter().map(|s| s[key].as_u64().unwrap()).sum() };
        assert_eq!(result["processing_minutes"], total("processing_minutes"));
        assert_eq!(result["queue_minutes"], total("waiting_minutes"));
        let missing = compose(&[], &[], 0, 100, None, None, None, false);
        assert_eq!(missing["steps"], json!([]));
    }

    #[test]
    fn completed_null_stage_is_not_counted_as_processing() {
        let segments = [
            segment("WO-1", "processing", "WA-VMC", 0, 10),
            Segment {
                work_order: "WO-1".into(),
                stage: None,
                work_center: None,
                from: 10,
                until: 20,
            },
        ];
        let result = compose(&segments, &[], 0, 20, None, None, None, true);
        assert_eq!(result["processing_minutes"], 10);
        assert_eq!(result["work_minutes"], 10);
        assert_eq!(result["cycle_quantiles"]["completed_order_count"], 1);
        assert_eq!(result["cycle_quantiles"]["p50_minutes"], 10);
    }
}
