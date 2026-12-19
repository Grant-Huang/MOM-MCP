use std::collections::{BTreeMap, BTreeSet};

use crate::equipment_facts::{self, Activity, Minute, Monitor};
use crate::work_order_stage_facts;
use mom_des::{Model, Rule, Timeline};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub fn load_model(
    id: &str,
    version: u32,
    parameters: &Map<String, Value>,
) -> Result<Box<dyn Model>, String> {
    resolve_model(id, version, parameters, false).map(|(model, _)| model)
}

pub fn effective_model_parameters(
    id: &str,
    version: u32,
    parameters: &Map<String, Value>,
) -> Result<Value, String> {
    resolve_model(id, version, parameters, true).map(|(_, parameters)| parameters)
}

fn resolve_model(
    id: &str,
    version: u32,
    parameters: &Map<String, Value>,
    resolve_parameters: bool,
) -> Result<(Box<dyn Model>, Value), String> {
    fn boxed<T: Model + Serialize + 'static>(
        model: T,
        resolve_parameters: bool,
    ) -> Result<(Box<dyn Model>, Value), String> {
        let parameters = if resolve_parameters {
            serde_json::to_value(&model).map_err(|err| err.to_string())?
        } else {
            Value::Null
        };
        Ok((Box::new(model), parameters))
    }

    match id {
        mom_model_cnc::ID if version == mom_model_cnc::VERSION => {
            mom_model_cnc::Cnc::load(Value::Object(parameters.clone()))
                .and_then(|model| boxed(model, resolve_parameters))
        }
        mom_model_smt::ID if version == mom_model_smt::VERSION => {
            mom_model_smt::Smt::load(Value::Object(parameters.clone()))
                .and_then(|model| boxed(model, resolve_parameters))
        }
        mom_model_assembly::ID if version == mom_model_assembly::VERSION => {
            mom_model_assembly::Assembly::load(Value::Object(parameters.clone()))
                .and_then(|model| boxed(model, resolve_parameters))
        }
        id if matches!(
            id,
            mom_model_fabrication::SHEET | mom_model_fabrication::HARNESS
        ) && version == mom_model_fabrication::VERSION =>
        {
            mom_model_fabrication::Fabrication::load(id, Value::Object(parameters.clone()))
                .and_then(|model| boxed(model, resolve_parameters))
        }
        id if mom_model_fixture::IDS.contains(&id) && version == mom_model_fixture::VERSION => {
            if !parameters.is_empty() {
                return Err("fixture does not accept model parameters".into());
            }
            Ok((Box::new(mom_model_fixture::Fixture), json!({})))
        }
        _ => Err(format!("unknown model or model_version: {id}@{version}")),
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct OperationCompletion {
    pub work_order: String,
    pub work_center: String,
    pub device: String,
    pub quantity: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lot_id: Option<String>,
}

pub(crate) const MACHINING_COMPLETED_EVENT: &str = "machining_operations_completed";
pub(crate) const ASSEMBLY_COMPLETED_EVENT: &str = "assembly_operations_completed";
pub(crate) const INSPECTION_COMPLETED_EVENT: &str = "inspection_operations_completed";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimedOperation {
    Machining,
    Assembly,
    Inspection,
}

impl TimedOperation {
    fn completed_event(self) -> &'static str {
        match self {
            Self::Machining => MACHINING_COMPLETED_EVENT,
            Self::Assembly => ASSEMBLY_COMPLETED_EVENT,
            Self::Inspection => INSPECTION_COMPLETED_EVENT,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Command {
    Advance {
        #[serde(default = "one", skip_serializing_if = "is_one")]
        repetitions: usize,
        event_budget: usize,
        minutes: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        advance_idle: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        machining_completions: Vec<OperationCompletion>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        assembly_completions: Vec<OperationCompletion>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        inspection_completions: Vec<OperationCompletion>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quality_facts: Vec<crate::quality_facts::Fact>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        work_order_stages: Vec<work_order_stage_facts::Fact>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        equipment: Option<Minute>,
    },
    Intervene {
        action: String,
    },
    RepairEquipment {
        asset: String,
    },
    FirstArticleFailure {
        payload: Value,
    },
    ObserveQuality {
        facts: Vec<crate::quality_facts::Fact>,
    },
    ObservePlanning {
        fact: crate::planning_facts::Fact,
    },
}

const EVALUATION_COMMAND_LIMIT: usize = 10_000;
const HOST_COMMAND_LIMIT: usize = 20_160;

fn one() -> usize {
    1
}

fn is_one(count: &usize) -> bool {
    *count == 1
}

impl Command {
    fn repetitions(&self) -> usize {
        match self {
            Self::Advance { repetitions, .. } => *repetitions,
            Self::Intervene { .. }
            | Self::RepairEquipment { .. }
            | Self::FirstArticleFailure { .. }
            | Self::ObserveQuality { .. }
            | Self::ObservePlanning { .. } => 1,
        }
    }

    fn compactable_minute(&mut self) -> Option<&mut usize> {
        match self {
            Self::Advance {
                repetitions,
                event_budget: mom_des::MAX_STEP_EVENTS,
                minutes: Some(1),
                advance_idle: true,
                machining_completions,
                assembly_completions,
                inspection_completions,
                quality_facts,
                work_order_stages,
                equipment: None,
            } if machining_completions.is_empty()
                && assembly_completions.is_empty()
                && inspection_completions.is_empty()
                && quality_facts.is_empty()
                && work_order_stages.is_empty() =>
            {
                Some(repetitions)
            }
            _ => None,
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Simulation {
    pub timeline: Timeline,
    commands: Vec<Command>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    host_history: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) equipment: Option<Monitor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) work_order_stages: Option<work_order_stage_facts::Monitor>,
}

impl Simulation {
    pub(crate) fn from_offline_checkpoint(timeline: Timeline) -> Self {
        Self {
            timeline,
            commands: Vec::new(),
            host_history: true,
            equipment: None,
            work_order_stages: None,
        }
    }

    pub fn restore_or_start(
        stored: Option<Self>,
        seed: &str,
        rules: &[Rule],
        model: &dyn Model,
    ) -> anyhow::Result<Self> {
        if let Some(stored) = stored {
            return Ok(stored);
        }
        Self::new(seed.parse()?, rules, model).map_err(anyhow::Error::msg)
    }

    fn new(seed: u64, rules: &[Rule], model: &dyn Model) -> Result<Self, &'static str> {
        Ok(Self {
            timeline: Timeline::new(seed, rules, model)?,
            commands: vec![],
            host_history: false,
            equipment: None,
            work_order_stages: None,
        })
    }

    pub(crate) fn enable_host_history(&mut self) {
        self.host_history = true;
    }

    /// Called after manufacturing projections have recorded any observations.
    pub(crate) fn compact_host_minute(&mut self) {
        if let [.., previous, latest] = self.commands.as_mut_slice()
            && let (Some(previous), Some(latest)) =
                (previous.compactable_minute(), latest.compactable_minute())
        {
            *previous += *latest;
            self.commands.pop();
        }
    }

    pub fn execute(
        &mut self,
        command: Command,
        rules: &[Rule],
        model: &dyn Model,
    ) -> Result<&'static str, &'static str> {
        let limit = if self.host_history {
            HOST_COMMAND_LIMIT
        } else {
            EVALUATION_COMMAND_LIMIT
        };
        let count: usize = self.commands.iter().map(Command::repetitions).sum();
        if count >= limit {
            return Err("COMMAND_LIMIT");
        }
        let status = self.apply_command(&command, rules, model)?;
        self.commands.push(command);
        Ok(status)
    }

    fn apply_command(
        &mut self,
        command: &Command,
        rules: &[Rule],
        model: &dyn Model,
    ) -> Result<&'static str, &'static str> {
        let status = match command {
            Command::Advance {
                event_budget,
                minutes,
                advance_idle,
                machining_completions,
                assembly_completions,
                inspection_completions,
                quality_facts,
                work_order_stages,
                equipment,
                ..
            } => {
                if let Some(initial) = equipment
                    .as_ref()
                    .and_then(|minute| minute.initial.as_ref())
                {
                    self.equipment
                        .as_mut()
                        .ok_or("EQUIPMENT_FACTS_REQUIRED")?
                        .record_states(&mut self.timeline, initial)?;
                }
                let horizon = minutes.map(|minutes| self.timeline.clock.saturating_add(minutes));
                let stop = self
                    .timeline
                    .advance(*event_budget, *minutes, rules, model)?;
                let status = if *advance_idle
                    && stop == "queue_empty"
                    && let Some(horizon) = horizon
                    && self.timeline.clock < horizon
                {
                    self.timeline.clock = horizon;
                    "time_budget"
                } else {
                    stop
                };
                if equipment.is_some() {
                    self.equipment
                        .as_mut()
                        .ok_or("EQUIPMENT_FACTS_REQUIRED")?
                        .repair_boundaries(&mut self.timeline)?;
                }
                for (operation, completions) in [
                    (TimedOperation::Machining, machining_completions),
                    (TimedOperation::Assembly, assembly_completions),
                    (TimedOperation::Inspection, inspection_completions),
                ] {
                    if !completions.is_empty() {
                        self.timeline.record_observation(
                            operation.completed_event(),
                            json!({"completions":completions}),
                        )?;
                    }
                }
                self.apply_quality_facts(quality_facts)?;
                if let Some(minute) = equipment {
                    let monitor = self.equipment.as_mut().ok_or("EQUIPMENT_FACTS_REQUIRED")?;
                    monitor.record_work(&mut self.timeline, &minute.worked)?;
                    if !minute.current.activity.is_empty() {
                        monitor.record_states(&mut self.timeline, &minute.current)?;
                    }
                }
                self.apply_work_order_stages(work_order_stages)?;
                status
            }
            Command::FirstArticleFailure { payload } => {
                self.timeline.record_observation(
                    crate::quality_facts::FIRST_ARTICLE_FAILED,
                    payload.clone(),
                )?;
                "quality_observation_recorded"
            }
            Command::ObserveQuality { facts } => {
                self.apply_quality_facts(facts)?;
                "quality_observed"
            }
            Command::ObservePlanning { fact } => {
                let (kind, payload) = fact.observation(self.timeline.clock);
                self.timeline.record_observation(kind, payload)?;
                "planning_observed"
            }
            Command::RepairEquipment { asset } => {
                self.equipment
                    .as_mut()
                    .ok_or("EQUIPMENT_FACTS_REQUIRED")?
                    .request_repair(&mut self.timeline, asset)?;
                "intervention_scheduled"
            }
            Command::Intervene { action } => {
                self.timeline.apply(
                    model
                        .intervention(action)
                        .ok_or("INTERVENTION_UNSUPPORTED")?,
                )?;
                "intervention_scheduled"
            }
        };
        Ok(status)
    }

    pub(crate) fn record_first_article_failure(
        &mut self,
        payload: Value,
    ) -> Result<(), &'static str> {
        self.timeline
            .record_observation(crate::quality_facts::FIRST_ARTICLE_FAILED, payload.clone())?;
        self.commands.push(Command::FirstArticleFailure { payload });
        Ok(())
    }

    pub(crate) fn record_operation_completions(
        &mut self,
        operation: TimedOperation,
        completions: Vec<OperationCompletion>,
    ) -> Result<(), &'static str> {
        if completions.is_empty() {
            return Ok(());
        }
        let Some(Command::Advance {
            machining_completions,
            assembly_completions,
            inspection_completions,
            ..
        }) = self.commands.last_mut()
        else {
            return Err("ADVANCE_REQUIRED");
        };
        self.timeline.record_observation(
            operation.completed_event(),
            json!({"completions":completions}),
        )?;
        *match operation {
            TimedOperation::Machining => machining_completions,
            TimedOperation::Assembly => assembly_completions,
            TimedOperation::Inspection => inspection_completions,
        } = completions;
        Ok(())
    }

    fn apply_quality_facts(
        &mut self,
        facts: &[crate::quality_facts::Fact],
    ) -> Result<(), &'static str> {
        for fact in facts {
            self.timeline
                .record_observation(fact.kind.event(), fact.payload.clone())?;
        }
        Ok(())
    }

    pub(crate) fn record_quality_facts(
        &mut self,
        facts: Vec<crate::quality_facts::Fact>,
    ) -> Result<(), &'static str> {
        if facts.is_empty() {
            return Ok(());
        }
        self.apply_quality_facts(&facts)?;
        let Some(Command::Advance { quality_facts, .. }) = self.commands.last_mut() else {
            return Err("ADVANCE_REQUIRED");
        };
        quality_facts.extend(facts);
        Ok(())
    }

    fn apply_work_order_stages(
        &mut self,
        facts: &[work_order_stage_facts::Fact],
    ) -> Result<(), &'static str> {
        if facts.is_empty() {
            return Ok(());
        }
        let monitor = self
            .work_order_stages
            .get_or_insert_with(work_order_stage_facts::Monitor::new);
        for fact in facts {
            self.timeline
                .record_observation(work_order_stage_facts::CHANGED, fact.payload())?;
        }
        monitor.apply_recorded(facts);
        Ok(())
    }

    pub(crate) fn record_work_order_stages(
        &mut self,
        observed: BTreeMap<String, work_order_stage_facts::Observation>,
    ) -> Result<(), &'static str> {
        let monitor = self
            .work_order_stages
            .get_or_insert_with(work_order_stage_facts::Monitor::new);
        let facts = monitor.sync(&mut self.timeline, observed)?;
        if facts.is_empty() {
            return Ok(());
        }
        let Some(Command::Advance {
            work_order_stages, ..
        }) = self.commands.last_mut()
        else {
            return Err("ADVANCE_REQUIRED");
        };
        work_order_stages.extend(facts);
        Ok(())
    }

    pub(crate) fn record_equipment_work(
        &mut self,
        worked: BTreeSet<String>,
    ) -> Result<(), &'static str> {
        let Some(Command::Advance {
            equipment: Some(minute),
            ..
        }) = self.commands.last_mut()
        else {
            return Err("ADVANCE_REQUIRED");
        };
        self.equipment
            .as_mut()
            .ok_or("EQUIPMENT_FACTS_REQUIRED")?
            .record_work(&mut self.timeline, &worked)?;
        minute.worked = worked;
        Ok(())
    }

    pub(crate) fn record_equipment_states(
        &mut self,
        activity: BTreeMap<String, Activity>,
    ) -> Result<(), &'static str> {
        let Some(Command::Advance {
            equipment: Some(minute),
            ..
        }) = self.commands.last_mut()
        else {
            return Err("ADVANCE_REQUIRED");
        };
        minute.current.activity = activity;
        self.equipment
            .as_mut()
            .ok_or("EQUIPMENT_FACTS_REQUIRED")?
            .record_states(&mut self.timeline, &minute.current)?;
        Ok(())
    }

    pub(crate) fn has_host_minute_history(&self) -> bool {
        (self.timeline.clock == 0 || self.host_history)
            && self.commands.iter().all(|command| {
                matches!(
                    command,
                    Command::Advance {
                        advance_idle: true,
                        minutes: Some(1),
                        event_budget: mom_des::MAX_STEP_EVENTS,
                        ..
                    } | Command::Intervene { .. }
                        | Command::RepairEquipment { .. }
                        | Command::ObserveQuality { .. }
                        | Command::FirstArticleFailure { .. }
                )
            })
    }

    pub(crate) fn good_output_points(&self, after: u64, end: u64) -> anyhow::Result<Vec<[u64; 2]>> {
        let mut receipts = self
            .timeline
            .events
            .iter()
            .filter(|event| {
                matches!(
                    event.kind.as_str(),
                    INSPECTION_COMPLETED_EVENT | crate::quality_facts::INSPECTION
                )
            })
            .peekable();
        let mut count = 0;
        let mut points = Vec::new();
        for minute in after + 1..=end {
            while receipts.peek().is_some_and(|event| event.minute <= minute) {
                let event = receipts.next().expect("peeked inspection event");
                count += committed_good_quantity(event)?;
            }
            points.push([minute, count]);
        }
        Ok(points)
    }

    pub fn verify_replay(
        &self,
        seed: u64,
        rules: &[Rule],
        model: &dyn Model,
    ) -> anyhow::Result<bool> {
        let mut replay = Self::new(seed, rules, model).map_err(anyhow::Error::msg)?;
        replay.equipment = self
            .equipment
            .as_ref()
            .map(|monitor| Monitor::new(monitor.config.clone()));
        if self.work_order_stages.is_some() {
            replay.work_order_stages = Some(work_order_stage_facts::Monitor::new());
        }
        for command in &self.commands {
            for _ in 0..command.repetitions() {
                replay
                    .apply_command(command, rules, model)
                    .map_err(|reason| anyhow::anyhow!("{reason}"))?;
            }
        }
        Ok(
            serde_json::to_value(replay.timeline)? == serde_json::to_value(&self.timeline)?
                && serde_json::to_value(replay.equipment)?
                    == serde_json::to_value(&self.equipment)?
                && serde_json::to_value(&replay.work_order_stages)?
                    == serde_json::to_value(&self.work_order_stages)?,
        )
    }

    pub fn page(
        &self,
        after: usize,
        limit: usize,
        control: bool,
        bound: bool,
        planning: bool,
    ) -> Value {
        let visible = |event: &mom_des::Event| {
            control
                || (!crate::quality_facts::internal_event(&event.kind)
                    && (event.kind != crate::quality_facts::FIRST_ARTICLE_FAILED || bound)
                    && !matches!(
                        event.kind.as_str(),
                        equipment_facts::STATE_CHANGES
                            | equipment_facts::CALENDAR_BOUNDARIES
                            | crate::warehouse_calendar::EVENT
                    )
                    && (bound || !equipment_facts::is_component_event(event))
                    && (bound || !equipment_facts::is_changeover_event(event))
                    && !work_order_stage_facts::is_stage_event(&event.kind)
                    && (planning || !crate::planning_facts::EVENTS.contains(&event.kind.as_str())))
        };
        let mut events = self
            .timeline
            .events
            .iter()
            .skip(after)
            .filter(|event| visible(event));
        let page: Vec<_> = events.by_ref().take(limit).collect();
        let next = events.next();
        let cursor = next.map_or(self.timeline.event_cursor(), |event| event.cursor - 1);
        let events: Vec<_> = page
            .into_iter()
            .map(|event| {
                let kind = if control {
                    event.kind.as_str()
                } else {
                    match event.kind.as_str() {
                        "fixture_ready" => "station_ready",
                        "fixture_observation" => "station_observation",
                        kind => kind,
                    }
                };
                let payload =
                    if !control && event.kind == crate::quality_facts::FIRST_ARTICLE_FAILED {
                        crate::quality_facts::bound_first_article(&event.payload)
                    } else if !control
                        && (equipment_facts::is_component_event(event)
                            || equipment_facts::is_changeover_event(event))
                    {
                        equipment_facts::bound_component_payload(event)
                    } else {
                        event.payload.clone()
                    };
                json!({"cursor":event.cursor,"minute":event.minute,"kind":kind,"payload":payload})
            })
            .collect();
        json!({"ok":true,"clock":self.timeline.clock,"events":events,"event_cursor":cursor,
            "has_more":cursor < self.timeline.event_cursor()})
    }
}

pub(crate) fn committed_good_quantity(event: &mom_des::Event) -> anyhow::Result<u64> {
    match event.kind.as_str() {
        INSPECTION_COMPLETED_EVENT => {
            let completions: Vec<OperationCompletion> =
                serde_json::from_value(event.payload["completions"].clone())?;
            Ok(completions
                .iter()
                .filter(|completion| {
                    completion.result.as_deref() == Some("pass") && completion.lot_id.is_some()
                })
                .map(|completion| completion.quantity as u64)
                .sum())
        }
        crate::quality_facts::INSPECTION
            if event.payload["stage"] == "reinspection"
                && event.payload["result"] == "pass"
                && event.payload["lot_id"].is_string() =>
        {
            event.payload["quantity"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("invalid inspected output quantity"))
        }
        _ => Ok(0),
    }
}

#[cfg(test)]
mod quality_visibility {
    use super::*;
    use crate::quality_facts::{FIRST_ARTICLE_FAILED, INSPECTION};

    #[test]
    fn first_article_uses_only_the_bound_whitelist() {
        let mut run = Simulation::new(43, &[], &mom_model_cnc::Cnc::default()).unwrap();
        run.timeline
            .record_observation(INSPECTION, json!({"stage":"first","quantity":1}))
            .unwrap();
        run.timeline.record_observation(FIRST_ARTICLE_FAILED, json!({
            "inspection_id":"QA-1","equipment_id":"MILL-1","work_order":"WO-1",
            "operation":"machining","wip_batch_id":"WIP-1","failed_characteristics":["width"],
            "private_measurement":4
        })).unwrap();
        let legacy = run.page(0, 1, false, false, false);
        assert_eq!(legacy["events"], json!([]));
        assert_eq!(legacy["event_cursor"], 2);
        let bound = run.page(0, 1, false, true, false);
        assert_eq!(bound["events"][0]["kind"], FIRST_ARTICLE_FAILED);
        assert_eq!(
            bound["events"][0]["payload"],
            json!({
                "inspection_id":"QA-1","equipment_id":"MILL-1","work_order":"WO-1",
                "operation":"machining","wip_batch_id":"WIP-1","failed_characteristics":["width"]
            })
        );
        assert_eq!(
            run.page(0, 2, true, false, false)["events"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}
