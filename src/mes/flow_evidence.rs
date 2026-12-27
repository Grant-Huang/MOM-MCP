//! Private, minute-resolution manufacturing ledger. Included in mes_runs so that
//! snapshot restore, offline checkpoints and minute rollback keep the same WIP.
use super::*;
use crate::equipment_facts::{Activity, Config as Equipment, Monitor};
use crate::world_analysis::Plan;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    version: u32,
    promise_lead_minutes: u64,
    #[serde(default)]
    losses: BTreeMap<String, Vec<Window>>,
    #[serde(default)]
    fulfillment: Option<Fulfillment>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Fulfillment {
    dispatch_minutes: u64,
    transit_minutes: u64,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Loss {
    ShortStop,
    SpeedLoss,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Window {
    from_minute: u64,
    to_minute: u64,
    kind: Loss,
}

impl Config {
    pub(crate) fn validate(&self, equipment: &Equipment) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.version == 1
                && self.promise_lead_minutes > 0
                && self
                    .fulfillment
                    .as_ref()
                    .is_none_or(|f| f.dispatch_minutes > 0 && f.transit_minutes > 0),
            "flow_evidence requires version 1 and positive lead times"
        );
        for (device, windows) in &self.losses {
            anyhow::ensure!(
                equipment.devices.contains_key(device)
                    && windows.iter().all(|w| w.from_minute < w.to_minute)
                    && windows
                        .windows(2)
                        .all(|p| p[0].to_minute <= p[1].from_minute),
                "unknown equipment or overlapping loss windows: {device}"
            );
        }
        Ok(())
    }

    pub(super) fn loss(&self, device: &str, minute: u64) -> Option<Loss> {
        self.losses
            .get(device)?
            .iter()
            .find(|w| (w.from_minute..w.to_minute).contains(&minute))
            .map(|w| w.kind)
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Ledger {
    orders: BTreeMap<String, Trace>,
    devices: BTreeMap<String, Vec<Segment>>,
}

#[derive(Default, Deserialize, Serialize)]
struct Trace {
    promised_quantity: usize,
    revisions: Vec<Revision>,
    segments: Vec<Segment>,
    completed: Option<Output>,
    first_pass: Option<bool>,
    qualified: Option<Output>,
    scrapped: Option<Output>,
    shipped: Option<Output>,
    received: Option<Output>,
}

#[derive(Deserialize, Serialize)]
struct Output {
    minute: u64,
    quantity: usize,
}

#[derive(Deserialize, Serialize)]
struct Revision {
    effective_minute: u64,
    due_minute: Option<u64>,
    priority: u64,
    cancelled: bool,
}

#[derive(Deserialize, Serialize)]
struct Segment {
    from_minute: u64,
    to_minute: Option<u64>,
    detail: Value,
}

// Open intervals end at the reader's committed watermark, never at a forecast
// repair/production time. Two commands in one minute consume no process time.
fn transition(rows: &mut Vec<Segment>, minute: u64, next: Option<Value>) {
    if let Some(last) = rows.last_mut().filter(|r| r.to_minute.is_none()) {
        if Some(&last.detail) == next.as_ref() {
            return;
        }
        if last.from_minute == minute {
            rows.pop();
        } else {
            last.to_minute = Some(minute);
        }
    }
    if let Some(detail) = next {
        rows.push(Segment {
            from_minute: minute,
            to_minute: None,
            detail,
        });
    }
}

impl Trace {
    fn revise(&mut self, order: &Order, now: u64, due: Option<u64>) {
        let cancelled = order.phase == Phase::Cancelled;
        if self.revisions.last().is_none_or(|r| {
            r.due_minute != due || r.priority != order.priority || r.cancelled != cancelled
        }) {
            self.revisions.push(Revision {
                effective_minute: now,
                due_minute: due,
                priority: order.priority,
                cancelled,
            });
        }
    }

    fn output(&mut self, state: &State, order: &Order, id: &str, minute: u64, config: &Config) {
        // Assembly output awaiting final inspection is never a qualified delivery.
        if self.completed.is_none() && order.step == 2 {
            let quantity = reported_quantity(&state.reports, id, 1);
            if quantity > 0 {
                self.completed = Some(Output { minute, quantity });
            }
        }
        let Some(completed) = &self.completed else {
            return;
        };
        let quantity = completed.quantity;
        if state.automatic_rework.contains_key(id) || order.inspection.as_deref() == Some("fail") {
            self.first_pass = Some(false);
        }
        match order.inspection.as_deref() {
            Some("pass") => {
                self.first_pass.get_or_insert(true);
                self.qualified.get_or_insert(Output { minute, quantity });
            }
            Some("scrap") => {
                self.first_pass.get_or_insert(false);
                self.scrapped.get_or_insert(Output { minute, quantity });
            }
            _ => {}
        }
        let (Some(policy), Some(good)) = (&config.fulfillment, &self.qualified) else {
            return;
        };
        if minute - good.minute >= policy.dispatch_minutes {
            let dispatch = self.shipped.get_or_insert(Output { minute, quantity });
            if minute - dispatch.minute >= policy.transit_minutes {
                self.received.get_or_insert(Output { minute, quantity });
            }
        }
    }
}

fn machine_state(config: &Config, monitor: &Monitor, asset: &str, now: u64) -> Value {
    let Some((activity, calendar)) = monitor.committed_activity(asset) else {
        return json!({"state":"unknown"});
    };
    // Machine segments split on their detail. Only the state separates idle time here.
    let mut value = match activity {
        Activity::Idle { .. } => json!({"state":"idle"}),
        activity => json!(activity),
    };
    if matches!(activity, Activity::Running)
        && let Some(loss) = config.loss(asset, now)
    {
        value["state"] = json!(loss);
    }
    // Calendar flags can overlap a fault or a repair. Only "state" owns time.
    value["planned_stop"] = json!(calendar.planned_stop);
    value["off_shift"] = json!(calendar.off_shift);
    value
}

pub(crate) fn project(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    plan: Option<&Plan>,
    simulation: &crate::simulation::Simulation,
) -> anyhow::Result<()> {
    let Some(config) = &setup.flow_evidence else {
        return Ok(());
    };
    let now = simulation.timeline.clock;
    let mut state = load(tx, run, setup, orders)?;
    let mut ledger = state.flow_evidence.take().unwrap_or_default();
    // The monitor records the opening frame before the first advance.
    // Include that actual interval, even when the first plan starts at minute 1.
    if now == 1 && ledger.devices.is_empty() {
        let mut opening = BTreeMap::<&str, crate::equipment_facts::Calendar>::new();
        for event in simulation
            .timeline
            .events
            .iter()
            .take_while(|event| event.minute == 0)
        {
            if event.kind == crate::equipment_facts::CALENDAR_BOUNDARIES {
                for entry in event.payload["boundaries"].as_array().into_iter().flatten() {
                    let Some(asset) = entry["asset"].as_str() else {
                        continue;
                    };
                    let flags = opening.entry(asset).or_default();
                    match entry["source"].as_str() {
                        Some("planned_stop") => flags.planned_stop = entry["entering"] == true,
                        Some("off_shift") => flags.off_shift = entry["entering"] == true,
                        _ => {}
                    }
                }
            } else if event.kind == crate::equipment_facts::STATE_CHANGES {
                for change in event.payload["changes"].as_array().into_iter().flatten() {
                    let Some(asset) = change["asset"].as_str() else {
                        continue;
                    };
                    let mut detail = change.clone();
                    detail.as_object_mut().unwrap().remove("asset");
                    let flags = opening.entry(asset).or_default();
                    detail["planned_stop"] = json!(flags.planned_stop);
                    detail["off_shift"] = json!(flags.off_shift);
                    transition(
                        ledger.devices.entry(asset.into()).or_default(),
                        0,
                        Some(detail),
                    );
                }
            }
        }
    }
    if let Some(monitor) = &simulation.equipment {
        for asset in monitor.config.devices.keys() {
            let next = machine_state(config, monitor, asset, now);
            transition(
                ledger.devices.entry(asset.clone()).or_default(),
                now,
                Some(next),
            );
        }
    }
    let held: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM scenario_holds WHERE run=?1 AND batch=?2)",
        params![run, LOT],
        |row| row.get(0),
    )?;
    for (id, order) in &state.orders {
        // Static template orders are not additional customer demand.
        if arrival_sequence(id).is_none() {
            continue;
        }
        let trace = ledger.orders.entry(id.clone()).or_insert_with(|| Trace {
            promised_quantity: setup.order_quantity(id),
            ..Trace::default()
        });
        let frozen = plan.and_then(|p| p.due_revision_at(id, now));
        let event = simulation
            .timeline
            .events
            .iter()
            .rev()
            .take_while(|e| e.minute == now)
            .find(|e| {
                matches!(
                    e.kind.as_str(),
                    crate::planning_facts::URGENT | crate::planning_facts::DUE_CHANGED
                ) && e.payload["work_order"].as_str() == Some(id)
                    && frozen.is_none_or(|(m, _)| e.minute >= m)
            });
        let due = if let Some(event) = event {
            event.payload["due_minute"].as_u64()
        } else if let Some((effective, due)) = frozen
            && trace
                .revisions
                .last()
                .is_none_or(|r| r.effective_minute < effective)
        {
            due
        } else {
            trace.revisions.last().map_or_else(
                || now.checked_add(config.promise_lead_minutes),
                |r| r.due_minute,
            )
        };
        trace.revise(order, now, due);
        trace.output(&state, order, id, now, config);
        if matches!(
            order.phase,
            Phase::Complete | Phase::Closed | Phase::Cancelled
        ) {
            transition(&mut trace.segments, now, None);
            continue;
        }
        let asset = order.assigned_devices.get(&order.step);
        let center = operation_center(order, order.step).or_else(|| {
            setup
                .work_centers
                .as_ref()?
                .get(order.step)
                .map(String::as_str)
        });
        let machine = asset
            .and_then(|name| ledger.devices.get(name)?.last())
            .map(|s| &s.detail);
        let status = if held
            || order.hold_reason.is_some()
            || order.phase == Phase::Paused
            || crate::quality::blocking(tx, run, id)?.is_some()
        {
            "blocked"
        } else if order.phase == Phase::Planned
            && available_stock(&state, setup, id) < trace.promised_quantity
        {
            "waiting_material"
        } else if matches!(order.phase, Phase::Planned | Phase::Ready) {
            "queued"
        } else if state.automatic_rework.contains_key(id) {
            "rework"
        } else if order.step == 2 {
            "inspection"
        } else if let Some(machine) = machine {
            machine["state"].as_str().unwrap_or("unknown")
        } else if order.phase == Phase::Running {
            "running"
        } else {
            "unknown"
        };
        transition(
            &mut trace.segments,
            now,
            Some(json!({
                "state":status,"operation":ROUTE[order.step],"work_center":center,
                "device":asset,"route_version":order.route_version,"reason":order.hold_reason,
            })),
        );
    }
    state.flow_evidence = Some(ledger);
    store(tx, run, &state)
}
