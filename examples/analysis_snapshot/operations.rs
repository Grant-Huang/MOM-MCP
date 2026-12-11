use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub type Time = DateTime<FixedOffset>;

fn seconds(from: Time, until: Time) -> f64 {
    let delta = until - from;
    delta.num_seconds() as f64 + f64::from(delta.subsec_nanos()) / 1_000_000_000.0
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    work_order: String,
    released_at: Time,
    due_at: Option<Time>,
    completed_at: Option<Time>,
    finished_quantity: Option<u64>,
    scrapped_quantity: Option<u64>,
    unit: String,
    segments: Option<Vec<FlowSegment>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FlowSegment {
    from: Time,
    until: Time,
    work_center: String,
    activity: Activity,
}

#[derive(Clone, Copy, Deserialize, Serialize, Ord, PartialOrd, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Activity {
    Processing,
    WaitingForMaterial,
    WaitingForResource,
    WaitingForQuality,
    Changeover,
    Rework,
    Transport,
}

impl Flow {
    pub fn validate(&mut self, observed_at: Time) -> anyhow::Result<()> {
        let end = self.completed_at.unwrap_or(observed_at);
        anyhow::ensure!(
            self.released_at <= end && end <= observed_at,
            "Invalid work order timeline"
        );
        if let Some(segments) = &mut self.segments {
            segments.sort_by_key(|segment| segment.from);
            let mut previous = self.released_at;
            for segment in segments {
                anyhow::ensure!(
                    previous <= segment.from
                        && segment.from < segment.until
                        && segment.until <= end,
                    "Work order timeline contains overlapping or out-of-window segments"
                );
                previous = segment.until;
            }
        }
        Ok(())
    }

    pub fn evidence(&self, observed_at: Time) -> Value {
        let end = self.completed_at.unwrap_or(observed_at);
        let elapsed = seconds(self.released_at, end);
        let breakdown = self.segments.as_ref().map(|segments| {
            let mut by_activity = BTreeMap::new();
            let mut by_work_center = BTreeMap::<&str, BTreeMap<Activity, f64>>::new();
            let mut cursor = self.released_at;
            let mut unclassified = 0.0;
            for segment in segments {
                unclassified += seconds(cursor, segment.from);
                cursor = segment.until;
                let duration = seconds(segment.from, segment.until);
                *by_activity.entry(segment.activity).or_insert(0.0) += duration;
                *by_work_center
                    .entry(&segment.work_center)
                    .or_default()
                    .entry(segment.activity)
                    .or_insert(0.0) += duration;
            }
            unclassified += seconds(cursor, end);
            let observed_waiting: f64 = [
                Activity::WaitingForMaterial,
                Activity::WaitingForResource,
                Activity::WaitingForQuality,
            ]
            .iter()
            .filter_map(|kind| by_activity.get(kind))
            .sum();
            json!({"by_activity_seconds":by_activity,"by_work_center_seconds":by_work_center,
                "observed_waiting_seconds":observed_waiting,"unclassified_seconds":unclassified})
        });
        // An open order has a current delay, but no on-time completion verdict.
        let on_time = self
            .completed_at
            .zip(self.due_at)
            .map(|(finished, due)| finished <= due);
        let overdue = self.due_at.map(|due| seconds(due, end).max(0.0));
        json!({"work_order":self,"elapsed_seconds":elapsed,"on_time":on_time,
            "overdue_seconds":overdue,"time_breakdown":breakdown})
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Maintenance {
    equipment: String,
    from: Time,
    until: Time,
    operating_seconds: Option<u64>,
    /// Complete history of production-stopping faults intersecting the window.
    failures: Option<Vec<Failure>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Failure {
    failure_ref: String,
    reason: String,
    stopped_at: Time,
    restored_at: Option<Time>,
}

impl Maintenance {
    pub fn validate(&self, observed_at: Time) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.from < self.until && self.until <= observed_at,
            "Invalid maintenance window"
        );
        anyhow::ensure!(
            self.operating_seconds
                .is_none_or(|s| s as f64 <= seconds(self.from, self.until)),
            "Operating time exceeds the maintenance window"
        );
        let mut seen = BTreeSet::new();
        for failure in self.failures.iter().flatten() {
            anyhow::ensure!(
                seen.insert(&failure.failure_ref),
                "Duplicate equipment failure"
            );
            anyhow::ensure!(
                failure.stopped_at < self.until
                    && failure.restored_at.is_none_or(|t| failure.stopped_at <= t
                        && self.from < t
                        && t <= observed_at),
                "Equipment failure outside the window"
            );
        }
        Ok(())
    }

    pub fn evidence(&self) -> Value {
        let metrics = self.failures.as_ref().map(|failures| {
            let mut open = 0;
            let mut started = 0;
            let mut totals: BTreeMap<&str, f64> = BTreeMap::new();
            let mut restored_seconds = 0.0;
            let mut stop_windows = Vec::new();
            for failure in failures {
                let restored_in_window = failure.restored_at.filter(|&time| time <= self.until);
                let end = restored_in_window.unwrap_or(self.until);
                started += usize::from(failure.stopped_at >= self.from);
                let from = failure.stopped_at.max(self.from);
                stop_windows.push((from, end));
                let stopped = seconds(from, end);
                *totals.entry(&failure.reason).or_default() += stopped;
                if restored_in_window.is_some() {
                    restored_seconds += seconds(failure.stopped_at, end);
                } else {
                    open += 1;
                }
            }
            // Different fault records may describe simultaneous stops. Count
            // the actual equipment outage only once; reason durations can overlap.
            stop_windows.sort_unstable();
            let mut cursor = self.from;
            let mut downtime = 0.0;
            for (from, end) in stop_windows {
                if cursor < end {
                    downtime += seconds(from.max(cursor), end);
                    cursor = end;
                }
            }
            let closed = failures.len() - open;
            let operating_per_failure = self.operating_seconds.filter(|&operating| {
                started > 0 && operating > 0
                    && operating as f64 + downtime <= seconds(self.from, self.until)
            }).map(|operating| operating as f64 / started as f64);
            json!({"failure_count":started,"carry_in_failure_count":failures.len()-started,
                "open_failure_count":open,"restored_failure_count":closed,
                "observed_failure_downtime_seconds":downtime,"reported_seconds_by_reason":totals,
                "mean_time_to_restore_seconds":(closed > 0).then(|| restored_seconds / closed as f64),
                "observed_operating_seconds_per_failure":operating_per_failure})
        });
        json!({"equipment_window":self,"metrics":metrics})
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    item: String,
    location: String,
    unit: String,
    from: Time,
    until: Time,
    opening_on_hand: Option<i64>,
    closing_on_hand: i64,
    closing_issuable: Option<u64>,
    movements: Option<Movements>,
    /// Remaining on-hand by receipt layer at the closing instant.
    layers: Option<Vec<ReceiptLayer>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Movements {
    receipts: u64,
    production_issues: u64,
    transfers_in: u64,
    transfers_out: u64,
    other_net: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReceiptLayer {
    quantity: u64,
    received_at: Option<Time>,
}

impl Inventory {
    pub fn validate(&self, observed_at: Time) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.from < self.until && self.until <= observed_at,
            "Invalid inventory window"
        );
        let nonnegative_on_hand = u64::try_from(self.closing_on_hand).unwrap_or(0);
        anyhow::ensure!(
            self.closing_issuable
                .is_none_or(|q| q <= nonnegative_on_hand),
            "Issuable stock exceeds on-hand stock"
        );
        if let Some(layers) = &self.layers {
            let total: u128 = layers.iter().map(|layer| u128::from(layer.quantity)).sum();
            anyhow::ensure!(
                total <= u128::from(nonnegative_on_hand),
                "Inventory age layers exceed on-hand stock"
            );
            anyhow::ensure!(
                layers
                    .iter()
                    .all(|layer| layer.received_at.is_none_or(|t| t <= self.until)),
                "Receipt layer after inventory close"
            );
        }
        Ok(())
    }

    pub fn evidence(&self) -> Value {
        let variance = self
            .movements
            .as_ref()
            .zip(self.opening_on_hand)
            .map(|(m, opening)| {
                i128::from(self.closing_on_hand)
                    - (i128::from(opening) + i128::from(m.receipts) + i128::from(m.transfers_in)
                        - i128::from(m.transfers_out)
                        - i128::from(m.production_issues)
                        + i128::from(m.other_net))
            });
        let coverage =
            self.movements
                .as_ref()
                .zip(self.closing_issuable)
                .and_then(|(m, available)| {
                    (self.closing_on_hand >= 0 && variance == Some(0) && m.production_issues > 0)
                        .then(|| {
                            available as f64 * (seconds(self.from, self.until) / 86400.0)
                                / m.production_issues as f64
                        })
                });
        let age = self.layers.as_ref().zip(u64::try_from(self.closing_on_hand).ok()).map(|(layers, on_hand)| {
            let mut bands = [0_u64; 3];
            for layer in layers {
                if let Some(received) = layer.received_at {
                    let days = (self.until - received).num_days();
                    let band = if days < 30 { 0 } else if days < 90 { 1 } else { 2 };
                    bands[band] += layer.quantity;
                }
            }
            json!({"under_30_days":bands[0],"from_30_to_89_days":bands[1],"at_least_90_days":bands[2],
                "unknown_age":on_hand - bands.iter().sum::<u64>()})
        });
        // Serialize a signed decimal string so even extreme inconsistent books
        // fit the output contract without integer JSON range loss.
        json!({"stock_window":self,"closing_variance":variance.map(|v| v.to_string()),
            "negative_closing_balance":self.closing_on_hand < 0,
            "net_on_hand_change":self.opening_on_hand.map(|opening| (i128::from(self.closing_on_hand)-i128::from(opening)).to_string()),
            "historical_coverage_days":coverage,"age_quantities":age})
    }
}
