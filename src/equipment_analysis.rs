use std::collections::{BTreeMap, BTreeSet};

use mom_des::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    production_flow::Topology,
    production_settings::RunSettings,
    scenario::{Rejection, reject},
    simulation::{
        ASSEMBLY_COMPLETED_EVENT, INSPECTION_COMPLETED_EVENT, MACHINING_COMPLETED_EVENT,
        OperationCompletion,
    },
    world_analysis::Plan,
};

pub(crate) const OVERVIEW: &str = "read_equipment_overview";
pub(crate) const INTERVALS: &str = "read_equipment_state_intervals";
pub(crate) const MAX_WINDOW: u64 = 7 * 1440;
const DEFAULT_WINDOW: u64 = 1440;

/// 省略窗口起点时取终点之前最近的一段，长期运行不会因默认从零开始而越过窗口上限。
pub(crate) fn recent_from(to: u64, window: u64) -> u64 {
    to.saturating_sub(window)
}

pub(crate) fn is_read(name: &str) -> bool {
    matches!(name, OVERVIEW | INTERVALS)
}

/// Removes the inputs that only the loss read uses, so the public overview is unchanged.
pub(crate) fn hide_loss_inputs(data: &mut Value) {
    for key in ["items", "groups"] {
        let Some(rows) = data.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        for row in rows {
            if let Some(efficiency) = row.get_mut("efficiency").and_then(Value::as_object_mut) {
                efficiency.remove("standard_time_parts");
            }
            if let Some(states) = row.get_mut("states").and_then(Value::as_object_mut) {
                states.remove("classified_in_plan_minutes");
            }
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Span {
    start: u64,
    end: u64,
}

impl Span {
    fn minutes(self, from: u64, to: u64) -> u64 {
        self.end.min(to).saturating_sub(self.start.max(from))
    }
}

/// A committed tick records which equipment actually consumed an operation minute.
/// Consecutive ticks are stored as one range in the same transaction as the MES state.
#[derive(Deserialize, Serialize)]
pub(crate) struct Activity {
    observed_from: u64,
    running: Vec<Span>,
}

impl Activity {
    pub(crate) fn new(minute: u64) -> Self {
        Self {
            observed_from: minute,
            running: Vec::new(),
        }
    }

    pub(crate) fn overlaps(&self, window: &std::ops::Range<u64>) -> bool {
        self.running
            .iter()
            .any(|span| span.start < window.end && span.end > window.start)
    }

    pub(crate) fn record(&mut self, minute: u64) {
        if let Some(last) = self.running.last_mut()
            && last.end >= minute
        {
            last.end = last.end.max(minute + 1);
        } else {
            self.running.push(Span {
                start: minute,
                end: minute + 1,
            });
        }
    }
}

#[derive(Serialize)]
struct Fault<'a> {
    event_cursor: usize,
    start_minute: u64,
    end_minute: Option<u64>,
    component_id: Option<&'a str>,
    fault_type: Option<&'a str>,
    reason: Option<&'a str>,
}

#[derive(Serialize)]
struct Repair<'a> {
    repair_id: Option<&'a str>,
    event_cursor: usize,
    start_minute: u64,
    end_minute: Option<u64>,
    repair_type: Option<&'a str>,
}

#[derive(Default)]
struct Maintenance<'a> {
    faults: Vec<Fault<'a>>,
    repairs: Vec<Repair<'a>>,
    completed_tasks: BTreeSet<&'a str>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FaultKey<'a> {
    Id(&'a str),
    Component(&'a str),
    Asset,
}

impl<'a> FaultKey<'a> {
    fn for_event(payload: &'a Value) -> Self {
        if let Some(id) = payload["fault_id"].as_str() {
            Self::Id(id)
        } else if let Some(component) = payload["component_id"].as_str() {
            Self::Component(component)
        } else {
            Self::Asset
        }
    }

    fn for_repair(self, open: &BTreeMap<Self, usize>, faults: &[Fault<'_>]) -> Option<Self> {
        if open.contains_key(&self) {
            return Some(self);
        }
        let mut matches = open.iter().filter(|(_, index)| match self {
            Self::Id(_) => false,
            Self::Component(component) => faults[**index].component_id == Some(component),
            Self::Asset => true,
        });
        let (&key, _) = matches.next()?;
        matches.next().is_none().then_some(key)
    }
}

impl<'a> Maintenance<'a> {
    fn from_events(events: impl Iterator<Item = &'a Event>) -> Self {
        let mut result = Self::default();
        let mut faults = BTreeMap::new();
        let mut repairs = BTreeMap::new();
        let mut seen_faults = BTreeSet::new();
        let mut seen_repairs = BTreeSet::new();
        for event in events {
            let p = &event.payload;
            let fault_key = FaultKey::for_event(p);
            let repair_id = p["repair_id"].as_str();
            let repair_type = p["repair_type"]
                .as_str()
                .filter(|t| matches!(*t, "corrective" | "preventive"));
            match event.kind.as_str() {
                "cnc_equipment_stopped" => {
                    if faults.contains_key(&fault_key)
                        || p["fault_id"]
                            .as_str()
                            .is_some_and(|id| !seen_faults.insert(id))
                    {
                        continue;
                    }
                    faults.insert(fault_key, result.faults.len());
                    result.faults.push(Fault {
                        event_cursor: event.cursor,
                        start_minute: event.minute,
                        end_minute: None,
                        component_id: p["component_id"].as_str(),
                        fault_type: p["fault_type"].as_str(),
                        reason: p["reason"].as_str(),
                    });
                }
                "cnc_repair_started" => {
                    if repairs.contains_key(&repair_id)
                        || repair_id.is_some_and(|id| !seen_repairs.insert(id))
                    {
                        continue;
                    }
                    let fault = fault_key
                        .for_repair(&faults, &result.faults)
                        .map(|key| (key, faults[&key]));
                    repairs.insert(repair_id, (result.repairs.len(), fault));
                    result.repairs.push(Repair {
                        repair_id,
                        event_cursor: event.cursor,
                        start_minute: event.minute,
                        end_minute: None,
                        repair_type,
                    });
                }
                "cnc_repair_completed" => {
                    let Some((index, started_fault)) = repairs.remove(&repair_id) else {
                        continue;
                    };
                    let repair = &mut result.repairs[index];
                    repair.end_minute = Some(event.minute);
                    repair.repair_type = repair.repair_type.or(repair_type);
                    if repair.repair_type == Some("preventive") {
                        if let Some(task) = p["task_id"].as_str() {
                            result.completed_tasks.insert(task);
                        }
                    } else {
                        let fault = if fault_key == FaultKey::Asset {
                            started_fault
                                .filter(|(key, index)| faults.get(key) == Some(index))
                                .map(|(key, _)| key)
                        } else {
                            fault_key.for_repair(&faults, &result.faults)
                        };
                        if let Some(index) = fault.and_then(|key| faults.remove(&key)) {
                            result.faults[index].end_minute = Some(event.minute);
                        }
                    }
                }
                _ => {}
            }
        }
        result
    }

    fn fault_spans(&self, until: u64) -> Vec<Span> {
        let mut spans: Vec<Span> = Vec::new();
        for fault in &self.faults {
            let span = Span {
                start: fault.start_minute,
                end: fault.end_minute.unwrap_or(until),
            };
            if span.start >= span.end {
                continue;
            }
            if let Some(last) = spans.last_mut()
                && last.end >= span.start
            {
                last.end = last.end.max(span.end);
            } else {
                spans.push(span);
            }
        }
        spans
    }
}

pub(crate) fn fault_windows(events: &[Event], equipment: &str, clock: u64) -> Vec<(u64, u64)> {
    Maintenance::from_events(
        events
            .iter()
            .filter(|event| event.payload["asset"] == equipment),
    )
    .fault_spans(clock)
    .into_iter()
    .map(|span| (span.start, span.end))
    .collect()
}

const STATES: [&str; 8] = [
    "running",
    "idle",
    "starved",
    "blocked",
    "fault",
    "repair",
    "changeover",
    "planned_stop",
];

#[derive(Clone, Copy, PartialEq)]
struct Status<'a> {
    state: &'a str,
    reason: Option<&'a Value>,
}

fn idle_reason(reason: &Value) -> Option<&str> {
    reason["reason"].as_str()
}

struct Segment<'a> {
    start: u64,
    end: Option<u64>,
    status: Option<Status<'a>>,
}

impl Segment<'_> {
    fn item(&self, device: &str, clock: u64) -> Value {
        match self.status {
            None => json!({"equipment_id":device,"start_minute":self.start,
                "end_minute":self.end.unwrap_or(clock),"gap_reason":"STATE_EVIDENCE_UNAVAILABLE"}),
            Some(status) => {
                let reason = status.reason.and_then(|reason| match status.state {
                    "fault" => reason.as_object().map(|_| json!({
                        "component_id": reason["component_id"].as_str(),
                        "fault_type": reason["fault_type"].as_str(),
                    })),
                    "starved" => reason["material_id"]
                        .as_str()
                        .or_else(|| reason["material"].as_str())
                        .map(|value| json!({"material_id":value})),
                    "changeover" => Some(json!({
                        "from_part":reason["from_part"].as_str(),"to_part":reason["to_part"].as_str(),
                    })),
                    "idle" => idle_reason(reason).map(|value| json!({"idle_reason":value})),
                    _ => None,
                });
                let needed: &[&str] = match status.state {
                    "fault" => &["component_id", "fault_type"],
                    "starved" => &["material_id"],
                    "changeover" => &["from_part", "to_part"],
                    "idle" => &["idle_reason"],
                    _ => &[],
                };
                let missing = needed
                    .iter()
                    .any(|key| reason.as_ref().is_none_or(|r| r[*key].is_null()));
                json!({"equipment_id":device,"state":status.state,"start_minute":self.start,
                    "end_minute":self.end,"ongoing":self.end.is_none(),
                    "reason":reason,"reason_missing":missing})
            }
        }
    }
}

fn segments<'a>(
    activity: Option<&Activity>,
    maintenance: &Maintenance<'_>,
    events: &[&'a Event],
    transitions: &[(u64, &'a Value)],
    clock: u64,
) -> Vec<Segment<'a>> {
    // Explicit status transitions, when available, take precedence over the
    // fallback facts. Absence of evidence is represented as a gap.
    let mut changes = BTreeMap::<u64, Vec<(usize, Option<Status<'a>>)>>::from([(0, Vec::new())]);
    let mut add = |priority, start, end: Option<u64>, status| {
        if start > clock || end.is_some_and(|end| end <= start) {
            return;
        }
        changes
            .entry(start)
            .or_default()
            .push((priority, Some(status)));
        if let Some(end) = end.filter(|end| *end <= clock) {
            changes.entry(end).or_default().push((priority, None));
        }
    };
    if let Some(activity) = activity {
        for span in &activity.running {
            add(
                0,
                span.start,
                Some(span.end),
                Status {
                    state: "running",
                    reason: None,
                },
            );
        }
    }
    for (index, fault) in maintenance.faults.iter().enumerate() {
        let event = events
            .iter()
            .find(|event| event.cursor == fault.event_cursor);
        let reason = event.map(|event| &event.payload).filter(|payload| {
            payload["component_id"].is_string() || payload["fault_type"].is_string()
        });
        add(
            1 + index,
            fault.start_minute,
            fault.end_minute,
            Status {
                state: "fault",
                reason,
            },
        );
    }
    let repair_priority = 1 + maintenance.faults.len();
    let mut repair_spans: Vec<Span> = Vec::new();
    for repair in &maintenance.repairs {
        let end = repair.end_minute.unwrap_or(clock.saturating_add(1));
        if let Some(last) = repair_spans.last_mut()
            && last.end >= repair.start_minute
        {
            last.end = last.end.max(end);
        } else {
            repair_spans.push(Span {
                start: repair.start_minute,
                end,
            });
        }
    }
    for span in repair_spans {
        add(
            repair_priority,
            span.start,
            Some(span.end),
            Status {
                state: "repair",
                reason: None,
            },
        );
    }
    for &(minute, payload) in transitions {
        let state = match payload["state"].as_str() {
            Some("waiting_material") => "starved",
            Some(state) if STATES.contains(&state) => state,
            _ => continue,
        };
        add(
            repair_priority + 1,
            minute,
            None,
            Status {
                state,
                reason: Some(
                    payload
                        .get("reason")
                        .filter(|r| r.is_object())
                        .unwrap_or(payload),
                ),
            },
        );
    }
    let mut active = BTreeMap::new();
    let mut segments: Vec<Segment<'a>> = Vec::new();
    for (start, updates) in changes {
        for (priority, state) in updates {
            if let Some(state) = state {
                active.insert(priority, state);
            } else {
                active.remove(&priority);
            }
        }
        let status = active.last_key_value().map(|(_, status)| *status);
        if let Some(last) = segments.last_mut() {
            if last.status == status {
                continue;
            }
            last.end = Some(start);
        }
        segments.push(Segment {
            start,
            end: None,
            status,
        });
    }
    segments
}

/// One unbroken idle period. The bounds are the real ones, the minutes are those in the window.
#[derive(Serialize)]
struct IdleStretch {
    start: u64,
    /// Null while the device is still idle at the snapshot.
    end: Option<u64>,
    minutes: u64,
    in_plan: u64,
}

/// Idle periods that reach into the window. They are joined over the whole history first, so
/// neither the window edge nor a change inside the idle time shortens a period. Without a
/// planned grid the minutes are still known and only `in_plan` stays zero.
fn idle_stretches(
    segments: &[Segment],
    planned: Option<&[bool]>,
    from: u64,
    to: u64,
    clock: u64,
) -> Vec<IdleStretch> {
    let mut stretches = Vec::<IdleStretch>::new();
    for segment in segments {
        if segment.status.is_none_or(|status| status.state != "idle") {
            continue;
        }
        let start = segment.start.max(from);
        let end = segment.end.unwrap_or(clock).min(to).max(start);
        let minutes = end - start;
        let in_plan = planned.filter(|_| minutes > 0).map_or(0, |grid| {
            grid[(start - from) as usize..(end - from) as usize]
                .iter()
                .filter(|&&yes| yes)
                .count() as u64
        });
        match stretches.last_mut() {
            Some(last) if last.end == Some(segment.start) => {
                last.end = segment.end;
                last.minutes += minutes;
                last.in_plan += in_plan;
            }
            _ => stretches.push(IdleStretch {
                start: segment.start,
                end: segment.end,
                minutes,
                in_plan,
            }),
        }
    }
    stretches.retain(|stretch| stretch.minutes > 0);
    stretches
}

#[derive(Default)]
struct Output {
    completed: u64,
    ideal_seconds: Option<f64>,
    standard_time_parts: Option<BTreeMap<String, (u64, f64)>>,
    inspected: u64,
    passed: u64,
    during_peer_fault: u64,
}

#[derive(Default)]
struct Oee {
    planned: Option<u64>,
    operating: Option<u64>,
    ideal: Option<f64>,
    standard_time_parts: Option<BTreeMap<String, (u64, f64)>>,
    inspected: Option<u64>,
    passed: Option<u64>,
}

fn standard_time_parts_json(parts: &Option<BTreeMap<String, (u64, f64)>>) -> Value {
    match parts {
        Some(parts) => json!(
            parts
                .iter()
                .map(|(route, (quantity, seconds))| json!({
                    "route_version": route,
                    "quantity": quantity,
                    "standard_seconds_per_unit": seconds,
                    "ideal_seconds": *quantity as f64 * seconds,
                }))
                .collect::<Vec<_>>()
        ),
        None => Value::Null,
    }
}

fn merge_standard_time_parts(
    left: &Option<BTreeMap<String, (u64, f64)>>,
    right: &Option<BTreeMap<String, (u64, f64)>>,
) -> Option<BTreeMap<String, (u64, f64)>> {
    let mut merged = left.clone()?;
    for (route, (quantity, seconds)) in right.as_ref()? {
        let entry = merged.entry(route.clone()).or_insert((0, *seconds));
        entry.0 += quantity;
    }
    Some(merged)
}

fn divide(numerator: Option<f64>, denominator: Option<f64>) -> Option<f64> {
    let denominator = denominator.filter(|value| *value > 0.0)?;
    Some(numerator? / denominator)
}

impl Oee {
    fn json(&self) -> Value {
        let availability = divide(
            self.operating.map(|n| n as f64),
            self.planned.map(|n| n as f64),
        );
        let performance = divide(self.ideal, self.operating.map(|n| n as f64 * 60.0));
        let quality = divide(
            self.passed.map(|n| n as f64),
            self.inspected.map(|n| n as f64),
        );
        let oee = availability
            .zip(performance)
            .zip(quality)
            .map(|((a, p), q)| a * p * q);
        json!({"planned_minutes":self.planned,"operating_minutes":self.operating,
            "ideal_production_seconds":self.ideal,"inspected_quantity":self.inspected,
            "first_pass_quantity":self.passed,"availability":availability,
            "performance":performance,"quality":quality,"oee":oee,
            "standard_time_parts":standard_time_parts_json(&self.standard_time_parts)})
    }

    fn add(&mut self, other: &Self) {
        self.planned = self.planned.zip(other.planned).map(|(a, b)| a + b);
        self.operating = self.operating.zip(other.operating).map(|(a, b)| a + b);
        self.ideal = self.ideal.zip(other.ideal).map(|(a, b)| a + b);
        self.standard_time_parts =
            merge_standard_time_parts(&self.standard_time_parts, &other.standard_time_parts);
        self.inspected = self.inspected.zip(other.inspected).map(|(a, b)| a + b);
        self.passed = self.passed.zip(other.passed).map(|(a, b)| a + b);
    }
}

#[derive(Default)]
struct Group {
    oee: Oee,
    count: usize,
    fault_minutes: u64,
    unrecovered: usize,
    completed: u64,
    during_peer_fault: u64,
    backlog_count: Option<usize>,
}

impl Group {
    fn json(&self, line: Option<&str>, center: Option<&str>) -> Value {
        json!({"line_id":line,"work_center_id":center,"equipment_count":self.count,
            "efficiency":self.oee.json(),"fault_minutes":self.fault_minutes,
            "unrecovered_fault_count":self.unrecovered,"preventive_backlog_count":self.backlog_count,
            "completed_quantity":self.completed,"quantity_during_peer_fault":self.during_peer_fault})
    }
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    key: String,
    clock: u64,
    event_cursor: usize,
    offset: usize,
}

#[derive(Default)]
pub(crate) struct Evidence {
    pub activity: BTreeMap<String, Activity>,
    pub released_routes: BTreeMap<String, String>,
}

pub(crate) struct Run<'a> {
    pub id: &'a str,
    pub topology: &'a Topology,
    pub settings: &'a RunSettings,
    pub plan: Option<&'a Plan>,
    pub events: &'a [Event],
    pub clock: u64,
    pub minute_history: bool,
    /// Adds idle stretches and lost minutes by cause for the loss read. Not part of the overview.
    /// The stretches are null when the window is not fully covered by state evidence.
    pub loss_detail: bool,
    pub fault_sources: BTreeSet<&'a str>,
    pub evidence: Evidence,
}

impl Run<'_> {
    pub(crate) fn read(
        &self,
        name: &str,
        args: &serde_json::Map<String, Value>,
    ) -> anyhow::Result<Result<Value, Rejection>> {
        let a = |key: &str| args.get(key).unwrap_or(&Value::Null);
        let requested_from = a("from_minute").as_u64();
        let requested_to = a("to_minute").as_u64();
        let filter = a("equipment_id").as_str();
        let center_filter = a("work_center_id").as_str();
        let line_filter = a("line_id").as_str();
        let key: String = Sha256::digest(serde_json::to_vec(&json!([
            name,
            self.id,
            requested_from,
            requested_to,
            filter,
            center_filter,
            line_filter
        ]))?)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
        let cursor = if let Some(token) = a("cursor").as_str() {
            let Ok(cursor) = serde_json::from_str::<Cursor>(token) else {
                return Ok(Err(reject("INVALID_CURSOR", "cursor")));
            };
            if cursor.key != key
                || cursor.clock > self.clock
                || cursor.event_cursor > self.events.len()
            {
                return Ok(Err(reject("INVALID_CURSOR", "cursor")));
            }
            cursor
        } else {
            Cursor {
                key,
                clock: self.clock,
                event_cursor: self.events.len(),
                offset: 0,
            }
        };
        let clock = cursor.clock;
        let to = requested_to.unwrap_or(clock + 1);
        let from = requested_from.unwrap_or_else(|| recent_from(to, DEFAULT_WINDOW));
        if to > clock + 1 {
            return Ok(Err(reject("INVALID_ARGUMENT", "to_minute")));
        }
        if from >= to || to - from > MAX_WINDOW {
            return Ok(Err(reject("INVALID_ARGUMENT", "from_minute")));
        }

        let devices = self.topology.equipment_list();
        if filter.is_some_and(|id| self.topology.device_center(id).is_none()) {
            return Ok(Err(reject("EQUIPMENT_NOT_FOUND", "equipment_id")));
        }
        if center_filter.is_some_and(|id| !self.topology.contains_work_center(id)) {
            return Ok(Err(reject("WORK_CENTER_NOT_FOUND", "work_center_id")));
        }
        let mut by_device: BTreeMap<&str, Vec<&Event>> = BTreeMap::new();
        let mut transitions: BTreeMap<&str, Vec<(u64, &Value)>> = BTreeMap::new();
        let mut events = Vec::new();
        for event in self
            .events
            .iter()
            .take(cursor.event_cursor)
            .filter(|e| e.minute <= clock)
        {
            events.push(event);
            if event.kind == crate::equipment_facts::STATE_CHANGES {
                for change in event.payload["changes"].as_array().into_iter().flatten() {
                    if let Some(asset) = change["asset"].as_str() {
                        transitions
                            .entry(asset)
                            .or_default()
                            .push((event.minute, change));
                    }
                }
            }
            if let Some(device) = event.payload["asset"]
                .as_str()
                .or_else(|| event.payload["equipment_id"].as_str())
            {
                by_device.entry(device).or_default().push(event);
            }
        }
        let maintenance: BTreeMap<_, _> = by_device
            .iter()
            .map(|(&device, events)| (device, Maintenance::from_events(events.iter().copied())))
            .collect();
        let peer_faults: BTreeMap<_, _> = maintenance
            .iter()
            .map(|(&device, data)| (device, data.fault_spans(clock)))
            .collect();

        let default_maintenance = Maintenance::default();
        let mut items = Vec::new();
        let mut groups = BTreeMap::<(u8, Option<&str>, Option<&str>), Group>::new();
        let mut calendars = BTreeMap::new();
        let output = if name == OVERVIEW {
            self.output(&events, &peer_faults, from, to)?
        } else {
            BTreeMap::new()
        };
        for device in &devices {
            let id = device["equipment_id"]
                .as_str()
                .expect("topology equipment ID");
            let center = device["work_center_id"]
                .as_str()
                .expect("topology work center");
            let line = self.topology.center_line(center);
            if filter.is_some_and(|select| select != id)
                || center_filter.is_some_and(|select| select != center)
                || line_filter.is_some_and(|select| Some(select) != line)
            {
                continue;
            }
            let service = maintenance.get(id).unwrap_or(&default_maintenance);
            let activity = self
                .evidence
                .activity
                .get(id)
                .filter(|_| self.minute_history);
            let segments = segments(
                activity,
                service,
                by_device.get(id).map_or(&[], Vec::as_slice),
                transitions.get(id).map_or(&[], Vec::as_slice),
                clock,
            );
            if name == INTERVALS {
                items.extend(
                    segments
                        .iter()
                        .filter(|s| from < to && s.start < to && s.end.unwrap_or(clock) > from)
                        .map(|s| s.item(id, clock)),
                );
                continue;
            }
            if !calendars.contains_key(center) {
                let staffed = (from..to)
                    .map(|minute| self.settings.staffed_minute(center, minute))
                    .collect::<anyhow::Result<Option<Vec<_>>>>()?;
                calendars.insert(center, staffed);
            }
            let stops = self.plan.and_then(|p| p.stops(id));
            let mut planned_grid = calendars[center].clone();
            if let (Some(windows), Some(grid)) = (stops, &mut planned_grid) {
                for window in windows {
                    let start = window.start_minute.max(from);
                    let end = window.end_minute.min(to);
                    if start < end {
                        grid[(start - from) as usize..(end - from) as usize].fill(false);
                    }
                }
            }
            let planned = planned_grid
                .as_ref()
                .map(|grid| grid.iter().filter(|&&yes| yes).count() as u64);
            let planned_fault_minutes = stops.map(|windows| {
                peer_faults
                    .get(id)
                    .into_iter()
                    .flatten()
                    .flat_map(|span| {
                        windows.iter().map(|window| {
                            span.minutes(from.max(window.start_minute), to.min(window.end_minute))
                        })
                    })
                    .sum::<u64>()
            });
            let out = output.get(id);
            let mut state_minutes: BTreeMap<_, _> =
                STATES.iter().map(|&state| (state, 0)).collect();
            let mut unknown = 0;
            let mut operating_in_plan = 0;
            let mut classified_in_plan = 0;
            let mut lost_in_plan = BTreeMap::<(&str, Option<&str>), u64>::new();
            for segment in &segments {
                let start = segment.start.max(from);
                let end = segment.end.unwrap_or(clock).min(to);
                if start >= end {
                    continue;
                }
                let minutes = end - start;
                if let Some(status) = segment.status {
                    *state_minutes.get_mut(status.state).expect("known state") += minutes;
                    let in_plan = |grid: &Vec<bool>| {
                        grid[(start - from) as usize..(end - from) as usize]
                            .iter()
                            .filter(|&&yes| yes)
                            .count() as u64
                    };
                    if let Some(grid) = &planned_grid {
                        // Planned stops are not a loss and running time is not lost.
                        if self.loss_detail && !matches!(status.state, "running" | "planned_stop") {
                            let cause = status
                                .reason
                                .filter(|_| status.state == "idle")
                                .and_then(idle_reason);
                            *lost_in_plan.entry((status.state, cause)).or_default() +=
                                in_plan(grid);
                        }
                        match status.state {
                            "running" => operating_in_plan += in_plan(grid),
                            "fault" | "repair" | "changeover" => {
                                classified_in_plan += in_plan(grid);
                            }
                            _ => {}
                        }
                    }
                } else {
                    unknown += minutes;
                }
            }
            let operating = (from < to
                && (unknown == 0
                    || activity.is_some_and(|a| a.observed_from == 1 || from >= a.observed_from)))
            .then_some(state_minutes["running"]);
            let oee = Oee {
                planned,
                operating: operating.zip(planned).map(|_| operating_in_plan),
                ideal: out.and_then(|out| out.ideal_seconds),
                standard_time_parts: out.and_then(|out| out.standard_time_parts.clone()),
                inspected: out.map(|out| out.inspected),
                passed: out.map(|out| out.passed),
            };
            let fault_minutes = peer_faults
                .get(id)
                .into_iter()
                .flatten()
                .map(|s| s.minutes(from, to))
                .sum::<u64>();
            let starts = service
                .faults
                .iter()
                .filter(|fault| (from..to).contains(&fault.start_minute))
                .count();
            let recovered: Vec<_> = service
                .faults
                .iter()
                .filter_map(|fault| {
                    let end = fault.end_minute?;
                    (from < end && end <= to).then_some(end - fault.start_minute)
                })
                .collect();
            let open_faults: Vec<_> = service.faults.iter().filter(|fault| {
                from < to && fault.start_minute < to && fault.end_minute.is_none_or(|end| end > to)
            }).map(|fault| json!({"event_cursor":fault.event_cursor,"start_minute":fault.start_minute,
                "component_id":fault.component_id,"fault_type":fault.fault_type,"reason":fault.reason})).collect();
            let faults: Vec<_> = service.faults.iter().filter(|fault| {
                from < to && fault.start_minute < to && fault.end_minute.is_none_or(|end| end > from)
            }).map(|fault| json!({"event_cursor":fault.event_cursor,"start_minute":fault.start_minute,
                "end_minute":fault.end_minute.filter(|&end| end <= to),
                "component_id":fault.component_id,"fault_type":fault.fault_type,"reason":fault.reason})).collect();
            let mut repair_types =
                BTreeMap::from([("corrective", 0), ("preventive", 0), ("unknown", 0)]);
            for repair in service
                .repairs
                .iter()
                .filter(|r| (from..to).contains(&r.start_minute))
            {
                *repair_types
                    .get_mut(repair.repair_type.unwrap_or("unknown"))
                    .unwrap() += 1;
            }
            let in_progress: Vec<_> = service
                .repairs
                .iter()
                .filter(|repair| {
                    from < to
                        && repair.start_minute < to
                        && repair.end_minute.is_none_or(|end| end > to)
                })
                .map(|r| {
                    json!({"repair_id":r.repair_id,"event_cursor":r.event_cursor,
                "start_minute":r.start_minute,"repair_type":r.repair_type})
                })
                .collect();
            let backlog = self.plan.and_then(|p| p.preventive_tasks(id)).map(|tasks| {
                // Age and completion follow the last included committed minute. Default
                // half-open windows use to=clock+1, so as_of stays at clock.
                let as_of = to.min(clock);
                let completed = Maintenance::from_events(
                    by_device
                        .get(id)
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|event| event.minute <= as_of),
                )
                .completed_tasks;
                tasks
                    .iter()
                    .filter(|task| {
                        task.due_minute <= as_of && !completed.contains(task.task_id.as_str())
                    })
                    .map(|task| {
                        json!({"task_id":task.task_id,"due_minute":task.due_minute,
                        "overdue_minutes":as_of-task.due_minute})
                    })
                    .collect::<Vec<_>>()
            });
            let observed = to - from - unknown;
            let state_share = state_minutes
                .iter()
                .map(|(&state, &minutes)| {
                    (state, divide(Some(minutes as f64), Some(observed as f64)))
                })
                .collect::<BTreeMap<_, _>>();
            let completed = out.map_or(0, |out| out.completed);
            let during_peer_fault = out.map_or(0, |out| out.during_peer_fault);
            let fault_history_available =
                self.fault_sources.contains(id) || !service.faults.is_empty();
            let mtbf = divide(operating.map(|n| n as f64), Some(starts as f64));
            // State at the snapshot, whatever the window. Null when the last stretch has no evidence.
            let current_state = segments
                .last()
                .filter(|segment| segment.end.is_none())
                .and_then(|segment| segment.status)
                .map(|status| status.state);
            items.push(json!({"equipment_id":id,"equipment_type":device["equipment_type"],
                "current_state":current_state,
                "line_id":line,"work_center_id":center,"efficiency":oee.json(),
                "reliability":{"fault_history_available":fault_history_available,"fault_minutes":fault_minutes,
                    "fault_starts":starts,"recovered_count":recovered.len(),"unrecovered":open_faults,"faults":faults,
                    "mttr_minutes":divide(Some(recovered.iter().map(|&n| n as f64).sum()), Some(recovered.len() as f64)),
                    "mtbf_minutes":mtbf,"operating_minutes":operating,"planned_fault_overlap_minutes":planned_fault_minutes},
                "states":{"minutes":state_minutes,"share_of_observed_minutes":state_share,"unobserved_minutes":unknown,
                    "classified_in_plan_minutes":planned.map(|_| classified_in_plan)},
                "maintenance":{"repair_starts_by_type":repair_types,"in_progress":in_progress,"preventive_backlog":backlog},
                "output":{"completed_quantity":completed,"quantity_during_peer_fault":during_peer_fault}}));
            if self.loss_detail {
                let states = &mut items.last_mut().expect("device just added")["states"];
                states["idle_stretches"] = json!(operating.map(|_| idle_stretches(
                    &segments,
                    planned_grid.as_deref(),
                    from,
                    to,
                    clock
                )));
                states["lost_in_plan"] = lost_in_plan
                    .iter()
                    .filter(|(_, minutes)| **minutes > 0)
                    .map(|((state, cause), minutes)| {
                        json!({"state":state,"idle_reason":cause,
                            "reason_missing":*state == "idle" && cause.is_none(),
                            "minutes":minutes})
                    })
                    .collect();
            }
            let pools = [(0, None, None), (2, line, Some(center))];
            for key in pools
                .into_iter()
                .chain(line.map(|line| (1, Some(line), None)))
            {
                let g = groups.entry(key).or_default();
                if g.count == 0 {
                    g.oee = Oee {
                        planned: Some(0),
                        operating: Some(0),
                        ideal: Some(0.0),
                        standard_time_parts: Some(BTreeMap::new()),
                        inspected: Some(0),
                        passed: Some(0),
                    };
                    g.backlog_count = Some(0);
                }
                g.count += 1;
                g.oee.add(&oee);
                g.fault_minutes += fault_minutes;
                g.unrecovered += open_faults.len();
                g.completed += completed;
                g.during_peer_fault += during_peer_fault;
                g.backlog_count = g
                    .backlog_count
                    .zip(backlog.as_ref())
                    .map(|(count, tasks)| count + tasks.len());
            }
        }
        if cursor.offset > items.len() {
            return Ok(Err(reject("INVALID_CURSOR", "cursor")));
        }
        let limit = a("limit").as_u64().unwrap_or(25) as usize;
        let end = (cursor.offset + limit).min(items.len());
        let next = (end < items.len())
            .then(|| {
                serde_json::to_string(&Cursor {
                    offset: end,
                    ..cursor
                })
            })
            .transpose()?;
        let mut response = json!({"ok":true,"run_id":self.id,"committed_minute":clock,
            "event_cursor":cursor.event_cursor,"from_minute":from,"to_minute":to,
            "next_cursor":next,"items":items[cursor.offset..end]});
        if name == OVERVIEW {
            response["site_id"] = json!(self.settings.site());
            response["groups"] = json!(
                groups
                    .into_iter()
                    .map(|((_, line, center), g)| g.json(line, center))
                    .collect::<Vec<_>>()
            );
        }
        Ok(Ok(response))
    }

    fn output<'a>(
        &self,
        events: &[&'a Event],
        faults: &BTreeMap<&str, Vec<Span>>,
        from: u64,
        to: u64,
    ) -> anyhow::Result<BTreeMap<String, Output>> {
        let mut result = BTreeMap::<String, Output>::new();
        let mut producers = BTreeMap::<String, BTreeSet<String>>::new();
        let devices: BTreeMap<_, _> = self
            .topology
            .equipment_list()
            .into_iter()
            .filter_map(|row| {
                Some((
                    row["equipment_id"].as_str()?.to_owned(),
                    row["equipment_type"].as_str()?.to_owned(),
                ))
            })
            .collect();
        let mut seen = BTreeSet::new();
        for event in events.iter().filter(|e| e.minute < to) {
            let operation = match event.kind.as_str() {
                MACHINING_COMPLETED_EVENT => "machining",
                ASSEMBLY_COMPLETED_EVENT => "assembly",
                INSPECTION_COMPLETED_EVENT => "inspection",
                _ => continue,
            };
            let completions: Vec<OperationCompletion> =
                serde_json::from_value(event.payload["completions"].clone())?;
            for completion in completions {
                if !seen.insert((
                    operation,
                    completion.work_order.clone(),
                    completion.device.clone(),
                )) {
                    continue;
                }
                if operation != "inspection" {
                    producers
                        .entry(completion.work_order.clone())
                        .or_default()
                        .insert(completion.device.clone());
                }
                if event.minute < from {
                    continue;
                }
                let out = result
                    .entry(completion.device.clone())
                    .or_insert_with(|| Output {
                        ideal_seconds: Some(0.0),
                        standard_time_parts: Some(BTreeMap::new()),
                        ..Output::default()
                    });
                let quantity = completion.quantity as u64;
                out.completed += quantity;
                if quantity > 0 {
                    let route = self.evidence.released_routes.get(&completion.work_order);
                    let ideal = self
                        .plan
                        .zip(devices.get(&completion.device))
                        .zip(route)
                        .and_then(|((plan, class), route)| {
                            plan.ideal_seconds(class, operation, route)
                        });
                    match (
                        out.ideal_seconds,
                        out.standard_time_parts.as_mut(),
                        route,
                        ideal,
                    ) {
                        (Some(sum), Some(parts), Some(route), Some(seconds)) => {
                            out.ideal_seconds = Some(sum + seconds * quantity as f64);
                            let entry = parts.entry(route.clone()).or_insert((0, seconds));
                            entry.0 += quantity;
                        }
                        _ => {
                            out.ideal_seconds = None;
                            out.standard_time_parts = None;
                        }
                    }
                }
                if faults.iter().any(|(&peer, spans)| {
                    peer != completion.device
                        && self.topology.device_center(peer)
                            == Some(completion.work_center.as_str())
                        && spans
                            .iter()
                            .any(|s| (s.start..s.end).contains(&event.minute))
                }) {
                    out.during_peer_fault += quantity;
                }
                if let Some(outcome @ ("pass" | "fail")) = completion.result.as_deref() {
                    out.inspected += quantity;
                    out.passed += u64::from(outcome == "pass") * quantity;
                    for producer in producers
                        .get(&completion.work_order)
                        .into_iter()
                        .flatten()
                        .filter(|id| **id != completion.device)
                    {
                        let out = result.entry(producer.clone()).or_default();
                        out.inspected += quantity;
                        out.passed += u64::from(outcome == "pass") * quantity;
                    }
                }
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_window_start_stays_inside_the_limit_on_long_runs() {
        assert_eq!(recent_from(481, DEFAULT_WINDOW), 0);
        assert_eq!(recent_from(10_081, DEFAULT_WINDOW), 8_641);
        assert_eq!(10_081 - recent_from(10_081, MAX_WINDOW), MAX_WINDOW);
    }

    #[test]
    fn overlapping_faults_and_repeat_repairs_are_counted_once() {
        let event = |cursor, minute, kind: &str, payload| Event {
            cursor,
            minute,
            kind: kind.into(),
            payload,
        };
        let events = [
            event(
                1,
                2,
                "cnc_equipment_stopped",
                json!({"fault_id":"f-1","component_id":"spindle"}),
            ),
            event(2, 3, "cnc_equipment_stopped", json!({"fault_id":"f-2"})),
            event(
                3,
                4,
                "cnc_repair_started",
                json!({"repair_id":"r-1","component_id":"spindle","repair_type":"corrective"}),
            ),
            event(
                4,
                5,
                "cnc_repair_completed",
                json!({"repair_id":"r-1","fault_id":"f-1"}),
            ),
            event(
                5,
                6,
                "cnc_repair_started",
                json!({"repair_id":"r-1","fault_id":"f-1"}),
            ),
            event(
                6,
                7,
                "cnc_repair_completed",
                json!({"repair_id":"r-1","fault_id":"f-1"}),
            ),
            event(
                7,
                7,
                "cnc_repair_started",
                json!({"repair_id":"r-2","repair_type":"preventive"}),
            ),
            event(
                8,
                8,
                "cnc_repair_completed",
                json!({"repair_id":"r-2","task_id":"PM-1"}),
            ),
        ];
        let maintenance = Maintenance::from_events(events.iter());
        assert_eq!(maintenance.repairs.len(), 2);
        assert_eq!(maintenance.faults[0].end_minute, Some(5));
        assert_eq!(maintenance.faults[1].end_minute, None);
        assert_eq!(maintenance.completed_tasks, BTreeSet::from(["PM-1"]));
        let spans = maintenance.fault_spans(9);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].minutes(4, 8), 4);
    }

    #[test]
    fn idle_time_carries_its_reason_or_says_it_is_missing() {
        let changes = [
            (0, json!({"state":"idle"})),
            (3, json!({"state":"idle","reason":"no_dispatchable_order"})),
            (5, json!({"state":"idle","reason":"dispatched_not_started"})),
        ];
        let transitions: Vec<_> = changes
            .iter()
            .map(|(minute, change)| (*minute, change))
            .collect();
        let rows: Vec<_> = segments(None, &Maintenance::default(), &[], &transitions, 6)
            .iter()
            .map(|segment| segment.item("MILL", 6))
            .collect();
        let seen: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row["reason"]["idle_reason"].as_str(),
                    row["reason_missing"].as_bool(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (None, Some(true)),
                (Some("no_dispatchable_order"), Some(false)),
                (Some("dispatched_not_started"), Some(false)),
            ]
        );
    }

    #[test]
    fn idle_stretches_keep_their_length_and_need_no_calendar() {
        // Idle from 11 to 13, then still idle from 20.
        let changes = [
            (0, json!({"state":"running"})),
            (11, json!({"state":"idle"})),
            (13, json!({"state":"running"})),
            (20, json!({"state":"idle"})),
        ];
        let transitions: Vec<_> = changes
            .iter()
            .map(|(minute, change)| (*minute, change))
            .collect();
        let segments = segments(None, &Maintenance::default(), &[], &transitions, 30);
        let read = |planned: Option<&[bool]>, from, to| {
            idle_stretches(&segments, planned, from, to, 30)
                .iter()
                .map(|row| (row.start, row.end, row.minutes, row.in_plan))
                .collect::<Vec<_>>()
        };
        assert_eq!(read(None, 10, 14), [(11, Some(13), 2, 0)]);
        assert_eq!(
            read(Some(&[true, true, false, true]), 10, 14),
            [(11, Some(13), 2, 1)]
        );
        // Cut on either side, a stretch keeps its real bounds.
        assert_eq!(read(None, 12, 14), [(11, Some(13), 1, 0)]);
        assert_eq!(read(None, 10, 12), [(11, Some(13), 1, 0)]);
        assert_eq!(read(None, 25, 30), [(20, None, 5, 0)]);
        assert!(read(None, 14, 20).is_empty());
    }

    #[test]
    fn a_new_idle_reason_never_turns_a_long_stop_into_a_micro_stop() {
        // Idle from 0 to 10 with a new reason at 8, running, then idle again from 20 with a
        // new reason at 23 and still idle at 30.
        let changes = [
            (0, json!({"state":"idle","reason":"no_dispatchable_order"})),
            (8, json!({"state":"idle","reason":"dispatched_not_started"})),
            (10, json!({"state":"running"})),
            (20, json!({"state":"idle","reason":"no_dispatchable_order"})),
            (23, json!({"state":"idle"})),
        ];
        let transitions: Vec<_> = changes
            .iter()
            .map(|(minute, change)| (*minute, change))
            .collect();
        let segments = segments(None, &Maintenance::default(), &[], &transitions, 30);
        for (from, to, start, end) in [
            (0, 10, 0, Some(10)),
            // The window edge falls on the change of reason, on either side of it.
            (8, 10, 0, Some(10)),
            (5, 8, 0, Some(10)),
            // Still idle, so its length is not known yet.
            (20, 23, 20, None),
            (23, 30, 20, None),
        ] {
            let grid = vec![true; (to - from) as usize];
            let rows = idle_stretches(&segments, Some(&grid), from, to, 30);
            assert_eq!(rows.len(), 1);
            assert_eq!((rows[0].start, rows[0].end), (start, end));
            assert_eq!((rows[0].minutes, rows[0].in_plan), (to - from, to - from));
            let item = json!({
                "efficiency":{"planned_minutes":to - from,"operating_minutes":0},
                "states":{"idle_stretches":rows}
            });
            let losses =
                crate::equipment_losses::compose_device(&item, from, to, Some(5), None)["losses"]
                    .clone();
            assert_eq!(losses["micro_stop"]["minutes"], 0, "[{from},{to})");
            assert_eq!(losses["micro_stop"]["starts"], 0);
            assert_eq!(losses["unallocated_minutes"], to - from);
        }
    }

    #[test]
    fn equipment_state_uses_last_transition_at_each_minute() {
        let changes = [
            (2, json!({"state":"running"})),
            (4, json!({"state":"idle"})),
            (
                4,
                json!({"state":"waiting_material","material":"PART-1","internal":"private"}),
            ),
        ];
        let transitions: Vec<_> = changes
            .iter()
            .map(|(minute, change)| (*minute, change))
            .collect();
        let segments = segments(None, &Maintenance::default(), &[], &transitions, 6);
        assert_eq!(segments.len(), 3);
        assert_eq!(
            segments[0].item("MILL", 6)["gap_reason"],
            "STATE_EVIDENCE_UNAVAILABLE"
        );
        assert_eq!(segments[1].item("MILL", 6)["end_minute"], 4);
        assert_eq!(
            segments[2].item("MILL", 6),
            json!({
                "equipment_id":"MILL","state":"starved","start_minute":4,"end_minute":null,
                "ongoing":true,"reason":{"material_id":"PART-1"},"reason_missing":false
            })
        );
    }
}
