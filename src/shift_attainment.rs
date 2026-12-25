//! Shift attainment, capacity load and delivery deviation from frozen plans and committed facts.

use mom_des::Event;
use rusqlite::Transaction;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    mes::{self, Setup},
    planning_facts,
    production_flow::Topology,
    production_settings::RunSettings,
    shift_capacity,
    world_analysis::Plan,
};

pub(crate) use mom_mcp::mes_world::{
    SHIFT_ATTAINMENT as OPERATION, SHIFT_ATTAINMENT_CONTRACT as CONTRACT, SHIFT_PLANS as LIST,
};

pub(crate) const LABEL: &str = mom_mcp::mes_world::SHIFT_ATTAINMENT_LABEL;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub line: String,
    pub shift: String,
    pub local_date: chrono::NaiveDate,
    pub plan_as_of_minute: Option<u64>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub hourly_plan_assumption: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListSelection {
    pub limit: Option<u64>,
    pub offset: Option<u64>,
}

/// List only the shifts that `Source::read` can resolve, latest started first, then upcoming.
pub(crate) fn list(
    clock: u64,
    settings: &RunSettings,
    topology: &Topology,
    plan: &Plan,
    request: &ListSelection,
) -> anyhow::Result<Value> {
    let limit = request.limit.unwrap_or(50);
    let offset = request.offset.unwrap_or(0);
    if !(1..=100).contains(&limit) || offset > 10_000 {
        return Ok(json!({"error":"INVALID_ARGUMENT"}));
    }
    let mut rows = Vec::new();
    for entry in plan.shift_plans() {
        let Some((center, intervals)) =
            settings.shift_intervals(entry.shift(), entry.local_date())?
        else {
            continue;
        };
        if topology.center_line(center) != Some(entry.line()) {
            continue;
        }
        let Some(window) = intervals
            .first()
            .zip(intervals.last())
            .and_then(|((start, _), (_, end))| settings.minute_window(*start, *end))
        else {
            continue;
        };
        rows.push((window, entry));
    }
    rows.sort_by_key(|(window, entry)| {
        let upcoming = window.start > clock;
        let distance = window.start.abs_diff(clock);
        (upcoming, distance, entry.line(), entry.shift())
    });
    let total = rows.len();
    let items = rows
        .iter()
        .skip(offset as usize)
        .take(limit as usize)
        .map(|(window, entry)| {
            json!({
                "line": entry.line(),
                "shift": entry.shift(),
                "local_date": entry.local_date(),
                "product": entry.product(),
                "plan_quantity": entry.demand_quantity(),
                "start_minute": window.start,
                "end_minute": window.end,
                "status": if window.start > clock {
                    "upcoming"
                } else if window.end > clock {
                    "in_progress"
                } else {
                    "ended"
                },
            })
        })
        .collect::<Vec<_>>();
    let seen = offset as usize + items.len();
    Ok(json!({
        "site": settings.site(),
        "items": items,
        "total": total,
        "next_offset": (seen < total).then_some(seen),
        "committed_minute": clock,
    }))
}

#[derive(Clone, Debug)]
pub(crate) struct OrderFact {
    pub id: String,
    pub quantity: f64,
    pub cancelled: bool,
    pub scrapped: bool,
    pub finished: bool,
    pub qualified_at: Option<u64>,
    pub pending_inspection: bool,
    pub due_minute: Option<u64>,
    pub original_due_minute: Option<u64>,
    pub inserted: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PlanView {
    pub plan_quantity: f64,
    pub plan_version: Option<String>,
    pub window_start: u64,
    pub window_end: u64,
    pub scheduled_minutes: u64,
    pub available_minutes: Option<f64>,
    pub standard_minutes_per_unit: Option<f64>,
}

fn in_window(minute: u64, start: u64, end: u64, clock: u64) -> bool {
    minute >= start && minute < end && minute <= clock
}

fn qualified(order: &OrderFact, plan: &PlanView, clock: u64) -> bool {
    !order.cancelled
        && order
            .qualified_at
            .is_some_and(|minute| in_window(minute, plan.window_start, plan.window_end, clock))
}

/// Work still to do at the committed minute. Unlike `qualified`, this ignores the shift
/// window: an order finished before or after the shift is not open.
fn open(order: &OrderFact) -> bool {
    !order.cancelled && !order.scrapped && !order.finished && order.qualified_at.is_none()
}

fn overdue(order: &OrderFact, clock: u64) -> bool {
    open(order) && order.due_minute.is_some_and(|due| due < clock)
}

/// Order status at the committed minute, in the vocabulary of the planning reads.
fn outcome(order: &OrderFact, clock: u64) -> &'static str {
    match (order.qualified_at, order.due_minute) {
        _ if order.cancelled => "cancelled",
        (Some(_), None) => "missing_due",
        (Some(done), Some(due)) if done > due => "completed_late",
        (Some(_), Some(_)) => "on_time",
        _ if order.scrapped => "not_qualified",
        _ if order.finished => "completion_time_unknown",
        _ if overdue(order, clock) => "overdue_open",
        _ if order.pending_inspection => "pending_inspection",
        _ => "open",
    }
}

fn ratio(numerator: f64, denominator: f64) -> Value {
    if denominator > 0.0 {
        json!(numerator / denominator)
    } else {
        Value::Null
    }
}

pub(crate) fn compose(
    plan: &PlanView,
    orders: &[OrderFact],
    clock: u64,
    plan_as_of: u64,
    limit: usize,
    offset: usize,
    linear_hourly: bool,
) -> Value {
    let mut rows = orders.to_vec();
    rows.sort_by(|left, right| left.id.cmp(&right.id));
    let qualified_quantity = rows
        .iter()
        .filter(|order| qualified(order, plan, clock))
        .map(|order| order.quantity)
        .fold(0.0, |total, quantity| total + quantity);
    let pending_inspection_quantity = rows
        .iter()
        .filter(|order| {
            !order.cancelled && order.pending_inspection && order.qualified_at.is_none()
        })
        .map(|order| order.quantity)
        .fold(0.0, |total, quantity| total + quantity);
    let inserted_open_quantity = rows
        .iter()
        .filter(|order| order.inserted && open(order))
        .map(|order| order.quantity)
        .fold(0.0, |total, quantity| total + quantity);
    let cancelled_quantity = rows
        .iter()
        .filter(|order| order.cancelled)
        .map(|order| order.quantity)
        .fold(0.0, |total, quantity| total + quantity);
    let overdue_open = rows.iter().filter(|order| overdue(order, clock)).count();
    let completed_late = rows
        .iter()
        .filter(|order| {
            qualified(order, plan, clock)
                && order
                    .qualified_at
                    .zip(order.due_minute)
                    .is_some_and(|(done, due)| done > due)
        })
        .count();
    let completed_late_against_original = rows
        .iter()
        .filter(|order| {
            qualified(order, plan, clock)
                && order
                    .qualified_at
                    .zip(order.original_due_minute)
                    .is_some_and(|(done, due)| done > due)
        })
        .count();
    let scheduled = plan.scheduled_minutes.max(1) as f64;
    let mut buckets = Vec::new();
    let mut cursor = plan.window_start;
    let mut allocated = 0.0;
    let bucket_count = plan
        .window_end
        .saturating_sub(plan.window_start)
        .div_ceil(60);
    let mut index = 0;
    while cursor < plan.window_end {
        let end = (cursor + 60).min(plan.window_end);
        let minutes = end - cursor;
        index += 1;
        let planned = if linear_hourly {
            if index == bucket_count {
                Some(plan.plan_quantity - allocated)
            } else {
                let share = plan.plan_quantity * minutes as f64 / scheduled;
                allocated += share;
                Some(share)
            }
        } else {
            None
        };
        let bucket_qualified = rows
            .iter()
            .filter(|order| {
                qualified(order, plan, clock)
                    && order
                        .qualified_at
                        .is_some_and(|minute| minute >= cursor && minute < end)
            })
            .map(|order| order.quantity)
            .fold(0.0, |total, quantity| total + quantity);
        let available = plan.available_minutes.map(|total| {
            if plan.scheduled_minutes == 0 {
                0.0
            } else {
                total * minutes as f64 / plan.scheduled_minutes as f64
            }
        });
        let demand_standard = plan
            .standard_minutes_per_unit
            .zip(planned)
            .map(|(standard, quantity)| standard * quantity);
        buckets.push(json!({
            "start_minute": cursor,
            "end_minute": end,
            "planned_quantity": planned,
            "qualified_quantity": bucket_qualified,
            "gap_quantity": planned.map(|quantity| quantity - bucket_qualified),
            "available_minutes": available,
            "demand_standard_minutes": demand_standard,
            "available_basis": if available.is_some() { "shift_capacity_share" } else { "unavailable" },
        }));
        cursor = end;
    }
    let details = rows
        .iter()
        .map(|order| {
            json!({
                "work_order": order.id,
                "quantity": order.quantity,
                "cancelled": order.cancelled,
                "inserted": order.inserted,
                "qualified_minute": order.qualified_at,
                "pending_inspection": order.pending_inspection,
                "due_minute": order.due_minute,
                "original_due_minute": order.original_due_minute,
                "outcome": outcome(order, clock),
                "clues": clues(order),
            })
        })
        .collect::<Vec<_>>();
    let page = details
        .iter()
        .skip(offset)
        .take(limit)
        .cloned()
        .collect::<Vec<_>>();
    let next_offset = (offset + page.len() < details.len()).then_some(offset + page.len());
    let demand_standard_minutes = plan
        .standard_minutes_per_unit
        .map(|standard| standard * plan.plan_quantity);
    json!({
        "plan_quantity": plan.plan_quantity,
        "plan_version": plan.plan_version,
        "qualified_quantity": qualified_quantity,
        "pending_inspection_quantity": pending_inspection_quantity,
        "attainment_rate": ratio(qualified_quantity, plan.plan_quantity),
        "gap_quantity": plan.plan_quantity - qualified_quantity,
        "inserted_open_quantity": inserted_open_quantity,
        "cancelled_quantity": cancelled_quantity,
        "hourly_plan_basis": if linear_hourly { "linear_assumption" } else { "shift_total_only" },
        "buckets": buckets,
        "orders": page,
        "next_offset": next_offset,
        "limit": limit,
        "offset": offset,
        "committed_minute": clock,
        "plan_as_of_minute": plan_as_of,
        "from_minute": plan.window_start,
        "to_minute": plan.window_end,
        "delivery": {
            "overdue_open": overdue_open,
            "completed_late": completed_late,
            "completed_late_against_original": completed_late_against_original,
        },
        "capacity": {
            "available_minutes": plan.available_minutes,
            "demand_standard_minutes": demand_standard_minutes,
            "load_rate": demand_standard_minutes
                .zip(plan.available_minutes)
                .map(|(demand, available)| ratio(demand, available))
                .unwrap_or(Value::Null),
        },
        "otif": Value::Null,
        "otif_status": "unavailable",
        "otif_missing": ["order_line", "promised_date", "delivered_quantity", "receipt"],
        "evidence": {
            "plan": "registered_shift_capacity",
            "qualified": "finished_output_or_pass_inspection",
            "pending_inspection": "finished_without_pass_or_scrap",
            "hourly_plan": if linear_hourly { "linear_assumption" } else { "not_registered" },
        },
        "gaps": [
            "customer_receipt",
            "hourly_plan"
        ],
    })
}

pub(crate) struct Source<'a> {
    pub run: &'a str,
    pub clock: u64,
    pub settings: &'a RunSettings,
    pub topology: &'a Topology,
    pub plan: &'a Plan,
    pub events: &'a [Event],
    pub setup: &'a Setup,
    pub initial_orders: &'a [String],
    pub arrival_template: Option<&'a str>,
    pub interventions: bool,
}

impl Source<'_> {
    pub(crate) fn read(
        &self,
        tx: &Transaction<'_>,
        request: &Selection,
    ) -> anyhow::Result<Option<Value>> {
        let selection = shift_capacity::Selection {
            line: request.line.clone(),
            shift: request.shift.clone(),
            local_date: request.local_date,
            report_empty_window: false,
        };
        let Some(entry) = self.plan.shift_capacity(&selection) else {
            return Ok(None);
        };
        let plan_as_of = request.plan_as_of_minute.unwrap_or(self.clock);
        if plan_as_of > self.clock {
            return Ok(Some(json!({"error":"INVALID_ARGUMENT"})));
        }
        let limit = request.limit.unwrap_or(20);
        let offset = request.offset.unwrap_or(0);
        if !(1..=50).contains(&limit) || offset > 10_000 {
            return Ok(Some(json!({"error":"INVALID_ARGUMENT"})));
        }
        let linear = match request.hourly_plan_assumption.as_deref() {
            None => false,
            Some("linear") => true,
            Some(_) => return Ok(Some(json!({"error":"INVALID_ARGUMENT"}))),
        };
        let Some((center, intervals)) = self
            .settings
            .shift_intervals(entry.shift(), entry.local_date())?
        else {
            return Ok(Some(json!({"error":"WORLD_UNAVAILABLE"})));
        };
        if self.topology.center_line(center) != Some(entry.line()) {
            return Ok(None);
        }
        let Some(unit) = crate::items::registered_unit(tx, self.run, entry.product())? else {
            return Ok(Some(json!({"error":"WORLD_UNAVAILABLE"})));
        };
        let Some((start, end)) = intervals
            .first()
            .copied()
            .zip(intervals.last().copied())
            .map(|((start, _), (_, end))| (start, end))
        else {
            return Ok(Some(json!({"error":"WORLD_UNAVAILABLE"})));
        };
        let Some(window) = self.settings.minute_window(start, end) else {
            return Ok(Some(json!({"error":"WORLD_UNAVAILABLE"})));
        };
        let scheduled_minutes = intervals
            .iter()
            .map(|(from, to)| u64::try_from((*to - *from).num_minutes()).unwrap_or(0))
            .sum();
        let snapshot = shift_capacity::Source {
            run: self.run,
            clock: self.clock,
            settings: self.settings,
            topology: self.topology,
            plan: self.plan,
            events: self.events,
        }
        .snapshot(tx, &entry.capacity_selection(), |_| Ok(false))?;
        let (available_minutes, standard_minutes_per_unit, capacity_gap) =
            capacity_from_snapshot(snapshot.as_ref(), scheduled_minutes);
        let Some(orders) = self.order_facts(tx, entry, plan_as_of, window.start, window.end)?
        else {
            return Ok(Some(json!({"error":"WORLD_UNAVAILABLE"})));
        };
        let mut result = compose(
            &PlanView {
                plan_quantity: entry.demand_quantity(),
                plan_version: entry.plan_version().map(str::to_owned),
                window_start: window.start,
                window_end: window.end,
                scheduled_minutes,
                available_minutes,
                standard_minutes_per_unit,
            },
            &orders,
            self.clock,
            plan_as_of,
            limit as usize,
            offset as usize,
            linear,
        );
        result["site"] = json!(self.settings.site());
        result["line"] = json!(entry.line());
        result["product"] = json!({
            "id": entry.product(),
            "routing_version": entry.routing_version(),
            "unit": unit,
        });
        result["shift"] = json!({
            "id": entry.shift(),
            "local_date": entry.local_date(),
            "start": start.to_rfc3339(),
            "end": end.to_rfc3339(),
            "scheduled_minutes": scheduled_minutes,
            "timezone": self.settings.timezone_name(),
        });
        result["asOf"] = json!(self.settings.local_time(self.clock)?.to_rfc3339());
        result["scope"] = json!({
            "site": self.settings.site(),
            "line": entry.line(),
            "product": entry.product(),
            "shift": entry.shift(),
            "local_date": entry.local_date(),
            "plan_version": entry.plan_version(),
            "line_evidence": "registered_plan",
            "order_line_basis": "last_line_mapped_operation",
            "pending_window_basis": "assembly_completion",
        });
        if let Some(gap) = capacity_gap {
            result["gaps"]
                .as_array_mut()
                .expect("gaps")
                .push(json!(gap));
        }
        if !linear {
            // Hourly plan stays absent unless the caller labels the linear assumption.
        } else if let Some(gaps) = result["gaps"].as_array_mut() {
            gaps.retain(|gap| gap != "hourly_plan");
        }
        Ok(Some(result))
    }

    fn order_facts(
        &self,
        tx: &Transaction<'_>,
        entry: &shift_capacity::Registration,
        plan_as_of: u64,
        start: u64,
        end: u64,
    ) -> anyhow::Result<Option<Vec<OrderFact>>> {
        let mut created = tx.prepare("SELECT id FROM scenario_created_orders WHERE run=?1")?;
        let mut orders = self.initial_orders.to_vec();
        orders.extend(
            created
                .query_map([self.run], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
        for event in self.events {
            if event.kind == "work_order_arrival" {
                orders.push(format!(
                    "{}{}",
                    crate::scenario::ARRIVAL_ORDER_PREFIX,
                    event.cursor
                ));
            }
        }
        orders.sort();
        orders.dedup();
        let mut facts = Vec::new();
        for order in mes::planning_orders(tx, self.run, self.setup, &orders)? {
            if entry.work_order().is_some_and(|id| id != order.id) {
                continue;
            }
            // A plan covers one product; the other products of the mix are not its output.
            if let Some(mix) = &self.setup.product_mix
                && mix.contains(entry.product())
                && mix
                    .of(&order.id)
                    .is_some_and(|(item, _)| item != entry.product())
            {
                continue;
            }
            let template_shell = self.arrival_template == Some(order.id.as_str())
                && order.released_at.is_none()
                && order.qualified_at.is_none()
                && order.unqualified_at.is_none()
                && order.phase == "planned";
            if template_shell {
                continue;
            }
            let due = if self.interventions {
                planning_facts::due_at(Some(self.plan), self.events, &order.id, plan_as_of)
            } else {
                self.plan.due_at(&order.id, plan_as_of)
            };
            let original_due = self
                .plan
                .due_history(&order.id)
                .first()
                .and_then(|revision| revision.due_minute)
                .or(due);
            let qualified_at = (order.inspection.as_deref() == Some("pass"))
                .then_some(order.qualified_at)
                .flatten();
            // Shared assembly and QA centers may have no line. Count an order once,
            // at the last operation with a registered line on its frozen route.
            let line = order
                .operation_centers
                .iter()
                .rev()
                .flatten()
                .find_map(|center| self.topology.center_line(center));
            let Some(line) = line else {
                if order.released_at.is_none() && order.phase == "planned" {
                    continue;
                }
                return Ok(None);
            };
            if line != entry.line() {
                continue;
            }
            let pending = pending_inspection(&order);
            if pending && order.assembly_completed_at.is_none() {
                return Ok(None);
            }
            facts.push(OrderFact {
                inserted: !self.initial_orders.iter().any(|id| id == &order.id),
                cancelled: order.phase == "cancelled",
                scrapped: order.scrapped(),
                finished: order.finished(),
                pending_inspection: pending
                    && order
                        .assembly_completed_at
                        .is_some_and(|minute| in_window(minute, start, end, self.clock)),
                quantity: order.quantity as f64,
                id: order.id,
                qualified_at,
                due_minute: due,
                original_due_minute: original_due,
            });
        }
        Ok(Some(facts))
    }
}

fn capacity_from_snapshot(
    snapshot: Option<&Value>,
    scheduled_minutes: u64,
) -> (Option<f64>, Option<f64>, Option<&'static str>) {
    let Some(snapshot) = snapshot.filter(|value| value.get("error").is_none()) else {
        return (None, None, Some("capacity_facts_incomplete"));
    };
    let standard = snapshot["processes"].as_array().and_then(|processes| {
        processes.iter().find_map(|process| {
            process["cycleTime"]["value"]
                .as_f64()
                .map(|seconds| seconds / 60.0)
                .or_else(|| process["laborTime"]["value"].as_f64())
        })
    });
    let available = snapshot["shift"]["scheduledMinutes"]
        .as_f64()
        .or(Some(scheduled_minutes as f64));
    (available, standard, None)
}

fn pending_inspection(order: &mes::PlanningOrder) -> bool {
    if order.phase == "cancelled" || matches!(order.inspection.as_deref(), Some("pass" | "scrap")) {
        return false;
    }
    order.phase == "complete" || order.on_final_inspection
}

fn clues(order: &OrderFact) -> Vec<&'static str> {
    let mut clues = Vec::new();
    if order.pending_inspection {
        clues.push("inspection_record");
    }
    if order.inserted {
        clues.push("inserted_order");
    }
    clues
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(quantity: f64) -> PlanView {
        PlanView {
            plan_quantity: quantity,
            plan_version: Some("PLAN-1".into()),
            window_start: 0,
            window_end: 180,
            scheduled_minutes: 180,
            available_minutes: Some(150.0),
            standard_minutes_per_unit: Some(1.2),
        }
    }

    fn order(
        id: &str,
        quantity: f64,
        qualified_at: Option<u64>,
        pending_inspection: bool,
        due_minute: Option<u64>,
    ) -> OrderFact {
        OrderFact {
            id: id.into(),
            quantity,
            cancelled: false,
            scrapped: false,
            finished: qualified_at.is_some(),
            qualified_at,
            pending_inspection,
            due_minute,
            original_due_minute: due_minute,
            inserted: false,
        }
    }

    fn sample_orders() -> Vec<OrderFact> {
        let mut orders = Vec::new();
        for index in 1..=8 {
            orders.push(order(
                &format!("WO-{index}"),
                10.0,
                Some(20),
                false,
                Some(40),
            ));
        }
        orders.push(order("WO-9", 10.0, None, true, Some(40)));
        orders.push(order("WO-10", 10.0, None, false, Some(10)));
        orders
    }

    #[test]
    fn sample_plan_100_qualified_80_pending_10_is_eighty_percent() {
        let result = compose(&plan(100.0), &sample_orders(), 50, 50, 20, 0, false);
        assert_eq!(result["plan_quantity"], 100.0);
        assert_eq!(result["qualified_quantity"], 80.0);
        assert_eq!(result["pending_inspection_quantity"], 10.0);
        assert_eq!(result["attainment_rate"], 0.8);
        assert_eq!(result["gap_quantity"], 20.0);
        assert_eq!(result["hourly_plan_basis"], "shift_total_only");
        assert!(result["buckets"][0]["planned_quantity"].is_null());
        assert_eq!(result["otif"], Value::Null);
        assert_eq!(result["otif_status"], "unavailable");
        assert_eq!(result["delivery"]["overdue_open"], 2);
        assert_eq!(result["delivery"]["completed_late"], 0);
        let bucket_qualified: f64 = result["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bucket| bucket["qualified_quantity"].as_f64().unwrap())
            .sum();
        assert_eq!(bucket_qualified, 80.0);
        let page: Vec<_> = result["orders"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["work_order"].as_str().unwrap().to_owned())
            .collect();
        let mut unique = page.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(page.len(), unique.len());
    }

    #[test]
    fn orders_finished_outside_the_shift_are_not_overdue_open() {
        let mut shift = plan(100.0);
        (shift.window_start, shift.window_end) = (100, 280);
        let mut scrapped = order("WO-SCRAP", 10.0, None, false, Some(40));
        (scrapped.scrapped, scrapped.finished) = (true, true);
        let mut orders = vec![
            order("WO-BEFORE", 10.0, Some(20), false, Some(40)),
            order("WO-BEFORE-LATE", 10.0, Some(60), false, Some(40)),
            scrapped,
            order("WO-IN-SHIFT", 10.0, Some(150), false, Some(200)),
            order("WO-AFTER", 10.0, Some(300), false, Some(320)),
            order("WO-OPEN", 10.0, None, false, Some(40)),
            order("WO-DUE-NOW", 10.0, None, false, Some(400)),
        ];
        for order in &mut orders {
            order.inserted = true;
        }
        let result = compose(&shift, &orders, 400, 400, 20, 0, false);
        let outcomes: std::collections::BTreeMap<_, _> = result["orders"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["work_order"].as_str().unwrap(),
                    row["outcome"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            outcomes,
            [
                ("WO-AFTER", "on_time"),
                ("WO-BEFORE", "on_time"),
                ("WO-BEFORE-LATE", "completed_late"),
                ("WO-DUE-NOW", "open"),
                ("WO-IN-SHIFT", "on_time"),
                ("WO-OPEN", "overdue_open"),
                ("WO-SCRAP", "not_qualified"),
            ]
            .into()
        );
        assert_eq!(result["delivery"]["overdue_open"], 1);
        // Shift output keeps counting only what was qualified inside the window.
        assert_eq!(result["delivery"]["completed_late"], 0);
        assert_eq!(result["qualified_quantity"], 10.0);
        assert_eq!(result["attainment_rate"], 0.1);
        assert_eq!(result["inserted_open_quantity"], 20.0);
    }

    #[test]
    fn zero_plan_does_not_divide() {
        let result = compose(&plan(0.0), &sample_orders(), 50, 50, 20, 0, false);
        assert_eq!(result["plan_quantity"], 0.0);
        assert_eq!(result["qualified_quantity"], 80.0);
        assert!(result["attainment_rate"].is_null());
        assert_eq!(result["gap_quantity"], -80.0);
    }

    #[test]
    fn measured_zero_qualified_stays_zero() {
        let orders = vec![order("WO-1", 10.0, None, false, Some(40))];
        let result = compose(&plan(100.0), &orders, 0, 0, 20, 0, false);
        assert_eq!(result["qualified_quantity"], 0.0);
        assert_eq!(result["pending_inspection_quantity"], 0.0);
        assert_eq!(result["attainment_rate"], 0.0);
        assert_eq!(result["gap_quantity"], 100.0);
    }

    #[test]
    fn reschedule_keeps_original_plan_and_separates_late_completion() {
        let mut orders = sample_orders();
        orders[0].qualified_at = Some(45);
        orders[0].due_minute = Some(60);
        orders[0].original_due_minute = Some(40);
        let current = compose(&plan(100.0), &orders, 50, 50, 20, 0, false);
        orders[0].due_minute = Some(40);
        let original = compose(&plan(100.0), &orders, 50, 0, 20, 0, false);
        assert_eq!(current["plan_quantity"], 100.0);
        assert_eq!(original["plan_quantity"], 100.0);
        assert_eq!(current["delivery"]["completed_late"], 0);
        assert_eq!(current["delivery"]["completed_late_against_original"], 1);
        assert_eq!(original["delivery"]["completed_late"], 1);
        assert_eq!(current["plan_as_of_minute"], 50);
        assert_eq!(original["plan_as_of_minute"], 0);
    }

    #[test]
    fn cancel_and_insert_do_not_rewrite_frozen_plan() {
        let mut orders = sample_orders();
        orders[9].cancelled = true;
        let mut inserted = order("WO-11", 10.0, None, false, Some(80));
        inserted.inserted = true;
        orders.push(inserted);
        let result = compose(&plan(100.0), &orders, 50, 50, 20, 0, false);
        assert_eq!(result["plan_quantity"], 100.0);
        assert_eq!(result["qualified_quantity"], 80.0);
        assert_eq!(result["inserted_open_quantity"], 10.0);
        assert_eq!(result["cancelled_quantity"], 10.0);
        assert!(
            result["orders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["work_order"] == "WO-11")
        );
        assert!(
            result["orders"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["work_order"] != "WO-10" || row["cancelled"] == true)
        );
    }

    #[test]
    fn linear_hourly_plan_is_labeled_assumption() {
        let result = compose(&plan(90.0), &sample_orders(), 50, 50, 20, 0, true);
        assert_eq!(result["hourly_plan_basis"], "linear_assumption");
        let planned: f64 = result["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|bucket| bucket["planned_quantity"].as_f64().unwrap())
            .sum();
        assert_eq!(planned, 90.0);
    }

    #[test]
    fn pagination_has_no_duplicate_orders() {
        let first = compose(&plan(100.0), &sample_orders(), 50, 50, 4, 0, false);
        let second = compose(&plan(100.0), &sample_orders(), 50, 50, 4, 4, false);
        let ids = |value: &Value| {
            value["orders"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["work_order"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let left = ids(&first);
        let right = ids(&second);
        assert_eq!(left.len(), 4);
        assert!(left.iter().all(|id| !right.contains(id)));
        assert_eq!(first["next_offset"], 4);
        assert_eq!(first["qualified_quantity"], second["qualified_quantity"]);
    }

    #[test]
    fn finished_orders_in_inspection_count_as_pending() {
        let inspecting = mes::PlanningOrder {
            id: "ARRIVAL-74".into(),
            priority: 0,
            quantity: 10,
            phase: "dispatched",
            inspection: None,
            released_at: Some(18),
            qualified_at: None,
            unqualified_at: None,
            operation_centers: Default::default(),
            assembly_completed_at: None,
            on_final_inspection: true,
        };
        let machining = mes::PlanningOrder {
            id: "ARRIVAL-84".into(),
            priority: 0,
            quantity: 10,
            phase: "running",
            inspection: None,
            released_at: Some(20),
            qualified_at: None,
            unqualified_at: None,
            operation_centers: Default::default(),
            assembly_completed_at: None,
            on_final_inspection: false,
        };
        let passed = mes::PlanningOrder {
            id: "ARRIVAL-64".into(),
            priority: 0,
            quantity: 10,
            phase: "complete",
            inspection: Some("pass".into()),
            released_at: Some(16),
            qualified_at: Some(20),
            unqualified_at: None,
            operation_centers: Default::default(),
            assembly_completed_at: None,
            on_final_inspection: true,
        };
        assert!(pending_inspection(&inspecting));
        assert!(!pending_inspection(&machining));
        assert!(!pending_inspection(&passed));
    }
}
