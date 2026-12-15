//! Committed planning interventions and their work-order evidence.

use std::collections::BTreeMap;

use mom_des::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::world_analysis::Plan;

pub(crate) const URGENT: &str = "urgent_work_order_inserted";
pub(crate) const DUE_CHANGED: &str = "work_order_due_changed";
pub(crate) const PRIORITY_CHANGED: &str = "work_order_priority_changed";
pub(crate) const EVENTS: [&str; 3] = [URGENT, DUE_CHANGED, PRIORITY_CHANGED];

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Intervention {
    InsertUrgent { priority: u64, due_minute: u64 },
    ChangeDue { work_order: String, due_minute: u64 },
}

#[derive(Deserialize, Serialize)]
pub(crate) struct RankChange {
    work_order: String,
    previous_rank: usize,
    new_rank: usize,
}

pub(crate) fn rank_changes(before: &[String], after: &[String]) -> Vec<RankChange> {
    let positions: BTreeMap<_, _> = before
        .iter()
        .enumerate()
        .map(|(index, id)| (id, index + 1))
        .collect();
    after
        .iter()
        .enumerate()
        .filter_map(|(index, id)| {
            let previous_rank = *positions.get(id)?;
            let new_rank = index + 1;
            (previous_rank != new_rank).then(|| RankChange {
                work_order: id.clone(),
                previous_rank,
                new_rank,
            })
        })
        .collect()
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Fact {
    Urgent {
        work_order: String,
        priority: u64,
        due_minute: u64,
        affected_work_orders: Vec<RankChange>,
    },
    DueChanged {
        work_order: String,
        priority: u64,
        previous_due_minute: Option<u64>,
        due_minute: u64,
    },
    PriorityChanged {
        work_order: String,
        priority: u64,
        due_minute: Option<u64>,
        affected_work_orders: Vec<RankChange>,
    },
}

impl Fact {
    pub(crate) fn observation(&self, minute: u64) -> (&'static str, Value) {
        match self {
            Self::Urgent {
                work_order,
                priority,
                due_minute,
                affected_work_orders,
            } => (
                URGENT,
                json!({ "work_order":work_order, "priority":priority, "due_minute":due_minute,
                        "affected_work_orders":affected_work_orders }),
            ),
            Self::DueChanged {
                work_order,
                priority,
                previous_due_minute,
                due_minute,
            } => (
                DUE_CHANGED,
                json!({ "work_order":work_order, "priority":priority, "due_minute":due_minute,
                        "previous_due_minute":previous_due_minute, "effective_minute":minute }),
            ),
            Self::PriorityChanged {
                work_order,
                priority,
                due_minute,
                affected_work_orders,
            } => (
                PRIORITY_CHANGED,
                json!({ "work_order":work_order, "priority":priority, "due_minute":due_minute,
                        "affected_work_orders":affected_work_orders }),
            ),
        }
    }
}

/// Select the latest effective revision. A committed intervention wins ties with the
/// frozen plan, and the last event wins between interventions in the same minute.
pub(crate) fn due_at(
    plan: Option<&Plan>,
    events: &[Event],
    order: &str,
    minute: u64,
) -> Option<u64> {
    let frozen = plan.and_then(|plan| plan.due_revision_at(order, minute));
    events
        .iter()
        .rev()
        .find(|event| {
            event.minute <= minute
                && frozen.is_none_or(|(effective, _)| event.minute >= effective)
                && matches!(event.kind.as_str(), URGENT | DUE_CHANGED)
                && event.payload["work_order"].as_str() == Some(order)
        })
        .map_or_else(
            || frozen.and_then(|(_, due)| due),
            |event| event.payload["due_minute"].as_u64(),
        )
}
