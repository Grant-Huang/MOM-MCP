//! Narrow, source-backed records whose semantics differ from aggregate KPIs.
use super::operations::Time;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn possible_business_date(date: chrono::NaiveDate, observed: Time) -> bool {
    // Date-only records lack a source timezone. Allow the adjacent UTC day.
    observed
        .date_naive()
        .succ_opt()
        .is_some_and(|latest| date <= latest)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum DeadlineBasis {
    ManufacturingDeadline,
    WorkOrderDueTimestamp,
    JobDueCalendarDay,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProductionDue {
    work_order: String,
    basis: DeadlineBasis,
    deadline: Option<Time>,
    completed_at: Option<Time>,
    cancelled: bool,
}

impl ProductionDue {
    pub fn work_order(&self) -> &str {
        &self.work_order
    }

    pub fn deadline(&self) -> Option<Time> {
        self.deadline
    }

    pub fn completed_at(&self) -> Option<Time> {
        self.completed_at
    }

    pub fn late_seconds(&self, observed_at: Time) -> Option<i64> {
        if self.cancelled {
            return None;
        }
        self.deadline.map(|deadline| {
            (self.completed_at.unwrap_or(observed_at) - deadline)
                .num_seconds()
                .max(0)
        })
    }

    pub fn validate(&self, observed_at: Time) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.work_order.trim().is_empty()
                && self.completed_at.is_none_or(|value| value <= observed_at)
                && !(self.cancelled && self.completed_at.is_some()),
            "Invalid production deadline record"
        );
        Ok(())
    }

    pub fn evidence(&self, observed_at: Time) -> Value {
        // For a date-only commitment, the deadline is the exclusive start of the next local day.
        let inclusive = !matches!(self.basis, DeadlineBasis::JobDueCalendarDay);
        let passed = |time: Time, deadline: Time| {
            if inclusive {
                time > deadline
            } else {
                time >= deadline
            }
        };
        let outcome = match (self.cancelled, self.deadline, self.completed_at) {
            (true, _, _) => "cancelled",
            (false, None, _) => "unknown_deadline",
            (false, Some(due), Some(done)) if passed(done, due) => "completed_late",
            (false, Some(_), Some(_)) => "completed_on_time",
            (false, Some(due), None) if passed(observed_at, due) => "overdue_open",
            _ => "open",
        };
        json!({"production":self,"deadline_exclusive":!inclusive,"outcome":outcome})
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum QualityObservation {
    BatchCheck {
        batch: String,
        checked_at: Time,
        passed: bool,
        production_quantity: Option<u64>,
    },
    Nonconformance {
        item: String,
        opened_on: chrono::NaiveDate,
        closed_on: Option<chrono::NaiveDate>,
        status: String,
        affected_quantity: u64,
    },
}

impl QualityObservation {
    pub fn validate(&self, observed_at: Time) -> anyhow::Result<()> {
        match self {
            Self::BatchCheck {
                batch, checked_at, ..
            } => anyhow::ensure!(
                !batch.trim().is_empty() && *checked_at <= observed_at,
                "Invalid batch quality check"
            ),
            Self::Nonconformance {
                item,
                opened_on,
                closed_on,
                status,
                ..
            } => anyhow::ensure!(
                !item.trim().is_empty()
                    && !status.trim().is_empty()
                    && possible_business_date(*opened_on, observed_at)
                    && closed_on.is_none_or(|closed| closed >= *opened_on
                        && possible_business_date(closed, observed_at)),
                "Invalid nonconformance record"
            ),
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StockPosition {
    item: String,
    location: String,
    unit: String,
    on_hand: i64,
    reserved: u64,
}

impl StockPosition {
    pub fn evidence(&self) -> Value {
        // Quant availability precedes lot holds and warehouse policy.
        json!({"position":self,
            "unreserved_on_hand":(i128::from(self.on_hand) - i128::from(self.reserved)).to_string()})
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MaintenanceObservation {
    Request {
        equipment: String,
        maintenance_type: String,
        scheduled_at: Option<Time>,
        closed_on: Option<chrono::NaiveDate>,
        archived: bool,
    },
    Dispatch {
        work_center: String,
        source: String,
        status: String,
        planned_start_at: Option<Time>,
        started_at: Option<Time>,
        ended_at: Option<Time>,
        completed_at: Option<Time>,
    },
}

impl MaintenanceObservation {
    pub fn validate(&self, observed_at: Time) -> anyhow::Result<()> {
        match self {
            Self::Request {
                equipment,
                closed_on,
                ..
            } => anyhow::ensure!(
                !equipment.trim().is_empty()
                    && closed_on.is_none_or(|date| possible_business_date(date, observed_at)),
                "Invalid maintenance equipment"
            ),
            Self::Dispatch {
                work_center,
                started_at,
                ended_at,
                completed_at,
                ..
            } => anyhow::ensure!(
                !work_center.trim().is_empty()
                    && started_at.is_none_or(|start| start <= observed_at)
                    && ended_at
                        .is_none_or(|end| started_at.is_some_and(|start| start <= end)
                            && end <= observed_at)
                    && completed_at.is_none_or(|done| done <= observed_at
                        && started_at.is_none_or(|start| start <= done)
                        && ended_at.is_none_or(|end| end <= done)),
                "Invalid maintenance dispatch timing"
            ),
        }
        Ok(())
    }
}
