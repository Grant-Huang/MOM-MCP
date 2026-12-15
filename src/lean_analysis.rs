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
            "Read lean overview tiles for waiting structure and on-time delivery",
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

pub(crate) struct Run<'a> {
    pub id: &'a str,
    pub clock: u64,
    pub events: &'a [Event],
    pub delivery: Option<Value>,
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
            .unwrap_or(self.clock)
            .min(self.clock);
        if to < from {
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
            OVERVIEW => Ok(json!({
                "ok": true,
                "run_id": self.id,
                "committed_minute": self.clock,
                "from_minute": from,
                "to_minute": to,
                "waiting": self.waiting_structure(from, to),
                "delivery": self.delivery.clone().unwrap_or(Value::Null),
                "oee": Value::Null,
                "available": Value::Null,
                "coverage_days": Value::Null,
                "fpy": Value::Null,
                "gaps": {
                    "oee": "equipment_overview_not_assembled",
                    "available": "warehouse_overview_not_assembled",
                    "coverage_days": "warehouse_overview_not_assembled",
                    "fpy": "quality_overview_not_assembled",
                    "delivery": if self.delivery.is_none() {
                        Value::String("planning_overview_unavailable".into())
                    } else {
                        Value::Null
                    },
                },
            })),
            _ => Err(reject("UNKNOWN_TOOL", "name")),
        })
    }

    fn flow_for(&self, work_order: &str, from: u64, to: u64) -> Value {
        let mut intervals = self.intervals_for(work_order, to);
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
        let span = to.saturating_sub(from.max(released.unwrap_or(from)));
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

    fn intervals_for(&self, work_order: &str, clock: u64) -> Vec<Interval> {
        let mut current: Option<Interval> = None;
        let mut intervals = Vec::new();
        for event in self.events {
            if !work_order_stage_facts::is_stage_event(&event.kind) {
                continue;
            }
            if event.payload["work_order"].as_str() != Some(work_order) {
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
                until: clock,
            });
        }
        if let Some(open) = current {
            intervals.push(open);
        }
        intervals
    }
}

pub(crate) fn delivery_tile(overview: &Value) -> Option<Value> {
    overview
        .get("delivery")
        .cloned()
        .filter(|value| !value.is_null())
}

pub(crate) fn planning_delivery(
    run: &planning::Run<'_>,
    tx: &rusqlite::Transaction<'_>,
) -> anyhow::Result<Option<Value>> {
    let result = run.read(tx, planning::OVERVIEW, &Map::new())?;
    Ok(match result {
        Ok(value) => delivery_tile(&value),
        Err(_) => None,
    })
}
