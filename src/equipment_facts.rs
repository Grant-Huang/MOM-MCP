//! Trusted equipment facts for minute-committed CNC production runs.

use std::collections::{BTreeMap, BTreeSet};

use mom_des::{Delay, Event, Timeline};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const STATE_CHANGES: &str = "equipment_state_changes";
pub(crate) const CALENDAR_BOUNDARIES: &str = "equipment_planned_stop_boundaries";
pub(crate) const STOPPED: &str = "cnc_equipment_stopped";
pub(crate) const REPAIR_STARTED: &str = "cnc_repair_started";
pub(crate) const REPAIR_COMPLETED: &str = "cnc_repair_completed";
pub(crate) const CHANGEOVER_STARTED: &str = "cnc_changeover_started";
pub(crate) const CHANGEOVER_COMPLETED: &str = "cnc_changeover_completed";
pub(crate) const HEALTH_WARNING: &str = "cnc_component_health_warning";
const HEALTH_WARNING_RATIO: f64 = 0.70;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub devices: BTreeMap<String, DeviceConfig>,
    /// Records why a device idles. Off by default, so scenarios registered without it keep
    /// their events and fingerprints.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idle_reasons: bool,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeviceConfig {
    component: Option<Component>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changeovers: Vec<Changeover>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Component {
    id: String,
    wear_life_minutes: Option<u64>,
    random_failure_delay: Option<Delay>,
    repair_delay: Delay,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Changeover {
    pub from_minute: u64,
    pub to_minute: u64,
    from_part: String,
    to_part: String,
    /// Part of the stop spent on work that does not need the machine stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    external_minutes: Option<u64>,
}

impl Config {
    /// Registered external work of a changeover that ran exactly as planned. An interrupted
    /// changeover matches no window, because nobody registered how its parts divide.
    pub(crate) fn external_minutes(&self, asset: &str, start: u64, end: u64) -> Option<u64> {
        self.devices
            .get(asset)?
            .changeovers
            .iter()
            .find(|window| window.from_minute == start && window.to_minute == end)?
            .external_minutes
    }

    pub(crate) fn fault_sources(&self) -> impl Iterator<Item = &str> {
        self.devices
            .iter()
            .filter(|(_, device)| device.component.is_some())
            .map(|(asset, _)| asset.as_str())
    }

    pub fn validate(&self, eligible: &BTreeSet<&str>) -> anyhow::Result<()> {
        use crate::scenario::identifier;
        anyhow::ensure!(
            !self.devices.is_empty(),
            "equipment facts need at least one device"
        );
        for (asset, device) in &self.devices {
            anyhow::ensure!(
                eligible.contains(asset.as_str()),
                "ineligible equipment facts device: {asset}"
            );
            if let Some(component) = &device.component {
                anyhow::ensure!(
                    identifier(&component.id)
                        && component.wear_life_minutes != Some(0)
                        && (component.wear_life_minutes.is_some()
                            || component.random_failure_delay.is_some())
                        && component
                            .random_failure_delay
                            .as_ref()
                            .is_none_or(Delay::valid)
                        && component.repair_delay.valid(),
                    "invalid component configuration for {asset}"
                );
            }
            anyhow::ensure!(
                device
                    .changeovers
                    .iter()
                    .all(|window| window.from_minute < window.to_minute
                        && identifier(&window.from_part)
                        && identifier(&window.to_part)
                        && window.from_part != window.to_part
                        && window.external_minutes.is_none_or(
                            |external| external <= window.to_minute - window.from_minute
                        ))
                    && device
                        .changeovers
                        .windows(2)
                        .all(|pair| pair[0].to_minute <= pair[1].from_minute),
                "invalid changeover windows for {asset}"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
pub(crate) struct Calendar {
    pub planned_stop: bool,
    pub off_shift: bool,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Activity {
    Running,
    Idle {
        /// Absent when the committed orders do not settle it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<IdleReason>,
    },
    WaitingMaterial {
        material: String,
    },
    Blocked,
    Fault {
        component_id: String,
        fault_type: FaultType,
    },
    Repair,
    Changeover {
        from_part: String,
        to_part: String,
    },
    PlannedStop,
}

impl Activity {
    pub(crate) fn load_label(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Idle { .. } => "idle",
            Self::WaitingMaterial { .. } => "waiting_material",
            Self::Blocked => "blocked",
            Self::Fault { .. } => "fault",
            Self::Repair => "repair",
            Self::Changeover { .. } => "changeover",
            Self::PlannedStop => "planned_stop",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IdleReason {
    /// No order at the device's work center could be dispatched to it.
    NoDispatchableOrder,
    /// An order is assigned to the device but its operation has not started.
    DispatchedNotStarted,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FaultType {
    Wear,
    Random,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Minute {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial: Option<Frame>,
    pub current: Frame,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub worked: BTreeSet<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Frame {
    pub calendar: BTreeMap<String, Calendar>,
    pub activity: BTreeMap<String, Activity>,
}

#[derive(Default, Deserialize, Serialize)]
struct DeviceState {
    running_minutes: u64,
    random_failure_at: Option<u64>,
    fault: Option<FaultType>,
    repair: Option<Repair>,
    repair_sequence: u64,
    changeover_sequence: u64,
    active_changeover: Option<ActiveChangeover>,
    health_warned: bool,
    calendar: Calendar,
    activity: Option<Activity>,
}

#[derive(Clone, Deserialize, Serialize)]
struct ActiveChangeover {
    id: String,
    from_part: String,
    to_part: String,
}

#[derive(Deserialize, Serialize)]
struct Repair {
    id: String,
    start: u64,
    end: u64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Monitor {
    pub config: Config,
    devices: BTreeMap<String, DeviceState>,
}

impl Monitor {
    pub fn new(config: Config) -> Self {
        Self {
            devices: config
                .devices
                .keys()
                .map(|asset| (asset.clone(), DeviceState::default()))
                .collect(),
            config,
        }
    }

    pub(crate) fn committed_activity(&self, asset: &str) -> Option<(&Activity, Calendar)> {
        let device = self.devices.get(asset)?;
        Some((device.activity.as_ref()?, device.calendar))
    }

    pub(crate) fn recorded_activity(&self, asset: &str) -> Option<&Activity> {
        self.devices
            .get(asset)
            .and_then(|state| state.activity.as_ref())
    }

    pub fn unavailable(
        &self,
        minute: u64,
        calendar: &BTreeMap<String, Calendar>,
    ) -> BTreeSet<String> {
        calendar
            .iter()
            .filter(|(asset, entry)| {
                entry.planned_stop
                    || entry.off_shift
                    || self.changeover(asset, minute).is_some()
                    || self.devices[asset.as_str()].fault.is_some()
            })
            .map(|(asset, _)| asset.clone())
            .collect()
    }

    fn changeover(&self, asset: &str, minute: u64) -> Option<&Changeover> {
        self.config.devices[asset]
            .changeovers
            .iter()
            .find(|window| (window.from_minute..window.to_minute).contains(&minute))
    }

    pub fn request_repair(
        &mut self,
        timeline: &mut Timeline,
        asset: &str,
    ) -> Result<(), &'static str> {
        let component = self
            .config
            .devices
            .get(asset)
            .and_then(|device| device.component.as_ref())
            .ok_or("ASSET_NOT_FOUND")?;
        let state = self.devices.get_mut(asset).expect("configured device");
        if state.repair.is_some() {
            return Err("MAINTENANCE_PENDING");
        }
        if state.fault.is_none() {
            return Err("INVALID_STATE");
        }
        let start = timeline.clock + 1;
        let duration =
            timeline.sample_model_delay(&format!("cnc:{asset}:repair"), &component.repair_delay)?;
        state.repair_sequence += 1;
        state.repair = Some(Repair {
            id: format!("{asset}-REPAIR-{}", state.repair_sequence),
            start,
            end: start + duration,
        });
        Ok(())
    }

    pub fn repair_boundaries(&mut self, timeline: &mut Timeline) -> Result<(), &'static str> {
        for (asset, state) in &mut self.devices {
            let Some(repair) = &state.repair else {
                continue;
            };
            if timeline.clock != repair.start && timeline.clock != repair.end {
                continue;
            }
            let component = self.config.devices[asset]
                .component
                .as_ref()
                .expect("configured component");
            let mut payload = json!({
                "asset":asset,"component_id":component.id,"repair_id":repair.id,"repair_type":"corrective"
            });
            if timeline.clock == repair.end {
                payload["damage_reset"] = true.into();
                payload["damage_after_ratio"] = 0.into();
                timeline.record_observation(REPAIR_COMPLETED, payload)?;
                state.running_minutes = 0;
                state.random_failure_at = None;
                state.fault = None;
                state.repair = None;
                state.health_warned = false;
            } else {
                timeline.record_observation(REPAIR_STARTED, payload)?;
            }
        }
        Ok(())
    }

    pub fn record_work(
        &mut self,
        timeline: &mut Timeline,
        worked: &BTreeSet<String>,
    ) -> Result<(), &'static str> {
        for asset in worked {
            let Some(component) = self
                .config
                .devices
                .get(asset)
                .and_then(|device| device.component.as_ref())
            else {
                continue;
            };
            let state = self.devices.get_mut(asset).expect("configured device");
            if state.fault.is_some() {
                continue;
            }
            if state.running_minutes == 0
                && let Some(delay) = &component.random_failure_delay
            {
                state.random_failure_at = Some(timeline.sample_model_delay(
                    &format!("cnc:{asset}:component:{}:random_failure", component.id),
                    delay,
                )?);
            }
            state.running_minutes += 1;
            if let Some(life) = component.wear_life_minutes.filter(|life| *life > 0) {
                let ratio = state.running_minutes as f64 / life as f64;
                if !state.health_warned && ratio > HEALTH_WARNING_RATIO {
                    timeline.record_observation(
                        HEALTH_WARNING,
                        json!({
                            "asset":asset,
                            "component_id":component.id,
                            "damage_ratio":ratio
                        }),
                    )?;
                    state.health_warned = true;
                }
            }
            let fault = if component.wear_life_minutes == Some(state.running_minutes) {
                Some((FaultType::Wear, "COMPONENT_WEAR"))
            } else if state.random_failure_at == Some(state.running_minutes) {
                Some((FaultType::Random, "COMPONENT_RANDOM_FAILURE"))
            } else {
                None
            };
            if let Some((fault_type, reason)) = fault {
                timeline.record_observation(STOPPED, json!({
                    "asset":asset,"reason":reason,"component_id":component.id,"fault_type":fault_type
                }))?;
                state.fault = Some(fault_type);
            }
        }
        Ok(())
    }

    pub fn record_states(
        &mut self,
        timeline: &mut Timeline,
        frame: &Frame,
    ) -> Result<(), &'static str> {
        let mut boundaries = Vec::new();
        let mut changes = Vec::new();
        for (asset, entry) in &frame.calendar {
            let changeover =
                self.changeover(asset, timeline.clock)
                    .map(|window| Activity::Changeover {
                        from_part: window.from_part.clone(),
                        to_part: window.to_part.clone(),
                    });
            let state = self.devices.get_mut(asset).expect("configured device");
            for (source, was_inside, inside) in [
                (
                    "planned_stop",
                    state.calendar.planned_stop,
                    entry.planned_stop,
                ),
                ("off_shift", state.calendar.off_shift, entry.off_shift),
            ] {
                if was_inside != inside {
                    boundaries.push(json!({"asset":asset,"source":source,"entering":inside}));
                }
            }
            state.calendar = *entry;
            let next = if state
                .repair
                .as_ref()
                .is_some_and(|repair| timeline.clock >= repair.start)
            {
                Activity::Repair
            } else if let Some(fault_type) = state.fault {
                let component = self.config.devices[asset]
                    .component
                    .as_ref()
                    .expect("configured component");
                Activity::Fault {
                    component_id: component.id.clone(),
                    fault_type,
                }
            } else if entry.planned_stop || entry.off_shift {
                Activity::PlannedStop
            } else {
                changeover.unwrap_or_else(|| {
                    frame
                        .activity
                        .get(asset)
                        .cloned()
                        .unwrap_or(Activity::Idle { reason: None })
                })
            };
            let previous = state.activity.clone();
            if previous.as_ref() != Some(&next) {
                if let Activity::Changeover { from_part, to_part } = &next
                    && !matches!(previous, Some(Activity::Changeover { .. }))
                {
                    state.changeover_sequence += 1;
                    let id = format!("{asset}-CO-{}", state.changeover_sequence);
                    timeline.record_observation(
                        CHANGEOVER_STARTED,
                        json!({
                            "changeover_id":id,
                            "equipment_id":asset,
                            "from_part_number":from_part,
                            "to_part_number":to_part
                        }),
                    )?;
                    state.active_changeover = Some(ActiveChangeover {
                        id,
                        from_part: from_part.clone(),
                        to_part: to_part.clone(),
                    });
                }
                if matches!(previous, Some(Activity::Changeover { .. }))
                    && !matches!(next, Activity::Changeover { .. })
                    && let Some(active) = state.active_changeover.take()
                {
                    timeline.record_observation(
                        CHANGEOVER_COMPLETED,
                        json!({
                            "changeover_id":active.id,
                            "equipment_id":asset,
                            "from_part_number":active.from_part,
                            "to_part_number":active.to_part
                        }),
                    )?;
                }
                let mut change = serde_json::to_value(&next).expect("serializable equipment state");
                change["asset"] = asset.as_str().into();
                changes.push(change);
                state.activity = Some(next);
            }
        }
        if !boundaries.is_empty() {
            timeline.record_observation(CALENDAR_BOUNDARIES, json!({"boundaries":boundaries}))?;
        }
        if !changes.is_empty() {
            timeline.record_observation(STATE_CHANGES, json!({"changes":changes}))?;
        }
        Ok(())
    }
}

pub(crate) fn is_component_event(event: &Event) -> bool {
    matches!(
        event.kind.as_str(),
        STOPPED | REPAIR_STARTED | REPAIR_COMPLETED | HEALTH_WARNING
    ) && event.payload.get("component_id").is_some()
}

pub(crate) fn is_changeover_event(event: &Event) -> bool {
    matches!(
        event.kind.as_str(),
        CHANGEOVER_STARTED | CHANGEOVER_COMPLETED
    )
}

pub(crate) fn bound_component_payload(event: &Event) -> Value {
    let fields: &[&str] = match event.kind.as_str() {
        STOPPED => &["asset", "reason", "component_id", "fault_type"],
        REPAIR_STARTED => &["asset", "component_id", "repair_id", "repair_type"],
        REPAIR_COMPLETED => &[
            "asset",
            "component_id",
            "repair_id",
            "repair_type",
            "damage_reset",
            "damage_after_ratio",
        ],
        HEALTH_WARNING => &["asset", "component_id", "damage_ratio"],
        CHANGEOVER_STARTED | CHANGEOVER_COMPLETED => &[
            "changeover_id",
            "equipment_id",
            "from_part_number",
            "to_part_number",
        ],
        _ => unreachable!("bound equipment event"),
    };
    Value::Object(
        fields
            .iter()
            .map(|field| ((*field).into(), event.payload[*field].clone()))
            .collect(),
    )
}
