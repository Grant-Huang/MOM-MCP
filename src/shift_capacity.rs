//! Compose a production shift snapshot from approved plans and committed events.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, FixedOffset, NaiveDate};
use mom_des::Event;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{production_flow::Topology, production_settings::RunSettings, world_analysis::Plan};

pub(crate) use mom_mcp::mes_world::{
    SHIFT_CAPACITY as OPERATION, SHIFT_CAPACITY_CONTRACT as CONTRACT,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub line: String,
    pub shift: String,
    pub local_date: NaiveDate,
    #[serde(default)]
    pub report_empty_window: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registration {
    line: String,
    shift: String,
    local_date: NaiveDate,
    product: String,
    routing_version: String,
    demand_quantity: f64,
    plan_version: Option<String>,
    work_order: Option<String>,
    processes: Vec<Process>,
    personnel_pools: Option<Vec<PersonnelPool>>,
    qualification_source: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Process {
    id: String,
    name: Option<String>,
    #[serde(rename = "mode")]
    kind: ProcessKind,
    headcount: Option<u32>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ProcessKind {
    Machine {
        equipment_class: String,
        devices: Vec<String>,
        parallel_devices: Option<bool>,
        enabled_devices: Option<usize>,
        devices_per_person: Option<Attendance>,
    },
    Labor {
        labor_minutes_per_unit: Option<f64>,
        standard_source_ref: Option<String>,
        parallel_people: Option<bool>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Attendance {
    value: u32,
    evidence: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PersonnelPool {
    id: String,
    headcount: u32,
    skills: Option<Vec<String>>,
    available: Vec<Interval>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Interval {
    start: u32,
    end: u32,
}

fn label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

impl Registration {
    pub(crate) fn matches(&self, selection: &Selection) -> bool {
        self.line == selection.line
            && self.shift == selection.shift
            && self.local_date == selection.local_date
    }

    pub(crate) fn line(&self) -> &str {
        &self.line
    }

    pub(crate) fn shift(&self) -> &str {
        &self.shift
    }

    pub(crate) fn local_date(&self) -> NaiveDate {
        self.local_date
    }

    pub(crate) fn product(&self) -> &str {
        &self.product
    }

    pub(crate) fn routing_version(&self) -> &str {
        &self.routing_version
    }

    pub(crate) fn demand_quantity(&self) -> f64 {
        self.demand_quantity
    }

    pub(crate) fn plan_version(&self) -> Option<&str> {
        self.plan_version.as_deref()
    }

    pub(crate) fn work_order(&self) -> Option<&str> {
        self.work_order.as_deref()
    }

    /// Equipment class and operation of every machine process.
    pub(crate) fn machine_processes(&self) -> impl Iterator<Item = (&str, &str)> {
        self.processes
            .iter()
            .filter_map(|process| match &process.kind {
                ProcessKind::Machine {
                    equipment_class, ..
                } => Some((equipment_class.as_str(), process.id.as_str())),
                ProcessKind::Labor { .. } => None,
            })
    }

    pub(crate) fn capacity_selection(&self) -> Selection {
        Selection {
            line: self.line.clone(),
            shift: self.shift.clone(),
            local_date: self.local_date,
            report_empty_window: false,
        }
    }

    pub(crate) fn validate_all(
        entries: &[Self],
        topology: Option<&Topology>,
    ) -> anyhow::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let topology = topology
            .ok_or_else(|| anyhow::anyhow!("shift snapshots require a production topology"))?;
        let mut scopes = BTreeSet::new();
        for entry in entries {
            anyhow::ensure!(
                [
                    &entry.line,
                    &entry.shift,
                    &entry.product,
                    &entry.routing_version
                ]
                .into_iter()
                .all(|id| label(id))
                    && [
                        &entry.plan_version,
                        &entry.work_order,
                        &entry.qualification_source
                    ]
                    .into_iter()
                    .flatten()
                    .all(|id| label(id))
                    && entry.demand_quantity.is_finite()
                    && entry.demand_quantity >= 0.0
                    && topology.contains_line(&entry.line)
                    && !entry.processes.is_empty()
                    && scopes.insert((&entry.line, &entry.shift, entry.local_date)),
                "invalid or duplicate shift capacity plan"
            );
            let mut processes = BTreeSet::new();
            for process in &entry.processes {
                anyhow::ensure!(
                    label(&process.id)
                        && !matches!(
                            process.id.as_str(),
                            "__proto__" | "constructor" | "prototype"
                        )
                        && process.name.as_deref().is_none_or(label)
                        && process.headcount.is_none_or(|count| count <= 500)
                        && processes.insert(&process.id),
                    "invalid or duplicate shift capacity process"
                );
                match &process.kind {
                    ProcessKind::Machine {
                        equipment_class,
                        devices,
                        enabled_devices,
                        devices_per_person,
                        ..
                    } => {
                        let distinct: BTreeSet<_> = devices.iter().collect();
                        anyhow::ensure!(
                            label(equipment_class)
                                && !devices.is_empty()
                                && distinct.len() == devices.len()
                                && devices.iter().all(|device| {
                                    !matches!(
                                        device.as_str(),
                                        "__proto__" | "constructor" | "prototype"
                                    ) && topology
                                        .device_center(device)
                                        .and_then(|center| topology.center_line(center))
                                        == Some(entry.line.as_str())
                                })
                                && enabled_devices.is_none_or(|count| count <= devices.len())
                                && devices_per_person.as_ref().is_none_or(|ratio| {
                                    ratio.value > 0 && ratio.evidence.as_deref().is_none_or(label)
                                }),
                            "invalid equipment process or shift allocation"
                        );
                    }
                    ProcessKind::Labor {
                        labor_minutes_per_unit,
                        standard_source_ref,
                        ..
                    } => {
                        anyhow::ensure!(
                            labor_minutes_per_unit
                                .is_none_or(|minutes| minutes.is_finite() && minutes > 0.0)
                                && standard_source_ref.as_deref().is_none_or(label)
                                && labor_minutes_per_unit.is_some()
                                    == standard_source_ref.is_some(),
                            "manual work standards require positive minutes per unit and a source"
                        );
                    }
                }
            }
            if let Some(pools) = &entry.personnel_pools {
                let mut ids = BTreeSet::new();
                anyhow::ensure!(
                    pools
                        .iter()
                        .map(|pool| u64::from(pool.headcount))
                        .sum::<u64>()
                        <= 500
                        && pools.iter().all(|pool| {
                            label(&pool.id)
                                && ids.insert(&pool.id)
                                && pool.skills.as_ref().is_none_or(|skills| {
                                    skills.iter().all(|id| processes.contains(id))
                                })
                                && pool
                                    .available
                                    .iter()
                                    .all(|window| window.start < window.end)
                        }),
                    "invalid shift personnel pools or more than 500 people"
                );
            }
        }
        Ok(())
    }
}

pub(crate) struct Source<'a> {
    pub run: &'a str,
    pub clock: u64,
    pub settings: &'a RunSettings,
    pub topology: &'a Topology,
    pub plan: &'a Plan,
    pub events: &'a [Event],
}

impl Source<'_> {
    pub(crate) fn snapshot(
        &self,
        tx: &Transaction<'_>,
        request: &Selection,
        no_activity: impl Fn(std::ops::Range<u64>) -> anyhow::Result<bool>,
    ) -> anyhow::Result<Option<Value>> {
        let Some(entry) = self.plan.shift_capacity(request) else {
            return Ok(None);
        };
        let unavailable = || Ok(Some(json!({"error":"WORLD_UNAVAILABLE"})));
        let Some((center, intervals)) = self
            .settings
            .shift_intervals(&entry.shift, entry.local_date)?
        else {
            return unavailable();
        };
        let Some((start, end)) = intervals
            .first()
            .copied()
            .zip(intervals.last().copied())
            .map(|((start, _), (_, end))| (start, end))
        else {
            return unavailable();
        };
        let offsets: Vec<_> = intervals
            .iter()
            .map(|(from, to)| ((*from - start).num_minutes(), (*to - start).num_minutes()))
            .collect();
        let scheduled_minutes: i64 = offsets.iter().map(|(from, to)| to - from).sum();
        if self.topology.center_line(center) != Some(entry.line.as_str()) {
            return Ok(None);
        }
        let Some(unit) = crate::items::registered_unit(tx, self.run, &entry.product)? else {
            return unavailable();
        };
        let as_of = self.settings.local_time(self.clock)?;
        let mut devices = BTreeSet::<&str>::new();
        let mut processes = Vec::new();
        let mut allocations = BTreeMap::new();
        for process in &entry.processes {
            let mut row = json!({"id":process.id});
            if let Some(name) = &process.name {
                row["name"] = json!(name);
            }
            let mut allocation = process.headcount.map(|count| json!({"headcount":count}));
            match &process.kind {
                ProcessKind::Machine {
                    equipment_class,
                    devices: eligible,
                    parallel_devices,
                    enabled_devices,
                    devices_per_person,
                } => {
                    row["kind"] = json!("machine");
                    row["deviceIds"] = json!(eligible);
                    devices.extend(eligible.iter().map(String::as_str));
                    match self.plan.capacity_cycle_seconds(
                        equipment_class,
                        &process.id,
                        &entry.routing_version,
                        &unit,
                    ) {
                        Some(Ok((seconds, source))) => {
                            row["cycleTime"] = json!({"value":seconds,"unit":"sec/unit"});
                            row["standardTimeSource"] = json!(source);
                        }
                        // The product's unit can be unknown until it is created in the run.
                        Some(Err(standard)) => {
                            row["standardTimeGap"] = json!({"reason":"unit_mismatch",
                                "standardUnit":standard,"productUnit":unit});
                        }
                        None => {}
                    }
                    if let Some(parallel) = parallel_devices {
                        row["parallelDevices"] = json!(parallel);
                    }
                    if let Some(ratio) = devices_per_person {
                        row["devicesPerPerson"] = json!({"value":ratio.value});
                        if let Some(evidence) = &ratio.evidence {
                            row["devicesPerPerson"]["evidence"] = json!(evidence);
                        }
                    }
                    // AgentPod defaults an omitted machine count to all devices.
                    // Include a baseline only when the actual count was registered.
                    if let (Some(value), Some(count)) = (&mut allocation, enabled_devices) {
                        value["enabledDevices"] = json!(count);
                    } else {
                        allocation = None;
                    }
                }
                ProcessKind::Labor {
                    labor_minutes_per_unit,
                    standard_source_ref,
                    parallel_people,
                } => {
                    row["kind"] = json!("labor");
                    if let Some(minutes) = labor_minutes_per_unit {
                        row["laborTime"] = json!({"value":minutes,"unit":"person-min/unit"});
                        row["standardTimeSource"] = json!(standard_source_ref);
                    }
                    if let Some(parallel) = parallel_people {
                        row["parallelPeople"] = json!(parallel);
                    }
                }
            }
            if let Some(allocation) = allocation {
                allocations.insert(&process.id, allocation);
            }
            processes.push(row);
        }

        let mut equipment = Vec::new();
        for id in devices {
            let center = self
                .topology
                .device_center(id)
                .expect("registered equipment");
            let mut available = Vec::new();
            let mut deductions = Vec::new();
            let faults = crate::equipment_analysis::fault_windows(self.events, id, self.clock);
            for ((interval_start, interval_end), (base, _)) in intervals.iter().zip(&offsets) {
                let Some(blocks) =
                    self.settings
                        .capacity_availability(center, *interval_start, *interval_end)?
                else {
                    return unavailable();
                };
                for block in blocks {
                    available.push(json!({
                        "start": base + block["start"].as_i64().unwrap_or(0),
                        "end": base + block["end"].as_i64().unwrap_or(0),
                    }));
                }
                for stop in self.plan.stops(id).into_iter().flatten() {
                    self.add_deduction(
                        &mut deductions,
                        *interval_start,
                        *interval_end,
                        stop.start_minute,
                        stop.end_minute,
                        "planned_downtime",
                    );
                }
                for &(from, to) in &faults {
                    self.add_deduction(
                        &mut deductions,
                        *interval_start,
                        *interval_end,
                        from,
                        to,
                        "breakdown",
                    );
                }
            }
            equipment
                .push(json!({"id":id,"calendar":{"available":available,"deductions":deductions}}));
        }

        let shift_event_cursor = if start <= as_of {
            let mut cursor = 0;
            for event in self.events.iter().rev() {
                if self.settings.local_time(event.minute)? < start {
                    cursor = event.cursor;
                    break;
                }
            }
            Some(cursor.to_string())
        } else {
            None
        };
        let window_committed = end <= as_of;
        let as_of = as_of.to_rfc3339();
        let shift_intervals = intervals
            .iter()
            .map(|(from, to)| json!({"start":from.to_rfc3339(),"end":to.to_rfc3339()}))
            .collect::<Vec<_>>();
        let mut result = json!({
            "site":self.settings.site(), "line":entry.line,"asOf":as_of,
            "shift":{
                "id":entry.shift,
                "start":start.to_rfc3339(),
                "end":end.to_rfc3339(),
                "scheduledMinutes":scheduled_minutes,
                "intervals":shift_intervals,
                "timezone":self.settings.timezone_name()
            },
            "product":{"id":entry.product,"routingVersion":entry.routing_version,"unit":unit},
            "demand":{"quantity":entry.demand_quantity,"unit":unit},
            "calendarVersion":self.settings.version().to_string(),
            "devices":equipment,"processes":processes,
            "sources":[{"name":"生产班次日历","asOf":as_of},{"name":"班次计划及工艺标准","asOf":as_of},
                       {"name":"设备停机与维修记录","asOf":as_of}]
        });
        if let Some(cursor) = shift_event_cursor {
            result["shiftEventCursor"] = json!(cursor);
        }
        if let Some(version) = &entry.plan_version {
            result["demand"]["planVersion"] = json!(version);
        }
        if let Some(due) = entry
            .work_order
            .as_ref()
            .and_then(|id| self.plan.due_at(id, self.clock))
        {
            result["demand"]["dueAt"] = json!(self.settings.local_time(due)?.to_rfc3339());
        }
        if let Some(pools) = &entry.personnel_pools {
            let duration = u32::try_from((end - start).num_minutes()).unwrap_or(u32::MAX);
            if pools
                .iter()
                .any(|pool| pool.available.iter().any(|window| window.end > duration))
            {
                return unavailable();
            }
            let pools = pools.iter().map(|pool| {
                let available = pool.available.iter().flat_map(|window| {
                    offsets.iter().filter_map(move |(from, to)| {
                        let start = (*from).max(i64::from(window.start));
                        let end = (*to).min(i64::from(window.end));
                        (start < end).then_some(json!({"start":start,"end":end}))
                    })
                }).collect::<Vec<_>>();
                let mut value = json!({"id":pool.id,"headcount":pool.headcount,"calendar":{"available":available}});
                if let Some(skills) = &pool.skills {
                    value["skills"] = json!(skills);
                }
                value
            }).collect::<Vec<_>>();
            result["personnel"] = json!({"pools":pools});
            if let Some(source) = &entry.qualification_source {
                result["personnel"]["qualificationSource"] = json!(source);
            }
        }
        if offsets.len() > 1 {
            let available: Vec<_> = offsets
                .iter()
                .map(|(start, end)| json!({"start":start,"end":end}))
                .collect();
            result["personnel"]["defaultCalendar"] = json!({"available":available});
        }
        if allocations.len() == entry.processes.len() {
            result["currentAllocation"] = json!({"processes":allocations});
        }
        if request.report_empty_window && window_committed {
            let mut empty = true;
            for (from, to) in &intervals {
                let Some(window) = self.settings.minute_window(*from, *to) else {
                    empty = false;
                    break;
                };
                if !no_activity(window)? {
                    empty = false;
                    break;
                }
            }
            if empty {
                return Ok(Some(json!({"error":"NO_DATA_IN_WINDOW"})));
            }
        }
        let fingerprint = Sha256::digest(serde_json::to_vec(&(self.run, &result))?);
        let id: String = fingerprint
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        result["snapshotId"] = json!(id);
        Ok(Some(result))
    }

    fn add_deduction(
        &self,
        out: &mut Vec<Value>,
        shift_start: DateTime<FixedOffset>,
        shift_end: DateTime<FixedOffset>,
        from: u64,
        to: u64,
        kind: &str,
    ) {
        if let Some((from, to)) = self
            .settings
            .capacity_deduction(shift_start, shift_end, from, to)
        {
            out.push(json!({"start":from.to_rfc3339(),"end":to.to_rfc3339(),"kind":kind}));
        }
    }
}
