pub(crate) mod minute_commit;
pub(crate) mod offline_preheat;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    catalog::{self, Action, PRODUCTION_TREND, ScenarioAccess},
    equipment_facts::{self, Calendar, Frame, Minute, Monitor},
    planning_facts::{self, Fact, Intervention},
    production_settings::{self, RunSettings, Source},
    run_snapshots::{self, Watermarks},
    simulation::{self, Command, Simulation},
};

const ORDER_ARRIVAL_EVENT: &str = "work_order_arrival";
pub(crate) const ARRIVAL_ORDER_PREFIX: &str = "ARRIVAL-";
const INSERT_CREATED_ORDER: &str =
    "INSERT INTO scenario_created_orders (run,id,template,demand,serial) VALUES (?1,?2,?3,?4,?5)";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    scenario_id: String,
    version: u32,
    title: String,
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    production_flow: Option<crate::production_flow::Topology>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    analysis_plan: Option<crate::world_analysis::Plan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    warehouse_plan: Option<crate::warehouse::Config>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    equipment_facts: Option<equipment_facts::Config>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    process_sampling: Option<crate::process_sampling::Config>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    warehouse_calendar: Option<crate::warehouse_calendar::Calendar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    order_arrival_template: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    planning_interventions: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work_order_stages: Option<bool>,
    #[serde(default)]
    manufacturing: Option<crate::mes::Setup>,
    #[serde(default)]
    smt: Option<crate::smt::Setup>,
    #[serde(default)]
    assembly: Option<crate::assembly::Setup>,
    #[serde(default)]
    fabrication: Option<crate::fabrication::Setup>,
    #[serde(default = "model_version")]
    model_version: u32,
    #[serde(default)]
    model_parameters: Map<String, Value>,
    #[serde(default)]
    event_rules: Vec<mom_des::Rule>,
    work_orders: Vec<String>,
    materials: BTreeMap<String, String>,
    capabilities: Vec<Action>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    receipt_reversals: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    operation_material_reversals: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    partial_lot_transfers: bool,
}

impl Definition {
    fn has_harness_route(&self) -> bool {
        self.scenario_id == "wire-harness"
            && self.version == 1
            && self.fabrication == Some(crate::fabrication::Setup::WireHarness)
            && [
                Action::HarnessCut,
                Action::HarnessCrimp,
                Action::HarnessSample,
                Action::HarnessTest,
                Action::HarnessRework,
                Action::HarnessRelease,
            ]
            .iter()
            .all(|a| self.capabilities.contains(a))
    }

    fn runtime_model(
        &self,
    ) -> anyhow::Result<crate::warehouse_calendar::Scheduled<Box<dyn mom_des::Model>>> {
        let model = simulation::load_model(&self.model, self.model_version, &self.model_parameters)
            .map_err(anyhow::Error::msg)?;
        Ok(crate::warehouse_calendar::Scheduled::new(
            model,
            self.warehouse_calendar.clone(),
        ))
    }

    fn dispatch_rejection(
        &self,
        settings: Option<&RunSettings>,
        action: Action,
        args: &Map<String, Value>,
        clock: u64,
    ) -> anyhow::Result<Option<Value>> {
        if let Some(topology) = &self.production_flow
            && let Some(field) = production_settings::dispatch_field(action)
            && let Some(center) = args.get(field).and_then(Value::as_str)
            && !topology.contains_work_center(center)
        {
            return Ok(Some(reject("WORK_CENTER_UNAVAILABLE", field).json()));
        }
        match settings {
            Some(settings) => settings.dispatch_rejection(action, args, clock),
            None => Ok(None),
        }
    }

    /// Date the orders that have arrived so far, for plans that promise arrivals.
    fn register_arrival_dues(&mut self, events: &[mom_des::Event]) {
        if let Some(plan) = &mut self.analysis_plan {
            plan.register_arrivals(
                ARRIVAL_ORDER_PREFIX,
                events
                    .iter()
                    .filter(|event| event.kind == ORDER_ARRIVAL_EVENT)
                    .map(|event| (event.cursor, event.minute)),
            );
        }
    }

    fn equipment_calendar(
        &self,
        settings: Option<&RunSettings>,
        clock: u64,
    ) -> anyhow::Result<BTreeMap<String, Calendar>> {
        let Some(config) = &self.equipment_facts else {
            return Ok(BTreeMap::new());
        };
        let topology = self.production_flow.as_ref().expect("equipment topology");
        config
            .devices
            .keys()
            .map(|asset| {
                let center = topology.device_center(asset).expect("validated equipment");
                let off_shift = settings
                    .map(|settings| settings.off_shift(center, clock))
                    .transpose()?
                    .unwrap_or_default();
                let planned_stop = self
                    .analysis_plan
                    .as_ref()
                    .and_then(|plan| plan.stops(asset))
                    .is_some_and(|windows| {
                        windows
                            .iter()
                            .any(|window| (window.start_minute..window.end_minute).contains(&clock))
                    });
                Ok((
                    asset.clone(),
                    Calendar {
                        planned_stop,
                        off_shift,
                    },
                ))
            })
            .collect()
    }

    fn project_timed_operations(
        &self,
        tx: &Transaction<'_>,
        run: &str,
        settings: Option<&RunSettings>,
        minute: i64,
        state: &mut Simulation,
    ) -> anyhow::Result<Result<(), &'static str>> {
        let setup = self.manufacturing.as_ref().expect("timed manufacturing");
        let dispatch_rejection = |args: &Map<String, Value>| {
            self.dispatch_rejection(settings, Action::DispatchOperation, args, minute as u64)
        };
        let completion_clock = if state.equipment.is_some() {
            (minute as u64).saturating_sub(1)
        } else {
            minute as u64
        };
        let completion_rejection = |args: &Map<String, Value>| {
            self.dispatch_rejection(settings, Action::DispatchOperation, args, completion_clock)
        };
        use simulation::TimedOperation;
        let mut equipment_work = BTreeSet::new();
        for (operation, duration) in [
            (TimedOperation::Machining, setup.machining_duration_minutes),
            (TimedOperation::Assembly, setup.assembly_duration_minutes),
            (
                TimedOperation::Inspection,
                setup
                    .automatic_inspection
                    .as_ref()
                    .map(|inspection| inspection.duration_minutes),
            ),
        ] {
            if duration.is_none() {
                continue;
            }
            let projection = crate::mes::project_operation_completions(
                tx,
                run,
                setup,
                &self.work_orders,
                minute,
                state.timeline.event_cursor() + 1,
                operation,
                &completion_rejection,
                self.process_sampling
                    .as_ref()
                    .and_then(|c| c.inspection_point()),
            )?;
            if operation == TimedOperation::Machining {
                equipment_work = projection.worked;
            }
            if let Err(code) = state
                .record_operation_completions(operation, projection.completions)
                .and_then(|()| state.record_quality_facts(projection.quality))
            {
                return Ok(Err(code));
            }
        }
        let mut current_setup;
        let setup = if state.equipment.is_some() {
            if let Err(code) = state.record_equipment_work(equipment_work) {
                return Ok(Err(code));
            }
            crate::mes::project_equipment(
                tx,
                run,
                setup,
                &self.work_orders,
                &state.timeline.events,
            )?;
            let calendar = self.equipment_calendar(settings, minute as u64)?;
            current_setup = setup.clone();
            current_setup.unavailable_devices = state
                .equipment
                .as_ref()
                .expect("equipment monitor")
                .unavailable(minute as u64, &calendar);
            &current_setup
        } else {
            setup
        };
        crate::mes::project_operation_starts(
            tx,
            run,
            setup,
            &self.work_orders,
            minute,
            dispatch_rejection,
        )?;
        if let Some(config) = &self.equipment_facts {
            let activity = crate::mes::equipment_activity(
                tx,
                run,
                setup,
                &self.work_orders,
                config,
                minute as u64,
            )?;
            if let Err(code) = state.record_equipment_states(activity) {
                return Ok(Err(code));
            }
        }
        if self.work_order_stages == Some(true) {
            let stages = crate::mes::work_order_stages(
                tx,
                run,
                setup,
                &self.work_orders,
                minute as u64,
                &|center| {
                    settings.map_or(Ok(false), |settings| {
                        settings.off_shift(center, minute as u64)
                    })
                },
            )?;
            if let Err(code) = state.record_work_order_stages(stages) {
                return Ok(Err(code));
            }
        }
        crate::mes::flow_evidence::project(
            tx,
            run,
            setup,
            &self.work_orders,
            self.analysis_plan.as_ref(),
            state,
        )?;
        Ok(Ok(()))
    }

    fn factory_fingerprint(
        &self,
        parameters: Value,
        settings: Option<&RunSettings>,
    ) -> anyhow::Result<String> {
        let Value::Object(mut definition) = serde_json::to_value(self)? else {
            unreachable!("scenario definition serializes as an object");
        };
        for key in ["scenario_id", "version", "title"] {
            definition.remove(key);
        }
        definition.insert("model_parameters".into(), parameters);
        let mut factory =
            json!({"definition":definition,"settings":settings.map(RunSettings::factory_settings)});
        factory.sort_all_objects();
        let digest = Sha256::digest(serde_json::to_vec(&factory)?);
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(format!("factory-v1:sha256:{hex}"))
    }

    fn issued_report_inputs(&self) -> bool {
        self.manufacturing
            .as_ref()
            .is_some_and(|setup| setup.issued_report_inputs)
            || self
                .assembly
                .as_ref()
                .is_some_and(|setup| setup.issued_report_inputs)
    }
}

const fn model_version() -> u32 {
    1
}

#[derive(Clone)]
struct DesktopScope {
    harness_route: bool,
    run: String,
    domains: mom_mcp::mes_world::DesktopDomains,
    trend: bool,
}

#[derive(Clone)]
pub struct Scenarios {
    db: PathBuf,
    production: Option<Source>,
    read_only_run: Option<String>,
    quality_reads: bool,
    desktop_scope: Option<DesktopScope>,
}

pub struct Rejection {
    code: &'static str,
    field: String,
}

impl Rejection {
    pub(crate) fn json(self) -> Value {
        json!({"ok":false,"code":self.code,"field":self.field})
    }
}

pub(crate) fn reject(code: &'static str, field: &'static str) -> Rejection {
    Rejection {
        code,
        field: field.into(),
    }
}

fn control_rejection(error: crate::run_control::ControlError) -> Rejection {
    match error {
        crate::run_control::ControlError::Invalid(field) => Rejection::invalid(field),
        crate::run_control::ControlError::Code(code, field) => reject(code, field),
    }
}

impl Rejection {
    pub fn invalid(field: &str) -> Self {
        Self {
            code: "INVALID_ARGUMENT",
            field: field.into(),
        }
    }
}

pub(crate) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn explicit_time(value: &Value, path: &str) -> Option<String> {
    match value {
        Value::Object(fields) => fields.iter().find_map(|(name, value)| {
            let key = name.replace(['_', '-'], "").to_ascii_lowercase();
            let field = format!("{path}.{name}");
            if matches!(
                key.as_str(),
                "occurredat"
                    | "eventtime"
                    | "atminute"
                    | "timestamp"
                    | "timeline"
                    | "startminute"
                    | "scheduledat"
                    | "dueat"
            ) {
                Some(field)
            } else {
                explicit_time(value, &field)
            }
        }),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .find_map(|(index, value)| explicit_time(value, &format!("{path}[{index}]"))),
        _ => None,
    }
}

fn parse_definition(source: &str) -> anyhow::Result<Definition> {
    let raw: Value = serde_json::from_str(source)?;
    if let Some(field) = explicit_time(&raw, "$") {
        anyhow::bail!("explicit event timestamps are not supported at {field}");
    }
    let definition: Definition = serde_json::from_value(raw)?;
    anyhow::ensure!(identifier(&definition.scenario_id), "invalid scenario_id");
    anyhow::ensure!(definition.version > 0, "invalid version");
    anyhow::ensure!(
        !definition.title.trim().is_empty() && definition.title.len() <= 160,
        "invalid title"
    );
    anyhow::ensure!(identifier(&definition.model), "invalid model");
    if let Some(topology) = &definition.production_flow {
        topology.validate()?;
    }
    if let Some(plan) = &definition.warehouse_plan {
        plan.validate(definition.manufacturing.as_ref())?;
    }
    if let Some(plan) = &definition.analysis_plan {
        plan.validate()?;
        crate::shift_capacity::Registration::validate_all(
            &plan.shift_capacity,
            definition.production_flow.as_ref(),
        )?;
        let policy = definition
            .warehouse_plan
            .as_ref()
            .and_then(|warehouse| warehouse.stock_policy.as_ref());
        plan.validate_capacity_units(|product| policy?.unit(product))?;
    }
    if let Some(config) = &definition.process_sampling {
        config.validate()?;
        if config.inspection_point().is_some() {
            anyhow::ensure!(
                definition
                    .manufacturing
                    .as_ref()
                    .filter(|s| s.machining_duration_minutes.is_some())
                    .and_then(|s| s.automatic_inspection.as_ref())
                    .and_then(|i| i.quality_facts.as_ref())
                    .and_then(|q| q.sampling_v1.as_ref())
                    .is_some(),
                "diameter_shift_um requires timed machining and sampling_v1"
            );
        }
    }
    if let Some(setup) = &definition.manufacturing
        && let Some(config) = &setup.flow_evidence
    {
        anyhow::ensure!(
            setup.automatic_inspection.is_some() && definition.work_order_stages == Some(true),
            "flow_evidence requires automatic inspection and work_order_stages"
        );
        config.validate(
            definition
                .equipment_facts
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("flow_evidence requires equipment facts"))?,
        )?;
    }
    if let Some(config) = &definition.equipment_facts {
        let (Some(setup), Some(topology)) =
            (&definition.manufacturing, &definition.production_flow)
        else {
            anyhow::bail!("equipment facts require timed CNC production and a topology");
        };
        anyhow::ensure!(
            definition.model == mom_model_cnc::ID
                && definition.model_parameters.get("alarm_enabled") == Some(&json!(false))
                && !definition.model_parameters.contains_key("asset")
                && setup.equipment_events
                && setup.strict_dispatch
                && setup.auto_start_arrivals
                && setup.machining_duration_minutes.is_some()
                && !definition.capabilities.contains(&Action::SetEquipment),
            "equipment facts require timed CNC production with component-driven equipment events"
        );
        let eligible = topology.device_pool();
        let eligible = setup
            .work_centers
            .iter()
            .map(|centers| &centers[0])
            .flat_map(|center| {
                std::iter::once(center)
                    .chain(setup.alternate_centers.get(center).into_iter().flatten())
            })
            .filter_map(|center| eligible.get(center))
            .flatten()
            .map(String::as_str)
            .collect();
        config.validate(&eligible)?;
    }
    if definition.model == mom_model_cnc::ID
        && let Some(asset) = definition
            .model_parameters
            .get("asset")
            .and_then(Value::as_str)
    {
        anyhow::ensure!(
            definition.manufacturing.as_ref().is_some_and(|setup| {
                setup.equipment_events
                    && setup.strict_dispatch
                    && setup.work_centers.as_ref().is_some_and(|centers| {
                        definition.production_flow.as_ref().is_some_and(|topology| {
                            topology.device_pool().iter().any(|(center, devices)| {
                                crate::mes::eligible_center(setup, &centers[0], center)
                                    && devices.iter().any(|device| device == asset)
                            })
                        })
                    })
            }),
            "CNC asset must identify an eligible machining device in an equipment-enabled topology"
        );
    }
    if let Some(calendar) = &definition.warehouse_calendar {
        calendar.validate()?;
    }
    anyhow::ensure!(definition.event_rules.len() <= 64, "too many event_rules");
    for (index, rule) in definition.event_rules.iter().enumerate() {
        anyhow::ensure!(
            identifier(&rule.event),
            "invalid event_rules[{index}].event"
        );
        anyhow::ensure!(
            definition.equipment_facts.is_none()
                || !matches!(
                    rule.event.as_str(),
                    equipment_facts::STATE_CHANGES
                        | equipment_facts::CALENDAR_BOUNDARIES
                        | equipment_facts::STOPPED
                        | equipment_facts::REPAIR_STARTED
                        | equipment_facts::REPAIR_COMPLETED
                ),
            "event_rules[{index}].event is reserved for equipment facts"
        );
        anyhow::ensure!(
            rule.event != crate::warehouse_calendar::EVENT,
            "event_rules[{index}].event is reserved for the warehouse calendar"
        );
        anyhow::ensure!(
            !planning_facts::EVENTS.contains(&rule.event.as_str()),
            "event_rules[{index}].event is reserved for planning interventions"
        );
        anyhow::ensure!(rule.delay.valid(), "invalid event_rules[{index}].delay");
    }
    let orders = &definition.work_orders;
    anyhow::ensure!(
        !orders.is_empty() && orders.iter().all(|id| identifier(id)),
        "invalid work_orders"
    );
    anyhow::ensure!(
        orders
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == orders.len(),
        "duplicate work_orders"
    );
    anyhow::ensure!(
        definition.order_arrival_template.is_some()
            || definition
                .analysis_plan
                .as_ref()
                .is_none_or(|plan| !plan.promises_arrivals()),
        "arrival due lead minutes require automatic order arrivals"
    );
    if let Some(template) = &definition.order_arrival_template {
        anyhow::ensure!(
            definition.production_flow.is_some()
                && definition.model == mom_model_cnc::ID
                && definition.manufacturing.is_some()
                && definition.assembly.is_none()
                && definition.smt.is_none()
                && definition.fabrication.is_none(),
            "order arrival requires a CNC manufacturing topology"
        );
        anyhow::ensure!(orders.contains(template), "unknown order arrival template");
        anyhow::ensure!(
            orders
                .iter()
                .all(|order| !order.starts_with(ARRIVAL_ORDER_PREFIX)),
            "reserved arrival work order identifier"
        );
        anyhow::ensure!(
            definition
                .event_rules
                .iter()
                .filter(|rule| rule.event == ORDER_ARRIVAL_EVENT)
                .count()
                == 1,
            "order arrival requires one {ORDER_ARRIVAL_EVENT} rule"
        );
    }
    anyhow::ensure!(
        !definition.planning_interventions
            || (definition.order_arrival_template.is_some()
                && definition
                    .manufacturing
                    .as_ref()
                    .is_some_and(|setup| setup.auto_start_arrivals)
                && definition
                    .capabilities
                    .contains(&Action::SetDispatchPriority)),
        "planning interventions require CNC automatic arrivals and dispatch priority"
    );
    for (batch, order) in &definition.materials {
        anyhow::ensure!(identifier(batch), "invalid materials batch {batch}");
        anyhow::ensure!(
            orders.contains(order),
            "materials.{batch} references unknown work order {order}"
        );
    }
    anyhow::ensure!(
        definition
            .capabilities
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == definition.capabilities.len(),
        "duplicate capabilities"
    );
    anyhow::ensure!(
        definition.event_rules.iter().all(|rule| {
            !crate::quality_facts::internal_event(&rule.event)
                && rule.event != crate::quality_facts::FIRST_ARTICLE_FAILED
        }),
        "quality observations are emitted by committed inspections"
    );
    if let Some(setup) = &definition.manufacturing {
        anyhow::ensure!(
            !setup.first_article_facts || setup.machining_inspections,
            "first article facts require machining inspections"
        );
        if let Some(inspection) = &setup.automatic_inspection {
            anyhow::ensure!(
                (1..=mom_des::MAX_STEP_MINUTES).contains(&inspection.duration_minutes)
                    && inspection.reject_every.is_none_or(|interval| interval > 0)
                    && inspection.quality_facts.as_ref().is_none_or(|facts| {
                        facts.valid(inspection.duration_minutes) && setup.auto_start_arrivals
                    })
                    && identifier(&inspection.item_id)
                    && inspection.revision > 0
                    && crate::inventory::LOCATIONS.contains(&inspection.location.as_str())
                    && setup.assembly_duration_minutes.is_some()
                    && !definition.capabilities.contains(&Action::CloseOrder)
                    && setup.work_centers.as_ref().is_some_and(|centers| {
                        definition.production_flow.as_ref().is_some_and(|topology| {
                            topology.device_pool().contains_key(&centers[2])
                        })
                    })
                    && definition
                        .event_rules
                        .iter()
                        .all(|rule| rule.event != simulation::INSPECTION_COMPLETED_EVENT),
                "automatic inspection requires an assembly flow, an inspection device and a valid finished item and location"
            );
        }
        if let Some(duration) = setup.assembly_duration_minutes {
            anyhow::ensure!(
                (1..=mom_des::MAX_STEP_MINUTES).contains(&duration)
                    && setup.machining_duration_minutes.is_some()
                    && !setup.wip_movements
                    && !setup.operation_genealogy
                    && setup.work_centers.as_ref().is_some_and(|centers| {
                        definition.production_flow.as_ref().is_some_and(|topology| {
                            topology.device_pool().contains_key(&centers[1])
                        })
                    })
                    && definition
                        .event_rules
                        .iter()
                        .all(|rule| rule.event != simulation::ASSEMBLY_COMPLETED_EVENT),
                "automatic assembly requires automatic machining, a configured assembly device and standard CNC work in process"
            );
        }
        if let Some(duration) = setup.machining_duration_minutes {
            anyhow::ensure!(
                (1..=mom_des::MAX_STEP_MINUTES).contains(&duration)
                    && setup.auto_start_arrivals
                    && !setup.machining_inspections
                    && definition
                        .event_rules
                        .iter()
                        .all(|rule| rule.event != simulation::MACHINING_COMPLETED_EVENT),
                "automatic machining completion requires a positive duration, standard inspection flow and an unreserved event rule"
            );
        }
        anyhow::ensure!(
            setup.arrival_lot_sizes.is_empty()
                || (setup.auto_start_arrivals
                    && setup.machining_duration_minutes.is_some()
                    && setup.arrival_lot_sizes.len() <= 32
                    && setup
                        .arrival_lot_sizes
                        .iter()
                        .all(|quantity| (1..=crate::mes::QUANTITY).contains(quantity))),
            "manufacturing.arrival_lot_sizes requires automatic CNC and 1 to 10 pieces per order"
        );
        if let Some(handling) = &setup.handling {
            anyhow::ensure!(
                setup.auto_start_arrivals
                    && setup.assembly_duration_minutes.is_some()
                    && setup.automatic_inspection.is_some()
                    && [handling.to_assembly_minutes, handling.to_inspection_minutes]
                        .into_iter()
                        .all(|minutes| (1..=mom_des::MAX_STEP_MINUTES).contains(&minutes)),
                "manufacturing.handling requires automatic assembly and inspection and positive minutes"
            );
        }
        if let Some(mix) = &setup.product_mix {
            anyhow::ensure!(
                setup.auto_start_arrivals && setup.automatic_inspection.is_some(),
                "manufacturing.product_mix requires automatic arrivals and inspection"
            );
            mix.validate()?;
        }
        if setup.auto_start_arrivals {
            anyhow::ensure!(
                definition.order_arrival_template.is_some()
                    && setup.strict_dispatch
                    && !setup.issued_report_inputs
                    && setup.qualified_tools.is_empty()
                    && !definition.capabilities.contains(&Action::GetOrderSnapshot)
                    && setup.work_centers.as_ref().is_some_and(|centers| {
                        definition.production_flow.as_ref().is_some_and(|topology| {
                            topology.device_pool().contains_key(&centers[0])
                        })
                    }),
                "automatic start requires an arrival template, a machining device and the standard CNC material flow"
            );
        }
        anyhow::ensure!(
            setup
                .work_centers
                .as_ref()
                .is_none_or(|centers| centers.iter().all(|id| identifier(id))),
            "invalid manufacturing work center"
        );
        anyhow::ensure!(
            setup.initial_stock <= 1_000_000,
            "manufacturing.initial_stock exceeds the supported range"
        );
        anyhow::ensure!(
            setup
                .raw_receipt_quantity
                .is_none_or(|quantity| (1..=1_000_000).contains(&quantity)),
            "manufacturing.raw_receipt_quantity must be 1 to 1000000"
        );
        anyhow::ensure!(
            definition.materials.contains_key("LOT-1"),
            "manufacturing requires materials.LOT-1"
        );
    }
    simulation::load_model(
        &definition.model,
        definition.model_version,
        &definition.model_parameters,
    )
    .map_err(|reason| anyhow::anyhow!("model configuration: {reason}"))?;
    if let Some(setup) = &definition.smt {
        anyhow::ensure!(
            !setup.shared_material
                || definition.capabilities.contains(&Action::SmtRework) == setup.shared_rework,
            "shared SMT rework requires issued replacement material"
        );
        anyhow::ensure!(
            definition
                .capabilities
                .contains(&Action::SmtGetRecallImpact)
                == setup.recall_impact
                && (!setup.recall_impact || definition.capabilities.contains(&Action::SmtIsolate)),
            "SMT recall impact requires isolation"
        );
        anyhow::ensure!(
            definition.capabilities.contains(&Action::SmtReviewAoi) == setup.aoi_review
                && (!setup.aoi_review
                    || [Action::SmtAoi, Action::SmtSplit, Action::SmtFinish]
                        .iter()
                        .all(|action| definition.capabilities.contains(action))),
            "SMT AOI review requires inspection, board split and finish"
        );
        anyhow::ensure!(
            definition.capabilities.contains(&Action::SmtSpliceReel) == setup.spliced_placement,
            "SMT splice capability requires spliced placement"
        );
        anyhow::ensure!(
            !setup.shared_material
                || (definition.capabilities.contains(&Action::GetOrderSnapshot)
                    && definition
                        .capabilities
                        .contains(&Action::IssueMaterialToOperation)
                    && !definition.capabilities.iter().any(|action| matches!(
                        action,
                        Action::SmtRelease | Action::ReturnUnusedMaterial
                    ))
                    && (!definition
                        .capabilities
                        .contains(&Action::ReverseInventoryMovement)
                        || (definition.partial_lot_transfers
                            && !definition.receipt_reversals
                            && !definition.operation_material_reversals))),
            "shared SMT inventory requires frozen order release and placement-only consumption"
        );
        setup.validate(
            &definition.work_orders,
            &definition.model,
            &definition.model_parameters,
        )?;
    }
    anyhow::ensure!(
        definition.smt.is_some()
            || !definition
                .capabilities
                .iter()
                .any(|action| crate::smt::TOOLS.iter().any(|tool| tool.0 == *action)),
        "SMT capabilities require smt setup"
    );
    if let Some(setup) = &definition.assembly {
        setup.validate(
            &definition.work_orders,
            &definition.model,
            &definition.model_parameters,
        )?;
    }
    anyhow::ensure!(
        definition.assembly.is_some()
            || !definition
                .capabilities
                .iter()
                .any(|action| crate::assembly::TOOLS.iter().any(|tool| tool.0 == *action)),
        "assembly capabilities require assembly setup"
    );
    if let Some(setup) = definition.fabrication {
        anyhow::ensure!(
            setup.model() == definition.model,
            "fabrication setup requires its registered model"
        );
        anyhow::ensure!(
            setup != crate::fabrication::Setup::WireHarnessBatches
                || definition.work_orders.len() == 1,
            "batch cutting requires exactly one work order"
        );
    }
    anyhow::ensure!(
        !definition.capabilities.contains(&Action::ReleaseWorkOrder)
            || definition.assembly.is_some()
            || definition.manufacturing.is_some()
            || definition
                .smt
                .as_ref()
                .is_some_and(|setup| setup.shared_material),
        "work order release requires assembly, manufacturing, or shared SMT setup"
    );
    anyhow::ensure!(
        (!definition.capabilities.contains(&Action::CreateWorkOrder)
            && !definition.capabilities.contains(&Action::UpdateDraftOrder))
            || (definition.capabilities.contains(&Action::CreateWorkOrder)
                && definition.capabilities.contains(&Action::ReleaseWorkOrder)),
        "draft capabilities require work order creation and release"
    );
    anyhow::ensure!(
        !definition.capabilities.contains(&Action::ReleaseWorkOrders)
            || definition.capabilities.contains(&Action::ReleaseWorkOrder),
        "batch release requires single work order release"
    );
    anyhow::ensure!(
        !definition
            .capabilities
            .iter()
            .any(|action| matches!(action, Action::HoldWorkOrder | Action::ResumeWorkOrder))
            || [
                Action::HoldWorkOrder,
                Action::ResumeWorkOrder,
                Action::ReleaseWorkOrder
            ]
            .iter()
            .all(|action| definition.capabilities.contains(action)),
        "work order hold and resume require both commands and work order release"
    );
    anyhow::ensure!(
        !definition.capabilities.iter().any(|action| matches!(
            action,
            Action::CancelWorkOrder | Action::CompleteWorkOrder | Action::CloseWorkOrder
        )) || (definition.capabilities.contains(&Action::ReleaseWorkOrder)
            && !definition.capabilities.contains(&Action::CloseOrder)),
        "terminal actions require work order release and exclude legacy close"
    );
    anyhow::ensure!(
        !definition.capabilities.iter().any(|action| matches!(
            action,
            Action::ListOperations | Action::GetOperation | Action::ListDispatchQueue
        )) || definition.assembly.is_some()
            || definition.manufacturing.is_some(),
        "operation queries require assembly or manufacturing setup"
    );
    anyhow::ensure!(
        !definition
            .capabilities
            .contains(&Action::SetDispatchPriority)
            || (definition.capabilities.contains(&Action::DispatchOperation)
                && (definition.assembly.is_some()
                    || definition.manufacturing.as_ref().is_some_and(|setup| setup
                        .strict_dispatch
                        && setup.work_centers.is_some()))),
        "shared dispatch requires assembly or configured manufacturing work centers"
    );
    anyhow::ensure!(
        !definition.capabilities.contains(&Action::ReassignOperation)
            || (definition.capabilities.contains(&Action::DispatchOperation)
                && (definition
                    .assembly
                    .as_ref()
                    .is_some_and(|setup| setup.exclusive_dispatch)
                    || definition.manufacturing.as_ref().is_some_and(|setup| setup
                        .strict_dispatch
                        && setup.work_centers.is_some()
                        && !setup.alternate_centers.is_empty()
                        && setup
                            .alternate_centers
                            .iter()
                            .all(|(center, alternates)| identifier(center)
                                && alternates.iter().all(|alternate| identifier(alternate)))))),
        "resource reassignment requires exclusive dispatch and valid work centers"
    );
    anyhow::ensure!(
        !definition.capabilities.iter().any(|action| matches!(
            action,
            Action::PostOperationReport
                | Action::ListOperationReports
                | Action::ReverseOperationReport
                | Action::CompleteOperation
        )) || ((definition.manufacturing.is_some() || definition.assembly.is_some())
            && !definition.capabilities.contains(&Action::AssemblyBuild)
            && !definition.capabilities.contains(&Action::ReportOperation)
            && !definition.capabilities.contains(&Action::ReverseReport)),
        "public operation actuals require manufacturing or assembly and exclude legacy write commands"
    );
    anyhow::ensure!(
        !definition
            .capabilities
            .contains(&Action::GetAssemblyAsBuilt)
            || (definition
                .assembly
                .as_ref()
                .is_some_and(|setup| setup.configuration_bom && setup.issued_report_inputs)
                && definition
                    .capabilities
                    .contains(&Action::PostOperationReport)),
        "assembly as-built history requires frozen definitions and recorded material inputs"
    );
    anyhow::ensure!(
        !definition
            .capabilities
            .contains(&Action::ReturnUnusedMaterial)
            || (definition.issued_report_inputs()
                && definition
                    .capabilities
                    .contains(&Action::IssueMaterialToOperation)
                && definition
                    .capabilities
                    .contains(&Action::PostOperationReport)),
        "operation material returns require recorded issue and report inputs"
    );
    anyhow::ensure!(
        !definition.operation_material_reversals
            || (definition.issued_report_inputs()
                && definition
                    .capabilities
                    .contains(&Action::ReturnUnusedMaterial)
                && definition
                    .capabilities
                    .contains(&Action::ReverseInventoryMovement)),
        "operation material reversals require recorded manufacturing inputs and returns"
    );
    anyhow::ensure!(
        !definition.capabilities.contains(&Action::GetWip)
            || (definition
                .manufacturing
                .as_ref()
                .is_some_and(|setup| setup.issued_report_inputs)
                && definition
                    .capabilities
                    .contains(&Action::PostOperationReport)),
        "work in process requires recorded operation output"
    );
    anyhow::ensure!(
        !definition
            .capabilities
            .iter()
            .any(|action| action.is_genealogy_action())
            || definition.capabilities.contains(&Action::MoveWip)
            || (definition
                .assembly
                .as_ref()
                .is_some_and(|setup| setup.issued_report_inputs)
                && definition
                    .capabilities
                    .contains(&Action::PostOperationReport))
            || definition
                .smt
                .as_ref()
                .is_some_and(|setup| setup.shared_material),
        "genealogy requires recorded material inputs"
    );
    anyhow::ensure!(
        !definition
            .capabilities
            .contains(&Action::ReverseWipMovement)
            || definition.capabilities.contains(&Action::MoveWip),
        "work in process movement reversal requires work in process movement"
    );
    anyhow::ensure!(
        !definition.capabilities.iter().any(|action| matches!(
            action,
            Action::SplitWip | Action::MergeWip | Action::ConsolidateWip
        )) || [
            Action::SplitWip,
            Action::MergeWip,
            Action::ReverseWipMovement,
            Action::ListGenealogyEdges
        ]
        .iter()
        .all(|action| definition.capabilities.contains(action)),
        "work in process split and merge require movement reversal and genealogy"
    );
    anyhow::ensure!(
        definition.capabilities.contains(&Action::SetOperationTool)
            == definition
                .manufacturing
                .as_ref()
                .is_some_and(|setup| !setup.qualified_tools.is_empty()),
        "operation tool setup requires qualified tools"
    );
    anyhow::ensure!(
        !definition
            .manufacturing
            .as_ref()
            .is_some_and(|setup| setup.machining_inspections)
            || ([
                Action::SetOperationTool,
                Action::PostOperationReport,
                Action::CompleteOperation,
                Action::CreateInspection,
                Action::CompleteInspection,
                Action::ActivateInspectionPlanRevision
            ]
            .iter()
            .all(|action| definition.capabilities.contains(action))
                && !definition.capabilities.contains(&Action::ReportOperation)),
        "machining inspections require tool setups, versioned inspections and controlled reporting"
    );
    anyhow::ensure!(
        definition.manufacturing.as_ref().is_none_or(|setup| {
            setup.equipment_center.as_ref().is_none_or(|center| {
                setup.equipment_events
                    && setup.machining_inspections
                    && setup.strict_dispatch
                    && setup.qualified_tools.contains_key(center)
                    && setup
                        .alternate_centers
                        .get(center)
                        .is_some_and(|alternates| {
                            alternates
                                .iter()
                                .any(|alternate| setup.qualified_tools.contains_key(alternate))
                        })
                    && setup
                        .work_centers
                        .as_ref()
                        .is_some_and(|centers| &centers[0] == center)
            })
        }),
        "equipment recovery requires a primary machining center and a qualified alternate"
    );
    anyhow::ensure!(
        !definition
            .manufacturing
            .as_ref()
            .is_some_and(|setup| setup.operation_genealogy)
            || [
                Action::CompleteCoating,
                Action::TraceSerialBackward,
                Action::TraceLotForward
            ]
            .iter()
            .all(|action| definition.capabilities.contains(action)),
        "operation genealogy requires coating and bilateral trace"
    );
    anyhow::ensure!(
        !definition.capabilities.contains(&Action::CompleteCoating)
            || definition.capabilities.contains(&Action::ConsolidateWip),
        "coating handoff requires work in process consolidation"
    );
    anyhow::ensure!(
        definition
            .capabilities
            .contains(&Action::ReceiveWorkOrderOutput)
            == definition
                .manufacturing
                .as_ref()
                .is_some_and(|setup| setup.finished_output_receipt)
            && (!definition
                .capabilities
                .contains(&Action::ReceiveWorkOrderOutput)
                || [
                    Action::CompleteWorkOrder,
                    Action::CloseWorkOrder,
                    Action::MoveWip,
                    Action::GetLot,
                    Action::GetStockBalance,
                    Action::ListGenealogyEdges,
                    Action::ReverseInventoryMovement
                ]
                .iter()
                .all(|action| definition.capabilities.contains(action))
                    && !definition.capabilities.contains(&Action::CloseOrder)),
        "finished output requires recorded WIP, inventory, genealogy and controlled work-order closure"
    );
    anyhow::ensure!(
        !definition
            .capabilities
            .contains(&Action::ReconcileWorkOrder)
            || definition.capabilities.contains(&Action::MoveWip),
        "work order reconciliation requires work in process movement"
    );
    anyhow::ensure!(
        definition.capabilities.contains(&Action::MoveWip)
            == definition
                .manufacturing
                .as_ref()
                .is_some_and(|setup| setup.wip_movements),
        "work in process movement must be enabled with downstream input validation"
    );
    anyhow::ensure!(
        !definition.capabilities.contains(&Action::MoveWip)
            || (definition.capabilities.contains(&Action::GetWip)
                && definition.capabilities.contains(&Action::GetOrderSnapshot)),
        "work in process movement requires a frozen operation route"
    );

    anyhow::ensure!(
        !definition
            .capabilities
            .contains(&Action::RequestMaintenance)
            || (definition
                .manufacturing
                .as_ref()
                .is_some_and(|setup| setup.equipment_events)
                && definition.model == "cnc_wear"
                && (definition.equipment_facts.is_some()
                    || definition.model_parameters.get("stop_on_alarm") == Some(&json!(true)))
                && !definition.capabilities.contains(&Action::SetEquipment)),
        "maintenance requires event-driven CNC equipment"
    );
    let has = |action| definition.capabilities.contains(&action);
    anyhow::ensure!(
        !has(Action::AssessEngineeringChange) || has(Action::GetOrderSnapshot),
        "engineering change assessment requires order snapshots"
    );
    anyhow::ensure!(
        !has(Action::GetOrderSnapshot)
            || ([
                Action::GetReleaseReadiness,
                Action::ReleaseWorkOrder,
                Action::CreateBomRevision,
                Action::CreateRouteRevision,
                Action::ActivateInspectionPlanRevision
            ]
            .into_iter()
            .all(has)
                && !has(Action::ReleaseOrder)
                && !has(Action::ReleaseWorkOrders)),
        "order snapshots require versioned definitions and single-order release"
    );
    for action in &definition.capabilities {
        if crate::fabrication::tools().any(|tool| tool.0 == *action) {
            anyhow::ensure!(
                definition
                    .fabrication
                    .is_some_and(|setup| setup.valid(&definition.model, *action)),
                "fabrication capability does not match setup"
            );
        }
    }
    Ok(definition)
}

fn posted_receipt_lots(
    tx: &Transaction<'_>,
    run: &str,
) -> anyhow::Result<Vec<crate::inventory_operations::PostedReceipt>> {
    let mut statement = tx.prepare(
        "SELECT s.lot, s.item, s.unit, s.quantity FROM stock_receipts s
         WHERE s.run=?1
           AND s.lot IS NOT NULL
           AND s.posted_cursor IS NOT NULL
           AND NOT EXISTS(
             SELECT 1 FROM stock_receipt_reversals r
             WHERE r.run=s.run AND r.receipt=s.receipt
           )",
    )?;
    let rows = statement.query_map([run], |row| {
        Ok(crate::inventory_operations::PostedReceipt {
            lot: row.get(0)?,
            item: row.get(1)?,
            unit: row.get(2)?,
            quantity: row.get(3)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

fn read_work_order(
    tx: &rusqlite::Transaction<'_>,
    run: &str,
    definition: &Definition,
    order: &str,
) -> anyhow::Result<Option<Value>> {
    if !definition.work_orders.iter().any(|id| id == order) {
        return Ok(None);
    }
    if let Some(setup) = &definition.assembly {
        return crate::assembly::status(tx, run, setup, order);
    }
    if let Some(setup) = &definition.smt {
        let status = crate::smt::work_order_status(tx, run, setup, order)?;
        return Ok(Some(
            json!({"ok":true,"run_id":run,"work_order":order,"status":status}),
        ));
    }
    if let Some(setup) = &definition.manufacturing {
        return crate::mes::order_status(tx, run, setup, &definition.work_orders, order);
    }
    Ok(Some(
        json!({"ok":true,"run_id":run,"work_order":order,"status":"planned"}),
    ))
}

impl Scenarios {
    pub fn new(db: PathBuf, production: Option<Source>) -> anyhow::Result<Self> {
        let store = Self {
            db,
            production,
            read_only_run: None,
            quality_reads: false,
            desktop_scope: None,
        };
        let mut conn = store.connect()?;
        // Commit the schema and built-in fixtures together before accepting requests.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let returns_existed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='stock_operation_returns')",
            [],
            |row| row.get(0),
        )?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS scenario_definitions (
                 id TEXT NOT NULL, version INTEGER NOT NULL, definition TEXT NOT NULL,
                 PRIMARY KEY (id, version)
             );
             CREATE TABLE IF NOT EXISTS scenario_runs (
                 id TEXT PRIMARY KEY, scenario TEXT NOT NULL, version INTEGER NOT NULL,
                 seed TEXT NOT NULL, closed INTEGER NOT NULL DEFAULT 0, cursor INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS scenario_run_settings (
                 run TEXT PRIMARY KEY REFERENCES scenario_runs(id),
                 snapshot TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS scenario_factory_fingerprints (
                 run TEXT PRIMARY KEY REFERENCES scenario_runs(id),
                 fingerprint TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS scenario_base_restores (
                 scope TEXT NOT NULL, idempotency_key TEXT NOT NULL,
                 source_run TEXT NOT NULL REFERENCES scenario_runs(id),
                 seed TEXT NOT NULL, receipt TEXT NOT NULL,
                 PRIMARY KEY (scope, idempotency_key)
             );
             CREATE TABLE IF NOT EXISTS scenario_holds (
                 run TEXT NOT NULL, batch TEXT NOT NULL, reason TEXT NOT NULL,
                 PRIMARY KEY (run, batch)
             );
             CREATE TABLE IF NOT EXISTS fabrication_runs (run TEXT PRIMARY KEY, state TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS assembly_runs (run TEXT PRIMARY KEY, state TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS smt_runs (run TEXT PRIMARY KEY, state TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS mes_runs (run TEXT PRIMARY KEY, state TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS des_runs (run TEXT PRIMARY KEY, state TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS scenario_created_orders (
                 run TEXT NOT NULL, id TEXT NOT NULL, template TEXT NOT NULL,
                 demand TEXT NOT NULL, serial TEXT,
                 PRIMARY KEY (run, id)
             );
             CREATE TABLE IF NOT EXISTS stock_receipt_inspections (
                 run TEXT NOT NULL, inspection TEXT NOT NULL, receipt TEXT NOT NULL,
                 PRIMARY KEY (run,inspection)
             );
             CREATE TABLE IF NOT EXISTS stock_receipt_releases (
                 run TEXT NOT NULL, receipt TEXT NOT NULL, inspection TEXT NOT NULL,
                 released_cursor INTEGER NOT NULL,
                 PRIMARY KEY (run,receipt)
             );
             CREATE TABLE IF NOT EXISTS stock_receipt_dispositions (
                 run TEXT NOT NULL, receipt TEXT NOT NULL, inspection TEXT NOT NULL,
                 decision TEXT NOT NULL CHECK(decision IN ('accept','reject')),
                 quantity INTEGER NOT NULL CHECK(quantity>0), cursor INTEGER NOT NULL,
                 PRIMARY KEY(run,receipt,inspection)
             );
             CREATE VIEW IF NOT EXISTS stock_receipt_disposition_summary AS
                 SELECT d.run AS disposition_run,d.receipt AS disposition_receipt,
                     CASE WHEN q.receipt IS NOT NULL THEN 0 ELSE s.quantity-SUM(d.quantity) END AS pending,
                     SUM(CASE WHEN d.decision='reject' THEN d.quantity ELSE 0 END) AS rejected
                 FROM stock_receipt_dispositions d
                 JOIN stock_receipts s ON s.run=d.run AND s.receipt=d.receipt
                 LEFT JOIN stock_receipt_releases q ON q.run=d.run AND q.receipt=d.receipt
                 GROUP BY d.run,d.receipt;
             CREATE TABLE IF NOT EXISTS stock_operation_issues (
                 run TEXT NOT NULL, reservation TEXT NOT NULL,
                 operation TEXT NOT NULL, work_center TEXT NOT NULL, issued_cursor INTEGER NOT NULL,
                 PRIMARY KEY(run,reservation)
             );
             CREATE TABLE IF NOT EXISTS stock_transfers (
                 run TEXT NOT NULL, transfer TEXT NOT NULL, lot TEXT NOT NULL,
                 source TEXT NOT NULL, destination TEXT NOT NULL, reason TEXT NOT NULL,
                 posted_cursor INTEGER, quantity INTEGER,
                 PRIMARY KEY(run,transfer)
             );
             CREATE TABLE IF NOT EXISTS stock_lot_splits (
                 run TEXT NOT NULL, transfer TEXT NOT NULL, child TEXT NOT NULL, amount INTEGER NOT NULL,
                 PRIMARY KEY(run,transfer), UNIQUE(run,child)
             );
             CREATE VIEW IF NOT EXISTS stock_lot_origins AS
                 SELECT run,receipt,item,revision,unit,quantity,requires_inspection,lot,supplier_lot,location,posted_cursor,
                     NULL AS parent_lot FROM stock_receipts
                 UNION ALL
                 SELECT t.run,s.receipt,s.item,s.revision,s.unit,p.amount,s.requires_inspection,p.child,s.supplier_lot,
                     t.destination,s.posted_cursor,s.lot
                 FROM stock_lot_splits p JOIN stock_transfers t ON t.run=p.run AND t.transfer=p.transfer
                 JOIN stock_receipts s ON s.run=t.run AND s.lot=t.lot WHERE t.posted_cursor IS NOT NULL;
             CREATE VIEW IF NOT EXISTS stock_position_lots AS
                 SELECT o.run,o.receipt,o.item,o.revision,o.unit,
                     o.quantity-COALESCE((SELECT SUM(p.amount) FROM stock_lot_splits p
                       JOIN stock_transfers t ON t.run=p.run AND t.transfer=p.transfer
                       WHERE t.run=o.run AND t.lot=o.lot AND t.posted_cursor IS NOT NULL
                       AND NOT EXISTS(SELECT 1 FROM stock_transfer_reversals r WHERE r.run=t.run AND r.original=t.transfer)),0) AS quantity,
                     o.requires_inspection,o.lot,o.supplier_lot,
                     COALESCE((SELECT t.destination FROM stock_whole_transfers t WHERE t.run=o.run AND t.lot=o.lot
                       AND t.posted_cursor IS NOT NULL
                       ORDER BY t.posted_cursor DESC LIMIT 1),o.location) AS location,o.posted_cursor,o.parent_lot
                 FROM stock_lot_origins o;
             CREATE VIEW IF NOT EXISTS stock_available_lots AS
                 SELECT s.* FROM stock_position_lots s WHERE NOT EXISTS(
                     SELECT 1 FROM stock_receipt_reversals r WHERE r.run=s.run AND r.receipt=s.receipt)
                 AND NOT EXISTS(SELECT 1 FROM stock_lot_splits p JOIN stock_transfer_reversals r
                     ON r.run=p.run AND r.original=p.transfer WHERE p.run=s.run AND p.child=s.lot);
             CREATE VIEW IF NOT EXISTS stock_inspected_lots AS
                 SELECT s.*,
                     CASE WHEN s.parent_lot IS NOT NULL THEN 0
                          WHEN d.disposition_receipt IS NOT NULL THEN d.pending
                          WHEN s.requires_inspection AND q.receipt IS NULL THEN s.quantity ELSE 0 END AS pending,
                     CASE WHEN s.parent_lot IS NOT NULL THEN 0 ELSE COALESCE(d.rejected,0) END AS rejected
                 FROM stock_available_lots s
                 LEFT JOIN stock_receipt_disposition_summary d ON d.disposition_run=s.run AND d.disposition_receipt=s.receipt
                 LEFT JOIN stock_receipt_releases q ON q.run=s.run AND q.receipt=s.receipt;
             CREATE VIEW IF NOT EXISTS stock_whole_transfers AS
                 SELECT t.* FROM stock_transfers t WHERE NOT EXISTS(SELECT 1 FROM stock_lot_splits p
                   WHERE p.run=t.run AND (p.transfer=t.transfer OR EXISTS(SELECT 1 FROM stock_transfer_reversals r
                      WHERE r.run=t.run AND r.reversal=t.transfer AND r.original=p.transfer)));
             CREATE TABLE IF NOT EXISTS stock_quality_holds (
                 run TEXT NOT NULL, hold TEXT NOT NULL, lot TEXT NOT NULL,
                 reason TEXT NOT NULL, held_cursor INTEGER NOT NULL,
                 release_reason TEXT, released_cursor INTEGER,
                 PRIMARY KEY(run,hold)
             );
             CREATE UNIQUE INDEX IF NOT EXISTS active_stock_quality_hold ON stock_quality_holds(run,lot)
                 WHERE released_cursor IS NULL;
             CREATE VIEW IF NOT EXISTS stock_scoped_lot_holds AS
                 SELECT run,lot AS batch FROM stock_quality_holds WHERE released_cursor IS NULL
                 UNION
                 SELECT o.run,o.lot FROM stock_lot_origins o JOIN stock_quality_holds h
                     ON h.run=o.run AND h.lot=o.parent_lot WHERE h.released_cursor IS NULL;
             CREATE VIEW IF NOT EXISTS stock_effective_lot_holds AS
                 SELECT run,batch FROM stock_lot_holds UNION SELECT run,batch FROM stock_scoped_lot_holds;
             CREATE VIEW IF NOT EXISTS stock_lot_holds AS
                 SELECT run,batch FROM scenario_holds
                 UNION
                 SELECT o.run,o.lot FROM stock_lot_origins o JOIN scenario_holds h
                     ON h.run=o.run AND h.batch=o.parent_lot;
             CREATE TABLE IF NOT EXISTS stock_receipt_reversals (
                 run TEXT NOT NULL, receipt TEXT NOT NULL, reversal TEXT NOT NULL,
                 reason TEXT NOT NULL, reversed_cursor INTEGER NOT NULL,
                 PRIMARY KEY(run,receipt), UNIQUE(run,reversal)
             );
             CREATE TABLE IF NOT EXISTS stock_transfer_reversals (
                 run TEXT NOT NULL, original TEXT NOT NULL, reversal TEXT NOT NULL,
                 PRIMARY KEY(run,original), UNIQUE(run,reversal)
             );
             CREATE INDEX IF NOT EXISTS stock_transfer_history ON stock_transfers(run,lot,posted_cursor);
             CREATE TABLE IF NOT EXISTS stock_operation_returns (
                 run TEXT NOT NULL, movement TEXT NOT NULL, reservation TEXT NOT NULL,
                 quantity INTEGER NOT NULL, reason TEXT NOT NULL, returned_cursor INTEGER NOT NULL,
                 PRIMARY KEY(run,movement)
             );
             CREATE INDEX IF NOT EXISTS stock_return_reservation ON stock_operation_returns(run,reservation);
             CREATE TABLE IF NOT EXISTS stock_operation_reversals (
                 run TEXT NOT NULL, kind TEXT NOT NULL, original TEXT NOT NULL, reversal TEXT NOT NULL,
                 reservation TEXT NOT NULL, lot TEXT NOT NULL, location TEXT NOT NULL,
                 quantity INTEGER NOT NULL, reason TEXT NOT NULL, reversed_cursor INTEGER NOT NULL,
                 PRIMARY KEY(run,kind,original), UNIQUE(run,reversal)
             );
             CREATE VIEW IF NOT EXISTS stock_effective_return_totals AS
                 SELECT t.run,t.reservation,SUM(t.quantity) AS quantity FROM stock_operation_returns t
                 WHERE NOT EXISTS(SELECT 1 FROM stock_operation_reversals r
                     WHERE r.run=t.run AND r.kind='return' AND r.original=t.movement)
                 GROUP BY t.run,t.reservation;
             CREATE TABLE IF NOT EXISTS stock_reservations (
                 run TEXT NOT NULL, reservation TEXT NOT NULL, work_order TEXT NOT NULL,
                 lot TEXT NOT NULL, quantity INTEGER NOT NULL, status TEXT NOT NULL,
                 PRIMARY KEY(run,reservation)
             );
             CREATE INDEX IF NOT EXISTS stock_reservation_lot ON stock_reservations (run,lot,status);
             CREATE INDEX IF NOT EXISTS stock_reservation_order ON stock_reservations (run,work_order,status);
             CREATE TABLE IF NOT EXISTS stock_usage_issues (
                 run TEXT NOT NULL, usage TEXT NOT NULL, lot TEXT NOT NULL,
                 location TEXT NOT NULL, quantity INTEGER NOT NULL CHECK(quantity>0),
                 cost_center TEXT NOT NULL, posted_cursor INTEGER NOT NULL,
                 PRIMARY KEY(run,usage,lot)
             );
             CREATE INDEX IF NOT EXISTS stock_usage_lot ON stock_usage_issues (run,lot);
             CREATE TABLE IF NOT EXISTS stock_receipts (
                 run TEXT NOT NULL, receipt TEXT NOT NULL, item TEXT NOT NULL,
                 revision INTEGER NOT NULL, unit TEXT NOT NULL, quantity INTEGER NOT NULL,
                 requires_inspection INTEGER NOT NULL, lot TEXT, supplier_lot TEXT,
                 location TEXT, posted_cursor INTEGER,
                 PRIMARY KEY (run,receipt), UNIQUE (run,lot)
             );
             CREATE TABLE IF NOT EXISTS stock_work_order_output (
                 run TEXT NOT NULL, receipt TEXT NOT NULL, work_order TEXT NOT NULL,
                 serial_numbers TEXT NOT NULL, settled INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY(run,receipt)
             );
             CREATE INDEX IF NOT EXISTS stock_work_order_output_order ON stock_work_order_output(run,work_order);
             CREATE TABLE IF NOT EXISTS order_definition_snapshots (
                 run TEXT NOT NULL, work_order TEXT NOT NULL, snapshot TEXT NOT NULL,
                 PRIMARY KEY(run,work_order)
             );
             CREATE TABLE IF NOT EXISTS master_routes (
                 run TEXT NOT NULL, item TEXT NOT NULL, revision INTEGER NOT NULL,
                 operations TEXT NOT NULL, status TEXT NOT NULL,
                 PRIMARY KEY (run,item,revision)
             );
             CREATE UNIQUE INDEX IF NOT EXISTS master_active_route
                 ON master_routes (run,item) WHERE status='active';
             CREATE TABLE IF NOT EXISTS master_boms (
                 run TEXT NOT NULL, item TEXT NOT NULL, revision INTEGER NOT NULL,
                 components TEXT NOT NULL, status TEXT NOT NULL,
                 PRIMARY KEY (run,item,revision)
             );
             CREATE UNIQUE INDEX IF NOT EXISTS master_active_bom
                 ON master_boms (run,item) WHERE status='active';
             CREATE TABLE IF NOT EXISTS master_items (
                 run TEXT NOT NULL, item TEXT NOT NULL, unit TEXT NOT NULL,
                 PRIMARY KEY (run,item)
             );
             CREATE TABLE IF NOT EXISTS master_item_sequences (
                 run TEXT PRIMARY KEY REFERENCES scenario_runs(id),
                 last_number INTEGER NOT NULL CHECK(last_number BETWEEN 1 AND 999999)
             );
             CREATE TABLE IF NOT EXISTS master_item_revisions (
                 run TEXT NOT NULL, item TEXT NOT NULL, revision INTEGER NOT NULL,
                 name TEXT NOT NULL, status TEXT NOT NULL,
                 PRIMARY KEY (run,item,revision)
             );
             CREATE UNIQUE INDEX IF NOT EXISTS master_item_active_revision
                 ON master_item_revisions (run,item) WHERE status='active';
             CREATE TABLE IF NOT EXISTS quality_inspection_plans (
                 run TEXT NOT NULL, plan TEXT NOT NULL, revision INTEGER NOT NULL,
                 specification TEXT NOT NULL, characteristics TEXT NOT NULL, status TEXT NOT NULL,
                 PRIMARY KEY (run, plan, revision), UNIQUE (run, specification)
             );
             CREATE UNIQUE INDEX IF NOT EXISTS quality_active_plan
                 ON quality_inspection_plans (run,plan) WHERE status='active';
             CREATE TABLE IF NOT EXISTS quality_inspections (
                 run TEXT NOT NULL, id TEXT NOT NULL, work_order TEXT NOT NULL,
                 specification_version TEXT NOT NULL,
                 PRIMARY KEY (run, id)
             );
             CREATE TABLE IF NOT EXISTS quality_machining_inspections (
                 run TEXT NOT NULL, inspection TEXT NOT NULL, report TEXT NOT NULL,
                 kind TEXT NOT NULL, PRIMARY KEY(run,inspection)
             );
             CREATE TABLE IF NOT EXISTS quality_measurements (
                 run TEXT NOT NULL, inspection TEXT NOT NULL, characteristic TEXT NOT NULL,
                 value REAL NOT NULL, unit TEXT NOT NULL, lower_limit REAL NOT NULL,
                 upper_limit REAL NOT NULL, passed INTEGER NOT NULL,
                 PRIMARY KEY (run, inspection, characteristic)
             );
             CREATE TABLE IF NOT EXISTS quality_inspection_results (
                 run TEXT NOT NULL, inspection TEXT NOT NULL, status TEXT NOT NULL,
                 PRIMARY KEY (run, inspection)
             );
             CREATE TABLE IF NOT EXISTS quality_nonconformances (
                 run TEXT NOT NULL, inspection TEXT NOT NULL, state TEXT NOT NULL,
                 PRIMARY KEY (run, inspection)
             );
             CREATE TABLE IF NOT EXISTS scenario_requests (
                 run TEXT NOT NULL, key TEXT NOT NULL, request TEXT NOT NULL, response TEXT NOT NULL,
                 PRIMARY KEY (run, key)
             );
             CREATE TABLE IF NOT EXISTS scenario_write_authorizations (
                 run TEXT NOT NULL, key TEXT NOT NULL, authorization_ref TEXT NOT NULL,
                 PRIMARY KEY (run, key)
             );
             CREATE TABLE IF NOT EXISTS scenario_advance_receipts (
                 run TEXT NOT NULL, minute INTEGER NOT NULL, response TEXT NOT NULL,
                 PRIMARY KEY (run, minute)
             );"
        )?;
        tx.execute_batch(crate::run_control::SCHEMA)?;
        tx.execute_batch(run_snapshots::SCHEMA)?;
        crate::process_sampling::ensure(&tx)?;
        tx.execute_batch(crate::quality_analysis::SCHEMA)?;
        tx.execute_batch(crate::planning::SCHEMA)?;
        tx.execute_batch(crate::warehouse::SCHEMA)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS stock_operation_return_recording (
                 run TEXT PRIMARY KEY, recorded INTEGER NOT NULL
             );",
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO stock_operation_return_recording(run, recorded)
             SELECT id, ?1 FROM scenario_runs",
            [i64::from(returns_existed)],
        )?;
        for source in [
            include_str!("../fixtures/cnc.json"),
            include_str!("../fixtures/cnc-manufacturing.json"),
            include_str!("../fixtures/cnc-public-orders.json"),
            include_str!("../fixtures/cnc-order-release.json"),
            include_str!("../fixtures/cnc-order-drafts.json"),
            include_str!("../fixtures/cnc-batch-release.json"),
            include_str!("../fixtures/cnc-order-hold.json"),
            include_str!("../fixtures/cnc-order-terminal.json"),
            include_str!("../fixtures/cnc-cross-shop.json"),
            include_str!("../fixtures/cnc-operation-reads.json"),
            include_str!("../fixtures/cnc-resource-dispatch.json"),
            include_str!("../fixtures/cnc-resource-occupancy.json"),
            include_str!("../fixtures/cnc-operation-lifecycle.json"),
            include_str!("../fixtures/cnc-operation-reports.json"),
            include_str!("../fixtures/cnc-des-recovery.json"),
            include_str!("../fixtures/cnc-inspections.json"),
            include_str!("../fixtures/assembly-inspections.json"),
            include_str!("../fixtures/cnc-inspection-results.json"),
            include_str!("../fixtures/assembly-inspection-results.json"),
            include_str!("../fixtures/cnc-quality-gates.json"),
            include_str!("../fixtures/assembly-quality-gates.json"),
            include_str!("../fixtures/cnc-inspection-plans.json"),
            include_str!("../fixtures/assembly-inspection-plans.json"),
            include_str!("../fixtures/cnc-item-revisions.json"),
            include_str!("../fixtures/assembly-item-revisions.json"),
            include_str!("../fixtures/cnc-bom-revisions.json"),
            include_str!("../fixtures/assembly-bom-revisions.json"),
            include_str!("../fixtures/cnc-route-revisions.json"),
            include_str!("../fixtures/wa-cnc.json"),
            include_str!("../fixtures/wa-cnc-equipment.json"),
            include_str!("../fixtures/assembly-route-revisions.json"),
            include_str!("../fixtures/cnc-order-snapshots.json"),
            include_str!("../fixtures/assembly-order-snapshots.json"),
            include_str!("../fixtures/cnc-receipts.json"),
            include_str!("../fixtures/assembly-receipts.json"),
            include_str!("../fixtures/cnc-receipt-quality.json"),
            include_str!("../fixtures/assembly-receipt-quality.json"),
            include_str!("../fixtures/cnc-reservations.json"),
            include_str!("../fixtures/assembly-reservations.json"),
            include_str!("../fixtures/cnc-operation-issues.json"),
            include_str!("../fixtures/cnc-report-inputs.json"),
            include_str!("../fixtures/cnc-unused-material-returns.json"),
            include_str!("../fixtures/cnc-stock-transfers.json"),
            include_str!("../fixtures/cnc-stock-transfer-reversal.json"),
            include_str!("../fixtures/cnc-receipt-reversal.json"),
            include_str!("../fixtures/cnc-operation-material-reversals.json"),
            include_str!("../fixtures/cnc-partial-lot-transfers.json"),
            include_str!("../fixtures/cnc-wip-output.json"),
            include_str!("../fixtures/cnc-wip-movement.json"),
            include_str!("../fixtures/cnc-wip-genealogy.json"),
            include_str!("../fixtures/cnc-wip-movement-reversal.json"),
            include_str!("../fixtures/cnc-wip-split-merge.json"),
            include_str!("../fixtures/cnc-finished-output-receipt.json"),
            include_str!("../fixtures/cnc-work-order-reconciliation.json"),
            include_str!("../fixtures/cnc-full-order-reconciliation.json"),
            include_str!("../fixtures/cnc-lot-quality-scope.json"),
            include_str!("../fixtures/cnc-cross-source-wip.json"),
            include_str!("../fixtures/cnc-coating-handoff.json"),
            include_str!("../fixtures/cnc-tool-setup.json"),
            include_str!("../fixtures/cnc-machining-inspections.json"),
            include_str!("../fixtures/cnc-device-recovery.json"),
            include_str!("../fixtures/cnc-receipt-disposition.json"),
            include_str!("../fixtures/cnc-operation-genealogy.json"),
            include_str!("../fixtures/assembly-operation-issues.json"),
            include_str!("../fixtures/assembly-materials.json"),
            include_str!("../fixtures/assembly-closed-loop.json"),
            include_str!("../fixtures/assembly-configuration-bom.json"),
            include_str!("../fixtures/assembly-qualified-substitute.json"),
            include_str!("../fixtures/assembly-as-built.json"),
            include_str!("../fixtures/assembly-versioned-test.json"),
            include_str!("../fixtures/assembly-partial-lot-transfers.json"),
            include_str!("../fixtures/assembly-operation-reports.json"),
            include_str!("../fixtures/assembly-operation-lifecycle.json"),
            include_str!("../fixtures/assembly-resource-occupancy.json"),
            include_str!("../fixtures/assembly-resource-dispatch.json"),
            include_str!("../fixtures/assembly-operation-reads.json"),
            include_str!("../fixtures/assembly-order-terminal.json"),
            include_str!("../fixtures/assembly-order-hold.json"),
            include_str!("../fixtures/assembly-batch-release.json"),
            include_str!("../fixtures/assembly-shortage-batch-release.json"),
            include_str!("../fixtures/assembly-order-drafts.json"),
            include_str!("../fixtures/assembly-order-release.json"),
            include_str!("../fixtures/assembly-shortage-order-release.json"),
            include_str!("../fixtures/cnc-shortage.json"),
            include_str!("../fixtures/cnc-lot.json"),
            include_str!("../fixtures/smt.json"),
            include_str!("../fixtures/smt-production.json"),
            include_str!("../fixtures/smt-shared-ledger.json"),
            include_str!("../fixtures/smt-lot-holds.json"),
            include_str!("../fixtures/smt-split-reels.json"),
            include_str!("../fixtures/smt-spliced-placement.json"),
            include_str!("../fixtures/smt-aoi-review.json"),
            include_str!("../fixtures/smt-recall-impact.json"),
            include_str!("../fixtures/smt-shared-rework.json"),
            include_str!("../fixtures/assembly.json"),
            include_str!("../fixtures/assembly-production.json"),
            include_str!("../fixtures/assembly-public-orders.json"),
            include_str!("../fixtures/assembly-shortage.json"),
            include_str!("../fixtures/assembly-release-readiness.json"),
            include_str!("../fixtures/assembly-shortage-readiness.json"),
            include_str!("../fixtures/sheet-metal.json"),
            include_str!("../fixtures/sheet-metal-nesting.json"),
            include_str!("../fixtures/sheet-metal-dimensional.json"),
            include_str!("../fixtures/sheet-metal-remnant.json"),
            include_str!("../fixtures/sheet-metal-trace.json"),
            include_str!("../fixtures/sheet-metal-layout.json"),
            include_str!("../fixtures/wire-harness.json"),
            include_str!("../fixtures/wire-harness-cut-batches.json"),
            include_str!("../fixtures/wire-harness-crimp-qualification.json"),
            include_str!("../fixtures/wire-harness-segment-crimp.json"),
            include_str!("../fixtures/wire-harness-sample-isolation.json"),
            include_str!("../fixtures/wire-harness-rework-release.json"),
        ] {
            let definition = parse_definition(source)?;
            tx.execute(
                "INSERT OR IGNORE INTO scenario_definitions VALUES (?1,?2,?3)",
                params![definition.scenario_id, definition.version, source],
            )?;
        }
        tx.commit()?;
        Ok(store)
    }

    fn connect(&self) -> rusqlite::Result<Connection> {
        let connection = Connection::open(&self.db)?;
        connection.busy_timeout(crate::probe::BUSY_TIMEOUT)?;
        Ok(connection)
    }

    pub(crate) fn validate_definition(source: &str) -> anyhow::Result<()> {
        parse_definition(source).map(|_| ())
    }

    pub fn register(&self, source: &Path) -> anyhow::Result<()> {
        let mut definition = parse_definition(&std::fs::read_to_string(source)?)?;
        // Freeze the default in newly registered CNC capacity versions. Existing
        // definitions must keep their original stage history and replay inputs.
        if definition.work_order_stages.is_none()
            && definition.model == mom_model_cnc::ID
            && definition.manufacturing.is_some()
            && definition
                .analysis_plan
                .as_ref()
                .is_some_and(|plan| !plan.shift_capacity.is_empty())
        {
            definition.work_order_stages = Some(true);
        }
        self.connect()?.execute(
            "INSERT INTO scenario_definitions VALUES (?1,?2,?3)",
            params![
                definition.scenario_id,
                definition.version,
                serde_json::to_string(&definition)?
            ],
        )?;
        Ok(())
    }

    // Startup diagnostics stay on the launcher side. Dispatch still masks site mismatches.
    pub(crate) fn check_world_binding(&self, run: &str) -> anyhow::Result<Option<RunSettings>> {
        let snapshot: Option<Option<String>> = self
            .connect()?
            .query_row(
                "SELECT s.snapshot FROM scenario_runs r
             LEFT JOIN scenario_run_settings s ON r.id = s.run WHERE r.id = ?1",
                [run],
                |row| row.get(0),
            )
            .optional()?;
        let snapshot = snapshot.ok_or_else(|| anyhow::anyhow!(
            "Cannot bind the world to the requested run: run ID not found in the supplied database"
        ))?;
        if let Some(snapshot) = snapshot {
            let settings: RunSettings = serde_json::from_str(&snapshot)?;
            let source = self.production.as_ref().ok_or_else(|| anyhow::anyhow!(
                "Cannot bind the world to the requested run: supply --production-site and --production-settings-db for this site-bound run"
            ))?;
            anyhow::ensure!(
                source.site.id() == settings.site(),
                "Cannot bind the world to the requested run: --production-site does not match the frozen site"
            );
            return Ok(Some(settings));
        }
        Ok(None)
    }

    pub(crate) fn harness_route_available(&self) -> bool {
        self.desktop_scope
            .as_ref()
            .is_some_and(|scope| scope.harness_route)
    }

    pub(crate) fn world_query_sources(&self, run: &str) -> anyhow::Result<(bool, bool)> {
        Ok(self.connect()?.query_row(
            "SELECT COALESCE(json_type(d.definition, '$.manufacturing') = 'object', 0),
                    COALESCE(json_type(d.definition, '$.production_flow') = 'object', 0)
             FROM scenario_runs r JOIN scenario_definitions d
             ON d.id=r.scenario AND d.version=r.version WHERE r.id=?1 AND NOT r.closed",
            [run],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    pub(crate) fn bind_desktop_reads(
        &mut self,
        run: &str,
        requested: mom_mcp::mes_world::DesktopDomains,
    ) -> anyhow::Result<()> {
        let definition: String = self.connect()?.query_row(
            "SELECT d.definition FROM scenario_runs r JOIN scenario_definitions d
             ON d.id=r.scenario AND d.version=r.version WHERE r.id=?1 AND NOT r.closed",
            [run],
            |row| row.get(0),
        )?;
        let definition: Definition = serde_json::from_str(&definition)?;
        let manufacturing = definition.manufacturing.is_some();
        let domains = mom_mcp::mes_world::DesktopDomains {
            equipment: requested.equipment && manufacturing && definition.production_flow.is_some(),
            quality: requested.quality && manufacturing,
            warehouse: requested.warehouse && definition.warehouse_plan.is_some(),
            planning: requested.planning
                && manufacturing
                && definition
                    .analysis_plan
                    .as_ref()
                    .is_some_and(|plan| plan.has_registered_due()),
            lean: requested.lean && manufacturing && definition.work_order_stages == Some(true),
            lean_value_stream: requested.lean_value_stream,
            shift_attainment: requested.shift_attainment,
            equipment_losses: requested.equipment_losses,
            quality_yield: requested.quality_yield,
            inventory_operations: requested.inventory_operations,
            quality_measurements: requested.quality_measurements,
            process_series: requested.process_series,
            lot_genealogy: requested.lot_genealogy,
            quality_spc: requested.quality_spc,
            energy_efficiency: requested.energy_efficiency,
        };
        let trend = domains.planning
            && definition
                .manufacturing
                .as_ref()
                .is_some_and(|setup| setup.automatic_inspection.is_some());
        self.quality_reads = domains.quality;
        self.desktop_scope = Some(DesktopScope {
            harness_route: definition.has_harness_route(),
            run: run.into(),
            domains,
            trend,
        });
        Ok(())
    }

    pub(crate) fn desktop_available(
        &self,
        operation: &mom_mcp::mes_world::DesktopOperation,
    ) -> bool {
        self.desktop_scope.as_ref().is_some_and(|scope| {
            scope.domains.enabled(operation.domain)
                && (operation.tool != PRODUCTION_TREND || scope.trend)
        })
    }

    fn desktop_tile_available(&self, domain: mom_mcp::mes_world::DesktopDomain) -> bool {
        self.desktop_scope
            .as_ref()
            .is_none_or(|scope| scope.domains.enabled(domain))
    }

    pub(crate) fn has_work_order_stages(&self, run: &str) -> anyhow::Result<bool> {
        Ok(self.connect()?.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM scenario_runs r JOIN scenario_definitions d
                ON d.id=r.scenario AND d.version=r.version
                WHERE r.id=?1 AND NOT r.closed
                  AND json_extract(d.definition, '$.work_order_stages') = 1
            )",
            [run],
            |row| row.get(0),
        )?)
    }

    /// 场景冻结的采样点编号，按登记顺序；没有采样配置时为空。
    pub(crate) fn process_points(&self, run: &str) -> anyhow::Result<Vec<String>> {
        let connection = self.connect()?;
        let mut query = connection.prepare(
            "SELECT json_extract(p.value, '$.id')
             FROM scenario_runs r JOIN scenario_definitions d
               ON d.id=r.scenario AND d.version=r.version,
               json_each(d.definition, '$.process_sampling.points') p
             WHERE r.id=?1 AND NOT r.closed ORDER BY p.key",
        )?;
        let points = query
            .query_map([run], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(points)
    }

    pub(crate) fn has_process_sampling(&self, run: &str) -> anyhow::Result<bool> {
        Ok(self.connect()?.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM scenario_runs r JOIN scenario_definitions d
                ON d.id=r.scenario AND d.version=r.version
                WHERE r.id=?1 AND NOT r.closed
                  AND json_type(d.definition, '$.process_sampling') = 'object'
            )",
            [run],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn has_warehouse_plan(&self, run: &str) -> anyhow::Result<bool> {
        Ok(self.connect()?.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM scenario_runs r JOIN scenario_definitions d
                ON d.id=r.scenario AND d.version=r.version
                WHERE r.id=?1 AND NOT r.closed
                  AND json_type(d.definition, '$.warehouse_plan') = 'object'
            )",
            [run],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn has_shift_capacity(&self, run: &str) -> anyhow::Result<bool> {
        let has_plan = self.connect()?.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM scenario_runs r JOIN scenario_definitions d
                ON d.id=r.scenario AND d.version=r.version
                WHERE r.id=?1 AND NOT r.closed
                  AND json_array_length(d.definition, '$.analysis_plan.shift_capacity') > 0
            )",
            [run],
            |row| row.get(0),
        )?;
        Ok(has_plan)
    }

    pub(crate) fn has_planning_interventions(&self, run: &str) -> anyhow::Result<bool> {
        Ok(self.connect()?.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM scenario_runs r JOIN scenario_definitions d
                ON d.id=r.scenario AND d.version=r.version
                WHERE r.id=?1 AND NOT r.closed
                  AND json_extract(d.definition, '$.planning_interventions') = 1
            )",
            [run],
            |row| row.get(0),
        )?)
    }

    // A single read transaction supplies the frozen definition, settings and committed waterline.
    pub(crate) fn read_world_analysis(
        &self,
        run: &str,
        read: crate::world_analysis::Read,
    ) -> anyhow::Result<Option<Value>> {
        let mut conn = self.connect()?;
        let tx = conn.transaction()?;
        let record: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT d.definition, s.snapshot, r.cursor FROM scenario_runs r
             JOIN scenario_definitions d ON d.id = r.scenario AND d.version = r.version
             JOIN scenario_run_settings s ON r.id = s.run WHERE r.id = ?1 AND NOT r.closed",
                [run],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((definition, snapshot, cursor)) = record else {
            return Ok(None);
        };
        let mut definition: Definition = serde_json::from_str(&definition)?;
        let settings: RunSettings = serde_json::from_str(&snapshot)?;
        if self.production.as_ref().map(|source| source.site.id()) != Some(settings.site()) {
            return Ok(None);
        }
        let serialized: Option<String> = tx
            .query_row("SELECT state FROM des_runs WHERE run=?1", [run], |row| {
                row.get(0)
            })
            .optional()?;
        let simulation = serialized
            .as_deref()
            .map(serde_json::from_str::<Simulation>)
            .transpose()?;
        let timeline = simulation.as_ref().map(|state| &state.timeline);
        if let Some(timeline) = timeline {
            definition.register_arrival_dues(&timeline.events);
        }
        let clock = timeline.map_or(0, |timeline| timeline.clock);
        let no_activity = |window: std::ops::Range<u64>| -> anyhow::Result<bool> {
            let Some(timeline) = timeline else {
                return Ok(false);
            };
            if window.is_empty()
                || window.end > clock
                || timeline.event_cursor() != timeline.events.len()
                || timeline.events.iter().any(|event| {
                    window.contains(&event.minute)
                        && !matches!(
                            event.kind.as_str(),
                            crate::equipment_facts::STATE_CHANGES
                                | crate::equipment_facts::CALENDAR_BOUNDARIES
                        )
                })
            {
                return Ok(false);
            }
            let fault_assets: BTreeSet<_> = timeline
                .events
                .iter()
                .filter(|event| {
                    event.kind == crate::equipment_facts::STOPPED && event.minute < window.start
                })
                .filter_map(|event| event.payload["asset"].as_str())
                .collect();
            if fault_assets.into_iter().any(|asset| {
                crate::equipment_analysis::fault_windows(&timeline.events, asset, clock)
                    .into_iter()
                    .any(|(start, end)| start < window.end && end > window.start)
            }) {
                return Ok(false);
            }
            Ok(!crate::mes::has_window_activity(&tx, run, window)?)
        };
        let plan = definition.analysis_plan.as_ref();
        use crate::world_analysis::Read;
        let mut result = match read {
            Read::HarnessRoute => definition
                .has_harness_route()
                .then(crate::fabrication::simulated_route),
            Read::Equipment => definition
                .production_flow
                .as_ref()
                .map(|topology| json!({"run_id":run,"equipment":topology.equipment_list()})),
            Read::LeanValueStream(selection) => {
                if definition.work_order_stages != Some(true) || definition.manufacturing.is_none()
                {
                    return Ok(None);
                }
                let from = selection.from_minute.unwrap_or(0);
                let to = selection.to_minute.unwrap_or(clock + 1);
                if from >= to || to > clock + 1 {
                    Some(json!({"error":"INVALID_ARGUMENT"}))
                } else if selection.value_add_stages.as_ref().is_some_and(|stages| {
                    stages.iter().any(|stage| {
                        !crate::lean_value_stream::known_stages().contains(stage.as_str())
                    })
                }) {
                    Some(json!({"error":"INVALID_ARGUMENT"}))
                } else if selection.product_family.as_deref().is_some_and(|family| {
                    !definition
                        .manufacturing
                        .as_ref()
                        .and_then(|setup| setup.product_mix.as_ref())
                        .is_some_and(|mix| mix.families().contains_key(family))
                }) {
                    Some(json!({"error":"INVALID_ARGUMENT"}))
                } else {
                    let mix = definition
                        .manufacturing
                        .as_ref()
                        .and_then(|setup| setup.product_mix.as_ref());
                    let events = simulation
                        .as_ref()
                        .map_or(&[][..], |state| state.timeline.events.as_slice());
                    let segments = crate::lean_value_stream::segments_from_events(events, clock);
                    let mut changeovers = crate::lean_value_stream::changeovers_from_events(
                        events,
                        from,
                        to,
                        definition.equipment_facts.as_ref(),
                    );
                    let mut equipment_centers = std::collections::BTreeMap::new();
                    if let Some(topology) = &definition.production_flow {
                        for device in topology.equipment_list() {
                            if let (Some(id), Some(center)) = (
                                device["equipment_id"].as_str(),
                                device["work_center_id"].as_str(),
                            ) {
                                equipment_centers.insert(id.to_owned(), center.to_owned());
                            }
                        }
                    }
                    crate::lean_value_stream::pair_changeovers(
                        &mut changeovers,
                        &segments,
                        &equipment_centers,
                    );
                    let families =
                        mix.map(|mix| crate::lean_value_stream::families(&segments, mix, from, to));
                    let selected =
                        mix.zip(selection.product_family.as_deref())
                            .map(|(mix, family)| {
                                crate::lean_value_stream::of_family(&segments, mix, family)
                            });
                    let mut result = crate::lean_value_stream::compose(
                        selected.as_deref().unwrap_or(&segments),
                        &changeovers,
                        from,
                        to,
                        selection.net_available_minutes,
                        selection.demand_quantity,
                        selection.value_add_stages.as_deref(),
                        crate::lean_value_stream::has_stage_facts(events),
                    );
                    result["product_family"] = json!(selection.product_family);
                    result["product_families"] = json!([]);
                    if let Some((rows, known)) = families {
                        result["product_families"] = json!(rows);
                        if known && let Some(gaps) = result["gaps"].as_array_mut() {
                            gaps.retain(|gap| gap != "product_family");
                        }
                    }
                    crate::lean_value_stream::disclose_handling(
                        &mut result,
                        definition
                            .manufacturing
                            .as_ref()
                            .is_some_and(|setup| setup.handling.is_some()),
                    );
                    result["site"] = json!(settings.site());
                    result["committed_minute"] = json!(clock);
                    Some(result)
                }
            }
            Read::ShiftAttainment(selection) => {
                let (Some(topology), Some(plan), Some(setup)) = (
                    &definition.production_flow,
                    plan,
                    definition.manufacturing.as_ref(),
                ) else {
                    return Ok(None);
                };
                crate::shift_attainment::Source {
                    run,
                    clock,
                    settings: &settings,
                    topology,
                    plan,
                    events: simulation
                        .as_ref()
                        .map_or(&[], |state| state.timeline.events.as_slice()),
                    setup,
                    initial_orders: &definition.work_orders,
                    arrival_template: definition.order_arrival_template.as_deref(),
                    interventions: definition.planning_interventions,
                }
                .read(&tx, &selection)?
            }
            Read::ShiftPlans(selection) => {
                let (Some(topology), Some(plan)) = (&definition.production_flow, plan) else {
                    return Ok(None);
                };
                Some(crate::shift_attainment::list(
                    clock, &settings, topology, plan, &selection,
                )?)
            }
            Read::EnergyEfficiency(selection) => {
                let Some(config) = &definition.process_sampling else {
                    return Ok(None);
                };
                let to = selection.to_minute.unwrap_or(clock + 1);
                let from = selection.from_minute.unwrap_or_else(|| {
                    crate::equipment_analysis::recent_from(to, crate::energy_efficiency::MAX_WINDOW)
                });
                let invalid_filter = selection
                    .equipment_id
                    .as_deref()
                    .is_some_and(|value| value.is_empty() || value.len() > 128);
                if !crate::energy_efficiency::window_ok(from, to, clock) || invalid_filter {
                    Some(json!({"error":"INVALID_ARGUMENT"}))
                } else {
                    crate::process_sampling::ensure(&tx)?;
                    let mut meters = Vec::new();
                    let mut query = tx.prepare(
                        "SELECT meter_id, minute, consumed_watt_minutes, register_watt_minutes
                         FROM process_meter_minutes WHERE run=?1",
                    )?;
                    for row in query.query_map([run], |row| {
                        Ok(crate::energy_efficiency::MeterMinute {
                            meter_id: row.get(0)?,
                            minute: row.get::<_, i64>(1)? as u64,
                            consumed_watt_minutes: row.get(2)?,
                            register_watt_minutes: row.get(3)?,
                        })
                    })? {
                        meters.push(row?);
                    }
                    let mut samples = Vec::new();
                    let mut query = tx.prepare(
                        "SELECT point_id, minute, value, quality, activity
                         FROM process_sample_buckets WHERE run=?1",
                    )?;
                    for row in query.query_map([run], |row| {
                        Ok(crate::energy_efficiency::Sample {
                            point_id: row.get(0)?,
                            minute: row.get::<_, i64>(1)? as u64,
                            value: row.get(2)?,
                            quality: row.get(3)?,
                            activity: row.get(4)?,
                        })
                    })? {
                        samples.push(row?);
                    }
                    let events = simulation
                        .as_ref()
                        .map_or(&[][..], |state| state.timeline.events.as_slice());
                    let mut result = crate::energy_efficiency::compose(
                        config, &meters, &samples, events, from, to, &selection,
                    );
                    if result.get("error").is_none() {
                        result["site"] = json!(settings.site());
                        result["committed_minute"] = json!(clock);
                    }
                    Some(result)
                }
            }
            Read::ProcessSeries(selection) => {
                let Some(config) = &definition.process_sampling else {
                    return Ok(None);
                };
                let to = selection.to_minute.unwrap_or(clock + 1);
                let from = selection.from_minute.unwrap_or_else(|| {
                    crate::equipment_analysis::recent_from(to, crate::process_series::MAX_WINDOW)
                });
                let invalid_filter = [
                    selection.point_id.as_deref(),
                    selection.equipment_id.as_deref(),
                    selection.work_order.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|value| value.is_empty() || value.len() > 128);
                let invalid_page = selection
                    .limit
                    .is_some_and(|limit| !(1..=50).contains(&limit));
                if !crate::process_series::window_ok(from, to, clock)
                    || invalid_filter
                    || invalid_page
                {
                    Some(json!({"error":"INVALID_ARGUMENT"}))
                } else {
                    crate::process_sampling::ensure(&tx)?;
                    let mut buckets = Vec::new();
                    let mut query = tx.prepare(
                        "SELECT point_id, minute, value, quality, peak
                         FROM process_sample_buckets WHERE run=?1",
                    )?;
                    for row in query.query_map([run], |row| {
                        Ok(crate::process_series::Bucket {
                            point_id: row.get(0)?,
                            minute: row.get::<_, i64>(1)? as u64,
                            value: row.get(2)?,
                            quality: row.get(3)?,
                            peak: row.get(4)?,
                        })
                    })? {
                        buckets.push(row?);
                    }
                    let mut alarms = Vec::new();
                    let mut query = tx.prepare(
                        "SELECT point_id, minute, kind FROM process_alarm_events WHERE run=?1",
                    )?;
                    for row in query.query_map([run], |row| {
                        Ok(crate::process_series::Alarm {
                            point_id: row.get(0)?,
                            minute: row.get::<_, i64>(1)? as u64,
                            kind: row.get(2)?,
                        })
                    })? {
                        alarms.push(row?);
                    }
                    let events = simulation
                        .as_ref()
                        .map_or(&[][..], |state| state.timeline.events.as_slice());
                    let mut result = crate::process_series::compose(
                        config, &buckets, &alarms, events, from, to, &selection,
                    );
                    if result.get("error").is_none() {
                        result["site"] = json!(settings.site());
                        result["committed_minute"] = json!(clock);
                    }
                    Some(result)
                }
            }
            Read::QualityMeasurements(selection) => {
                if definition.manufacturing.is_none() {
                    return Ok(None);
                }
                let from = selection.from_minute.unwrap_or(0);
                let to = selection.to_minute.unwrap_or(clock + 1);
                let invalid_filter = [
                    selection.characteristic.as_deref(),
                    selection.operation.as_deref(),
                    selection.equipment_id.as_deref(),
                    selection.work_order.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|value| value.is_empty() || value.len() > 128);
                let invalid_page = selection
                    .limit
                    .is_some_and(|limit| !(1..=50).contains(&limit));
                let invalid_unit = selection
                    .unit
                    .as_deref()
                    .is_some_and(|unit| !crate::quality_measurements::known_unit(unit));
                if from >= to || to > clock + 1 || invalid_filter || invalid_page || invalid_unit {
                    Some(json!({"error":"INVALID_ARGUMENT"}))
                } else {
                    let events = simulation
                        .as_ref()
                        .map_or(&[][..], |state| state.timeline.events.as_slice());
                    let mut result =
                        crate::quality_measurements::compose(events, from, to, &selection);
                    result["site"] = json!(settings.site());
                    result["committed_minute"] = json!(clock);
                    Some(result)
                }
            }
            Read::QualitySpc(selection) => {
                if definition.manufacturing.is_none() {
                    return Ok(None);
                }
                let from = selection.from_minute.unwrap_or(0);
                let to = selection.to_minute.unwrap_or(clock + 1);
                let invalid_filter = [
                    selection.characteristic.as_deref(),
                    selection.operation.as_deref(),
                    selection.equipment_id.as_deref(),
                    selection.work_order.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|value| value.is_empty() || value.len() > 128);
                let invalid_unit = selection
                    .unit
                    .as_deref()
                    .is_some_and(|unit| !crate::quality_measurements::known_unit(unit));
                if from >= to || to > clock + 1 || invalid_filter || invalid_unit {
                    Some(json!({"error":"INVALID_ARGUMENT"}))
                } else {
                    let events = simulation
                        .as_ref()
                        .map_or(&[][..], |state| state.timeline.events.as_slice());
                    let mut result =
                        crate::quality_spc::compose(events, from, to, clock, &selection);
                    if result["error"] == "INVALID_ARGUMENT" {
                        Some(result)
                    } else {
                        result["site"] = json!(settings.site());
                        result["committed_minute"] = json!(clock);
                        Some(result)
                    }
                }
            }
            Read::QualityYield(selection) => {
                if definition.manufacturing.is_none() {
                    return Ok(None);
                }
                let from = selection.from_minute.unwrap_or(0);
                let to = selection.to_minute.unwrap_or(clock + 1);
                let invalid_filter = [
                    selection.operation.as_deref(),
                    selection.equipment_id.as_deref(),
                    selection.work_order.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|value| value.is_empty() || value.len() > 128);
                if from >= to || to > clock + 1 || invalid_filter {
                    Some(json!({"error":"INVALID_ARGUMENT"}))
                } else {
                    let events = simulation
                        .as_ref()
                        .map_or(&[][..], |state| state.timeline.events.as_slice());
                    let mut equipment_centers = BTreeMap::new();
                    if let Some(topology) = &definition.production_flow {
                        for device in topology.equipment_list() {
                            if let (Some(id), Some(center)) = (
                                device["equipment_id"].as_str(),
                                device["work_center_id"].as_str(),
                            ) {
                                equipment_centers.insert(id.to_owned(), center.to_owned());
                            }
                        }
                    }
                    let finished_item = definition
                        .manufacturing
                        .as_ref()
                        .and_then(|setup| setup.automatic_inspection.as_ref())
                        .map(|inspection| inspection.item_id.as_str());
                    let mut result = crate::quality_yield::compose_with(
                        events,
                        from,
                        to,
                        &selection,
                        &crate::quality_yield::Context {
                            finished_item,
                            product_mix: definition
                                .manufacturing
                                .as_ref()
                                .and_then(|setup| setup.product_mix.as_ref()),
                            equipment_centers: &equipment_centers,
                            settings: Some(&settings),
                            clock,
                        },
                    );
                    result["site"] = json!(settings.site());
                    result["committed_minute"] = json!(clock);
                    Some(result)
                }
            }
            Read::InventoryOperations(selection) => {
                let Some(config) = &definition.warehouse_plan else {
                    return Ok(None);
                };
                let to = selection.to_minute.unwrap_or(clock);
                let from = selection
                    .from_minute
                    .unwrap_or_else(|| crate::equipment_analysis::recent_from(to, 7 * 1440));
                if from > to || to > clock || to - from > 7 * 1440 {
                    Some(json!({"error":"INVALID_ARGUMENT"}))
                } else {
                    let mut orders = definition.work_orders.clone();
                    if definition.order_arrival_template.is_some() {
                        let mut query =
                            tx.prepare("SELECT id FROM scenario_created_orders WHERE run=?1")?;
                        for id in query.query_map([run], |row| row.get::<_, String>(0))? {
                            orders.push(id?);
                        }
                    }
                    let warehouse = crate::warehouse::Run {
                        id: run,
                        site: settings.site(),
                        clock,
                        business_cursor: cursor,
                        config,
                        setup: definition.manufacturing.as_ref(),
                        shared_smt: definition
                            .smt
                            .as_ref()
                            .filter(|setup| setup.shared_material),
                        orders: &orders,
                        plan: definition.analysis_plan.as_ref(),
                        events: simulation
                            .as_ref()
                            .map_or(&[][..], |state| state.timeline.events.as_slice()),
                    };
                    let facts = warehouse.operation_facts(&tx, from, to)?;
                    let page = |name: &str| -> anyhow::Result<Value> {
                        let mut items = Vec::new();
                        let mut offset = 0_u64;
                        loop {
                            let mut args = serde_json::Map::new();
                            args.insert("from_minute".into(), json!(from));
                            args.insert("to_minute".into(), json!(to));
                            args.insert("limit".into(), json!(100));
                            args.insert("offset".into(), json!(offset));
                            if offset > 0 {
                                args.insert("at_committed_minute".into(), json!(clock));
                                args.insert("at_business_cursor".into(), json!(cursor));
                            }
                            if let Some(item) = &selection.item_id {
                                args.insert("item_id".into(), json!(item));
                            }
                            if name != "read_material_readiness"
                                && let Some(location) = &selection.location
                            {
                                args.insert("location".into(), json!(location));
                            }
                            match warehouse.read(&tx, name, &args)? {
                                Ok(data) => {
                                    items.extend(
                                        data["items"].as_array().cloned().unwrap_or_default(),
                                    );
                                    match data["next_offset"].as_u64() {
                                        Some(next) => offset = next,
                                        None => break,
                                    }
                                }
                                Err(_) => return Ok(json!({"items":[]})),
                            }
                        }
                        Ok(json!({"items": items}))
                    };
                    let readiness = page("read_material_readiness")?;
                    let counts = page("read_inventory_cycle_count")?;
                    let mut result = crate::inventory_operations::compose_with(
                        &facts,
                        &readiness,
                        &counts,
                        from,
                        to,
                        clock,
                        selection.item_id.as_deref(),
                        selection.location.as_deref(),
                        warehouse.events,
                        definition.warehouse_calendar.as_ref(),
                        Some(&posted_receipt_lots(&tx, run)?),
                        config
                            .quantity_abc
                            .map(|thresholds| thresholds.a_through)
                            .unwrap_or(0.8),
                        config
                            .quantity_abc
                            .map(|thresholds| thresholds.b_through)
                            .unwrap_or(0.95),
                    );
                    crate::stock_policy::apply(
                        &mut result,
                        &facts,
                        config.stock_policy.as_ref(),
                        (from, to),
                        (selection.item_id.as_deref(), selection.location.as_deref()),
                    );
                    let unfilled = crate::warehouse::unfilled_usage(
                        &tx,
                        run,
                        warehouse.events,
                        (from, to),
                        (selection.item_id.as_deref(), selection.location.as_deref()),
                    )?;
                    if !unfilled.is_empty()
                        && let Some(gaps) = result["gaps"].as_array_mut()
                    {
                        gaps.push(json!("demand_understated_by_unfilled_usage"));
                    }
                    result["unfilled_usage"] = json!(unfilled);
                    result["site"] = json!(settings.site());
                    result["committed_minute"] = json!(clock);
                    Some(result)
                }
            }
            Read::LotGenealogy(selection) => {
                if definition.warehouse_plan.is_none() {
                    return Ok(None);
                }
                let reports = crate::mes::operation_reports(&tx, run)?;
                let lots = crate::lot_genealogy::load_incoming(&tx, run)?;
                let mut result =
                    crate::lot_genealogy::compose(&tx, run, &reports, &lots, &selection, clock)?;
                if result["error"] == "INVALID_ARGUMENT" {
                    Some(result)
                } else {
                    result["site"] = json!(settings.site());
                    Some(result)
                }
            }
            Read::EquipmentLosses(selection) => {
                let (Some(topology), Some(setup)) =
                    (&definition.production_flow, &definition.manufacturing)
                else {
                    return Ok(None);
                };
                let to = selection.to_minute.unwrap_or(clock + 1);
                let from = selection.from_minute.unwrap_or_else(|| {
                    crate::equipment_analysis::recent_from(
                        to,
                        crate::equipment_analysis::MAX_WINDOW,
                    )
                });
                if from >= to || to > clock + 1 {
                    Some(json!({"error":"INVALID_ARGUMENT"}))
                } else {
                    let fault_sources = if let Some(config) = &definition.equipment_facts {
                        config.fault_sources().collect()
                    } else if setup.equipment_events && definition.model == mom_model_cnc::ID {
                        std::collections::BTreeSet::from([definition
                            .model_parameters
                            .get("asset")
                            .and_then(Value::as_str)
                            .unwrap_or(setup.equipment_asset())])
                    } else {
                        std::collections::BTreeSet::new()
                    };
                    let mut window = serde_json::Map::new();
                    window.insert("from_minute".into(), json!(from));
                    window.insert("to_minute".into(), json!(to));
                    window.insert("limit".into(), json!(100));
                    if let Some(id) = &selection.equipment_id {
                        window.insert("equipment_id".into(), json!(id));
                    }
                    let events = simulation
                        .as_ref()
                        .map_or(&[][..], |state| state.timeline.events.as_slice());
                    let dashboard = crate::equipment_analysis::Run {
                        id: run,
                        topology,
                        settings: &settings,
                        plan: definition.analysis_plan.as_ref(),
                        events,
                        clock,
                        loss_detail: true,
                        minute_history: simulation
                            .as_ref()
                            .is_some_and(Simulation::has_host_minute_history),
                        evidence: crate::mes::equipment_evidence(&tx, run)?,
                        fault_sources,
                    };
                    match dashboard.read(crate::equipment_analysis::OVERVIEW, &window)? {
                        Ok(overview) => {
                            let mut result = crate::equipment_losses::compose(
                                &overview,
                                from,
                                to,
                                selection.equipment_id.as_deref(),
                                selection.micro_stop_threshold_minutes,
                                selection.threshold_version.as_deref(),
                            );
                            result["site"] = json!(settings.site());
                            result["committed_minute"] = json!(clock);
                            Some(result)
                        }
                        Err(_) => Some(json!({"error":"INVALID_ARGUMENT"})),
                    }
                }
            }
            Read::ShiftCapacity(selection) => {
                let (Some(topology), Some(plan)) = (&definition.production_flow, plan) else {
                    return Ok(None);
                };
                crate::shift_capacity::Source {
                    run,
                    clock,
                    settings: &settings,
                    topology,
                    plan,
                    events: simulation
                        .as_ref()
                        .map_or(&[], |state| state.timeline.events.as_slice()),
                }
                .snapshot(&tx, &selection, no_activity)?
            }
            Read::Order { id, at_minute } => {
                let Some(setup) = definition.manufacturing.as_ref() else {
                    return Ok(None);
                };
                let orders = if definition.planning_interventions
                    && !definition.work_orders.contains(&id)
                    && tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM scenario_created_orders WHERE run=?1 AND id=?2)",
                        params![run, id],
                        |row| row.get::<_, bool>(0),
                    )?
                {
                    std::slice::from_ref(&id)
                } else {
                    definition.work_orders.as_slice()
                };
                let Some(priority) = crate::mes::order_priority(&tx, run, setup, orders, &id)?
                else {
                    return Ok(None);
                };
                let minute = at_minute.unwrap_or(clock);
                if minute > clock {
                    return Ok(Some(json!({"error":"INVALID_ARGUMENT"})));
                }
                let events = simulation
                    .as_ref()
                    .filter(|_| definition.planning_interventions)
                    .map_or(&[][..], |state| &state.timeline.events);
                if let Some(position) = id
                    .strip_prefix(ARRIVAL_ORDER_PREFIX)
                    .and_then(|value| value.parse::<usize>().ok())
                    && events
                        .iter()
                        .find(|event| event.cursor == position)
                        .is_some_and(|event| event.minute > minute)
                {
                    return Ok(None);
                }
                let due = planning_facts::due_at(plan, events, &id, minute);
                Some(
                    json!({"work_order":id,"planned_quantity":setup.order_quantity(&id),
                    "quantity_unit":"件","priority":priority,"due_minute":due,
                    "time_base":"run_virtual_minute"}),
                )
            }
            Read::Find { order_number } => {
                let Some(setup) = definition.manufacturing.as_ref() else {
                    return Ok(None);
                };
                let events = simulation
                    .as_ref()
                    .map_or(&[][..], |state| state.timeline.events.as_slice());
                let planning = crate::planning::Run {
                    id: run,
                    site: settings.site(),
                    cursor: 0,
                    clock,
                    plan,
                    interventions: definition.planning_interventions,
                    setup,
                    initial_orders: &definition.work_orders,
                    arrival_template: definition.order_arrival_template.as_deref(),
                    events,
                };
                match planning.find_work_order(&tx, &order_number)? {
                    Ok(data) => Some(data),
                    Err("AMBIGUOUS") => Some(json!({"error":"AMBIGUOUS"})),
                    Err(_) => None,
                }
            }
            Read::Delay { reference } => {
                let Some(setup) = definition.manufacturing.as_ref() else {
                    return Ok(None);
                };
                let events = simulation
                    .as_ref()
                    .map_or(&[][..], |state| state.timeline.events.as_slice());
                let planning = crate::planning::Run {
                    id: run,
                    site: settings.site(),
                    cursor: 0,
                    clock,
                    plan,
                    interventions: definition.planning_interventions,
                    setup,
                    initial_orders: &definition.work_orders,
                    arrival_template: definition.order_arrival_template.as_deref(),
                    events,
                };
                planning.read_delay(&tx, &reference)?
            }
            Read::Standard {
                equipment_class,
                operation,
                route_version,
            } => {
                if definition.production_flow.is_none() {
                    return Ok(None);
                }
                Some(crate::world_analysis::standard(
                    plan,
                    &equipment_class,
                    &operation,
                    &route_version,
                ))
            }
            Read::Calendar {
                device,
                date,
                report_empty_window,
            } => {
                let Some(center) = definition
                    .production_flow
                    .as_ref()
                    .and_then(|topology| topology.device_center(&device))
                else {
                    return Ok(None);
                };
                let stops = plan.and_then(|plan| plan.stops(&device));
                let (calendar, day) = settings.analysis_calendar(&device, center, date, stops)?;
                if report_empty_window
                    && let Some(day) = day
                    && no_activity(day)?
                {
                    return Ok(Some(json!({"error":"NO_DATA_IN_WINDOW"})));
                }
                Some(calendar)
            }
        };
        if let Some(data) = &mut result {
            data["time_context"] = crate::world_time::run(
                Some(&settings),
                clock,
                timeline.map_or(0, |timeline| timeline.event_cursor()),
                cursor,
            );
            crate::run_control::project_target(&tx, run, &mut data["time_context"])?;
        }
        Ok(result)
    }

    /// Only the host startup arguments can enable a run-bound read channel.
    pub fn bind_read_only_run(mut self, selector: Option<String>) -> anyhow::Result<Self> {
        if let Some(run) = selector {
            let snapshot: Option<String> = self
                .connect()?
                .query_row(
                    "SELECT s.snapshot FROM scenario_run_settings s
                     JOIN scenario_runs r ON r.id = s.run WHERE r.id = ?1",
                    [&run],
                    |row| row.get(0),
                )
                .optional()?;
            let settings = snapshot
                .as_deref()
                .map(serde_json::from_str::<RunSettings>)
                .transpose()?;
            let site = self.production.as_ref().map(|source| source.site.id());
            anyhow::ensure!(
                site.is_some() && settings.as_ref().map(RunSettings::site) == site,
                "Cannot bind read channel to the requested production run"
            );
            self.read_only_run = Some(run);
        }
        Ok(self)
    }

    pub(crate) fn with_quality_reads(mut self, enabled: bool) -> Self {
        self.quality_reads = enabled;
        self
    }

    pub(crate) fn has_quality_reads(&self) -> bool {
        self.quality_reads
    }

    pub fn has_read_only_binding(&self) -> bool {
        self.read_only_run.is_some()
    }

    /// 世界协议专用：只读地读取已交付事件页。
    ///
    /// 与公开网关 `read_events` 的区别只有一点：不受网关输入里 `after ≤ 10000` 的上限约束，
    /// 这样长运行的事件游标不会越过上限而无法续读。仍然只读、仍然按事件位置返回，行为与网关一致。
    pub(crate) fn world_read_events(
        &self,
        run: &str,
        after: u64,
        limit: u64,
        planning_events: bool,
    ) -> anyhow::Result<Value> {
        let args = json!({"run_id": run, "after": after, "limit": limit})
            .as_object()
            .cloned()
            .unwrap_or_default();
        Ok(
            match self.dispatch(
                "read_events",
                &args,
                ScenarioAccess::ReadOnly,
                None,
                Some(planning_events),
                None,
            )? {
                Ok(value) => value,
                Err(rejection) => rejection.json(),
            },
        )
    }

    pub fn invoke(
        &self,
        name: &str,
        args: Map<String, Value>,
        access: ScenarioAccess,
    ) -> anyhow::Result<Value> {
        let requested = json!({
            "from_minute": args.get("from_minute"),
            "to_minute": args.get("to_minute"),
            "at_minute": args.get("at_minute"),
        });
        let result = self.invoke_raw(name, args, access)?;
        if access == ScenarioAccess::Execute && crate::world::is_execute_protocol_read(name) {
            let start_seconds = result
                .get("run_id")
                .and_then(Value::as_str)
                .and_then(|run| self.frozen_start_seconds(run));
            Ok(crate::world::wrap_execute_read(
                name,
                result,
                start_seconds,
                &requested,
            ))
        } else {
            Ok(result)
        }
    }

    fn frozen_start_seconds(&self, run: &str) -> Option<i64> {
        let snapshot: String = self
            .connect()
            .ok()?
            .query_row(
                "SELECT snapshot FROM scenario_run_settings WHERE run=?1",
                [run],
                |row| row.get(0),
            )
            .ok()?;
        serde_json::from_str::<RunSettings>(&snapshot)
            .ok()
            .map(|settings| settings.start_seconds())
    }

    fn dispatch_run_control(
        &self,
        name: &str,
        args: &Map<String, Value>,
        access: ScenarioAccess,
        tx: Transaction<'_>,
        run: &str,
        closed: bool,
        clock: u64,
    ) -> anyhow::Result<Result<Value, Rejection>> {
        if name == "read_run_control_status" {
            let state = crate::run_control::load(&tx, run)?;
            let audit = if args
                .get("include_audit")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                Some(crate::run_control::audit_page(&tx, run, 32)?)
            } else {
                None
            };
            return Ok(Ok(state.status_view(run, clock, audit)));
        }
        if access != ScenarioAccess::Execute {
            return Ok(Err(reject("ACCESS_DENIED", "name")));
        }
        if closed {
            return Ok(Err(reject("RUN_CLOSED", "run_id")));
        }
        let mono_now_ms = args["mono_now_ms"].as_u64().expect("validated mono");
        let mut state = crate::run_control::load(&tx, run)?;
        let host_utc = args.get("host_utc").and_then(Value::as_str);

        if name == "set_run_pace" {
            let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            if !enabled {
                state.clear_to_independent(mono_now_ms);
            } else {
                let Some(rate) = args.get("rate").and_then(Value::as_f64) else {
                    return Ok(Err(Rejection::invalid("rate")));
                };
                let paused = args.get("paused").and_then(Value::as_bool).unwrap_or(false);
                if let Err(error) = state.apply_pace(mono_now_ms, rate, paused, clock) {
                    return Ok(Err(control_rejection(error)));
                }
            }
            crate::run_control::store(&tx, run, &mut state, Some(mono_now_ms), host_utc)?;
            crate::run_control::append_audit(
                &tx,
                run,
                json!({
                    "kind": "set_run_pace",
                    "mode": state.mode,
                    "target_minute": state.target_minute,
                    "pace": state.pace,
                }),
            )?;
            let view = state.status_view(run, clock, None);
            tx.commit()?;
            return Ok(Ok(view));
        }

        if name == "set_run_follow" {
            let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            if !enabled {
                state.clear_to_independent(mono_now_ms);
                crate::run_control::store(&tx, run, &mut state, Some(mono_now_ms), host_utc)?;
                crate::run_control::append_audit(
                    &tx,
                    run,
                    json!({"kind":"set_run_follow","mode":"independent"}),
                )?;
                let view = state.status_view(run, clock, None);
                tx.commit()?;
                return Ok(Ok(view));
            }
            let utc_anchor = match args.get("utc_anchor").and_then(Value::as_str) {
                Some(value) => value,
                None => return Ok(Err(Rejection::invalid("utc_anchor"))),
            };
            let safety_margin_seconds =
                match args.get("safety_margin_seconds").and_then(Value::as_u64) {
                    Some(value) => value,
                    None => return Ok(Err(Rejection::invalid("safety_margin_seconds"))),
                };
            let required_sources = match args
                .get("required_sources")
                .ok_or(crate::run_control::ControlError::Invalid(
                    "required_sources",
                ))
                .and_then(crate::run_control::parse_sources)
            {
                Ok(value) => value,
                Err(error) => return Ok(Err(control_rejection(error))),
            };
            let watermarks = match crate::run_control::parse_string_map(args.get("watermarks")) {
                Ok(value) => value,
                Err(error) => return Ok(Err(control_rejection(error))),
            };
            let audit = match state.apply_follow(
                mono_now_ms,
                utc_anchor,
                safety_margin_seconds,
                required_sources,
                watermarks,
                host_utc,
                args.get("late_correction"),
            ) {
                Ok(audit) => audit,
                Err(error) => return Ok(Err(control_rejection(error))),
            };
            crate::run_control::store(&tx, run, &mut state, Some(mono_now_ms), host_utc)?;
            crate::run_control::append_audit(
                &tx,
                run,
                json!({
                    "kind": "set_run_follow",
                    "mode": state.mode,
                    "target_minute": state.target_minute,
                    "follow": state.follow,
                }),
            )?;
            for event in audit {
                crate::run_control::append_audit(&tx, run, event)?;
            }
            let view = state.status_view(run, clock, None);
            tx.commit()?;
            return Ok(Ok(view));
        }

        // tick_run_control: schedule target, then bound advance_to commits.
        let ceiling = match state.schedule_tick(mono_now_ms, host_utc, clock) {
            Ok(ceiling) => ceiling,
            Err(error) => return Ok(Err(control_rejection(error))),
        };
        crate::run_control::store(&tx, run, &mut state, Some(mono_now_ms), host_utc)?;
        let budget = crate::run_control::tick_budget(args);
        let view_before = state.status_view(run, clock, None);
        tx.commit()?;

        let mut committed = clock;
        let mut last_advance = Value::Null;
        let upper = ceiling
            .unwrap_or(clock)
            .min(clock.saturating_add(budget))
            .min(i64::MAX as u64);
        if upper > clock {
            for minute in (clock + 1)..=upper {
                let mut advance_args = Map::new();
                advance_args.insert("run_id".into(), json!(run));
                advance_args.insert("target_minute".into(), json!(minute));
                match self.dispatch(
                    "advance_to",
                    &advance_args,
                    access,
                    None,
                    None,
                    Some(state.revision),
                )? {
                    Ok(receipt) => {
                        committed = minute;
                        last_advance = receipt;
                    }
                    Err(error) => {
                        let mut view = view_before;
                        view["committed_minute"] = committed.into();
                        view["advance_error"] = error.json();
                        view["last_advance"] = last_advance;
                        return Ok(Ok(view));
                    }
                }
            }
        }
        let mut view = view_before;
        view["committed_minute"] = committed.into();
        view["last_advance"] = last_advance;
        Ok(Ok(view))
    }

    fn invoke_raw(
        &self,
        name: &str,
        args: Map<String, Value>,
        access: ScenarioAccess,
    ) -> anyhow::Result<Value> {
        if access == ScenarioAccess::Execute
            && let Some(scope) = &self.desktop_scope
        {
            if args.get("run_id").and_then(Value::as_str) != Some(scope.run.as_str()) {
                return Ok(reject("RUN_NOT_FOUND", "run_id").json());
            }
            if !mom_mcp::mes_world::DESKTOP_OPERATIONS
                .iter()
                .any(|op| op.tool == name && self.desktop_available(op))
            {
                return Ok(reject("ACCESS_DENIED", "name").json());
            }
        }
        let Some(tool) = catalog::gateway(name).filter(|tool| {
            tool.available(access, self.has_read_only_binding())
                && (!crate::quality_analysis::is_read(name) || self.quality_reads)
        }) else {
            return Ok(reject("UNKNOWN_TOOL", "name").json());
        };
        let write = !matches!(access, ScenarioAccess::Test { .. })
            && matches!(name, "call_tool" | "describe_tool")
            && args
                .get("name")
                .and_then(Value::as_str)
                .and_then(Action::named)
                .is_some_and(|action| action.spec().effect == "write");
        if access == ScenarioAccess::ReadOnly && (!tool.read_only(access) || write) {
            return Ok(reject("ACCESS_DENIED", "name").json());
        }
        if let Err(error) = catalog::validate(&tool.input_schema(access), &args) {
            return Ok(error.json());
        }
        if access == ScenarioAccess::ReadOnly {
            if let Some(bound) = &self.read_only_run
                && let Some(requested) = args.get("run_id").and_then(Value::as_str)
                && requested != bound
            {
                return Ok(reject("RUN_NOT_FOUND", "run_id").json());
            }
            if self.has_read_only_binding()
                && name == "call_tool"
                && args["name"] == PRODUCTION_TREND
            {
                let mut parameters = args["arguments"].as_object().unwrap().clone();
                if parameters.contains_key("run_id") {
                    return Ok(Rejection::invalid("run_id").json());
                }
                // The nested form must use the enclosing run and the same direct read path.
                parameters.insert("run_id".into(), args["run_id"].clone());
                return self.invoke(PRODUCTION_TREND, parameters, access);
            }
        }
        if access == ScenarioAccess::Execute
            && name == "call_tool"
            && let Some(action) = args["name"].as_str().filter(|name| {
                crate::equipment_analysis::is_read(name)
                    || crate::quality_analysis::is_read(name)
                    || crate::planning::is_read(name)
                    || crate::warehouse::is_read(name)
                    || crate::lean_analysis::is_read(name)
            })
        {
            let mut parameters = args["arguments"]
                .as_object()
                .expect("validated arguments")
                .clone();
            if parameters.contains_key("run_id") {
                return Ok(Rejection::invalid("run_id").json());
            }
            parameters.insert("run_id".into(), args["run_id"].clone());
            return self.invoke(action, parameters, access);
        }
        let authorization = if access == ScenarioAccess::Execute && name == "call_tool" && write {
            let Some(reference) = args.get("authorization_ref").and_then(Value::as_str) else {
                return Ok(reject("APPROVAL_REQUIRED", "authorization_ref").json());
            };
            if reference.trim() != reference
                || reference.len() > 256
                || reference.chars().any(char::is_control)
            {
                return Ok(Rejection::invalid("authorization_ref").json());
            }
            Some(reference)
        } else {
            None
        };
        match self.dispatch(name, &args, access, authorization, None, None)? {
            Ok(mut value) => {
                if let Some(reference) = authorization
                    && value["ok"] == true
                {
                    value["authorization_ref"] = reference.into();
                }
                Ok(value)
            }
            Err(error) => Ok(error.json()),
        }
    }

    fn dispatch(
        &self,
        name: &str,
        args: &Map<String, Value>,
        access: ScenarioAccess,
        authorization: Option<&str>,
        world_events: Option<bool>,
        control_revision: Option<u64>,
    ) -> anyhow::Result<Result<Value, Rejection>> {
        let control = access.control();
        let mut conn = self.connect()?;
        if access == ScenarioAccess::ReadOnly {
            conn.pragma_update(None, "query_only", true)?;
        }
        if name == "list_scenarios" {
            let mut query =
                conn.prepare("SELECT definition FROM scenario_definitions ORDER BY id, version")?;
            let mut scenarios = Vec::new();
            for row in query.query_map([], |r| r.get::<_, String>(0))? {
                let mut spec: Definition = serde_json::from_str(&row?)?;
                if access == ScenarioAccess::ReadOnly {
                    spec.capabilities
                        .retain(|action| action.spec().effect == "read");
                }
                let mut scenario = json!({"scenario_id":spec.scenario_id,"version":spec.version,
                    "title":spec.title,"capabilities":spec.capabilities});
                if control {
                    scenario["model"] = spec.model.into();
                    scenario["model_version"] = spec.model_version.into();
                }
                scenarios.push(scenario);
            }
            return Ok(Ok(json!({"ok":true,"scenarios":scenarios})));
        }
        if name == "open_scenario" {
            let scenario = args["scenario_id"].as_str().unwrap();
            let version = args["version"].as_i64().unwrap();
            let seed = args
                .get("seed")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .to_string();
            let source: Option<String> = conn
                .query_row(
                    "SELECT definition FROM scenario_definitions WHERE id=?1 AND version=?2",
                    params![scenario, version],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(source) = source else {
                return Ok(Err(reject("SCENARIO_NOT_FOUND", "scenario_id")));
            };
            // P1 allowed definitions before the versioned registry was available.
            let definition: Definition = serde_json::from_str(&source)?;
            let Ok(parameters) = simulation::effective_model_parameters(
                &definition.model,
                definition.model_version,
                &definition.model_parameters,
            ) else {
                return Ok(Err(reject("SCENARIO_CONFIGURATION_INVALID", "scenario_id")));
            };
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let snapshot = match self.production.as_ref().map(Source::snapshot).transpose() {
                Ok(snapshot) => snapshot,
                Err(_) => {
                    return Ok(Err(reject(
                        "PRODUCTION_SETTINGS_UNAVAILABLE",
                        "scenario_id",
                    )));
                }
            };
            if let Some(topology) = &definition.production_flow
                && (topology.validate().is_err()
                    || snapshot
                        .as_ref()
                        .is_some_and(|settings| !topology.matches_site(settings)))
            {
                return Ok(Err(reject("SCENARIO_CONFIGURATION_INVALID", "scenario_id")));
            }
            if let Some(settings) = &snapshot
                && let Some(parent) = &settings.derived_from
                && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM scenario_run_settings
                     WHERE run=?1 AND json_extract(snapshot,'$.calendar.site_id')=?2)",
                    params![parent, settings.site()],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(Err(reject("RUN_NOT_FOUND", "production_derived_from")));
            }
            let fingerprint = definition.factory_fingerprint(parameters, snapshot.as_ref())?;
            let id = insert_empty_run(
                &tx,
                scenario,
                version,
                &seed,
                snapshot.as_ref(),
                &fingerprint,
            )?;
            tx.commit()?;
            let mut view = run_view(&id, scenario, version, false, 0, None, snapshot.as_ref());
            if access == ScenarioAccess::Execute {
                view["scenario_fingerprint"] = fingerprint.into();
                if let Some(parent) = snapshot
                    .as_ref()
                    .and_then(|settings| settings.derived_from.as_ref())
                {
                    view["derived_from"] = json!(parent);
                }
            }
            return Ok(Ok(view));
        }

        if name == "open_from_snapshot" {
            let id = args["snapshot_id"].as_str().unwrap();
            let key = args["idempotency_key"].as_str().unwrap();
            if key.trim() != key || key.len() > 128 || key.chars().any(char::is_control) {
                return Ok(Err(Rejection::invalid("idempotency_key")));
            }
            let site = self.production.as_ref().map(|source| source.site.id());
            let scope = site.unwrap_or("");
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let previous: Option<(String, String)> = tx
                .query_row(
                    "SELECT snapshot,receipt FROM scenario_snapshot_restores
                     WHERE scope=?1 AND idempotency_key=?2",
                    params![scope, key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((snapshot, receipt)) = previous {
                return Ok(if snapshot == id {
                    Ok(serde_json::from_str(&receipt)?)
                } else {
                    Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key"))
                });
            }
            let payload: Option<String> = tx
                .query_row(
                    "SELECT payload FROM scenario_run_snapshots WHERE id=?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(payload) = payload else {
                return Ok(Err(reject("SNAPSHOT_NOT_FOUND", "snapshot_id")));
            };
            let incompatible = || reject("SNAPSHOT_INCOMPATIBLE", "snapshot_id");
            let Ok(saved) = serde_json::from_str::<run_snapshots::SavedState>(&payload) else {
                return Ok(Err(incompatible()));
            };
            if saved.settings.as_ref().map(RunSettings::site) != site {
                return Ok(Err(reject("SNAPSHOT_NOT_FOUND", "snapshot_id")));
            }
            if !saved.matches_format() {
                return Ok(Err(incompatible()));
            }
            let Ok(definition) = serde_json::from_value::<Definition>(saved.definition.clone())
            else {
                return Ok(Err(incompatible()));
            };
            let registered: Option<String> = tx
                .query_row(
                    "SELECT definition FROM scenario_definitions WHERE id=?1 AND version=?2",
                    params![definition.scenario_id, definition.version],
                    |row| row.get(0),
                )
                .optional()?;
            let registered = registered
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
            if registered.as_ref() != Some(&saved.definition) {
                return Ok(Err(incompatible()));
            }
            let Ok(parameters) = simulation::effective_model_parameters(
                &definition.model,
                definition.model_version,
                &definition.model_parameters,
            ) else {
                return Ok(Err(incompatible()));
            };
            if definition.factory_fingerprint(parameters, saved.settings.as_ref())?
                != saved.scenario_fingerprint
            {
                return Ok(Err(incompatible()));
            }
            let Ok(cursor) = i64::try_from(saved.watermarks.business_cursor) else {
                return Ok(Err(incompatible()));
            };
            let run: String = tx.query_row(
                "INSERT INTO scenario_runs (id,scenario,version,seed,cursor)
                 VALUES (lower(hex(randomblob(16))),?1,?2,?3,?4) RETURNING id",
                params![
                    definition.scenario_id,
                    definition.version,
                    saved.seed,
                    cursor
                ],
                |row| row.get(0),
            )?;
            saved.restore_rows(&tx, &run)?;
            tx.execute(
                "INSERT OR IGNORE INTO stock_operation_return_recording(run, recorded) VALUES (?1, 1)",
                [&run],
            )?;
            let mut receipt = serde_json::to_value(&saved.watermarks)?;
            receipt["ok"] = true.into();
            receipt["run_id"] = run.into();
            receipt["snapshot_id"] = id.into();
            receipt["scenario_fingerprint"] = saved.scenario_fingerprint.into();
            tx.execute(
                "INSERT INTO scenario_snapshot_restores (scope,idempotency_key,snapshot,receipt)
                 VALUES (?1,?2,?3,?4)",
                params![scope, key, id, receipt.to_string()],
            )?;
            tx.commit()?;
            return Ok(Ok(receipt));
        }

        let run = args["run_id"].as_str().unwrap();
        let tx = conn.transaction_with_behavior(
            if access == ScenarioAccess::ReadOnly
                || name == PRODUCTION_TREND
                || crate::equipment_analysis::is_read(name)
                || crate::quality_analysis::is_read(name)
                || crate::planning::is_read(name)
                || crate::warehouse::is_read(name)
                || crate::lean_analysis::is_read(name)
            {
                TransactionBehavior::Deferred
            } else {
                TransactionBehavior::Immediate
            },
        )?;
        let record = tx
            .query_row(
                "SELECT scenario,version,seed,closed,cursor FROM scenario_runs WHERE id=?1",
                [run],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, bool>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((scenario, version, seed, closed, cursor)) = record else {
            return Ok(Err(reject("RUN_NOT_FOUND", "run_id")));
        };
        let snapshot: Option<RunSettings> = tx
            .query_row(
                "SELECT snapshot FROM scenario_run_settings WHERE run=?1",
                [run],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|snapshot| serde_json::from_str(&snapshot))
            .transpose()?;
        let frozen_site = snapshot.as_ref().map(RunSettings::site);
        if access == ScenarioAccess::Execute
            && self.desktop_scope.is_some()
            && (closed || frozen_site.is_none())
        {
            return Ok(Err(reject("RUN_NOT_FOUND", "run_id")));
        }
        if (frozen_site.is_some()
            || (access == ScenarioAccess::ReadOnly && self.has_read_only_binding()))
            && self.production.as_ref().map(|source| source.site.id()) != frozen_site
        {
            return Ok(Err(reject("RUN_NOT_FOUND", "run_id")));
        }
        if name == "open_from_base" {
            let key = args["idempotency_key"].as_str().unwrap();
            if key.trim() != key || key.len() > 128 || key.chars().any(char::is_control) {
                return Ok(Err(Rejection::invalid("idempotency_key")));
            }
            let site = self.production.as_ref().map(|source| source.site.id());
            if snapshot.as_ref().map(RunSettings::site) != site {
                return Ok(Err(reject("RUN_NOT_FOUND", "run_id")));
            }
            let scope = site.unwrap_or("");
            let seed = args
                .get("seed")
                .and_then(Value::as_u64)
                .map_or(seed, |seed| seed.to_string());
            let previous: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT source_run,seed,receipt FROM scenario_base_restores
                     WHERE scope=?1 AND idempotency_key=?2",
                    params![scope, key],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if let Some((source, original_seed, receipt)) = previous {
                return Ok(if source == run && original_seed == seed {
                    Ok(serde_json::from_str(&receipt)?)
                } else {
                    Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key"))
                });
            }
            let Some(fingerprint) =
                read_factory_fingerprint(&tx, run, &scenario, version, snapshot.as_ref())?
            else {
                return Ok(Err(reject("SCENARIO_CONFIGURATION_INVALID", "run_id")));
            };
            let new_run = insert_empty_run(
                &tx,
                &scenario,
                version,
                &seed,
                snapshot.as_ref(),
                &fingerprint,
            )?;
            let receipt = json!({"ok":true,"run_id":new_run,"source_run_id":run,
                "committed_minute":0,"event_cursor":0,"business_cursor":0,
                "scenario_fingerprint":fingerprint});
            tx.execute(
                "INSERT INTO scenario_base_restores (scope,idempotency_key,source_run,seed,receipt)
                 VALUES (?1,?2,?3,?4,?5)",
                params![scope, key, run, seed, receipt.to_string()],
            )?;
            tx.commit()?;
            return Ok(Ok(receipt));
        }

        let serialized: Option<String> = tx
            .query_row("SELECT state FROM des_runs WHERE run=?1", [run], |row| {
                row.get(0)
            })
            .optional()?;
        let stored: Option<Simulation> = serialized
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;
        let clock = stored.as_ref().map_or(0, |state| state.timeline.clock);
        let time_context = || {
            crate::world_time::run(
                snapshot.as_ref(),
                clock,
                stored
                    .as_ref()
                    .map_or(0, |state| state.timeline.event_cursor()),
                cursor,
            )
        };
        let stamp_read = |result: anyhow::Result<Result<Value, Rejection>>| {
            let mut result = result?;
            if let Ok(data) = &mut result {
                let mut context = time_context();
                if let (Some(read_clock), Some(read_events)) = (
                    data["committed_minute"].as_u64(),
                    data["event_cursor"].as_u64(),
                ) && (read_clock != clock
                    || context["watermark"]["event_position"] != read_events)
                {
                    // Equipment pagination keeps its original clock and event position.
                    context["latest_commit"] = json!({"committed_minute": clock,
                            "watermark":context["watermark"]});
                    context["committed_minute"] = json!(read_clock);
                    context["business_as_of"] = json!(
                        snapshot
                            .as_ref()
                            .and_then(|settings| settings.local_time(read_clock).ok())
                            .map(|time| time.to_rfc3339())
                    );
                    context["watermark"] = json!({"kind":"event_checkpoint",
                            "event_position":read_events});
                } else {
                    crate::run_control::project_target(&tx, run, &mut context)?;
                }
                data["time_context"] = context;
                crate::equipment_analysis::hide_loss_inputs(data);
            }
            Ok::<_, anyhow::Error>(result)
        };

        if matches!(
            name,
            "set_run_pace" | "set_run_follow" | "tick_run_control" | "read_run_control_status"
        ) {
            return self.dispatch_run_control(name, args, access, tx, run, closed, clock);
        }

        if name == "save_snapshot" {
            let key = args["idempotency_key"].as_str().unwrap();
            if key.trim() != key || key.len() > 128 || key.chars().any(char::is_control) {
                return Ok(Err(Rejection::invalid("idempotency_key")));
            }
            let expected = Watermarks {
                committed_minute: args["expected_committed_minute"].as_u64().unwrap(),
                event_cursor: args["expected_event_cursor"].as_u64().unwrap(),
                business_cursor: args["expected_business_cursor"].as_u64().unwrap(),
            };
            if let Some((prior, receipt)) = run_snapshots::previous(&tx, run, key)? {
                return Ok(if expected == prior {
                    Ok(receipt)
                } else {
                    Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key"))
                });
            }
            if closed {
                return Ok(Err(reject("RUN_CLOSED", "run_id")));
            }
            let current = Watermarks {
                committed_minute: clock,
                event_cursor: stored
                    .as_ref()
                    .map_or(0, |state| state.timeline.event_cursor() as u64),
                business_cursor: cursor.try_into()?,
            };
            if current != expected {
                return Ok(Err(reject("SNAPSHOT_WATERMARK_CONFLICT", "run_id")));
            }
            let Some(fingerprint) =
                read_factory_fingerprint(&tx, run, &scenario, version, snapshot.as_ref())?
            else {
                return Ok(Err(reject("SCENARIO_CONFIGURATION_INVALID", "scenario_id")));
            };
            let source: String = tx.query_row(
                "SELECT definition FROM scenario_definitions WHERE id=?1 AND version=?2",
                params![scenario, version],
                |row| row.get(0),
            )?;
            let payload = json!({
                "definition":serde_json::from_str::<Value>(&source)?,
                "seed":seed,"settings":snapshot,"des":stored,
            });
            let receipt = run_snapshots::save(&tx, run, key, &current, &fingerprint, payload)?;
            tx.commit()?;
            return Ok(Ok(receipt));
        }
        let target_minute = if name == "advance_to" {
            if let Some(revision) = control_revision
                && crate::run_control::load(&tx, run)?.revision != revision
            {
                return Ok(Err(reject("CONTROL_CHANGED", "run_id")));
            }
            let target = args["target_minute"].as_i64().expect("validated minute");
            let receipt: Option<String> = tx
                .query_row(
                    "SELECT response FROM scenario_advance_receipts WHERE run=?1 AND minute=?2",
                    params![run, target],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(receipt) = receipt {
                return Ok(Ok(serde_json::from_str(&receipt)?));
            }
            if u64::try_from(target).ok() != clock.checked_add(1) {
                return Ok(Err(reject("TARGET_MINUTE_CONFLICT", "target_minute")));
            }
            Some(target)
        } else {
            None
        };
        if name == "get_run" {
            let mut view = run_view(
                run,
                &scenario,
                version,
                closed,
                cursor,
                stored.as_ref(),
                snapshot.as_ref(),
            );
            crate::run_control::project_target(&tx, run, &mut view)?;
            if access == ScenarioAccess::Execute
                && let Some(fingerprint) =
                    read_factory_fingerprint(&tx, run, &scenario, version, snapshot.as_ref())?
            {
                view["scenario_fingerprint"] = fingerprint.into();
            }
            return Ok(Ok(view));
        }
        if name == "close_run" {
            tx.execute("UPDATE scenario_runs SET closed=1 WHERE id=?1", [run])?;
            tx.commit()?;
            return Ok(Ok(run_view(
                run,
                &scenario,
                version,
                true,
                cursor,
                stored.as_ref(),
                snapshot.as_ref(),
            )));
        }
        if name == "read_events" {
            let after = args.get("after").and_then(Value::as_u64).unwrap_or(0) as usize;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let total = stored
                .as_ref()
                .map_or(0, |state| state.timeline.event_cursor());
            if after > total {
                return Ok(Err(reject("INVALID_CURSOR", "after")));
            }
            let page = stored.as_ref().map_or_else(
                || json!({"ok":true,"clock":0,"events":[],"event_cursor":0,"has_more":false}),
                |state| {
                    state.page(
                        after,
                        limit,
                        control,
                        access == ScenarioAccess::ReadOnly
                            && self.read_only_run.as_deref() == Some(run)
                            && snapshot.is_some(),
                        world_events == Some(true) && !closed && snapshot.is_some(),
                    )
                },
            );
            return if world_events.is_some() || access == ScenarioAccess::Execute {
                stamp_read(Ok(Ok(page)))
            } else {
                Ok(Ok(page))
            };
        }
        let include_trend = access == ScenarioAccess::ReadOnly && self.has_read_only_binding();
        if include_trend && name == "describe_tool" && args["name"] == PRODUCTION_TREND {
            return Ok(Ok(
                json!({"ok":true,"tool":catalog::production_trend_spec()}),
            ));
        }
        if include_trend && closed && name == "search_tools" {
            // Closed runs have no callable business actions apart from the retained trend.
            return Ok(Ok(
                json!({"ok":true,"tools":catalog::search(std::iter::empty(), args, true, false, false, false, false, false)}),
            ));
        }
        if closed && name != PRODUCTION_TREND {
            return Ok(Err(reject("RUN_CLOSED", "run_id")));
        }
        let source: String = tx.query_row(
            "SELECT definition FROM scenario_definitions WHERE id=?1 AND version=?2",
            params![scenario, version],
            |row| row.get(0),
        )?;
        let mut definition: Definition = serde_json::from_str(&source)?;
        if let Some(state) = &stored {
            definition.register_arrival_dues(&state.timeline.events);
        }
        let quality_reads = self.quality_reads
            && access == ScenarioAccess::Execute
            && snapshot.is_some()
            && definition.manufacturing.is_some();
        if let Some(action) = args.get("name").and_then(Value::as_str)
            && name == "describe_tool"
            && crate::quality_analysis::is_read(action)
            && access == ScenarioAccess::Execute
        {
            if !quality_reads {
                return Ok(Err(reject("QUALITY_ANALYSIS_UNAVAILABLE", "run_id")));
            }
            return Ok(Ok(
                json!({"ok":true,"tool":crate::quality_analysis::spec(action)}),
            ));
        }
        if crate::quality_analysis::is_read(name) {
            let (Some(settings), Some(setup)) = (&snapshot, &definition.manufacturing) else {
                return Ok(Err(reject("QUALITY_ANALYSIS_UNAVAILABLE", "run_id")));
            };
            return stamp_read(
                crate::quality_analysis::Run {
                    id: run,
                    settings,
                    events: stored
                        .as_ref()
                        .map_or(&[], |state| state.timeline.events.as_slice()),
                    clock,
                    cursor,
                    machining_inspections: setup.machining_inspections,
                    automatic_rework: setup
                        .automatic_inspection
                        .as_ref()
                        .is_some_and(|inspection| inspection.quality_facts.is_some()),
                }
                .read(&tx, name, args),
            );
        }
        let warehouse_reads = access == ScenarioAccess::Execute
            && snapshot.is_some()
            && definition.warehouse_plan.is_some();
        if name == "describe_tool"
            && access == ScenarioAccess::Execute
            && let Some(action) = args["name"]
                .as_str()
                .filter(|name| crate::warehouse::is_read(name))
        {
            if !warehouse_reads {
                return Ok(Err(reject("WAREHOUSE_ANALYSIS_UNAVAILABLE", "run_id")));
            }
            return Ok(Ok(
                json!({"ok":true,"tool":catalog::warehouse_read_spec(action)}),
            ));
        }
        if crate::warehouse::is_read(name) {
            let (Some(config), Some(settings)) = (&definition.warehouse_plan, &snapshot) else {
                return Ok(Err(reject("WAREHOUSE_ANALYSIS_UNAVAILABLE", "run_id")));
            };
            // Include committed arrival orders in addition to the scenario's initial references.
            let mut orders = definition.work_orders.clone();
            if definition.order_arrival_template.is_some() {
                let mut query =
                    tx.prepare("SELECT id FROM scenario_created_orders WHERE run=?1")?;
                for id in query.query_map([run], |row| row.get::<_, String>(0))? {
                    orders.push(id?);
                }
            }
            let warehouse = crate::warehouse::Run {
                id: run,
                site: settings.site(),
                clock,
                business_cursor: cursor,
                config,
                setup: definition.manufacturing.as_ref(),
                shared_smt: definition
                    .smt
                    .as_ref()
                    .filter(|setup| setup.shared_material),
                orders: &orders,
                plan: definition.analysis_plan.as_ref(),
                events: stored
                    .as_ref()
                    .map_or(&[], |s| s.timeline.events.as_slice()),
            };
            return stamp_read(warehouse.read(&tx, name, args));
        }
        let planning_enabled =
            definition.analysis_plan.is_some() || definition.planning_interventions;
        let planning_reads = access == ScenarioAccess::Execute
            && snapshot.is_some()
            && definition.manufacturing.is_some()
            && planning_enabled;
        if name == "describe_tool"
            && let Some(action) = args["name"]
                .as_str()
                .filter(|action| crate::planning::is_read(action))
        {
            return Ok(if access != ScenarioAccess::Execute {
                Err(reject("UNKNOWN_TOOL", "name"))
            } else if !planning_reads {
                Err(reject("PLANNING_UNAVAILABLE", "run_id"))
            } else {
                Ok(json!({"ok":true,"tool":crate::planning::spec(action)}))
            });
        }
        if crate::planning::is_read(name) {
            let (Some(settings), Some(setup), true) =
                (&snapshot, &definition.manufacturing, planning_reads)
            else {
                return Ok(Err(reject("PLANNING_UNAVAILABLE", "run_id")));
            };
            return stamp_read(
                crate::planning::Run {
                    id: run,
                    site: settings.site(),
                    cursor,
                    clock,
                    plan: definition.analysis_plan.as_ref(),
                    interventions: definition.planning_interventions,
                    setup,
                    initial_orders: &definition.work_orders,
                    arrival_template: definition.order_arrival_template.as_deref(),
                    events: stored
                        .as_ref()
                        .map_or(&[], |state| state.timeline.events.as_slice()),
                }
                .read(&tx, name, args),
            );
        }
        let equipment_reads = access == ScenarioAccess::Execute
            && snapshot.is_some()
            && definition.production_flow.is_some()
            && definition.manufacturing.is_some();
        if name == "describe_tool"
            && access == ScenarioAccess::Execute
            && let Some(action) = args["name"]
                .as_str()
                .filter(|name| crate::equipment_analysis::is_read(name))
        {
            if !equipment_reads {
                return Ok(Err(reject("EQUIPMENT_ANALYSIS_UNAVAILABLE", "run_id")));
            }
            return Ok(Ok(
                json!({"ok":true,"tool":catalog::equipment_read_spec(action)}),
            ));
        }
        if crate::equipment_analysis::is_read(name) {
            let (Some(topology), Some(settings), Some(setup)) = (
                &definition.production_flow,
                &snapshot,
                &definition.manufacturing,
            ) else {
                return Ok(Err(reject("EQUIPMENT_ANALYSIS_UNAVAILABLE", "run_id")));
            };
            let fault_sources = if let Some(config) = &definition.equipment_facts {
                config.fault_sources().collect()
            } else if setup.equipment_events && definition.model == mom_model_cnc::ID {
                BTreeSet::from([definition
                    .model_parameters
                    .get("asset")
                    .and_then(Value::as_str)
                    .unwrap_or(setup.equipment_asset())])
            } else {
                BTreeSet::new()
            };
            let dashboard = crate::equipment_analysis::Run {
                id: run,
                topology,
                settings,
                plan: definition.analysis_plan.as_ref(),
                events: stored
                    .as_ref()
                    .map_or(&[], |s| s.timeline.events.as_slice()),
                clock,
                loss_detail: false,
                minute_history: stored
                    .as_ref()
                    .is_some_and(Simulation::has_host_minute_history),
                evidence: crate::mes::equipment_evidence(&tx, run)?,
                fault_sources,
            };
            return stamp_read(dashboard.read(name, args));
        }
        let lean_reads = access == ScenarioAccess::Execute
            && snapshot.is_some()
            && definition.manufacturing.is_some()
            && definition.work_order_stages == Some(true);
        if name == "describe_tool"
            && let Some(action) = args["name"]
                .as_str()
                .filter(|action| crate::lean_analysis::is_read(action))
        {
            return Ok(if access != ScenarioAccess::Execute {
                Err(reject("UNKNOWN_TOOL", "name"))
            } else if !lean_reads {
                Err(reject("LEAN_ANALYSIS_UNAVAILABLE", "run_id"))
            } else {
                Ok(json!({"ok":true,"tool":crate::lean_analysis::spec(action)}))
            });
        }
        if crate::lean_analysis::is_read(name) {
            if !lean_reads {
                return Ok(Err(reject("LEAN_ANALYSIS_UNAVAILABLE", "run_id")));
            }
            if self.desktop_scope.is_some()
                && name == crate::lean_analysis::FLOW
                && definition
                    .order_arrival_template
                    .as_deref()
                    .is_some_and(|template| args["work_order"].as_str() == Some(template))
            {
                return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "work_order")));
            }
            let settings = snapshot.as_ref().expect("lean reads require snapshot");
            let setup = definition
                .manufacturing
                .as_ref()
                .expect("lean reads require manufacturing");
            let events: &[mom_des::Event] = stored
                .as_ref()
                .map_or(&[], |state| state.timeline.events.as_slice());
            let from = args.get("from_minute").and_then(Value::as_u64).unwrap_or(0);
            let to = args
                .get("to_minute")
                .and_then(Value::as_u64)
                .unwrap_or(clock)
                .min(clock);
            let mut assembly = crate::lean_analysis::Assembly::default();
            let mut delivery = None;
            use mom_mcp::mes_world::DesktopDomain;
            if planning_reads && self.desktop_tile_available(DesktopDomain::Planning) {
                let plan = crate::planning::Run {
                    id: run,
                    site: settings.site(),
                    cursor,
                    clock,
                    plan: definition.analysis_plan.as_ref(),
                    interventions: definition.planning_interventions,
                    setup,
                    initial_orders: &definition.work_orders,
                    arrival_template: definition.order_arrival_template.as_deref(),
                    events,
                };
                if let Some(overview) = crate::lean_analysis::planning_overview(&plan, &tx)? {
                    delivery = crate::lean_analysis::delivery_tile(&overview);
                    assembly.wip = crate::lean_analysis::wip_tile(&overview);
                }
            }
            if equipment_reads
                && self.desktop_tile_available(DesktopDomain::Equipment)
                && let (Some(topology), Some(setup)) =
                    (&definition.production_flow, &definition.manufacturing)
            {
                let fault_sources = if let Some(config) = &definition.equipment_facts {
                    config.fault_sources().collect()
                } else if setup.equipment_events && definition.model == mom_model_cnc::ID {
                    BTreeSet::from([definition
                        .model_parameters
                        .get("asset")
                        .and_then(Value::as_str)
                        .unwrap_or(setup.equipment_asset())])
                } else {
                    BTreeSet::new()
                };
                let mut window = Map::new();
                window.insert("from_minute".into(), json!(from));
                window.insert("to_minute".into(), json!(to));
                let dashboard = crate::equipment_analysis::Run {
                    id: run,
                    topology,
                    settings,
                    plan: definition.analysis_plan.as_ref(),
                    events,
                    clock,
                    loss_detail: false,
                    minute_history: stored
                        .as_ref()
                        .is_some_and(Simulation::has_host_minute_history),
                    evidence: crate::mes::equipment_evidence(&tx, run)?,
                    fault_sources,
                };
                if let Ok(Ok(overview)) =
                    dashboard.read(crate::equipment_analysis::OVERVIEW, &window)
                {
                    assembly.oee = crate::lean_analysis::oee_tile(&overview);
                }
            }
            if warehouse_reads
                && self.desktop_tile_available(DesktopDomain::Warehouse)
                && let Some(config) = &definition.warehouse_plan
            {
                let mut orders = definition.work_orders.clone();
                if definition.order_arrival_template.is_some() {
                    let mut query =
                        tx.prepare("SELECT id FROM scenario_created_orders WHERE run=?1")?;
                    for id in query.query_map([run], |row| row.get::<_, String>(0))? {
                        orders.push(id?);
                    }
                }
                let mut window = Map::new();
                window.insert("from_minute".into(), json!(from));
                window.insert("to_minute".into(), json!(to));
                let warehouse = crate::warehouse::Run {
                    id: run,
                    site: settings.site(),
                    clock,
                    business_cursor: cursor,
                    config,
                    setup: Some(setup),
                    shared_smt: definition
                        .smt
                        .as_ref()
                        .filter(|setup| setup.shared_material),
                    orders: &orders,
                    plan: definition.analysis_plan.as_ref(),
                    events,
                };
                if let Ok(Ok(overview)) = warehouse.read(&tx, "read_warehouse_overview", &window) {
                    let (available, coverage) = crate::lean_analysis::warehouse_tiles(&overview);
                    assembly.available = available;
                    assembly.coverage_days = coverage;
                }
            }
            if quality_reads {
                let mut window = Map::new();
                window.insert("from_minute".into(), json!(from));
                window.insert(
                    "to_minute".into(),
                    json!(to.saturating_add(1).min(clock.saturating_add(1))),
                );
                let quality = crate::quality_analysis::Run {
                    id: run,
                    settings,
                    events,
                    clock,
                    cursor,
                    machining_inspections: setup.machining_inspections,
                    automatic_rework: setup
                        .automatic_inspection
                        .as_ref()
                        .is_some_and(|inspection| inspection.quality_facts.is_some()),
                };
                if let Ok(Ok(overview)) =
                    quality.read(&tx, crate::quality_analysis::OVERVIEW, &window)
                {
                    assembly.fpy = crate::lean_analysis::fpy_tile(&overview);
                    let queue = overview
                        .get("outstanding_orders")
                        .cloned()
                        .unwrap_or(0.into());
                    assembly.bottleneck = Some(match assembly.bottleneck.take() {
                        Some(mut value) => {
                            value["disposition_queue_orders"] = queue;
                            value
                        }
                        None => json!({"disposition_queue_orders": queue}),
                    });
                }
            }
            return stamp_read(
                crate::lean_analysis::Run {
                    id: run,
                    clock,
                    events,
                    delivery,
                    assembly,
                }
                .read(name, args),
            );
        }
        if name == PRODUCTION_TREND {
            if !definition
                .manufacturing
                .as_ref()
                .is_some_and(|setup| setup.automatic_inspection.is_some())
                || stored
                    .as_ref()
                    .is_some_and(|state| !state.has_host_minute_history())
            {
                return Ok(Err(reject("TREND_UNAVAILABLE", "run_id")));
            }
            let after = args["after_minute"].as_u64().unwrap();
            if after > clock {
                return Ok(Err(reject("INVALID_CURSOR", "after_minute")));
            }
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(1000);
            let end = clock.min(after + limit);
            let points = stored
                .as_ref()
                .map_or(Ok(Vec::new()), |state| state.good_output_points(after, end))?;
            let mut series = vec![
                json!({"key":"good_output_cum","label":"累计合格产出","unit":"件",
                "points":points}),
            ];
            if let (Some(settings), Some(setup), Some(plan)) = (
                &snapshot,
                &definition.manufacturing,
                &definition.analysis_plan,
            ) {
                series.extend(
                    crate::planning::Run {
                        id: run,
                        site: settings.site(),
                        cursor,
                        clock,
                        plan: Some(plan),
                        interventions: definition.planning_interventions,
                        setup,
                        initial_orders: &definition.work_orders,
                        arrival_template: definition.order_arrival_template.as_deref(),
                        events: stored
                            .as_ref()
                            .map_or(&[], |state| state.timeline.events.as_slice()),
                    }
                    .production_trend_series(&tx, after, end)?,
                );
            }
            let data = json!({"ok":true,"run_id":run,"committed_minute":clock,
                "next_after_minute":end,"has_more":end < clock,"trend":{"series":series}});
            return if access == ScenarioAccess::Execute {
                stamp_read(Ok(Ok(data)))
            } else {
                Ok(Ok(data))
            };
        }
        let equipment_calendar = definition.equipment_calendar(
            snapshot.as_ref(),
            target_minute.map_or(clock, |minute| minute as u64),
        )?;
        let previous_calendar = if target_minute.is_some() && definition.equipment_facts.is_some() {
            definition.equipment_calendar(snapshot.as_ref(), clock)?
        } else {
            equipment_calendar.clone()
        };
        if let (Some(setup), Some(topology)) =
            (&mut definition.manufacturing, &definition.production_flow)
        {
            setup.devices_by_center = topology.device_pool();
            if let Some(monitor) = stored.as_ref().and_then(|state| state.equipment.as_ref()) {
                setup.unavailable_devices = monitor.unavailable(clock, &previous_calendar);
            } else if let Some(config) = &definition.equipment_facts {
                setup.unavailable_devices =
                    Monitor::new(config.clone()).unavailable(clock, &previous_calendar);
            }
            if definition.model == mom_model_cnc::ID {
                setup.equipment_asset = definition
                    .model_parameters
                    .get("asset")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
        }
        let mut created = BTreeMap::new();
        if definition.capabilities.contains(&Action::CreateWorkOrder)
            || definition.order_arrival_template.is_some()
        {
            let mut statement = tx.prepare(
                "SELECT id,template,demand,serial FROM scenario_created_orders WHERE run=?1",
            )?;
            let mut rows = statement.query([run])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let template: String = row.get(1)?;
                let demand: String = row.get(2)?;
                if let Some(setup) = &mut definition.assembly {
                    let serial: String = row.get(3)?;
                    setup
                        .add_order(&id, &template, &serial)
                        .map_err(anyhow::Error::msg)?;
                }
                definition.work_orders.push(id.clone());
                created.insert(id, (template, demand));
            }
        }
        if name == "apply_planning_intervention" {
            if !definition.planning_interventions || snapshot.is_none() {
                return Ok(Err(reject("PLANNING_INTERVENTION_UNAVAILABLE", "run_id")));
            }
            return apply_planning_intervention(tx, run, &definition, args, stored, &seed, cursor);
        }
        if matches!(
            name,
            "advance_to" | "advance_run" | "intervene_run" | "inspect_run"
        ) {
            let model = definition.runtime_model()?;
            let mut state =
                Simulation::restore_or_start(stored, &seed, &definition.event_rules, &model)?;
            let committed_events = state.timeline.events.len();
            if name == "inspect_run" {
                let replay_verified =
                    state.verify_replay(seed.parse()?, &definition.event_rules, &model)?;
                let mut inspection = json!({"ok":true,"seed":seed,"definition":definition,"model":definition.model,
                    "model_version":definition.model_version,"engine_version":env!("CARGO_PKG_VERSION"),
                    "diagnosis":model.base.diagnosis(),"replay_verified":replay_verified,"replay":state});
                if let Some(config) = &definition.process_sampling {
                    inspection["process_sampling"] =
                        crate::process_sampling::summary(&tx, run, config, None)?;
                }
                return Ok(Ok(inspection));
            }

            if definition.equipment_facts.is_some() && target_minute.is_none() {
                return Ok(Err(if name == "advance_run" {
                    reject("MINUTE_ADVANCE_REQUIRED", "run_id")
                } else {
                    reject("INTERVENTION_UNSUPPORTED", "action")
                }));
            }
            let command = if target_minute.is_some() {
                state.enable_host_history();
                let equipment = if let Some(config) = &definition.equipment_facts {
                    let initial = if state.equipment.is_none() {
                        state.equipment = Some(Monitor::new(config.clone()));
                        let setup = definition
                            .manufacturing
                            .as_ref()
                            .expect("equipment production setup");
                        Some(Frame {
                            calendar: previous_calendar,
                            activity: crate::mes::equipment_activity(
                                &tx,
                                run,
                                setup,
                                &definition.work_orders,
                                config,
                                state.timeline.clock,
                            )?,
                        })
                    } else {
                        None
                    };
                    Some(Minute {
                        initial,
                        current: Frame {
                            calendar: equipment_calendar.clone(),
                            activity: BTreeMap::new(),
                        },
                        worked: BTreeSet::new(),
                    })
                } else {
                    None
                };
                Command::Advance {
                    repetitions: 1,
                    event_budget: mom_des::MAX_STEP_EVENTS,
                    minutes: Some(1),
                    advance_idle: true,
                    machining_completions: Vec::new(),
                    assembly_completions: Vec::new(),
                    inspection_completions: Vec::new(),
                    quality_facts: Vec::new(),
                    work_order_stages: Vec::new(),
                    equipment,
                }
            } else if name == "advance_run" {
                Command::Advance {
                    repetitions: 1,
                    event_budget: args.get("max_events").and_then(Value::as_u64).unwrap_or(1)
                        as usize,
                    minutes: args.get("max_minutes").and_then(Value::as_u64),
                    advance_idle: snapshot.is_some(),
                    machining_completions: Vec::new(),
                    assembly_completions: Vec::new(),
                    inspection_completions: Vec::new(),
                    quality_facts: Vec::new(),
                    work_order_stages: Vec::new(),
                    equipment: None,
                }
            } else {
                Command::Intervene {
                    action: args["action"].as_str().expect("validated action").into(),
                }
            };
            if matches!(&command, Command::Intervene { action } if action.starts_with("assembly_test:"))
            {
                return Ok(Err(reject("INTERVENTION_UNSUPPORTED", "action")));
            }
            let stop = match state.execute(command, &definition.event_rules, &model) {
                Ok(stop) => stop,
                Err(code) => {
                    return Ok(Err(reject(
                        code,
                        if matches!(name, "advance_to" | "advance_run") {
                            "run_id"
                        } else {
                            "action"
                        },
                    )));
                }
            };
            if let Some(target) = target_minute
                && (state.timeline.clock != target as u64
                    || !matches!(stop, "time_budget" | "queue_empty"))
            {
                return Ok(Ok(
                    json!({"ok":false,"code":"ADVANCE_LIMIT_REACHED","field":"target_minute","stop":stop}),
                ));
            }
            let project_equipment = definition.manufacturing.is_some();
            if let Err(code) = minute_commit::project(
                &tx,
                minute_commit::Projection {
                    definition: &mut definition,
                    settings: snapshot.as_ref(),
                    run,
                    committed_events,
                    clock: state.timeline.clock,
                    receipt_inspection: snapshot
                        .as_ref()
                        .and_then(RunSettings::default_receipt_inspection),
                    timed_minute: target_minute,
                    scan_retained_timeline: true,
                    project_equipment,
                    run_timed_operations: target_minute.is_some(),
                },
                &mut state,
            )? {
                return Ok(Err(reject(code, "target_minute")));
            }
            if target_minute.is_some() {
                state.compact_host_minute();
            }
            store_simulation(&tx, run, &state)?;
            let response = if let Some(target) = target_minute {
                let business_cursor: i64 = tx.query_row(
                    "SELECT cursor FROM scenario_runs WHERE id=?1",
                    [run],
                    |row| row.get(0),
                )?;
                let receipt = json!({"ok":true,"run_id":run,"committed_minute":target,
                    "event_cursor":state.timeline.event_cursor(),"business_cursor":business_cursor});
                tx.execute(
                    "INSERT INTO scenario_advance_receipts (run,minute,response) VALUES (?1,?2,?3)",
                    params![run, target, receipt.to_string()],
                )?;
                receipt
            } else {
                json!({"ok":true,"clock":state.timeline.clock,
                    "event_cursor":state.timeline.event_cursor(),"stop":stop})
            };
            tx.commit()?;
            return Ok(Ok(response));
        }
        let handoff_enabled = snapshot.is_some()
            && definition.scenario_id == "cnc"
            && definition.manufacturing.is_some()
            && definition.capabilities.contains(&Action::ListOperations);
        let mut capabilities = definition
            .capabilities
            .iter()
            .copied()
            .chain(handoff_enabled.then_some(Action::ListShiftHandoff))
            .filter(|action| access != ScenarioAccess::ReadOnly || action.spec().effect == "read");
        if name == "search_tools" {
            return Ok(Ok(
                json!({"ok":true,"tools":catalog::search(capabilities, args, include_trend, equipment_reads, quality_reads, planning_reads, warehouse_reads, lean_reads)}),
            ));
        }
        let action = args["name"].as_str().unwrap();
        let Some(action) = Action::named(action) else {
            return Ok(Err(reject("UNKNOWN_TOOL", "name")));
        };
        if !capabilities.any(|available| available == action) {
            return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
        }
        let bom_enabled = definition.capabilities.contains(&Action::CreateBomRevision);
        let route_enabled = definition
            .capabilities
            .contains(&Action::CreateRouteRevision);
        let snapshot_enabled = definition.capabilities.contains(&Action::GetOrderSnapshot);
        let default_route_work_center = snapshot
            .as_ref()
            .and_then(RunSettings::default_route_work_center);
        let mut spec = match action {
            Action::SetRouteOperations => crate::routes::spec(action, default_route_work_center),
            Action::GetReleaseReadiness | Action::ReleaseWorkOrder if snapshot_enabled => {
                crate::snapshots::release_spec(action)
            }
            Action::ReverseInventoryMovement if definition.operation_material_reversals => {
                crate::operation_reversals::extend_spec(crate::receipt_reversals::extend_spec(
                    action.spec(),
                ))
            }
            Action::ReverseInventoryMovement if definition.receipt_reversals => {
                crate::receipt_reversals::extend_spec(action.spec())
            }
            Action::CreateStockTransfer if definition.partial_lot_transfers => {
                crate::transfers::partial_spec()
            }
            Action::ActivateRevision => crate::items::spec(action, bom_enabled, route_enabled),
            Action::ValidateRevision => crate::bom::validation_spec(route_enabled),
            _ => action.spec(),
        };
        if action == Action::CreateInspection
            && (definition
                .capabilities
                .contains(&Action::ReleaseReceiptInspection)
                || definition
                    .capabilities
                    .contains(&Action::RecordReceiptDisposition))
        {
            spec.input["properties"]["receipt_id"] = catalog::text();
        }
        if matches!(action, Action::CreateInspection | Action::GetInspection)
            && definition
                .manufacturing
                .as_ref()
                .is_some_and(|setup| setup.machining_inspections)
        {
            crate::quality::add_machining_inspection_schema(action, &mut spec);
        }
        if action == Action::PostOperationReport && !definition.issued_report_inputs() {
            spec.input["properties"]
                .as_object_mut()
                .unwrap()
                .remove("material_inputs");
        }
        if action == Action::PostOperationReport
            && definition.capabilities.contains(&Action::MoveWip)
        {
            spec.input["properties"]["wip_inputs"] = crate::wip::inputs_schema();
        }
        let shared_smt = definition
            .smt
            .as_ref()
            .filter(|setup| setup.shared_material);
        if action == Action::SmtRework && shared_smt.is_some_and(|setup| setup.shared_rework) {
            spec = crate::smt::shared_rework_spec(spec);
        }
        if action == Action::SmtPlace
            && let Some(setup) = shared_smt
        {
            spec = crate::smt::placement_spec(spec, setup.spliced_placement);
        }
        let default_unit = snapshot.as_ref().and_then(RunSettings::default_item_unit);
        let item_number_prefix = snapshot.as_ref().and_then(RunSettings::item_number_prefix);
        if action == Action::CreateItem
            && let Some(unit) = default_unit
        {
            spec.input["required"]
                .as_array_mut()
                .expect("item input required fields")
                .retain(|field| field != "base_unit");
            spec.input["properties"]["base_unit"]["default"] = json!(unit);
        }
        if action == Action::CreateItem
            && let Some(prefix) = item_number_prefix
        {
            spec.input["required"]
                .as_array_mut()
                .expect("item input required fields")
                .retain(|field| field != "item_id");
            spec.input["properties"]["item_id"]["description"] =
                json!(format!("省略时按 {prefix}-000001 格式分配物料编号"));
        }
        let default_receipt_inspection = snapshot
            .as_ref()
            .and_then(RunSettings::default_receipt_inspection);
        if action == Action::CreateReceipt
            && let Some(required) = default_receipt_inspection
        {
            spec.input["required"]
                .as_array_mut()
                .expect("receipt input required fields")
                .retain(|field| field != "requires_inspection");
            spec.input["properties"]["requires_inspection"]["default"] = json!(required);
        }
        if name == "describe_tool" {
            let mut tool = serde_json::to_value(spec)?;
            if action == Action::CreateItem && item_number_prefix.is_some() {
                tool["errors"]
                    .as_array_mut()
                    .expect("serialized tool errors")
                    .push(json!("ITEM_NUMBER_EXHAUSTED"));
            }
            if (snapshot.is_some() || definition.production_flow.is_some())
                && production_settings::dispatch_field(action).is_some()
            {
                let errors = tool["errors"]
                    .as_array_mut()
                    .expect("serialized tool errors");
                for code in production_settings::DISPATCH_ERRORS {
                    if *code == "WORK_CENTER_OFF_SHIFT" && snapshot.is_none() {
                        continue;
                    }
                    let code = json!(code);
                    if !errors.contains(&code) {
                        errors.push(code);
                    }
                }
            }
            return Ok(Ok(json!({"ok":true,"tool":tool})));
        }
        let parameters = args["arguments"].as_object().unwrap();
        if let Err(error) = catalog::validate(&spec.input, parameters) {
            return Ok(Err(error));
        }
        if access == ScenarioAccess::Execute && spec.effect == "write" {
            let Some(reference) = authorization else {
                return Ok(Err(reject("APPROVAL_REQUIRED", "authorization_ref")));
            };
            let Some(key) = parameters.get("idempotency_key").and_then(Value::as_str) else {
                return Ok(Err(Rejection::invalid("idempotency_key")));
            };
            if !bind_write_authorization(&tx, run, key, reference)? {
                return Ok(Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key")));
            }
        }
        if matches!(
            action,
            Action::GetOrderSnapshot | Action::AssessEngineeringChange
        ) {
            return crate::snapshots::query(
                &tx,
                run,
                action,
                parameters["work_order"].as_str().unwrap(),
                definition.production_flow.as_ref(),
            );
        }
        let mut definition_snapshot = None;
        if snapshot_enabled
            && matches!(
                action,
                Action::GetReleaseReadiness | Action::ReleaseWorkOrder
            )
        {
            let order = parameters["work_order"].as_str().unwrap();
            if !definition.work_orders.iter().any(|id| id == order) {
                return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "work_order")));
            }
            if action == Action::ReleaseWorkOrder {
                let key = parameters["idempotency_key"].as_str().unwrap();
                let request = json!({"action":action,"arguments":parameters}).to_string();
                let saved = tx
                    .query_row(
                        "SELECT request,response FROM scenario_requests WHERE run=?1 AND key=?2",
                        params![run, key],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()?;
                if let Some((original, response)) = saved {
                    return Ok(if original == request {
                        Ok(serde_json::from_str(&response)?)
                    } else {
                        Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key"))
                    });
                }
            }
            let mut selection =
                match crate::snapshots::selection(&parameters["definition_selection"]) {
                    Ok(selection) => selection,
                    Err(error) => return Ok(Err(error)),
                };
            if let Some(setup) = definition
                .assembly
                .as_ref()
                .filter(|setup| setup.configuration_bom)
            {
                let Some(configuration) = setup.configuration(order) else {
                    return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "work_order")));
                };
                selection.configuration = Some(configuration.to_owned());
            }
            let resolved = crate::snapshots::resolve(
                &tx,
                run,
                order,
                &selection,
                definition.production_flow.as_ref(),
            )?;
            match (action, resolved) {
                (Action::ReleaseWorkOrder, Ok(snapshot))
                    if snapshot["fingerprint"] == parameters["snapshot_fingerprint"] =>
                {
                    definition_snapshot = Some(snapshot);
                }
                (Action::ReleaseWorkOrder, _) => {
                    return Ok(Err(reject("SNAPSHOT_CHANGED", "snapshot_fingerprint")));
                }
                (_, Ok(snapshot)) => definition_snapshot = Some(snapshot),
                (_, Err(error)) => return Ok(Err(error)),
            }
        }
        if matches!(action, Action::HoldStockLot | Action::ReleaseStockLotHold) {
            return crate::lot_quality::invoke(tx, run, action, parameters, cursor, clock);
        }
        if action.is_reservation_action() {
            let order = match action {
                Action::ReserveMaterial => {
                    Some(parameters["work_order"].as_str().unwrap().to_owned())
                }
                Action::PickMaterial | Action::IssueMaterialToOperation => tx
                    .query_row(
                        "SELECT work_order FROM stock_reservations WHERE run=?1 AND reservation=?2",
                        params![run, parameters["reservation_id"].as_str().unwrap()],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?,
                _ => None,
            };
            let quantity = if let (Some(setup), Some(order)) = (shared_smt, order.as_deref()) {
                crate::smt::planned_units(setup, order)
                    + crate::smt::rework_units(&tx, run, setup, order)?
            } else if let (Some(setup), Some(order)) = (&definition.manufacturing, order.as_deref())
            {
                setup.order_quantity(order) as i64
            } else if definition.manufacturing.is_some() {
                crate::mes::QUANTITY as i64
            } else {
                1
            };
            let eligible = if let Some(order) = &order {
                read_work_order(&tx, run, &definition, order)?.is_some_and(|order| {
                    order["completion_confirmed"] != true
                        && !(shared_smt.is_some() && order["status"] == "complete")
                        && !matches!(
                            order["status"].as_str(),
                            Some("planned" | "cancelled" | "closed" | "completed")
                        )
                })
            } else {
                true
            };
            let issue = if action == Action::IssueMaterialToOperation
                && let Some(order) = &order
            {
                let operation = parameters["operation"].as_str().unwrap();
                let rows = if let Some(setup) = &definition.assembly {
                    crate::assembly::operations(&tx, run, setup, Some(order))?
                } else if let Some(setup) = &definition.manufacturing {
                    crate::mes::operations(&tx, run, setup, &definition.work_orders, Some(order))?
                } else {
                    Vec::new()
                };
                let snapshot = crate::snapshots::load(&tx, run, order)?;
                let center = snapshot.as_ref().and_then(|snapshot| {
                    snapshot["route"]["operations"][operation]["work_center"].as_str()
                });
                let actual = rows.iter().find(|row| row.operation == operation);
                if let Some(code) = crate::quality::blocking(&tx, run, order)? {
                    Err(if code == "QUALITY_SCRAPPED" {
                        "QUALITY_SCRAPPED"
                    } else {
                        "QUALITY_HOLD"
                    })
                } else if let Some(setup) = shared_smt {
                    if operation != crate::smt::PLACEMENT || center != Some(crate::smt::WORK_CENTER)
                    {
                        Err("ISSUE_OPERATION_NOT_FOUND")
                    } else if crate::smt::can_issue(&tx, run, setup, order)? {
                        Ok(Some(crate::smt::WORK_CENTER.to_owned()))
                    } else {
                        Err("ISSUE_OPERATION_NOT_ELIGIBLE")
                    }
                } else if center.is_none() || actual.is_none() {
                    Err("ISSUE_OPERATION_NOT_FOUND")
                } else if definition
                    .manufacturing
                    .as_ref()
                    .is_some_and(|setup| setup.issued_report_inputs)
                    && operation != crate::mes::MATERIAL_INPUT_OPERATION
                {
                    Err("ISSUE_OPERATION_NOT_ELIGIBLE")
                } else if definition
                    .assembly
                    .as_ref()
                    .is_some_and(|setup| setup.issued_report_inputs)
                    && operation != "build"
                {
                    Err("ISSUE_OPERATION_NOT_ELIGIBLE")
                } else if let Some(actual) = actual
                    && matches!(actual.status, "dispatched" | "running")
                    && actual.blocking.is_none()
                    && (actual.work_center.as_deref() == center
                        || definition.manufacturing.as_ref().is_some_and(|setup| {
                            !setup.qualified_tools.is_empty()
                                && operation == crate::mes::MATERIAL_INPUT_OPERATION
                                && center.zip(actual.work_center.as_deref()).is_some_and(
                                    |(primary, assigned)| {
                                        crate::mes::eligible_center(setup, primary, assigned)
                                    },
                                )
                        }))
                {
                    Ok(actual.work_center.clone())
                } else {
                    Err("ISSUE_OPERATION_NOT_ELIGIBLE")
                }
            } else {
                Ok(None)
            };
            return crate::reservations::invoke(
                tx, run, action, parameters, cursor, quantity, eligible, issue,
            );
        }
        if action == Action::GetMaterialRequirements {
            let order = parameters["work_order"].as_str().unwrap();
            let quantity = if let Some(setup) = shared_smt {
                crate::smt::planned_units(setup, order)
                    + crate::smt::rework_units(&tx, run, setup, order)?
            } else if let Some(setup) = &definition.manufacturing {
                setup.order_quantity(order) as i64
            } else {
                1
            };
            return crate::inventory::requirements(&tx, run, order, quantity);
        }
        if matches!(
            action,
            Action::CreateStockTransfer
                | Action::PostStockTransfer
                | Action::ReverseInventoryMovement
        ) {
            let order_quantity = if definition.assembly.is_some() {
                1
            } else {
                crate::mes::QUANTITY as i64
            };
            return crate::transfers::invoke(tx, run, action, parameters, cursor, order_quantity);
        }
        if action.is_receipt_action() {
            return crate::inventory::invoke(
                tx,
                run,
                action,
                parameters,
                cursor,
                default_receipt_inspection,
            );
        }
        if action.is_route_action()
            || (matches!(action, Action::ActivateRevision | Action::ValidateRevision)
                && parameters["revision_type"] == "route")
        {
            return crate::routes::invoke(
                tx,
                run,
                action,
                parameters,
                cursor,
                default_route_work_center,
                definition.production_flow.as_ref(),
            );
        }
        if action.is_bom_action()
            || (action == Action::ActivateRevision && parameters["revision_type"] == "bom")
        {
            if !definition.capabilities.contains(&Action::CreateBomRevision) {
                return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
            }
            return crate::bom::invoke(tx, run, action, parameters, cursor);
        }
        if action.is_item_action() {
            return crate::items::invoke(
                tx,
                run,
                action,
                parameters,
                cursor,
                default_unit,
                item_number_prefix,
            );
        }
        if matches!(
            action,
            Action::CreateInspectionPlanRevision
                | Action::ActivateInspectionPlanRevision
                | Action::CreateInspection
                | Action::ListInspections
                | Action::GetInspection
                | Action::RecordMeasurement
                | Action::CompleteInspection
                | Action::OpenNonconformance
                | Action::PlaceQualityHold
                | Action::DispositionNonconformance
                | Action::ReleaseQualityHold
        ) {
            let mut stored = stored;
            let machining = definition
                .manufacturing
                .as_ref()
                .filter(|setup| setup.machining_inspections);
            let simulation = if snapshot.is_some()
                && machining.is_some_and(|setup| !setup.first_article_facts)
                && action == Action::CompleteInspection
            {
                let model = definition.runtime_model()?;
                Some(Simulation::restore_or_start(
                    stored.take(),
                    &seed,
                    &definition.event_rules,
                    &model,
                )?)
            } else {
                None
            };
            let publish_fact = definition
                .manufacturing
                .as_ref()
                .filter(|setup| setup.first_article_facts)
                .map(|_| {
                    |tx: &Transaction<'_>, payload: Value| -> anyhow::Result<()> {
                        use crate::quality_facts::{Fact, Kind};
                        let model = definition.runtime_model()?;
                        let mut state = Simulation::restore_or_start(
                            stored,
                            &seed,
                            &definition.event_rules,
                            &model,
                        )?;
                        let first_article_failed = payload["stage"] == "first"
                            && payload["inspection_type"] == "first_article"
                            && payload["result"] == "fail";
                        let failure = first_article_failed.then(|| Fact {
                            kind: Kind::FirstArticleFailed,
                            payload: crate::quality_facts::bound_first_article(&payload),
                        });
                        let mut facts = vec![Fact {
                            kind: Kind::Inspection,
                            payload,
                        }];
                        facts.extend(failure);
                        state
                            .execute(
                                Command::ObserveQuality { facts },
                                &definition.event_rules,
                                &model,
                            )
                            .map_err(anyhow::Error::msg)?;
                        tx.execute(
                            "INSERT INTO des_runs (run,state) VALUES (?1,?2)
                         ON CONFLICT(run) DO UPDATE SET state=excluded.state",
                            params![run, serde_json::to_string(&state)?],
                        )?;
                        Ok(())
                    }
                });
            return crate::quality::invoke(
                tx,
                run,
                &definition.work_orders,
                action,
                parameters,
                cursor,
                definition
                    .capabilities
                    .contains(&Action::ActivateInspectionPlanRevision),
                definition
                    .manufacturing
                    .as_ref()
                    .is_some_and(|setup| setup.wip_movements),
                publish_fact,
                crate::quality::AnalysisContext {
                    clock,
                    manufacturing: machining,
                    simulation,
                },
            );
        }
        if definition
            .capabilities
            .contains(&Action::OpenNonconformance)
            && (matches!(
                action,
                Action::CompleteOperation
                    | Action::CompleteWorkOrder
                    | Action::CloseWorkOrder
                    | Action::CloseOrder
                    | Action::AssemblyDeliver
            ) || (matches!(action, Action::InspectUnits | Action::Disposition)
                && parameters["result"] == "pass"))
            && let Some(order) = parameters["work_order"].as_str()
            && let Some(code) = crate::quality::blocking(&tx, run, order)?
        {
            let key = parameters["idempotency_key"].as_str().unwrap();
            let has_receipt: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM scenario_requests WHERE run=?1 AND key=?2)",
                params![run, key],
                |row| row.get(0),
            )?;
            // A retry or key conflict is resolved by the write handler without a new mutation.
            if !has_receipt {
                return Ok(Ok(json!({"ok":false,"code":code,"field":"work_order"})));
            }
        }
        if action == Action::RequestMaintenance {
            let Some(setup) = definition
                .manufacturing
                .as_ref()
                .filter(|setup| setup.equipment_events)
            else {
                return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
            };
            let asset = parameters["asset"].as_str().expect("validated asset");
            let component_repair = definition.equipment_facts.is_some();
            let known_asset = definition.equipment_facts.as_ref().map_or_else(
                || asset == setup.equipment_asset(),
                |config| config.devices.contains_key(asset),
            );
            if !known_asset {
                return Ok(Err(reject("ASSET_NOT_FOUND", "asset")));
            }
            let key = parameters["idempotency_key"].as_str().unwrap();
            let request = json!({"action":action,"arguments":parameters}).to_string();
            let saved: Option<(String, String)> = tx
                .query_row(
                    "SELECT request,response FROM scenario_requests WHERE run=?1 AND key=?2",
                    params![run, key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((original, response)) = saved {
                return Ok(if original == request {
                    Ok(serde_json::from_str(&response)?)
                } else {
                    Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key"))
                });
            }
            if parameters["expected_cursor"].as_i64() != Some(cursor) {
                return Ok(Err(reject("VERSION_CONFLICT", "expected_cursor")));
            }
            if !component_repair
                && let Err(code) =
                    crate::mes::request_maintenance(&tx, run, setup, &definition.work_orders)?
            {
                return Ok(Err(reject(code, "asset")));
            }
            let model = definition.runtime_model()?;
            let mut state =
                Simulation::restore_or_start(stored, &seed, &definition.event_rules, &model)?;
            if component_repair && state.equipment.is_none() {
                return Ok(Err(reject("INVALID_STATE", "asset")));
            }
            let command = if component_repair {
                Command::RepairEquipment {
                    asset: asset.into(),
                }
            } else {
                Command::Intervene {
                    action: "maintenance".into(),
                }
            };
            if let Err(code) = state.execute(command, &definition.event_rules, &model) {
                return Ok(Err(reject(code, "asset")));
            }
            tx.execute("INSERT INTO des_runs (run,state) VALUES (?1,?2) ON CONFLICT(run) DO UPDATE SET state=excluded.state",
                params![run,serde_json::to_string(&state)?])?;
            let response = json!({"ok":true,"run_id":run,"asset":asset,"status":"maintenance_requested","cursor":cursor+1});
            tx.execute(
                "UPDATE scenario_runs SET cursor=cursor+1 WHERE id=?1",
                [run],
            )?;
            tx.execute(
                "INSERT INTO scenario_requests VALUES (?1,?2,?3,?4)",
                params![run, key, request, response.to_string()],
            )?;
            tx.commit()?;
            return Ok(Ok(response));
        }
        if action == Action::GetCommandResult {
            let key = parameters["idempotency_key"].as_str().unwrap();
            let saved: Option<String> = tx
                .query_row(
                    "SELECT response FROM scenario_requests WHERE run=?1 AND key=?2",
                    params![run, key],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(saved) = saved else {
                return Ok(Err(reject("COMMAND_RESULT_NOT_FOUND", "idempotency_key")));
            };
            let receipt: Value = serde_json::from_str(&saved)?;
            return Ok(Ok(json!({"ok":true,"run_id":run,"receipt":receipt})));
        }
        if action == Action::GetResourceCapability {
            let center = parameters["work_center"].as_str().unwrap();
            let result = if let Some(setup) = &definition.assembly {
                crate::assembly::resource_capability(&tx, run, setup, center)?
            } else if let Some(setup) = &definition.manufacturing {
                crate::mes::resource_capability(&tx, run, setup, &definition.work_orders, center)?
            } else {
                return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
            };
            return Ok(result
                .map(|resource| json!({"ok":true,"run_id":run,"resource":resource}))
                .ok_or_else(|| reject("RESOURCE_NOT_FOUND", "work_center")));
        }
        if action == Action::StartOperation
            && definition.capabilities.contains(&Action::PauseOperation)
            && !parameters.contains_key("expected_cursor")
        {
            return Ok(Err(reject("INVALID_ARGUMENT", "expected_cursor")));
        }
        if action == Action::DispatchOperation
            && definition
                .capabilities
                .contains(&Action::SetDispatchPriority)
        {
            for field in ["work_center", "expected_cursor"] {
                if !parameters.contains_key(field) {
                    return Ok(Err(reject("INVALID_ARGUMENT", field)));
                }
            }
        }
        if matches!(action, Action::CreateWorkOrder | Action::UpdateDraftOrder) {
            let id = parameters["work_order"].as_str().unwrap();
            let demand = parameters["source_demand"].as_str().unwrap();
            if !identifier(id) || demand.trim().is_empty() {
                return Ok(Err(reject(
                    "INVALID_ARGUMENT",
                    if !identifier(id) {
                        "work_order"
                    } else {
                        "source_demand"
                    },
                )));
            }
            let key = parameters["idempotency_key"].as_str().unwrap();
            let request = json!({"action":action,"arguments":parameters}).to_string();
            let saved: Option<(String, String)> = tx
                .query_row(
                    "SELECT request,response FROM scenario_requests WHERE run=?1 AND key=?2",
                    params![run, key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((original, response)) = saved {
                return Ok(if original == request {
                    Ok(serde_json::from_str(&response)?)
                } else {
                    Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key"))
                });
            }
            if parameters["expected_cursor"].as_i64() != Some(cursor) {
                return Ok(Err(reject("VERSION_CONFLICT", "expected_cursor")));
            }
            let template = if action == Action::CreateWorkOrder {
                if definition.order_arrival_template.is_some()
                    && id.starts_with(ARRIVAL_ORDER_PREFIX)
                {
                    return Ok(Err(Rejection::invalid("work_order")));
                }
                if definition.work_orders.iter().any(|order| order == id) {
                    return Ok(Err(reject("WORK_ORDER_EXISTS", "work_order")));
                }
                let template = parameters["template_work_order"].as_str().unwrap();
                if created.contains_key(template)
                    || !definition.work_orders.iter().any(|order| order == template)
                {
                    return Ok(Err(reject("TEMPLATE_NOT_FOUND", "template_work_order")));
                }
                let serial = parameters.get("serial").and_then(Value::as_str);
                if let Some(setup) = &mut definition.assembly {
                    let Some(serial) = serial.filter(|value| identifier(value)) else {
                        return Ok(Err(reject("INVALID_ARGUMENT", "serial")));
                    };
                    if let Err(code) = setup.add_order(id, template, serial) {
                        return Ok(Err(reject(code, "serial")));
                    }
                } else if serial.is_some() {
                    return Ok(Err(reject("INVALID_ARGUMENT", "serial")));
                }
                tx.execute(
                    INSERT_CREATED_ORDER,
                    params![run, id, template, demand, serial],
                )?;
                if planning_enabled && definition.manufacturing.is_some() {
                    crate::planning::record(&tx, run, "created", id, cursor + 1, clock, None)?;
                }
                template
            } else {
                let Some((template, _)) = created.get(id) else {
                    return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "work_order")));
                };
                if !read_work_order(&tx, run, &definition, id)?
                    .is_some_and(|order| order["status"] == "planned")
                {
                    return Ok(Err(reject("INVALID_STATE", "work_order")));
                }
                tx.execute(
                    "UPDATE scenario_created_orders SET demand=?3 WHERE run=?1 AND id=?2",
                    params![run, id, demand],
                )?;
                template
            };
            let response = json!({"ok":true,"run_id":run,"work_order":id,"status":"planned",
                "source_demand":demand,"template_work_order":template,"cursor":cursor+1});
            tx.execute(
                "UPDATE scenario_runs SET cursor=cursor+1 WHERE id=?1",
                [run],
            )?;
            tx.execute(
                "INSERT INTO scenario_requests VALUES (?1,?2,?3,?4)",
                params![run, key, request, response.to_string()],
            )?;
            tx.commit()?;
            return Ok(Ok(response));
        }
        if action == Action::ReleaseWorkOrders {
            let key = parameters["idempotency_key"].as_str().unwrap();
            let request = json!({"action":action,"arguments":parameters}).to_string();
            let saved: Option<(String, String)> = tx
                .query_row(
                    "SELECT request,response FROM scenario_requests WHERE run=?1 AND key=?2",
                    params![run, key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((original, response)) = saved {
                return Ok(if original == request {
                    Ok(serde_json::from_str(&response)?)
                } else {
                    Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key"))
                });
            }
            if parameters["expected_cursor"].as_i64() != Some(cursor) {
                return Ok(Err(reject("VERSION_CONFLICT", "expected_cursor")));
            }
            let mut apply_item: Box<
                dyn FnMut(&Map<String, Value>, i64) -> anyhow::Result<(Value, bool)>,
            > = if let Some(setup) = &definition.assembly {
                let model = definition.runtime_model()?;
                let mut simulation =
                    Simulation::restore_or_start(stored, &seed, &definition.event_rules, &model)?;
                let tx = &tx;
                let rules = &definition.event_rules;
                Box::new(move |args, version| {
                    crate::assembly::invoke(
                        tx,
                        run,
                        setup,
                        Action::ReleaseWorkOrder,
                        args,
                        version,
                        true,
                        &mut simulation,
                        rules,
                        &model,
                    )
                })
            } else if let Some(setup) = &definition.manufacturing {
                Box::new(|args, version| {
                    crate::mes::invoke(
                        &tx,
                        run,
                        setup,
                        &definition.work_orders,
                        Action::ReleaseWorkOrder,
                        args,
                        version,
                    )
                })
            } else {
                return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
            };
            let mut current = cursor;
            let mut results = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            // The prefix exceeds the public key length, so no direct request can claim an item key.
            let prefix = "_".repeat(257);
            for (index, id) in parameters["work_orders"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
            {
                let mut result = if seen.insert(id.as_str().unwrap()) {
                    let args = json!({"work_order":id,"expected_cursor":current,
                        "idempotency_key":format!("{prefix}{index}:{key}")});
                    let (response, changed) = apply_item(args.as_object().unwrap(), current)?;
                    if changed {
                        current += 1;
                        if planning_enabled && definition.manufacturing.is_some() {
                            crate::planning::record(
                                &tx,
                                run,
                                "released",
                                id.as_str().unwrap(),
                                current,
                                clock,
                                None,
                            )?;
                        }
                    }
                    response
                } else {
                    json!({"ok":false,"code":"DUPLICATE_WORK_ORDER"})
                };
                result["work_order"] = id.clone();
                results.push(result);
            }
            drop(apply_item);
            let response = json!({"ok":true,"run_id":run,"cursor":current,"results":results});
            tx.execute(
                "INSERT INTO scenario_requests VALUES (?1,?2,?3,?4)",
                params![run, key, request, response.to_string()],
            )?;
            tx.commit()?;
            return Ok(Ok(response));
        }
        if action == Action::GetReleaseReadiness
            && let Some(setup) = &definition.assembly
        {
            let mut response = crate::assembly::release_readiness(
                &tx,
                run,
                setup,
                parameters["work_order"].as_str().unwrap(),
                cursor,
            )?;
            if response["ok"] == true
                && let Some(snapshot) = definition_snapshot
            {
                response["definition_snapshot"] = snapshot;
            }
            return Ok(Ok(response));
        }
        if crate::fabrication::tools().any(|tool| tool.0 == action) {
            let Some(setup) = definition
                .fabrication
                .filter(|setup| setup.valid(&definition.model, action))
            else {
                return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
            };
            let events = stored
                .as_ref()
                .map_or(&[][..], |state| state.timeline.events.as_slice());
            let (response, changed) = crate::fabrication::invoke(
                &tx,
                run,
                setup,
                &definition.work_orders,
                action,
                parameters,
                cursor,
                events,
            )?;
            if changed {
                tx.commit()?;
            }
            return Ok(Ok(response));
        }
        if action == Action::GetAssemblyAsBuilt {
            let Some(setup) = &definition.assembly else {
                return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
            };
            return crate::assembly::as_built(
                &tx,
                run,
                setup,
                parameters["serial_number"].as_str().unwrap(),
            );
        }
        if crate::assembly::TOOLS.iter().any(|tool| tool.0 == action)
            || (matches!(
                action,
                Action::ReleaseWorkOrder
                    | Action::HoldWorkOrder
                    | Action::ResumeWorkOrder
                    | Action::CancelWorkOrder
                    | Action::CompleteWorkOrder
                    | Action::CloseWorkOrder
            ) && definition.assembly.is_some())
            || (definition.assembly.is_some()
                && matches!(
                    action,
                    Action::DispatchOperation
                        | Action::ReassignOperation
                        | Action::StartOperation
                        | Action::PauseOperation
                        | Action::ResumeOperation
                        | Action::PostOperationReport
                        | Action::ListOperationReports
                        | Action::ReverseOperationReport
                        | Action::CompleteOperation
                        | Action::SetDispatchPriority
                ))
        {
            let Some(setup) = &definition.assembly else {
                return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
            };
            let model = definition.runtime_model()?;
            let mut simulation =
                Simulation::restore_or_start(stored, &seed, &definition.event_rules, &model)?;
            let (mut response, changed) = crate::assembly::invoke(
                &tx,
                run,
                setup,
                action,
                parameters,
                cursor,
                definition.capabilities.contains(&Action::ReleaseWorkOrder),
                &mut simulation,
                &definition.event_rules,
                &model,
            )?;
            if changed {
                if let Some(rejection) =
                    definition.dispatch_rejection(snapshot.as_ref(), action, parameters, clock)?
                {
                    return Ok(Ok(rejection));
                }
                if action == Action::ReleaseWorkOrder
                    && let Some(snapshot) = &definition_snapshot
                {
                    crate::snapshots::freeze(&tx, run, parameters, snapshot, &mut response)?;
                }
                tx.commit()?;
            }
            return Ok(Ok(response));
        }
        if action.is_genealogy_action()
            && let Some(setup) = definition.assembly.as_ref()
        {
            if let Some(order) = parameters.get("work_order").and_then(Value::as_str)
                && !definition.work_orders.iter().any(|id| id == order)
            {
                return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "work_order")));
            }
            return Ok(Ok(crate::assembly::genealogy(
                &tx, run, setup, action, parameters,
            )?));
        }
        if let Some(setup) = shared_smt {
            if action.is_genealogy_action() {
                if let Some(order) = parameters.get("work_order").and_then(Value::as_str)
                    && !definition.work_orders.iter().any(|id| id == order)
                {
                    return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "work_order")));
                }
                return Ok(Ok(crate::smt::genealogy(
                    &tx, run, setup, action, parameters,
                )?));
            }
            if action == Action::GetReleaseReadiness {
                let order = parameters["work_order"].as_str().unwrap();
                let snapshot = definition_snapshot.as_ref().expect("configured snapshot");
                let route_ok = crate::smt::valid_frozen_placement(snapshot);
                let planned = crate::smt::work_order_status(&tx, run, setup, order)? == "planned";
                return Ok(Ok(
                    json!({"ok":true,"work_order":order,"ready":route_ok && planned,
                    "blocking":if !planned {Some("INVALID_STATE")} else if !route_ok {Some("CELL_NOT_CAPABLE")} else {None},
                    "cursor":cursor,"definition_snapshot":snapshot}),
                ));
            }
        }
        if crate::smt::TOOLS.iter().any(|tool| tool.0 == action)
            || (shared_smt.is_some() && action == Action::ReleaseWorkOrder)
        {
            let Some(setup) = &definition.smt else {
                return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
            };
            let events = stored
                .as_ref()
                .map_or(&[][..], |state| state.timeline.events.as_slice());
            if action == Action::ReleaseWorkOrder
                && !definition_snapshot
                    .as_ref()
                    .is_some_and(crate::smt::valid_frozen_placement)
            {
                return Ok(Ok(json!({"ok":false,"code":"CELL_NOT_CAPABLE"})));
            }
            let (mut response, changed) =
                crate::smt::invoke(&tx, run, setup, action, parameters, cursor, events)?;
            if changed {
                if let Some(snapshot) = definition_snapshot.as_ref() {
                    crate::snapshots::freeze(&tx, run, parameters, snapshot, &mut response)?;
                }
                tx.commit()?;
            }
            return Ok(Ok(response));
        }
        if action.is_genealogy_action()
            || matches!(
                action,
                Action::GetWip
                    | Action::MoveWip
                    | Action::ReverseWipMovement
                    | Action::ReceiveWorkOrderOutput
                    | Action::ReconcileWorkOrder
                    | Action::SplitWip
                    | Action::MergeWip
                    | Action::ConsolidateWip
                    | Action::CompleteCoating
            )
            || crate::mes::TOOLS.iter().any(|tool| tool.0 == action)
        {
            let Some(setup) = &definition.manufacturing else {
                return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
            };
            let priority_id = (action == Action::SetDispatchPriority
                && definition.analysis_plan.is_some()
                && !(definition.planning_interventions && snapshot.is_some()))
            .then(|| parameters["work_order"].as_str().unwrap());
            let prior_queue = if let Some(id) = priority_id
                && let Some(priority) =
                    crate::mes::order_priority(&tx, run, setup, &definition.work_orders, id)?
            {
                Some(crate::planning::Queue::for_order(
                    crate::mes::operations(&tx, run, setup, &definition.work_orders, None)?,
                    id,
                    priority,
                ))
            } else {
                None
            };
            let priority_order = (definition.planning_interventions
                && snapshot.is_some()
                && action == Action::SetDispatchPriority)
                .then(|| parameters["work_order"].as_str().unwrap());
            let before = match priority_order {
                Some(id) => {
                    crate::mes::planning_position(&tx, run, setup, &definition.work_orders, id)?
                }
                None => None,
            };
            let (mut response, changed) = crate::mes::invoke(
                &tx,
                run,
                setup,
                &definition.work_orders,
                action,
                parameters,
                cursor,
            )?;
            if changed
                && let Some(rejection) =
                    definition.dispatch_rejection(snapshot.as_ref(), action, parameters, clock)?
            {
                return Ok(Ok(rejection));
            }
            if changed
                && setup.flow_evidence.is_some()
                && let Some(state) = stored.as_ref()
            {
                crate::mes::flow_evidence::project(
                    &tx,
                    run,
                    setup,
                    &definition.work_orders,
                    definition.analysis_plan.as_ref(),
                    state,
                )?;
            }
            if changed && planning_enabled {
                let kind = match action {
                    Action::ReleaseWorkOrder => Some("released"),
                    Action::CancelWorkOrder => Some("cancelled"),
                    _ => None,
                };
                if let Some(kind) = kind {
                    crate::planning::record(
                        &tx,
                        run,
                        kind,
                        parameters["work_order"].as_str().unwrap(),
                        cursor + 1,
                        clock,
                        None,
                    )?;
                }
                if let (Some(id), Some(prior)) = (priority_id, prior_queue)
                    && let Some(priority) = response["priority"].as_u64()
                    && priority != prior.priority
                {
                    let after = crate::planning::Queue::for_order(
                        crate::mes::operations(&tx, run, setup, &definition.work_orders, None)?,
                        id,
                        priority,
                    );
                    crate::planning::record(
                        &tx,
                        run,
                        "priority",
                        id,
                        cursor + 1,
                        clock,
                        Some(&prior.change(&after, id)),
                    )?;
                }
            }
            if changed
                && let Some(id) = priority_order
                && let Some((previous, before)) = before
                && let Some((priority, after)) =
                    crate::mes::planning_position(&tx, run, setup, &definition.work_orders, id)?
                && priority != previous
            {
                let model = definition.runtime_model()?;
                let mut state =
                    Simulation::restore_or_start(stored, &seed, &definition.event_rules, &model)?;
                let fact = Fact::PriorityChanged {
                    work_order: id.to_owned(),
                    priority,
                    due_minute: planning_facts::due_at(
                        definition.analysis_plan.as_ref(),
                        &state.timeline.events,
                        id,
                        clock,
                    ),
                    affected_work_orders: planning_facts::rank_changes(&before, &after),
                };
                if let Err(code) = state.execute(
                    Command::ObservePlanning { fact },
                    &definition.event_rules,
                    &model,
                ) {
                    return Ok(Err(reject(code, "work_order")));
                }
                store_simulation(&tx, run, &state)?;
            }
            if changed && matches!(action, Action::InspectUnits | Action::Disposition) {
                let kind = if action == Action::InspectUnits {
                    "terminal_inspection"
                } else {
                    "disposition"
                };
                crate::quality_analysis::record(
                    &tx,
                    run,
                    kind,
                    parameters["work_order"].as_str().unwrap(),
                    cursor + 1,
                    clock,
                    parameters["result"].as_str(),
                )?;
            }
            if !changed
                && snapshot.is_some()
                && access == ScenarioAccess::Execute
                && setup.machining_inspections
                && matches!(
                    action,
                    Action::PostOperationReport | Action::CompleteOperation
                )
                && response["code"] == "QUALITY_HOLD"
                && parameters["operation"] == "machining"
                && let Some(order) = parameters["work_order"].as_str()
                && crate::quality_analysis::record_gate_denial(
                    &tx,
                    run,
                    order,
                    cursor,
                    clock,
                    parameters["idempotency_key"].as_str().unwrap(),
                )?
            {
                tx.commit()?;
                return Ok(Ok(response));
            }
            if action == Action::MesStatus
                && definition
                    .capabilities
                    .contains(&Action::PostOperationReport)
                && response["ok"] == true
            {
                if let Some(actions) = response["available_actions"].as_array_mut() {
                    for action in actions.iter_mut() {
                        if *action == "report_operation" {
                            *action = json!("post_operation_report");
                        }
                        if *action == "reverse_report" {
                            *action = json!("reverse_operation_report");
                        }
                    }
                }
            }
            if action == Action::MesStatus
                && definition.capabilities.contains(&Action::CloseWorkOrder)
                && response["available_actions"] == json!(["close_order"])
            {
                response["available_actions"] = if response["state"]["completion_confirmed"] == true
                {
                    json!(["close_work_order"])
                } else {
                    json!(["complete_work_order"])
                };
            }
            if action == Action::GetReleaseReadiness
                && response["ok"] == true
                && let Some(snapshot) = &definition_snapshot
            {
                response["definition_snapshot"] = snapshot.clone();
            }
            if changed {
                if action == Action::ReleaseWorkOrder
                    && let Some(snapshot) = &definition_snapshot
                {
                    crate::snapshots::freeze(&tx, run, parameters, snapshot, &mut response)?;
                }
                tx.commit()?;
            }
            return Ok(Ok(response));
        }
        if matches!(
            action,
            Action::ListOperations
                | Action::GetOperation
                | Action::ListDispatchQueue
                | Action::ListShiftHandoff
        ) {
            let filter = parameters.get("work_order").and_then(Value::as_str);
            if filter.is_some_and(|id| !definition.work_orders.iter().any(|order| order == id)) {
                return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "work_order")));
            }
            let handoff = if action == Action::ListShiftHandoff {
                let center = parameters["work_center"].as_str().unwrap();
                let settings = snapshot.as_ref().expect("handoff requires site settings");
                let Some(shift) = settings.work_center_shift(center, clock)? else {
                    return Ok(Err(reject("WORK_CENTER_NOT_FOUND", "work_center")));
                };
                Some((shift, settings.version()))
            } else {
                None
            };
            let mut rows = if let Some(setup) = &definition.assembly {
                crate::assembly::operations(&tx, run, setup, filter)?
            } else if let Some(setup) = &definition.manufacturing {
                crate::mes::operations(&tx, run, setup, &definition.work_orders, filter)?
            } else {
                return Ok(Err(reject("TOOL_UNAVAILABLE", "name")));
            };
            if action == Action::GetOperation {
                return Ok(rows
                    .into_iter()
                    .find(|row| Some(row.operation) == parameters["operation"].as_str())
                    .map(|row| json!({"ok":true,"run_id":run,"operation":row}))
                    .ok_or_else(|| reject("OPERATION_NOT_FOUND", "operation")));
            }
            if action == Action::ListDispatchQueue {
                let center = parameters.get("work_center").and_then(Value::as_str);
                if let (Some(setup), Some(center)) = (&definition.assembly, center) {
                    crate::assembly::dispatch_candidates(&tx, run, setup, center, &mut rows)?;
                }
                rows.retain(|row| {
                    row.status == "ready"
                        && center.is_none_or(|center| row.work_center.as_deref() == Some(center))
                });
            } else if action == Action::ListShiftHandoff {
                let center = parameters["work_center"].as_str();
                rows.retain(|row| {
                    row.work_center.as_deref() == center
                        && matches!(
                            row.status,
                            "ready" | "dispatched" | "running" | "paused" | "blocked" | "held"
                        )
                });
            }
            if matches!(action, Action::ListDispatchQueue | Action::ListShiftHandoff) {
                rows.sort_by(crate::operations::dispatch_order);
            }
            let mut response = json!({"ok":true,"run_id":run,"operations":rows});
            if let Some((shift, version)) = handoff {
                response["shift"] = json!(shift);
                response["settings_version"] = json!(version);
            }
            return Ok(Ok(response));
        }
        if action == Action::GetWorkOrder {
            let order = parameters["work_order"].as_str().unwrap();
            let Some(mut detail) = read_work_order(&tx, run, &definition, order)? else {
                return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "work_order")));
            };
            if let Some((template, demand)) = created.get(order) {
                detail["source_demand"] = json!(demand);
                detail["template_work_order"] = json!(template);
            }
            return Ok(Ok(detail));
        }
        if action == Action::ListWorkOrders {
            let limit = parameters
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50) as usize;
            let after = parameters.get("after_work_order").and_then(Value::as_str);
            let status = parameters.get("status").and_then(Value::as_str);
            let mut ids: Vec<_> = definition.work_orders.iter().map(String::as_str).collect();
            ids.sort_unstable();
            let mut orders = Vec::new();
            let mut next = None;
            for id in ids
                .into_iter()
                .filter(|id| after.is_none_or(|after| *id > after))
            {
                let Some(order) = read_work_order(&tx, run, &definition, id)? else {
                    continue;
                };
                if status.is_some_and(|status| order["status"] != status) {
                    continue;
                }
                if orders.len() == limit {
                    next = orders
                        .last()
                        .and_then(|order: &Value| order["work_order"].as_str());
                    break;
                }
                orders.push(json!({"work_order":id,"status":order["status"]}));
            }
            return Ok(Ok(
                json!({"ok":true,"run_id":run,"orders":orders,"next_after_work_order":next}),
            ));
        }
        let batch = parameters["batch"].as_str().unwrap();
        let Some(order) = definition.materials.get(batch) else {
            return Ok(Err(reject("MATERIAL_NOT_FOUND", "batch")));
        };
        let held: Option<String> = tx
            .query_row(
                "SELECT reason FROM scenario_holds WHERE run=?1 AND batch=?2",
                params![run, batch],
                |r| r.get(0),
            )
            .optional()?;
        if action == Action::GetMaterial {
            return Ok(Ok(
                json!({"ok":true,"run_id":run,"batch":batch,"work_order":order,"held":held.is_some(),"reason":held,"cursor":cursor}),
            ));
        }
        let reason = parameters["reason"].as_str().unwrap();
        let key = parameters["idempotency_key"].as_str().unwrap();
        let request = serde_json::to_string(parameters)?;
        let saved = tx
            .query_row(
                "SELECT request,response FROM scenario_requests WHERE run=?1 AND key=?2",
                params![run, key],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((original, response)) = saved {
            return Ok(if original == request {
                Ok(serde_json::from_str(&response)?)
            } else {
                Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key"))
            });
        }
        if held.is_some() {
            return Ok(Err(reject("ALREADY_HELD", "batch")));
        }
        tx.execute(
            "INSERT INTO scenario_holds VALUES (?1,?2,?3)",
            params![run, batch, reason],
        )?;
        tx.execute(
            "UPDATE scenario_runs SET cursor=cursor+1 WHERE id=?1",
            [run],
        )?;
        let response = json!({"ok":true,"run_id":run,"batch":batch,"held":true,"reason":reason,"cursor":cursor+1});
        tx.execute(
            "INSERT INTO scenario_requests VALUES (?1,?2,?3,?4)",
            params![run, key, request, response.to_string()],
        )?;
        tx.commit()?;
        Ok(Ok(response))
    }
}

fn store_simulation(tx: &Transaction<'_>, run: &str, state: &Simulation) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO des_runs (run,state) VALUES (?1,?2)
        ON CONFLICT(run) DO UPDATE SET state=excluded.state",
        params![run, serde_json::to_string(state)?],
    )?;
    Ok(())
}

fn apply_planning_intervention(
    tx: Transaction<'_>,
    run: &str,
    definition: &Definition,
    args: &Map<String, Value>,
    stored: Option<Simulation>,
    seed: &str,
    cursor: i64,
) -> anyhow::Result<Result<Value, Rejection>> {
    let key = args["idempotency_key"].as_str().unwrap();
    if !identifier(key) {
        return Ok(Err(Rejection::invalid("idempotency_key")));
    }
    let request = json!({"action":"apply_planning_intervention","arguments":args}).to_string();
    let saved: Option<(String, String)> = tx
        .query_row(
            "SELECT request,response FROM scenario_requests WHERE run=?1 AND key=?2",
            params![run, key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((original, response)) = saved {
        return Ok(if original == request {
            Ok(serde_json::from_str(&response)?)
        } else {
            Err(reject("IDEMPOTENCY_CONFLICT", "idempotency_key"))
        });
    }
    if args["expected_cursor"].as_i64() != Some(cursor) {
        return Ok(Err(reject("VERSION_CONFLICT", "expected_cursor")));
    }
    let Ok(intervention) = serde_json::from_value::<Intervention>(args["intervention"].clone())
    else {
        return Ok(Err(Rejection::invalid("intervention")));
    };
    let model = definition.runtime_model()?;
    let mut state = Simulation::restore_or_start(stored, seed, &definition.event_rules, &model)?;
    let minute = state.timeline.clock;
    let setup = definition
        .manufacturing
        .as_ref()
        .expect("validated planning setup");
    let (work_order, fact) = match intervention {
        Intervention::InsertUrgent {
            priority,
            due_minute,
        } => {
            if !(1..=9).contains(&priority) || due_minute > i64::MAX as u64 {
                return Ok(Err(Rejection::invalid("intervention")));
            }
            let position = state.timeline.event_cursor() + 1;
            let id = format!("{ARRIVAL_ORDER_PREFIX}{position}");
            let affected_work_orders = crate::mes::insert_urgent_order(
                &tx,
                run,
                setup,
                &definition.work_orders,
                &id,
                priority,
            )?;
            let demand = format!("DEMAND-{position}");
            tx.execute(
                INSERT_CREATED_ORDER,
                params![
                    run,
                    id,
                    definition.order_arrival_template,
                    demand,
                    Option::<String>::None
                ],
            )?;
            (
                id.clone(),
                Fact::Urgent {
                    work_order: id,
                    priority,
                    due_minute,
                    affected_work_orders,
                },
            )
        }
        Intervention::ChangeDue {
            work_order,
            due_minute,
        } => {
            if !identifier(&work_order) || due_minute > i64::MAX as u64 {
                return Ok(Err(Rejection::invalid("intervention")));
            }
            if !definition.work_orders.contains(&work_order) {
                return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "intervention")));
            }
            let Some(priority) =
                crate::mes::order_priority(&tx, run, setup, &definition.work_orders, &work_order)?
            else {
                return Ok(Err(reject("WORK_ORDER_NOT_FOUND", "intervention")));
            };
            let previous_due_minute = planning_facts::due_at(
                definition.analysis_plan.as_ref(),
                &state.timeline.events,
                &work_order,
                minute,
            );
            (
                work_order.clone(),
                Fact::DueChanged {
                    work_order,
                    priority,
                    previous_due_minute,
                    due_minute,
                },
            )
        }
    };
    if let Err(code) = state.execute(
        Command::ObservePlanning { fact },
        &definition.event_rules,
        &model,
    ) {
        return Ok(Err(reject(code, "intervention")));
    }
    crate::mes::flow_evidence::project(
        &tx,
        run,
        setup,
        &definition.work_orders,
        definition.analysis_plan.as_ref(),
        &state,
    )?;
    store_simulation(&tx, run, &state)?;
    tx.execute(
        "UPDATE scenario_runs SET cursor=cursor+1 WHERE id=?1",
        [run],
    )?;
    let response = json!({"ok":true,"run_id":run,"work_order":work_order,"cursor":cursor+1,
        "event_cursor":state.timeline.event_cursor(),"effective_minute":minute});
    tx.execute(
        "INSERT INTO scenario_requests VALUES (?1,?2,?3,?4)",
        params![run, key, request, response.to_string()],
    )?;
    tx.commit()?;
    Ok(Ok(response))
}

fn project_order_arrivals(
    tx: &Transaction<'_>,
    run: &str,
    template: &str,
    orders: &mut Vec<String>,
    events: &[mom_des::Event],
) -> anyhow::Result<()> {
    let mut count = 0_i64;
    for event in events
        .iter()
        .filter(|event| event.kind == ORDER_ARRIVAL_EVENT)
    {
        let id = format!("{ARRIVAL_ORDER_PREFIX}{}", event.cursor);
        let demand = format!("DEMAND-{}", event.cursor);
        tx.execute(
            INSERT_CREATED_ORDER,
            params![run, id, template, demand, Option::<String>::None],
        )?;
        orders.push(id);
        count += 1;
    }
    if count > 0 {
        tx.execute(
            "UPDATE scenario_runs SET cursor=cursor+?2 WHERE id=?1",
            params![run, count],
        )?;
    }
    Ok(())
}

fn bind_write_authorization(
    tx: &Transaction<'_>,
    run: &str,
    key: &str,
    reference: &str,
) -> rusqlite::Result<bool> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT authorization_ref FROM scenario_write_authorizations WHERE run=?1 AND key=?2",
            params![run, key],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(existing) = existing {
        return Ok(existing == reference);
    }
    // Commit with the business write. A previously issued isolated-test receipt cannot be reassigned.
    let inserted = tx.execute(
        "INSERT INTO scenario_write_authorizations
         SELECT ?1,?2,?3 WHERE NOT EXISTS
         (SELECT 1 FROM scenario_requests WHERE run=?1 AND key=?2)",
        params![run, key, reference],
    )?;
    Ok(inserted == 1)
}

fn insert_empty_run(
    tx: &Transaction<'_>,
    scenario: &str,
    version: i64,
    seed: &str,
    snapshot: Option<&RunSettings>,
    fingerprint: &str,
) -> anyhow::Result<String> {
    let run: String = tx.query_row(
        "INSERT INTO scenario_runs (id,scenario,version,seed)
         VALUES (lower(hex(randomblob(16))),?1,?2,?3) RETURNING id",
        params![scenario, version, seed],
        |row| row.get(0),
    )?;
    if let Some(snapshot) = snapshot {
        tx.execute(
            "INSERT INTO scenario_run_settings (run,snapshot) VALUES (?1,?2)",
            params![run, serde_json::to_string(snapshot)?],
        )?;
    }
    tx.execute(
        "INSERT INTO scenario_factory_fingerprints (run,fingerprint) VALUES (?1,?2)",
        params![run, fingerprint],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO stock_operation_return_recording(run, recorded) VALUES (?1, 1)",
        [&run],
    )?;
    Ok(run)
}

fn read_factory_fingerprint(
    tx: &Transaction<'_>,
    run: &str,
    scenario: &str,
    version: i64,
    settings: Option<&RunSettings>,
) -> anyhow::Result<Option<String>> {
    let saved: Option<String> = tx
        .query_row(
            "SELECT fingerprint FROM scenario_factory_fingerprints WHERE run=?1",
            [run],
            |row| row.get(0),
        )
        .optional()?;
    if saved.is_some() {
        return Ok(saved);
    }

    // Older runs already pinned the definition version and effective site settings.
    let source: Option<String> = tx
        .query_row(
            "SELECT definition FROM scenario_definitions WHERE id=?1 AND version=?2",
            params![scenario, version],
            |row| row.get(0),
        )
        .optional()?;
    let Some(definition) =
        source.and_then(|source| serde_json::from_str::<Definition>(&source).ok())
    else {
        return Ok(None);
    };
    let Ok(parameters) = simulation::effective_model_parameters(
        &definition.model,
        definition.model_version,
        &definition.model_parameters,
    ) else {
        return Ok(None);
    };
    Ok(Some(definition.factory_fingerprint(parameters, settings)?))
}

fn run_view(
    run: &str,
    scenario: &str,
    version: i64,
    closed: bool,
    cursor: i64,
    state: Option<&Simulation>,
    snapshot: Option<&RunSettings>,
) -> Value {
    let mut view = json!({"ok":true,"run_id":run,"scenario_id":scenario,"version":version,"closed":closed,"clock":state.map_or(0, |state| state.timeline.clock),"event_cursor":state.map_or(0, |state| state.timeline.event_cursor()),"cursor":cursor});
    if let Some(snapshot) = snapshot {
        view["site_id"] = json!(snapshot.site());
        view["settings_version"] = json!(snapshot.version());
        view["time_anchor"] = snapshot.time_anchor();
        view["business_as_of"] = json!(
            snapshot
                .local_time(view["clock"].as_u64().unwrap_or(0))
                .ok()
                .map(|time| time.to_rfc3339())
        );
    }
    view
}

#[cfg(test)]
mod lock_tests {
    use super::*;

    /// 另一个连接占着写锁超过两秒时，写请求应当等到它释放，而不是报 `database is locked`。
    #[test]
    fn writes_wait_for_a_slow_writer_instead_of_failing() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("busy.sqlite3");
        let store = Scenarios::new(db.clone(), None).unwrap();
        let source = directory.path().join("scenario.json");
        let mut definition: Value =
            serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
        definition["scenario_id"] = json!("busy-writer");
        std::fs::write(&source, definition.to_string()).unwrap();

        let (locked, ready) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let connection = Connection::open(db).unwrap();
            connection.execute_batch("BEGIN IMMEDIATE").unwrap();
            locked.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(3000));
            connection.execute_batch("COMMIT").unwrap();
        });
        ready.recv().unwrap();
        store.register(&source).unwrap();
        writer.join().unwrap();
    }
}
