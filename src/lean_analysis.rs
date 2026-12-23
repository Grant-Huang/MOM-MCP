//! Lean flow and overview reads over committed work-order stage evidence.

use std::collections::BTreeMap;

use mom_des::Event;
use serde_json::{Map, Value, json};

use crate::{
    catalog::{Spec, object, text},
    equipment_facts, planning,
    scenario::{Rejection, reject},
    work_order_stage_facts::{self, Stage},
};

pub(crate) const FLOW: &str = "read_work_order_flow";
pub(crate) const OVERVIEW: &str = "read_lean_overview";
pub(crate) const TOOLS: [&str; 2] = [FLOW, OVERVIEW];

pub(crate) fn is_read(name: &str) -> bool {
    TOOLS.contains(&name)
}

pub(crate) fn spec(name: &str) -> Spec {
    let (name, description, fields, required) = match name {
        FLOW => (
            FLOW,
            "Read work-order flow minutes from committed stage evidence",
            json!({
                "work_order": text(),
                "from_minute": {"type":"integer","minimum":0,"maximum":i64::MAX},
                "to_minute": {"type":"integer","minimum":0,"maximum":i64::MAX},
            }),
            vec!["work_order"],
        ),
        _ => (
            OVERVIEW,
            "Read lean overview tiles for waiting, delivery, assembled domain KPIs and bottlenecks",
            json!({
                "from_minute": {"type":"integer","minimum":0,"maximum":i64::MAX},
                "to_minute": {"type":"integer","minimum":0,"maximum":i64::MAX},
            }),
            vec![],
        ),
    };
    Spec {
        name,
        description,
        domain: "production",
        effect: "read",
        input: object(&required, fields),
        output: json!({"type":"object"}),
        preconditions: &["production_site_run"],
        side_effect: "none",
        errors: &[
            "RUN_NOT_FOUND",
            "WORK_ORDER_NOT_FOUND",
            "INVALID_ARGUMENT",
            "LEAN_ANALYSIS_UNAVAILABLE",
        ],
        visibility: "run",
    }
}

#[derive(Default)]
pub(crate) struct Assembly {
    pub oee: Option<Value>,
    pub available: Option<Value>,
    pub coverage_days: Option<Value>,
    pub fpy: Option<Value>,
    pub wip: Option<Value>,
    pub bottleneck: Option<Value>,
}

pub(crate) struct Run<'a> {
    pub id: &'a str,
    pub clock: u64,
    pub events: &'a [Event],
    pub delivery: Option<Value>,
    pub assembly: Assembly,
}

#[derive(Default)]
struct Interval {
    stage: Option<&'static str>,
    work_center: Option<String>,
    from: u64,
    until: u64,
}

impl Run<'_> {
    pub(crate) fn read(
        &self,
        name: &str,
        args: &Map<String, Value>,
    ) -> anyhow::Result<Result<Value, Rejection>> {
        let from = args.get("from_minute").and_then(Value::as_u64).unwrap_or(0);
        let to = args
            .get("to_minute")
            .and_then(Value::as_u64)
            .unwrap_or(self.clock + 1);
        if from >= to || to > self.clock + 1 {
            return Ok(Err(reject("INVALID_ARGUMENT", "to_minute")));
        }
        Ok(match name {
            FLOW => {
                let Some(work_order) = args.get("work_order").and_then(Value::as_str) else {
                    return Ok(Err(reject("INVALID_ARGUMENT", "work_order")));
                };
                let flow = self.flow_for(work_order, from, to);
                if flow["released_minute"].is_null()
                    && flow["segments"].as_array().is_some_and(|s| s.is_empty())
                {
                    return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "work_order")));
                }
                Ok(json!({
                    "ok": true,
                    "run_id": self.id,
                    "committed_minute": self.clock,
                    "work_order": work_order,
                    "from_minute": from,
                    "to_minute": to,
                    "flow": flow,
                }))
            }
            OVERVIEW => {
                let waiting = self.waiting_structure(from, to);
                let mut bottleneck = self.bottleneck_from_waiting(&waiting, from, to);
                if let Some(extra) = &self.assembly.bottleneck
                    && let Some(object) = bottleneck.as_object_mut()
                {
                    for (key, value) in extra.as_object().into_iter().flatten() {
                        object.insert(key.clone(), value.clone());
                    }
                }
                Ok(json!({
                    "ok": true,
                    "run_id": self.id,
                    "committed_minute": self.clock,
                    "from_minute": from,
                    "to_minute": to,
                    "waiting": waiting,
                    "delivery": self.delivery.clone().unwrap_or(Value::Null),
                    "oee": self.assembly.oee.clone().unwrap_or(Value::Null),
                    "available": self.assembly.available.clone().unwrap_or(Value::Null),
                    "coverage_days": self.assembly.coverage_days.clone().unwrap_or(Value::Null),
                    "fpy": self.assembly.fpy.clone().unwrap_or(Value::Null),
                    "wip": self.assembly.wip.clone().unwrap_or(Value::Null),
                    "bottleneck": bottleneck,
                    "gaps": {
                        "oee": gap(self.assembly.oee.is_none(), "equipment_overview_not_assembled"),
                        "available": gap(
                            self.assembly.available.is_none(),
                            "warehouse_overview_not_assembled",
                        ),
                        "coverage_days": gap(
                            self.assembly.coverage_days.is_none(),
                            "warehouse_overview_not_assembled",
                        ),
                        "fpy": gap(self.assembly.fpy.is_none(), "quality_overview_not_assembled"),
                        "wip": gap(self.assembly.wip.is_none(), "planning_overview_unavailable"),
                        "delivery": if self.delivery.is_none() {
                            Value::String("planning_overview_unavailable".into())
                        } else {
                            Value::Null
                        },
                    },
                }))
            }
            _ => Err(reject("UNKNOWN_TOOL", "name")),
        })
    }

    fn bottleneck_from_waiting(&self, waiting: &Value, from: u64, to: u64) -> Value {
        let by = waiting["by_activity_minutes"].as_object();
        let stage_orders = self.open_stage_counts();
        json!({
            "waiting_material_minutes": by.and_then(|m| m.get("waiting_material").and_then(Value::as_u64)).unwrap_or(0),
            "waiting_equipment_minutes": by.and_then(|m| m.get("waiting_equipment").and_then(Value::as_u64)).unwrap_or(0),
            "waiting_quality_minutes": by.and_then(|m| m.get("waiting_quality").and_then(Value::as_u64)).unwrap_or(0),
            "rework_minutes": by.and_then(|m| m.get("rework").and_then(Value::as_u64)).unwrap_or(0),
            "changeover_minutes": waiting["changeover_minutes"].as_u64().unwrap_or(0),
            "open_orders_by_stage": stage_orders,
            "equipment_waiting_material_minutes": self.equipment_state_minutes("waiting_material", from, to),
            "equipment_blocked_minutes": self.equipment_state_minutes("blocked", from, to),
        })
    }

    fn open_stage_counts(&self) -> Value {
        let mut latest = BTreeMap::<&str, Option<&str>>::new();
        for event in self.events {
            if !work_order_stage_facts::is_stage_event(&event.kind) {
                continue;
            }
            let Some(order) = event.payload["work_order"].as_str() else {
                continue;
            };
            latest.insert(order, event.payload["stage"].as_str());
        }
        let mut counts = BTreeMap::<&str, u64>::new();
        for stage in latest.into_values().flatten() {
            *counts.entry(stage).or_default() += 1;
        }
        json!(counts)
    }

    fn equipment_state_minutes(&self, state: &str, from: u64, to: u64) -> u64 {
        let to = to.min(self.clock);
        let mut open: BTreeMap<&str, (u64, &str)> = BTreeMap::new();
        let mut total = 0u64;
        for event in self.events {
            if event.kind != equipment_facts::STATE_CHANGES {
                continue;
            }
            let Some(changes) = event.payload["changes"].as_array() else {
                continue;
            };
            for change in changes {
                let Some(asset) = change["asset"].as_str() else {
                    continue;
                };
                if let Some((start, previous)) = open.remove(asset)
                    && previous == state
                {
                    let start = start.max(from);
                    let end = event.minute.min(to);
                    total += end.saturating_sub(start);
                }
                if let Some(next) = change["state"].as_str() {
                    open.insert(asset, (event.minute, next));
                }
            }
        }
        for (start, previous) in open.into_values() {
            if previous == state {
                total += to.saturating_sub(start.max(from));
            }
        }
        total
    }

    fn flow_for(&self, work_order: &str, from: u64, to: u64) -> Value {
        // The exclusive event bound may be clock + 1; elapsed time ends at clock.
        let mut intervals = self.intervals_for(work_order, to);
        let to = to.min(self.clock);
        let released = intervals.first().map(|interval| interval.from);
        let completed = intervals
            .iter()
            .rev()
            .find(|interval| interval.stage.is_none())
            .map(|interval| interval.from);
        intervals.retain(|interval| {
            interval.until > from && interval.from < to && interval.stage.is_some()
        });
        let mut by_activity = BTreeMap::<&str, u64>::new();
        let mut classified = 0u64;
        let mut segments = Vec::new();
        for interval in &intervals {
            let start = interval.from.max(from);
            let end = interval.until.min(to);
            let minutes = end.saturating_sub(start);
            if minutes == 0 {
                continue;
            }
            let stage = interval.stage.unwrap_or("unclassified");
            *by_activity.entry(stage).or_default() += minutes;
            classified += minutes;
            segments.push(json!({
                "from_minute": start,
                "until_minute": end,
                "stage": stage,
                "work_center": interval.work_center,
            }));
        }
        let span = completed
            .unwrap_or(to)
            .min(to)
            .saturating_sub(from.max(released.unwrap_or(from)));
        let unclassified = span.saturating_sub(classified);
        let observed_waiting = [
            Stage::WaitingMaterial.as_str(),
            Stage::WaitingEquipment.as_str(),
            Stage::WaitingQuality.as_str(),
        ]
        .into_iter()
        .filter_map(|stage| by_activity.get(stage).copied())
        .sum::<u64>();
        json!({
            "released_minute": released,
            "completed_minute": completed,
            "elapsed_minutes": span,
            "by_activity_minutes": by_activity,
            "observed_waiting_minutes": observed_waiting,
            "unclassified_minutes": unclassified,
            "segments": segments,
        })
    }

    fn waiting_structure(&self, from: u64, to: u64) -> Value {
        let mut by_activity = BTreeMap::<String, u64>::new();
        let mut orders = BTreeMap::<String, ()>::new();
        for event in self.events {
            if !work_order_stage_facts::is_stage_event(&event.kind) {
                continue;
            }
            if let Some(order) = event.payload["work_order"].as_str() {
                orders.insert(order.to_owned(), ());
            }
        }
        for order in orders.keys() {
            let flow = self.flow_for(order, from, to);
            if let Some(map) = flow["by_activity_minutes"].as_object() {
                for (stage, minutes) in map {
                    *by_activity.entry(stage.clone()).or_default() += minutes.as_u64().unwrap_or(0);
                }
            }
        }
        let changeover_minutes = self.changeover_minutes(from, to);
        if changeover_minutes > 0 {
            by_activity.insert("changeover".into(), changeover_minutes);
        }
        let waiting: u64 = [
            Stage::WaitingMaterial.as_str(),
            Stage::WaitingEquipment.as_str(),
            Stage::WaitingQuality.as_str(),
        ]
        .into_iter()
        .filter_map(|stage| by_activity.get(stage).copied())
        .sum();
        let classified: u64 = by_activity.values().sum();
        json!({
            "by_activity_minutes": by_activity,
            "observed_waiting_minutes": waiting,
            "changeover_minutes": changeover_minutes,
            "classified_minutes": classified,
            "work_order_count": orders.len(),
        })
    }

    fn changeover_minutes(&self, from: u64, to: u64) -> u64 {
        let to = to.min(self.clock);
        let mut open: BTreeMap<&str, u64> = BTreeMap::new();
        let mut total = 0u64;
        for event in self.events {
            match event.kind.as_str() {
                kind if kind == equipment_facts::CHANGEOVER_STARTED => {
                    if let Some(id) = event.payload["changeover_id"].as_str() {
                        open.insert(id, event.minute);
                    }
                }
                kind if kind == equipment_facts::CHANGEOVER_COMPLETED => {
                    if let Some(id) = event.payload["changeover_id"].as_str()
                        && let Some(start) = open.remove(id)
                    {
                        let start = start.max(from);
                        let end = event.minute.min(to);
                        total += end.saturating_sub(start);
                    }
                }
                _ => {}
            }
        }
        for start in open.into_values() {
            let start = start.max(from);
            total += to.saturating_sub(start);
        }
        total
    }

    fn intervals_for(&self, work_order: &str, to: u64) -> Vec<Interval> {
        let mut current: Option<Interval> = None;
        let mut intervals = Vec::new();
        for event in self.events {
            if !work_order_stage_facts::is_stage_event(&event.kind) {
                continue;
            }
            if event.minute >= to || event.payload["work_order"].as_str() != Some(work_order) {
                continue;
            }
            if let Some(mut open) = current.take() {
                open.until = event.minute;
                intervals.push(open);
            }
            let stage = event.payload["stage"].as_str().and_then(|stage| {
                [
                    Stage::WaitingMaterial.as_str(),
                    Stage::WaitingEquipment.as_str(),
                    Stage::Processing.as_str(),
                    Stage::WaitingQuality.as_str(),
                    Stage::Rework.as_str(),
                ]
                .into_iter()
                .find(|known| *known == stage)
            });
            current = Some(Interval {
                stage,
                work_center: event.payload["work_center"].as_str().map(str::to_owned),
                from: event.minute,
                until: to.min(self.clock),
            });
        }
        if let Some(open) = current {
            intervals.push(open);
        }
        intervals
    }
}

fn gap(missing: bool, code: &str) -> Value {
    if missing {
        Value::String(code.into())
    } else {
        Value::Null
    }
}

pub(crate) fn delivery_tile(overview: &Value) -> Option<Value> {
    overview
        .get("delivery")
        .cloned()
        .filter(|value| !value.is_null())
}

pub(crate) fn wip_tile(overview: &Value) -> Option<Value> {
    let backlog = overview.get("backlog")?;
    if backlog.is_null() {
        return None;
    }
    Some(json!({
        "work_in_process": backlog.get("work_in_process").cloned().unwrap_or(Value::Null),
        "overdue_open_order_count": backlog.get("overdue_open").cloned().unwrap_or(Value::Null),
        "start_blocked": backlog.get("start_blocked").cloned().unwrap_or(Value::Null),
        "due_open": overview.pointer("/delivery/due_open").cloned().unwrap_or(Value::Null),
    }))
}

pub(crate) fn oee_tile(overview: &Value) -> Option<Value> {
    overview["groups"].as_array()?.iter().find_map(|group| {
        (group.get("line_id").is_none_or(Value::is_null)
            && group.get("work_center_id").is_none_or(Value::is_null))
        .then(|| {
            let mut efficiency = group.get("efficiency").cloned()?;
            if let Some(object) = efficiency.as_object_mut() {
                object.remove("standard_time_parts");
            }
            Some(efficiency)
        })
        .flatten()
    })
}

pub(crate) fn warehouse_tiles(overview: &Value) -> (Option<Value>, Option<Value>) {
    let available = overview
        .get("summary_by_unit")
        .cloned()
        .filter(|value| value.as_array().is_some_and(|rows| !rows.is_empty()));
    let coverage = overview["items"].as_array().map(|items| {
        items
            .iter()
            .filter_map(|item| {
                let days = item.get("coverage_days")?;
                (!days.is_null()).then(|| {
                    json!({
                        "item_id": item.get("item_id"),
                        "location": item.get("location"),
                        "coverage_days": days,
                    })
                })
            })
            .collect::<Vec<_>>()
    });
    let coverage = coverage.filter(|rows| !rows.is_empty()).map(Value::from);
    (available, coverage)
}

pub(crate) fn fpy_tile(overview: &Value) -> Option<Value> {
    overview
        .get("quality")
        .and_then(|quality| quality.get("first_pass_yield"))
        .cloned()
        .or_else(|| overview.get("first_pass_yield").cloned())
        .map(|fpy| {
            json!({
                "first_pass_yield": fpy,
                "first_passed_quantity": overview.pointer("/quality/first_passed_quantity")
                    .or_else(|| overview.get("first_passed_quantity"))
                    .cloned()
                    .unwrap_or(Value::Null),
                "first_known_quantity": overview.pointer("/quality/first_known_quantity")
                    .or_else(|| overview.get("first_known_quantity"))
                    .cloned()
                    .unwrap_or(Value::Null),
            })
        })
}

pub(crate) fn planning_overview(
    run: &planning::Run<'_>,
    tx: &rusqlite::Transaction<'_>,
) -> anyhow::Result<Option<Value>> {
    Ok(match run.read(tx, planning::OVERVIEW, &Map::new())? {
        Ok(value) => Some(value),
        Err(_) => None,
    })
}
