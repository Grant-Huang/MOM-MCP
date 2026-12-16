//! Planning reads over committed work orders and dispatch queues.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};

use crate::{
    catalog::{Spec, object, text},
    mes::{self, PlanningOrder, Setup},
    operations::{Operation, dispatch_order},
    planning_facts::{self, DUE_CHANGED, PRIORITY_CHANGED, URGENT},
    scenario::{Rejection, reject},
    work_order_stage_facts::{self, Stage},
    world_analysis::Plan,
};

pub(crate) const OVERVIEW: &str = "read_planning_overview";
const ORDERS: &str = "read_planning_orders";
const CHANGES: &str = "read_planning_changes";
pub(crate) const TOOLS: [&str; 3] = [OVERVIEW, ORDERS, CHANGES];
const WEEK: u64 = 7 * 1440;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS planning_facts(
    run TEXT NOT NULL, kind TEXT NOT NULL, work_order TEXT NOT NULL,
    cursor INTEGER NOT NULL, minute INTEGER NOT NULL, detail TEXT,
    PRIMARY KEY(run,kind,work_order,cursor)
);";

fn current_stage(events: &[mom_des::Event], work_order: &str) -> Option<&'static str> {
    let mut stage = None;
    for event in events {
        if !work_order_stage_facts::is_stage_event(&event.kind) {
            continue;
        }
        if event.payload["work_order"].as_str() != Some(work_order) {
            continue;
        }
        stage = event.payload["stage"].as_str().and_then(|value| {
            [
                Stage::WaitingMaterial.as_str(),
                Stage::WaitingEquipment.as_str(),
                Stage::Processing.as_str(),
                Stage::WaitingQuality.as_str(),
                Stage::Rework.as_str(),
            ]
            .into_iter()
            .find(|known| *known == value)
        });
    }
    stage
}

pub(crate) fn is_read(name: &str) -> bool {
    TOOLS.contains(&name)
}

pub(crate) fn spec(name: &str) -> Spec {
    let number = json!({"type":"integer","minimum":0,"maximum":i64::MAX});
    let (name, description, mut fields, required) = match name {
        ORDERS => (
            ORDERS,
            "Read due, overdue, urgent, blocked, backlogged and in-process work orders",
            json!({"work_order":text(),"view":{"type":"string","enum":[
                "due","overdue","urgent","start_blocked","backlog","work_in_process",
                "missing_due","all"
            ]}}),
            vec![],
        ),
        CHANGES => (
            CHANGES,
            "Read commitment history and confirmed dispatch queue changes",
            json!({"work_order":text(),"at_minute":number}),
            vec!["work_order"],
        ),
        _ => (
            OVERVIEW,
            "Read on-time delivery, backlog and work-order throughput",
            json!({"from_minute":number,"bucket_minutes":{"type":"integer","minimum":60,"maximum":10080}}),
            vec![],
        ),
    };
    if name != OVERVIEW {
        fields["offset"] = number.clone();
        fields["at_business_cursor"] = number.clone();
        fields["at_committed_minute"] = number;
        fields["limit"] = crate::world::limit_schema(crate::world::MANAGER_LIMIT_MAX);
    }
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
            "INVALID_CURSOR",
            "PLANNING_UNAVAILABLE",
        ],
        visibility: "run",
    }
}

pub(crate) fn record(
    tx: &Transaction<'_>,
    run: &str,
    kind: &str,
    work_order: &str,
    cursor: i64,
    minute: u64,
    detail: Option<&Value>,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO planning_facts VALUES (?1,?2,?3,?4,?5,?6)",
        params![
            run,
            kind,
            work_order,
            cursor,
            minute as i64,
            detail.map(Value::to_string)
        ],
    )?;
    Ok(())
}

pub(crate) struct Queue {
    center: Option<String>,
    pub(crate) priority: u64,
    ranks: BTreeMap<String, usize>,
}

impl Queue {
    pub(crate) fn for_order(mut operations: Vec<Operation>, id: &str, priority: u64) -> Self {
        let center = operations
            .iter()
            .find(|op| op.work_order == id && op.status == "ready")
            .and_then(|op| op.work_center.clone());
        operations
            .retain(|op| op.status == "ready" && center.is_some() && op.work_center == center);
        operations.sort_by(dispatch_order);
        let ranks = operations
            .into_iter()
            .enumerate()
            .map(|(rank, op)| (op.work_order, rank + 1))
            .collect();
        Self {
            center,
            priority,
            ranks,
        }
    }

    pub(crate) fn change(&self, after: &Self, id: &str) -> Value {
        let neighbors: Vec<_> = self
            .ranks
            .iter()
            .filter_map(|(neighbor, before)| {
                let after = after.ranks.get(neighbor)?;
                (neighbor != id && before != after)
                    .then(|| json!({"work_order":neighbor,"before_rank":before,"after_rank":after}))
            })
            .collect();
        json!({"work_center":self.center,"previous_priority":self.priority,"priority":after.priority,
            "before_rank":self.ranks.get(id),"after_rank":after.ranks.get(id),
            "affected_orders":self.center.as_ref().map(|_| neighbors)})
    }
}

#[derive(Default)]
struct LifeCycle {
    arrived: Option<u64>,
    released: Option<u64>,
    qualified: Option<u64>,
    unqualified: Option<u64>,
    cancelled: Option<u64>,
}

struct Row {
    order: PlanningOrder,
    lifecycle: LifeCycle,
    due: Option<u64>,
    urgency_source: Option<&'static str>,
    operation: Option<&'static str>,
    work_center: Option<String>,
    queue_since: Option<u64>,
    cause: Option<&'static str>,
    current_stage: Option<&'static str>,
    blocking: Option<String>,
    material: Option<Value>,
    readiness_unknown: bool,
    start_blocked: Option<bool>,
    /// Arrival-template definition row with no release/stage/completion evidence.
    /// Excluded from due/overdue/bucket and operational lists so clients do not
    /// drill `read_work_order_flow` on a non-instance id such as `WO-1`.
    template_shell: bool,
}

impl Row {
    fn cancelled(&self) -> bool {
        self.order.phase == "cancelled"
    }

    fn scrap(&self) -> bool {
        self.order.inspection.as_deref() == Some("scrap")
    }

    fn finished(&self) -> bool {
        !self.cancelled()
            && (self.scrap() || self.order.inspection.as_deref() == Some("pass"))
            && matches!(self.order.phase, "complete" | "closed")
    }

    fn open(&self) -> bool {
        !self.cancelled() && !self.finished()
    }

    fn due_at(&self, clock: u64) -> bool {
        !self.cancelled() && self.due.is_some_and(|due| due <= clock)
    }

    fn overdue(&self, clock: u64) -> bool {
        self.open() && self.due.is_some_and(|due| due < clock)
    }

    fn operational(&self) -> bool {
        !self.template_shell
    }

    fn in_process(&self) -> bool {
        self.open() && self.order.phase != "planned"
    }

    fn outcome(&self, clock: u64) -> &'static str {
        match (self.due, self.lifecycle.qualified) {
            _ if self.cancelled() => "cancelled",
            (None, _) => "missing_due",
            (Some(due), Some(completed)) if completed <= due => "on_time",
            (Some(_), Some(_)) => "completed_late",
            (Some(_), None) if self.scrap() => "not_qualified",
            (Some(_), None) if self.finished() => "completion_time_unknown",
            (Some(due), None) if due < clock => "overdue_open",
            (Some(due), None) if due == clock => "due_now",
            _ => "not_due",
        }
    }

    fn deviation_minutes(&self, clock: u64) -> Option<i64> {
        self.due.and_then(|due| {
            self.lifecycle
                .qualified
                .or_else(|| self.open().then_some(clock))
                .map(|minute| i128::from(minute) - i128::from(due))
                .and_then(|value| i64::try_from(value).ok())
        })
    }

    fn view(&self, clock: u64) -> Value {
        let delay = self.deviation_minutes(clock);
        json!({"work_order":self.order.id,"phase":self.order.phase,"priority":self.order.priority,
            "planned_quantity":self.order.quantity,"urgent":self.urgency_source.is_some(),
            "urgency_source":self.urgency_source,"due_minute":self.due,
            "arrived_minute":self.lifecycle.arrived,"released_minute":self.lifecycle.released,
            "qualified_minute":self.lifecycle.qualified,"outcome":self.outcome(clock),
            "deviation_minutes":delay,"delay_minutes":delay.map(|n| n.max(0)),
            "operation":self.operation,"work_center":self.work_center,
            "queue_age_minutes":self.queue_since.and_then(|minute| clock.checked_sub(minute)),
            "blocking":self.blocking,"cause":self.cause,"current_stage":self.current_stage,
            "start_blocked":self.start_blocked,"material_requirements":self.material})
    }

    /// Map planning outcomes onto the snapshot delay vocabulary where they align.
    fn delay_outcome(&self, clock: u64) -> &'static str {
        match self.outcome(clock) {
            "missing_due" => "unknown_deadline",
            "on_time" => "completed_on_time",
            "due_now" | "not_due" => "open",
            other => other,
        }
    }

    fn delay_evidence(&self, clock: u64) -> Value {
        let mut missing = Vec::new();
        if self.due.is_none() && !self.cancelled() {
            missing.push("deadline_minute");
        }
        if self.finished() && self.lifecycle.qualified.is_none() && !self.scrap() {
            missing.push("completed_minute");
        }
        // Bound runs have no OpenMES-style work-order stop history or line alias.
        missing.push("production_line");
        missing.push("work_order_stop_history");
        let late_seconds = self
            .deviation_minutes(clock)
            .filter(|_| !self.cancelled())
            .map(|minutes| minutes.max(0).saturating_mul(60));
        json!({
            "line": Value::Null,
            "due": {
                "production": {
                    "work_order": self.order.id,
                    "basis": "run_due_minute",
                    "deadline": Value::Null,
                    "deadline_minute": self.due,
                    "completed_at": Value::Null,
                    "completed_minute": self.lifecycle.qualified,
                    "cancelled": self.cancelled()
                },
                "deadline_exclusive": false,
                "outcome": self.delay_outcome(clock)
            },
            "late_seconds": late_seconds,
            "stop_evidence_status": "unavailable",
            "stops": Value::Null,
            "root_cause": "not_established",
            "missing": missing
        })
    }
}

pub(crate) struct Run<'a> {
    pub id: &'a str,
    pub site: &'a str,
    pub cursor: i64,
    pub clock: u64,
    pub plan: Option<&'a Plan>,
    pub interventions: bool,
    pub setup: &'a Setup,
    pub initial_orders: &'a [String],
    pub arrival_template: Option<&'a str>,
    pub events: &'a [mom_des::Event],
}

impl Run<'_> {
    fn due_at(&self, order: &str, minute: u64) -> Option<u64> {
        if self.interventions {
            planning_facts::due_at(self.plan, self.events, order, minute)
        } else {
            self.plan.and_then(|plan| plan.due_at(order, minute))
        }
    }

    /// Exact displayed work-order number → opaque reference for `read_delay`.
    /// Includes arrival-template rows so plan dues registered on shell ids remain findable.
    pub(crate) fn find_work_order(
        &self,
        tx: &Transaction<'_>,
        order_number: &str,
    ) -> anyhow::Result<Result<Value, &'static str>> {
        let mut matches = self
            .rows(tx)?
            .into_iter()
            .filter(|row| row.order.id.eq_ignore_ascii_case(order_number));
        Ok(match (matches.next(), matches.next()) {
            (Some(row), None) => Ok(json!({
                "reference": row.order.id,
                "work_order": row.order.id,
                "line": Value::Null,
                "site": self.site,
                "source": "mom-mcp",
                "committed_minute": self.clock
            })),
            (Some(_), Some(_)) => Err("AMBIGUOUS"),
            _ => Err("NOT_VISIBLE"),
        })
    }

    /// Delay evidence for a reference returned by `find_work_order`.
    pub(crate) fn read_delay(
        &self,
        tx: &Transaction<'_>,
        reference: &str,
    ) -> anyhow::Result<Option<Value>> {
        let Some(row) = self
            .rows(tx)?
            .into_iter()
            .find(|row| row.order.id == reference)
        else {
            return Ok(None);
        };
        Ok(Some(json!({
            "reference": reference,
            "site": self.site,
            "source": "mom-mcp",
            "committed_minute": self.clock,
            "time_base": "run_virtual_minute",
            "evidence": row.delay_evidence(self.clock)
        })))
    }

    fn rows(&self, tx: &Transaction<'_>) -> anyhow::Result<Vec<Row>> {
        let mut created = tx.prepare("SELECT id FROM scenario_created_orders WHERE run=?1")?;
        let mut orders = self.initial_orders.to_vec();
        orders.extend(
            created
                .query_map([self.id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
        let mut lifecycle = BTreeMap::<String, LifeCycle>::new();
        let mut inserted_urgent = BTreeSet::new();
        for event in self.events {
            let id = match event.kind.as_str() {
                "work_order_arrival" => {
                    format!("{}{}", crate::scenario::ARRIVAL_ORDER_PREFIX, event.cursor)
                }
                URGENT => {
                    let Some(id) = event.payload["work_order"].as_str() else {
                        continue;
                    };
                    inserted_urgent.insert(id);
                    id.to_owned()
                }
                _ => continue,
            };
            lifecycle.entry(id).or_default().arrived = Some(event.minute);
        }
        let mut query = tx.prepare(
            "SELECT kind,work_order,minute FROM planning_facts
            WHERE run=?1 AND kind IN ('created','released','cancelled') ORDER BY cursor",
        )?;
        let mut facts = query.query([self.id])?;
        while let Some(fact) = facts.next()? {
            let times = lifecycle.entry(fact.get(1)?).or_default();
            let minute = Some(fact.get::<_, i64>(2)? as u64);
            match fact.get::<_, String>(0)?.as_str() {
                "created" => times.arrived = minute,
                "released" => times.released = times.released.or(minute),
                "cancelled" => times.cancelled = minute,
                _ => {}
            }
        }
        let mut quality = tx.prepare(
            "SELECT subject,minute,detail FROM quality_analysis_facts
            WHERE run=?1 AND kind IN ('terminal_inspection','disposition') ORDER BY cursor",
        )?;
        let mut facts = quality.query([self.id])?;
        while let Some(fact) = facts.next()? {
            let times = lifecycle.entry(fact.get(0)?).or_default();
            let minute = fact.get::<_, i64>(1)? as u64;
            match fact.get::<_, Option<String>>(2)?.as_deref() {
                Some("pass") => times.qualified = Some(minute),
                Some("scrap") => times.unqualified = Some(minute),
                _ => {}
            }
        }
        let operations = mes::operations(tx, self.id, self.setup, &orders, None)?;
        let mut active = BTreeMap::<&str, &Operation>::new();
        for operation in &operations {
            if operation.status != "completed" {
                active.entry(&operation.work_order).or_insert(operation);
            }
        }
        let mut rows = Vec::with_capacity(orders.len());
        for order in mes::planning_orders(tx, self.id, self.setup, &orders)? {
            let id = &order.id;
            let mut times = lifecycle.remove(id).unwrap_or_default();
            times.released = order.released_at.or(times.released);
            times.qualified = order.qualified_at.or(times.qualified);
            times.unqualified = order.unqualified_at.or(times.unqualified);
            if order.inspection.as_deref() != Some("pass") {
                times.qualified = None;
            }
            if order.inspection.as_deref() != Some("scrap") {
                times.unqualified = None;
            }
            let operation = active.get(id.as_str());
            let open = !matches!(order.phase, "cancelled" | "closed")
                && !(order.phase == "complete"
                    && matches!(order.inspection.as_deref(), Some("pass" | "scrap")));
            let can_start = open
                && matches!(order.phase, "planned" | "ready" | "dispatched")
                && operation.is_some_and(|op| op.sequence == 1);
            let material = if can_start {
                crate::inventory::planning_requirements(tx, self.id, id, order.quantity as i64)?
            } else {
                None
            };
            let shortage = material
                .as_ref()
                .and_then(Value::as_array)
                .and_then(|lines| {
                    let gaps = lines
                        .iter()
                        .map(|line| line["shortage"].as_str().map(|n| n != "0"));
                    if gaps.clone().any(|gap| gap == Some(true)) {
                        Some(true)
                    } else {
                        gaps.collect::<Option<Vec<_>>>().map(|_| false)
                    }
                });
            let mut blocking = if open {
                crate::quality::blocking(tx, self.id, id)?
                    .or_else(|| operation.and_then(|op| op.blocking).map(str::to_owned))
            } else {
                None
            };
            if shortage == Some(true)
                && matches!(blocking.as_deref(), None | Some("ORDER_NOT_RELEASED"))
            {
                blocking = Some("MATERIAL_SHORTAGE".into());
            }
            let current_stage = open.then(|| current_stage(self.events, id)).flatten();
            // Template shells may still get speculative stage labels (e.g. waiting_material)
            // while never released; exclude by release/completion evidence, not stage absence.
            let template_shell = self.arrival_template == Some(id.as_str())
                && times.released.is_none()
                && times.qualified.is_none()
                && times.unqualified.is_none()
                && times.cancelled.is_none()
                && order.phase == "planned";
            let cause = match blocking.as_deref() {
                Some("MATERIAL_SHORTAGE" | "MATERIAL_NOT_ISSUED") => Some("material_shortage"),
                Some("RESOURCE_BUSY" | "EQUIPMENT_UNAVAILABLE" | "WORK_CENTER_NOT_AVAILABLE") => {
                    Some("equipment_wait")
                }
                Some(
                    "QUALITY_HOLD"
                    | "QUALITY_SCRAPPED"
                    | "MATERIAL_HELD"
                    | "FIRST_ARTICLE_REQUIRED"
                    | "FIRST_ARTICLE_FAILED",
                ) => Some("quality"),
                _ => match current_stage {
                    Some("waiting_material") => Some("material_shortage"),
                    Some("waiting_equipment") => Some("equipment_wait"),
                    Some("waiting_quality") => Some("quality"),
                    Some("rework") => Some("rework"),
                    Some("processing") => Some("processing"),
                    None if open && order.phase == "running" => Some("processing"),
                    _ => None,
                },
            };
            let start_blocked = can_start
                .then(|| {
                    if matches!(
                        cause,
                        Some("material_shortage" | "equipment_wait" | "quality")
                    ) || blocking.as_deref() == Some("WORK_ORDER_HELD")
                    {
                        Some(true)
                    } else {
                        shortage
                    }
                })
                .flatten();
            let queue_since = match order.phase {
                "planned" if !template_shell => times
                    .arrived
                    .or_else(|| self.initial_orders.contains(id).then_some(0)),
                "ready" if operation.is_some_and(|op| op.sequence == 1) => times.released,
                _ => None,
            };
            rows.push(Row {
                due: self.due_at(id, self.clock),
                urgency_source: if inserted_urgent.contains(id.as_str()) {
                    Some("urgent_inserted")
                } else {
                    self.plan
                        .filter(|plan| plan.urgent_orders.contains(id))
                        .map(|_| "registered_plan")
                },
                operation: operation.map(|op| op.operation),
                work_center: operation.and_then(|op| op.work_center.clone()),
                queue_since,
                order,
                lifecycle: times,
                cause,
                current_stage,
                blocking,
                material,
                readiness_unknown: can_start && shortage.is_none(),
                start_blocked,
                template_shell,
            });
        }
        Ok(rows)
    }

    pub(crate) fn read(
        &self,
        tx: &Transaction<'_>,
        name: &str,
        args: &Map<String, Value>,
    ) -> anyhow::Result<Result<Value, Rejection>> {
        let rows = self.rows(tx)?;
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        if offset > 0
            && (args.get("at_business_cursor").and_then(Value::as_i64) != Some(self.cursor)
                || args.get("at_committed_minute").and_then(Value::as_u64) != Some(self.clock))
        {
            return Ok(Err(reject("INVALID_CURSOR", "offset")));
        }
        let mut result = json!({"ok":true,"run_id":self.id,"site_id":self.site,
            "business_cursor":self.cursor,"committed_minute":self.clock});
        if name == OVERVIEW {
            let from = args
                .get("from_minute")
                .and_then(Value::as_u64)
                .unwrap_or(self.clock.saturating_sub(WEEK));
            if from > self.clock || self.clock - from > WEEK {
                return Ok(Err(reject("INVALID_ARGUMENT", "from_minute")));
            }
            let bucket = args
                .get("bucket_minutes")
                .and_then(Value::as_u64)
                .unwrap_or(480);
            let live: Vec<_> = rows.iter().filter(|row| row.operational()).collect();
            let due = live.iter().filter(|row| row.due_at(self.clock)).count();
            let on_time = live
                .iter()
                .filter(|row| row.due_at(self.clock) && row.outcome(self.clock) == "on_time")
                .count();
            result["delivery"] = json!({"due_orders":due,"on_time_orders":on_time,
                "on_time_rate":(due > 0).then(|| on_time as f64 / due as f64),
                "due_open":live.iter().filter(|row| row.due_at(self.clock) && row.open()).count(),
                "missing_due":live.iter().filter(|row| !row.cancelled() && row.due.is_none()).count(),
                "completion_time_unknown":live.iter().filter(|row| row.due_at(self.clock) && row.outcome(self.clock) == "completion_time_unknown").count()});
            result["backlog"] = json!({
                "overdue_open":live.iter().filter(|row| row.overdue(self.clock)).count(),
                "urgent_open":live.iter().filter(|row| row.urgency_source.is_some() && row.open()).count(),
                "start_blocked":live.iter().filter(|row| row.start_blocked == Some(true)).count(),
                "readiness_unknown":live.iter().filter(|row| row.readiness_unknown).count(),
                "awaiting_release":live.iter().filter(|row| row.order.phase == "planned").count(),
                "awaiting_dispatch":live.iter().filter(|row| row.order.phase == "ready").count(),
                "work_in_process":live.iter().filter(|row| row.in_process()).count()
            });
            result["from_minute"] = json!(from);
            result["bucket_minutes"] = json!(bucket);
            result["buckets"] = json!(self.buckets(&rows, from, bucket));
            return Ok(Ok(result));
        }
        let mut items = if name == CHANGES {
            let id = args["work_order"].as_str().expect("validated work order");
            let Some(row) = rows.iter().find(|row| row.order.id == id) else {
                return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "work_order")));
            };
            let at = args
                .get("at_minute")
                .and_then(Value::as_u64)
                .unwrap_or(self.clock);
            if at > self.clock {
                return Ok(Err(reject("INVALID_ARGUMENT", "at_minute")));
            }
            result["at_minute"] = json!(at);
            result["due_at_minute"] = json!(self.due_at(id, at));
            result["current_due"] = json!(row.due);
            self.changes(tx, id, at)?
        } else {
            let filter = args.get("work_order").and_then(Value::as_str);
            let view = args.get("view").and_then(Value::as_str).unwrap_or("due");
            let mut matching: Vec<_> = rows
                .iter()
                .filter(|row| {
                    row.operational()
                        && filter.is_none_or(|id| row.order.id == id)
                        && match view {
                            "due" => row.due_at(self.clock),
                            "overdue" => row.overdue(self.clock),
                            "urgent" => row.urgency_source.is_some() && row.open(),
                            "start_blocked" => row.start_blocked == Some(true),
                            "backlog" => matches!(row.order.phase, "planned" | "ready"),
                            "work_in_process" => row.in_process(),
                            "missing_due" => !row.cancelled() && row.due.is_none(),
                            _ => true,
                        }
                })
                .collect();
            matching.sort_by_key(|row| {
                (
                    std::cmp::Reverse(row.order.priority),
                    row.due.unwrap_or(u64::MAX),
                    &row.order.id,
                )
            });
            matching
                .into_iter()
                .map(|row| row.view(self.clock))
                .collect()
        };
        if offset > items.len() {
            return Ok(Err(reject("INVALID_CURSOR", "offset")));
        }
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
        result["next_offset"] = json!((offset + limit < items.len()).then_some(offset + limit));
        items = items.into_iter().skip(offset).take(limit).collect();
        result["items"] = json!(items);
        Ok(Ok(result))
    }

    fn changes(&self, tx: &Transaction<'_>, id: &str, at: u64) -> anyhow::Result<Vec<Value>> {
        let mut changes = Vec::new();
        for due in self
            .plan
            .map_or(&[][..], |plan| plan.due_history(id))
            .iter()
            .take_while(|due| due.effective_minute <= at)
        {
            changes.push((
                due.effective_minute,
                0,
                json!({"kind":"due_revision","work_order":id,
                "effective_minute":due.effective_minute,"due_minute":due.due_minute}),
            ));
        }
        if self.interventions {
            changes.extend(
                self.events
                    .iter()
                    .filter(|event| event.minute <= at)
                    .filter_map(|event| {
                        intervention_change(event, id)
                            .map(|change| (event.minute, event.cursor as u64, change))
                    }),
            );
        } else {
            self.legacy_priority_changes(tx, id, at, &mut changes)?;
        }
        changes.sort_by_key(|(minute, cursor, _)| (*minute, *cursor));
        let mut previous_due = Value::Null;
        for (_, _, row) in &mut changes {
            if row["kind"] == "due_revision" || row["kind"] == "urgent_inserted" {
                if row.get("previous_due_minute").is_none() {
                    row["previous_due_minute"] = previous_due;
                }
                previous_due = row["due_minute"].clone();
            }
        }
        Ok(changes.into_iter().map(|(_, _, row)| row).collect())
    }

    fn legacy_priority_changes(
        &self,
        tx: &Transaction<'_>,
        id: &str,
        at: u64,
        changes: &mut Vec<(u64, u64, Value)>,
    ) -> anyhow::Result<()> {
        let mut query = tx.prepare(
            "SELECT cursor,minute,detail,work_order FROM planning_facts f
            WHERE run=?1 AND kind='priority' AND minute<=?3 AND (work_order=?2 OR EXISTS(
                SELECT 1 FROM json_each(f.detail,'$.affected_orders') AS a
                WHERE json_extract(a.value,'$.work_order')=?2)) ORDER BY cursor",
        )?;
        let mut facts = query.query(params![self.id, id, at as i64])?;
        while let Some(fact) = facts.next()? {
            let cursor = fact.get::<_, i64>(0)?;
            let minute = fact.get::<_, i64>(1)? as u64;
            changes.push((minute,cursor as u64,json!({"kind":"priority_change","work_order":fact.get::<_,String>(3)?,
                "effective_minute":minute,"business_cursor":cursor,"impact":serde_json::from_str::<Value>(&fact.get::<_,String>(2)?)?})));
        }
        Ok(())
    }

    fn buckets(&self, rows: &[Row], from: u64, bucket: u64) -> Vec<Value> {
        let initial: BTreeSet<_> = self.initial_orders.iter().map(String::as_str).collect();
        let mut output = Vec::new();
        let mut start = from;
        while start < self.clock {
            let end = self.clock.min(start.saturating_add(bucket));
            let contains = |minute: Option<u64>| {
                minute.is_some_and(|minute| {
                    (minute > start || (start == 0 && minute == 0)) && minute <= end
                })
            };
            let snapshot = self.counts_at(rows, &initial, end);
            output.push(json!({"from_minute":start,"to_minute":end,
                "arrivals":rows.iter().filter(|row| row.operational() && contains(row.lifecycle.arrived)).count(),
                "qualified_completions":rows.iter().filter(|row| row.operational() && contains(row.lifecycle.qualified)).count(),
                "due":rows.iter().filter(|row| row.operational() && !row.cancelled() && contains(row.due)).count(),
                "work_in_process":snapshot.work_in_process,"overdue_open":snapshot.overdue_open,
                "awaiting_release":snapshot.awaiting_release}));
            start = end;
        }
        output
    }

    fn counts_at(&self, rows: &[Row], initial: &BTreeSet<&str>, end: u64) -> Counts {
        let mut work_in_process = Some(0_usize);
        let mut overdue_open = Some(0_usize);
        let mut missing_due = Some(0_usize);
        let mut awaiting_release = Some(0_usize);
        for row in rows {
            if !row.operational() {
                continue;
            }
            if end == self.clock {
                let started = row.in_process();
                work_in_process = work_in_process.map(|n| n + usize::from(started));
                overdue_open = overdue_open.map(|n| n + usize::from(row.overdue(end)));
                missing_due = missing_due
                    .map(|n| n + usize::from(started && row.due.is_none() && !row.cancelled()));
                awaiting_release =
                    awaiting_release.map(|n| n + usize::from(row.order.phase == "planned"));
                continue;
            }
            let arrived = if initial.contains(row.order.id.as_str()) {
                Some(0)
            } else {
                row.lifecycle.arrived
            };
            let closed = row
                .lifecycle
                .qualified
                .or(row.lifecycle.unqualified)
                .or(row.lifecycle.cancelled);
            let known = arrived.is_some()
                && (row.open() || closed.is_some())
                && (row.order.phase == "planned"
                    || row.cancelled()
                    || row.lifecycle.released.is_some());
            let in_scope = arrived.is_some_and(|minute| minute <= end)
                && closed.is_none_or(|minute| minute > end);
            let released = row.lifecycle.released.is_some_and(|minute| minute <= end);
            let started = in_scope && released;
            work_in_process = work_in_process
                .filter(|_| known)
                .map(|n| n + usize::from(started));
            let due = self.due_at(&row.order.id, end);
            overdue_open = overdue_open
                .filter(|_| known)
                .map(|n| n + usize::from(started && due.is_some_and(|due| due < end)));
            missing_due = missing_due
                .filter(|_| known)
                .map(|n| n + usize::from(started && due.is_none()));
            awaiting_release = awaiting_release
                .filter(|_| known)
                .map(|n| n + usize::from(in_scope && !released));
        }
        Counts {
            work_in_process,
            overdue_open,
            missing_due,
            awaiting_release,
        }
    }

    /// Minute series for bound `read_production_trend` (#257 / #323).
    pub(crate) fn production_trend_series(
        &self,
        tx: &Transaction<'_>,
        after: u64,
        end: u64,
    ) -> anyhow::Result<Vec<Value>> {
        let rows = self.rows(tx)?;
        let initial: BTreeSet<_> = self.initial_orders.iter().map(String::as_str).collect();
        let mut wip = Vec::new();
        let mut overdue = Vec::new();
        let mut missing = Vec::new();
        for minute in after + 1..=end {
            let snapshot = self.counts_at(&rows, &initial, minute);
            wip.push(json!([minute, snapshot.work_in_process]));
            overdue.push(json!([minute, snapshot.overdue_open]));
            missing.push(json!([minute, snapshot.missing_due]));
        }
        Ok(vec![
            json!({"key":"wip_order_count","label":"在制工单数","unit":"单","points":wip}),
            json!({"key":"overdue_open_order_count","label":"超期未完工单数","unit":"单","points":overdue}),
            json!({"key":"missing_due_order_count","label":"缺交期在制单数","unit":"单","points":missing}),
        ])
    }
}

struct Counts {
    work_in_process: Option<usize>,
    overdue_open: Option<usize>,
    missing_due: Option<usize>,
    awaiting_release: Option<usize>,
}

fn intervention_change(event: &mom_des::Event, id: &str) -> Option<Value> {
    let kind = match event.kind.as_str() {
        URGENT => "urgent_inserted",
        DUE_CHANGED => "due_revision",
        PRIORITY_CHANGED => "priority_change",
        _ => return None,
    };
    let payload = &event.payload;
    let work_order = payload["work_order"].as_str()?;
    let ranks = payload["affected_work_orders"].as_array();
    if id != work_order && !ranks.is_some_and(|rows| rows.iter().any(|row| row["work_order"] == id))
    {
        return None;
    }
    let mut change = json!({"kind":kind,"work_order":work_order,
        "effective_minute":event.minute,"event_cursor":event.cursor,
        "priority":payload["priority"],"due_minute":payload["due_minute"]});
    if kind == "due_revision" {
        change["previous_due_minute"] = payload["previous_due_minute"].clone();
    }
    if let Some(ranks) = ranks {
        let entry = ranks.iter().find(|row| row["work_order"] == work_order);
        let affected: Vec<_> = ranks
            .iter()
            .filter(|row| row["work_order"] != work_order)
            .map(|row| {
                json!({"work_order":row["work_order"],
                "before_rank":row["previous_rank"],"after_rank":row["new_rank"]})
            })
            .collect();
        change["impact"] = json!({"affected_orders":affected,"priority":payload["priority"],
            "before_rank":entry.map(|row| &row["previous_rank"]),
            "after_rank":entry.map(|row| &row["new_rank"]),
            "work_center":null,"previous_priority":null});
    }
    Some(change)
}
