use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::operations::Time;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DemandBalance {
    item: String,
    fulfillment_scope: String,
    unit: String,
    from: Time,
    until: Time,
    /// Firm obligations due by the end, including orders already overdue at opening.
    firm_due_quantity: Option<u64>,
    opening_eligible_quantity: Option<u64>,
    other_eligible_receipts: Option<u64>,
    released_good_production: Option<u64>,
}

impl DemandBalance {
    pub fn validate(&self, observed_at: Time) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.from < self.until && self.until <= observed_at,
            "Invalid demand window"
        );
        Ok(())
    }

    pub fn evidence(&self) -> Value {
        let balance = self.firm_due_quantity.zip(self.opening_eligible_quantity)
            .zip(self.other_eligible_receipts).zip(self.released_good_production)
            .map(|(((due, opening), receipts), production)| {
                let supplied_without_production = u128::from(opening) + u128::from(receipts);
                let due = u128::from(due);
                let residual_before_production = due.saturating_sub(supplied_without_production);
                let production = u128::from(production);
                let supply = supplied_without_production + production;
                // Each component fits u64, but the sum of several supply buckets need not.
                json!({"due_quantity_uncovered":due.saturating_sub(supply).to_string(),
                    "eligible_quantity_above_due":supply.saturating_sub(due).to_string(),
                    "new_production_above_remaining_due":production.saturating_sub(residual_before_production).to_string()})
            });
        json!({"demand_window":self,"quantity_balance":balance})
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct QualityCohort {
    item: String,
    operation: String,
    work_center: String,
    entered_from: Time,
    entered_until: Time,
    outcomes_as_of: Time,
    /// Disjoint outcomes, one per enrolled unit. Null means the cohort was not reconciled.
    outcomes: Option<QualityOutcomes>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct QualityOutcomes {
    entered: u64,
    // These outcomes all have a recorded first result for this operation.
    passed_first: u64,
    passed_after_rework: u64,
    scrapped_after_rework: u64,
    scrapped_without_rework: u64,
    in_rework: u64,
    failed_awaiting_disposition: u64,
    passed_with_first_result_unknown: u64,
    scrapped_with_first_result_unknown: u64,
    both_results_unknown: u64,
}

impl QualityCohort {
    pub fn validate(&self, observed_at: Time) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.entered_from < self.entered_until
                && self.entered_until <= self.outcomes_as_of
                && self.outcomes_as_of <= observed_at,
            "Invalid inspection cohort window"
        );
        if let Some(o) = &self.outcomes {
            let total: u128 = [
                o.passed_first,
                o.passed_after_rework,
                o.scrapped_after_rework,
                o.scrapped_without_rework,
                o.in_rework,
                o.failed_awaiting_disposition,
                o.passed_with_first_result_unknown,
                o.scrapped_with_first_result_unknown,
                o.both_results_unknown,
            ]
            .into_iter()
            .map(u128::from)
            .sum();
            anyhow::ensure!(
                total == u128::from(o.entered),
                "Inspection outcomes do not match enrolled quantity"
            );
        }
        Ok(())
    }

    pub fn evidence(&self) -> Value {
        let metrics = self.outcomes.as_ref().map(|o| {
            let first_results = o.entered - o.both_results_unknown
                - o.passed_with_first_result_unknown - o.scrapped_with_first_result_unknown;
            let closed = o.entered - o.both_results_unknown - o.in_rework - o.failed_awaiting_disposition;
            let ratio = |part, whole| (whole > 0).then(|| part as f64 / whole as f64);
            json!({"first_result_count":first_results,"closed_count":closed,
                "first_result_coverage":ratio(first_results,o.entered),
                "first_pass_yield_observed":ratio(o.passed_first,first_results),
                "final_yield_observed":ratio(o.passed_first+o.passed_after_rework+o.passed_with_first_result_unknown,closed),
                "reworked_count":o.passed_after_rework+o.scrapped_after_rework+o.in_rework,
                "scrapped_count":o.scrapped_without_rework+o.scrapped_after_rework+o.scrapped_with_first_result_unknown})
        });
        json!({"quality_cohort":self,"metrics":metrics})
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreventiveBacklog {
    equipment: String,
    cutoff: Time,
    /// Complete preventive schedule due through the cutoff, including older open tasks.
    due_tasks: Option<Vec<PreventiveTask>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PreventiveTask {
    task_ref: String,
    due_at: Time,
    completed_at: Option<Time>,
    cancelled_at: Option<Time>,
}

impl PreventiveBacklog {
    pub fn validate(&self, observed_at: Time) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.cutoff <= observed_at,
            "Preventive schedule cutoff is after observation"
        );
        let mut seen = BTreeSet::new();
        for task in self.due_tasks.iter().flatten() {
            anyhow::ensure!(
                seen.insert(&task.task_ref)
                    && task.due_at <= self.cutoff
                    && !(task.completed_at.is_some() && task.cancelled_at.is_some())
                    && task
                        .completed_at
                        .or(task.cancelled_at)
                        .is_none_or(|time| time <= observed_at),
                "Invalid preventive task history"
            );
        }
        Ok(())
    }

    pub fn evidence(&self) -> Value {
        let metrics = self.due_tasks.as_ref().map(|tasks| {
            let (mut completed_on_time, mut completed_late, mut cancelled, mut due_now) =
                (0, 0, 0, 0);
            let mut overdue = Vec::new();
            for task in tasks {
                if let Some(time) = task.completed_at.filter(|&time| time <= self.cutoff) {
                    if time <= task.due_at {
                        completed_on_time += 1;
                    } else {
                        completed_late += 1;
                    }
                } else if task.cancelled_at.is_some_and(|time| time <= self.cutoff) {
                    cancelled += 1;
                } else if task.due_at < self.cutoff {
                    overdue.push(task);
                } else {
                    due_now += 1;
                }
            }
            overdue.sort_unstable_by(|a, b| (a.due_at, &a.task_ref).cmp(&(b.due_at, &b.task_ref)));
            let overdue_open = overdue
                .iter()
                .map(|task| {
                    json!({
                        "task_ref":task.task_ref,"due_at":task.due_at,
                        "overdue_seconds":(self.cutoff-task.due_at).num_seconds()
                    })
                })
                .collect::<Vec<_>>();
            json!({"completed_on_time":completed_on_time,"completed_late":completed_late,
                "cancelled":cancelled,"due_now":due_now,"overdue_open":overdue_open})
        });
        json!({"preventive_schedule":self,"metrics":metrics})
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CycleCount {
    item: String,
    location: String,
    unit: String,
    book_as_of: Time,
    counted_at: Option<Time>,
    book_on_hand: Option<i64>,
    counted_on_hand: Option<u64>,
    /// Complete net movement after the book snapshot through the actual count.
    movement_to_count: Option<i64>,
    /// The source can retain the count's book basis without an actual-count timestamp.
    recorded_book_at_count: Option<i64>,
}

impl CycleCount {
    pub fn validate(&self, observed_at: Time) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.book_as_of <= observed_at
                && (self.recorded_book_at_count.is_none()
                    || (self.counted_on_hand.is_some()
                        && self.counted_at.is_none()
                        && self.movement_to_count.is_none()))
                && self.counted_at.is_none_or(|time| self.book_as_of <= time
                    && time <= observed_at
                    && (self.book_as_of != time || self.movement_to_count.unwrap_or(0) == 0)),
            "Invalid cycle count time or movement"
        );
        Ok(())
    }

    pub fn evidence(&self) -> Value {
        let delta = self.counted_at.and_then(|time| {
            if self.book_as_of == time {
                Some(0)
            } else {
                self.movement_to_count
            }
        });
        let at_count = self.recorded_book_at_count.map(i128::from).or_else(|| {
            self.book_on_hand
                .zip(delta)
                .map(|(book, delta)| i128::from(book) + i128::from(delta))
        });
        let variance = self
            .counted_on_hand
            .zip(at_count)
            .map(|(count, book)| i128::from(count) - book);
        let status = match variance {
            None => "unknown",
            Some(0) => "matched",
            Some(value) if value < 0 => "shortage",
            Some(_) => "surplus",
        };
        json!({"count":self,"book_at_count":at_count.map(|v| v.to_string()),
            "physical_variance":variance.map(|v| v.to_string()),"status":status})
    }
}
