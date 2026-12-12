//! Employee-facing work-order lookup and bounded production stop evidence.
use std::collections::BTreeSet;

use super::{native::ProductionDue, operations::Time};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub fn valid_order_number(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"._/-".contains(&ch))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum StopCategory {
    Operational,
    MaterialShortage,
    MachineFailure,
    QualityHold,
    EngineeringChange,
    Other,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stop {
    evidence_ref: String,
    category: StopCategory,
    stopped_at: Time,
    resumed_at: Option<Time>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DelayEvidence {
    /// Site-facing production line alias, provisioned by the launcher.
    pub line: String,
    /// Null means stop history is unavailable; an empty list means no stops were recorded.
    stops: Option<Vec<Stop>>,
}

impl DelayEvidence {
    pub fn validate(&self, due: &ProductionDue, observed: Time) -> anyhow::Result<()> {
        anyhow::ensure!(
            valid_order_number(due.work_order())
                && valid_order_number(&self.line)
                && self.stops.as_ref().is_none_or(|rows| rows.len() <= 200),
            "Invalid order or line in delay evidence"
        );
        let mut seen = BTreeSet::new();
        let through = due.completed_at().unwrap_or(observed);
        for stop in self.stops.iter().flatten() {
            anyhow::ensure!(
                valid_order_number(&stop.evidence_ref)
                    && seen.insert(&stop.evidence_ref)
                    && stop.stopped_at <= through
                    && stop
                        .resumed_at
                        .is_none_or(|end| stop.stopped_at <= end && end <= through)
                    && (due.completed_at().is_none() || stop.resumed_at.is_some()),
                "Invalid work-order stop history"
            );
        }
        Ok(())
    }

    pub fn evidence(&self, due: &ProductionDue, observed: Time) -> Value {
        let deadline = due.deadline();
        let stops = self.stops.as_ref().map(|rows| {
            rows.iter()
                .map(|stop| {
                    let end = stop.resumed_at.unwrap_or(observed);
                    let relation = deadline.map(|cutoff| {
                        if stop.stopped_at >= cutoff {
                            "at_or_after_deadline"
                        } else if end <= cutoff {
                            "before_deadline"
                        } else {
                            "spans_deadline"
                        }
                    });
                    json!({"evidence_ref":stop.evidence_ref,"category":stop.category,
                        "stopped_at":stop.stopped_at,"resumed_at":stop.resumed_at,
                        "observed_seconds":(end-stop.stopped_at).num_seconds(),
                        "deadline_relation":relation})
                })
                .collect::<Vec<_>>()
        });
        let status = match &stops {
            None => "unavailable",
            Some(values) if values.is_empty() => "no_stops_recorded",
            Some(_) => "stops_recorded",
        };
        json!({"line":self.line,"due":due.evidence(observed),
            "late_seconds":due.late_seconds(observed),"stop_evidence_status":status,
            "stops":stops,"root_cause":"not_established"})
    }
}
