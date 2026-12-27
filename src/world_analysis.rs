//! Named read-only queries over a single authorized production run.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use rmcp::model::{Tool, ToolAnnotations};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};

use crate::{
    energy_efficiency, equipment_losses, inventory_operations, lean_value_stream, lot_genealogy,
    process_series, quality_measurements, quality_spc, quality_yield, scenario::Scenarios,
    shift_attainment, shift_capacity,
};

pub(crate) const QUERY: &str = "world.query";
pub(crate) use mom_mcp::mes_world::{
    Access, CALENDAR, CALENDAR_LABEL, DELAY, DELAY_LABEL, EQUIPMENT, EQUIPMENT_LABEL, FIND,
    FIND_LABEL, ORDER, ORDER_LABEL, SHIFT_CAPACITY_LABEL, STANDARD, STANDARD_LABEL,
};
use mom_mcp::mes_world::{RUN_TIME_BASE, ReferenceScope};
pub(crate) const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    #[serde(default)]
    due: BTreeMap<String, Vec<Due>>,
    /// Promised lead times for orders that arrive during the run, used in turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    arrival_due_lead_minutes: Vec<u64>,
    /// Derived per read. Never part of the registered definition or its fingerprint.
    #[serde(skip)]
    arrival_due: BTreeMap<String, Vec<Due>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) urgent_orders: BTreeSet<String>,
    #[serde(default)]
    standards: Vec<Standard>,
    #[serde(default)]
    planned_stops: BTreeMap<String, Vec<Window>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    preventive_tasks: BTreeMap<String, Vec<PreventiveTask>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) shift_capacity: Vec<shift_capacity::Registration>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Due {
    pub(crate) effective_minute: u64,
    pub(crate) due_minute: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Standard {
    equipment_class: String,
    operation: String,
    route_version: String,
    standard_cycle_seconds: u64,
    cycle_quantity: u64,
    quantity_unit: String,
    standard_source_ref: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreventiveTask {
    pub task_id: String,
    pub due_minute: u64,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Window {
    #[serde(rename = "from_minute")]
    pub start_minute: u64,
    #[serde(rename = "to_minute")]
    pub end_minute: u64,
}

impl Plan {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        for (id, revisions) in &self.due {
            anyhow::ensure!(
                identifier(id)
                    && !revisions.is_empty()
                    && revisions
                        .windows(2)
                        .all(|w| w[0].effective_minute < w[1].effective_minute),
                "invalid work-order due revisions"
            );
        }
        anyhow::ensure!(
            self.arrival_due_lead_minutes.len() <= 32
                && self
                    .arrival_due_lead_minutes
                    .iter()
                    .all(|lead| (1..=525_600).contains(lead)),
            "arrival due lead minutes must be 1 to 525600, at most 32 entries"
        );
        anyhow::ensure!(
            self.urgent_orders.iter().all(|id| identifier(id)),
            "invalid urgent work-order reference"
        );
        let mut keys = BTreeSet::new();
        for row in &self.standards {
            anyhow::ensure!(
                identifier(&row.equipment_class)
                    && identifier(&row.operation)
                    && identifier(&row.route_version)
                    && identifier(&row.quantity_unit)
                    && identifier(&row.standard_source_ref)
                    && row.standard_cycle_seconds > 0
                    && row.cycle_quantity > 0
                    && keys.insert((&row.equipment_class, &row.operation, &row.route_version)),
                "invalid or duplicate standard cycle"
            );
        }
        for (device, windows) in &self.planned_stops {
            anyhow::ensure!(
                identifier(device)
                    && windows.iter().all(|w| w.start_minute < w.end_minute)
                    && windows
                        .windows(2)
                        .all(|w| w[0].end_minute <= w[1].start_minute),
                "invalid planned stop windows"
            );
        }
        for (device, tasks) in &self.preventive_tasks {
            let mut seen = BTreeSet::new();
            anyhow::ensure!(
                identifier(device)
                    && tasks
                        .iter()
                        .all(|task| identifier(&task.task_id) && seen.insert(&task.task_id)),
                "invalid or duplicate preventive maintenance task"
            );
        }
        Ok(())
    }

    pub(crate) fn shift_capacity(
        &self,
        selection: &shift_capacity::Selection,
    ) -> Option<&shift_capacity::Registration> {
        self.shift_capacity
            .iter()
            .find(|entry| entry.matches(selection))
    }

    pub(crate) fn shift_plans(&self) -> impl Iterator<Item = &shift_capacity::Registration> {
        self.shift_capacity.iter()
    }

    /// The registered cycle, or the unit it is counted in when that is not the product's own.
    pub(crate) fn capacity_cycle_seconds(
        &self,
        class: &str,
        operation: &str,
        route_version: &str,
        unit: &str,
    ) -> Option<Result<(f64, &str), &str>> {
        let row = self.standards.iter().find(|row| {
            row.equipment_class == class
                && row.operation == operation
                && row.route_version == route_version
        })?;
        Some(if row.quantity_unit == unit {
            Ok((
                row.standard_cycle_seconds as f64 / row.cycle_quantity as f64,
                &row.standard_source_ref,
            ))
        } else {
            Err(&row.quantity_unit)
        })
    }

    /// Refuses a shift plan whose standard cycle is counted in another unit than the one the
    /// scenario declares for the product. Its cycle time could never reach a snapshot.
    pub(crate) fn validate_capacity_units<'a>(
        &self,
        declared: impl Fn(&str) -> Option<&'a str>,
    ) -> anyhow::Result<()> {
        for entry in &self.shift_capacity {
            let Some(unit) = declared(entry.product()) else {
                continue;
            };
            for (class, operation) in entry.machine_processes() {
                if let Some(Err(standard)) =
                    self.capacity_cycle_seconds(class, operation, entry.routing_version(), unit)
                {
                    anyhow::bail!(
                        "standard cycle {class}/{operation}/{} is counted in {standard:?} but product {} uses {unit:?}",
                        entry.routing_version(),
                        entry.product()
                    );
                }
            }
        }
        Ok(())
    }

    pub(crate) fn has_registered_due(&self) -> bool {
        !self.arrival_due_lead_minutes.is_empty()
            || self.due.values().any(|revisions| {
                revisions
                    .iter()
                    .any(|revision| revision.due_minute.is_some())
            })
    }

    pub(crate) fn promises_arrivals(&self) -> bool {
        !self.arrival_due_lead_minutes.is_empty()
    }

    /// Resolve the due of every committed arrival from its own commit minute.
    /// Rebuilt from the timeline instead of stored, so a due never precedes its
    /// order and a snapshot fork reaches the same dates. The lead is chosen by the
    /// order's own sequence, which stays stable when older events are archived.
    pub(crate) fn register_arrivals(
        &mut self,
        prefix: &str,
        arrivals: impl Iterator<Item = (usize, u64)>,
    ) {
        let leads = &self.arrival_due_lead_minutes;
        if leads.is_empty() {
            return;
        }
        for (sequence, minute) in arrivals {
            self.arrival_due
                .entry(format!("{prefix}{sequence}"))
                .or_insert_with(|| {
                    vec![Due {
                        effective_minute: minute,
                        due_minute: minute.checked_add(leads[sequence % leads.len()]),
                    }]
                });
        }
    }

    pub(crate) fn due_history(&self, id: &str) -> &[Due] {
        // An explicitly registered plan wins over the arrival promise.
        self.due
            .get(id)
            .or_else(|| self.arrival_due.get(id))
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn due_at(&self, id: &str, minute: u64) -> Option<u64> {
        self.due_revision_at(id, minute)?.1
    }

    pub(crate) fn due_revision_at(&self, id: &str, minute: u64) -> Option<(u64, Option<u64>)> {
        self.due_history(id)
            .iter()
            .rev()
            .find(|row| row.effective_minute <= minute)
            .map(|row| (row.effective_minute, row.due_minute))
    }

    pub(crate) fn preventive_tasks(&self, device: &str) -> Option<&[PreventiveTask]> {
        self.preventive_tasks.get(device).map(Vec::as_slice)
    }

    pub(crate) fn ideal_seconds(&self, class: &str, operation: &str, route: &str) -> Option<f64> {
        let row = self.standards.iter().find(|row| {
            row.equipment_class == class && row.operation == operation && row.route_version == route
        })?;
        (row.quantity_unit == "件" || row.quantity_unit == "each")
            .then_some(row.standard_cycle_seconds as f64 / row.cycle_quantity as f64)
    }

    pub(crate) fn stops(&self, device: &str) -> Option<&[Window]> {
        self.planned_stops.get(device).map(Vec::as_slice)
    }
}

pub(crate) fn standard(plan: Option<&Plan>, class: &str, operation: &str, route: &str) -> Value {
    let row = plan.and_then(|plan| {
        plan.standards.iter().find(|row| {
            row.equipment_class == class && row.operation == operation && row.route_version == route
        })
    });
    json!({"standard_cycle_seconds":row.map(|r| r.standard_cycle_seconds),
        "cycle_quantity":row.map(|r| r.cycle_quantity),
        "quantity_unit":row.map(|r| &r.quantity_unit),
        "standard_source_ref":row.map(|r| &r.standard_source_ref)})
}

pub(crate) enum Read {
    HarnessRoute,
    EquipmentLosses(equipment_losses::Selection),
    QualityYield(quality_yield::Selection),
    InventoryOperations(inventory_operations::Selection),
    QualityMeasurements(quality_measurements::Selection),
    ProcessSeries(process_series::Selection),
    LotGenealogy(lot_genealogy::Selection),
    QualitySpc(quality_spc::Selection),
    EnergyEfficiency(energy_efficiency::Selection),
    LeanValueStream(lean_value_stream::Selection),
    ShiftAttainment(shift_attainment::Selection),
    ShiftPlans(shift_attainment::ListSelection),
    ShiftCapacity(shift_capacity::Selection),
    Equipment,
    Order {
        id: String,
        at_minute: Option<u64>,
    },
    Find {
        order_number: String,
    },
    Delay {
        reference: String,
    },
    Standard {
        equipment_class: String,
        operation: String,
        route_version: String,
    },
    Calendar {
        device: String,
        date: NaiveDate,
        report_empty_window: bool,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderArgs {
    work_order: String,
    at_minute: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindArgs {
    order_number: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DelayArgs {
    reference: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StandardArgs {
    equipment_class: String,
    operation: String,
    route_version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CalendarArgs {
    equipment_id: String,
    local_date: NaiveDate,
    #[serde(default)]
    report_empty_window: bool,
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn order_number(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"._/-".contains(&ch))
}

fn parse<T: DeserializeOwned>(value: &Value) -> Option<T> {
    serde_json::from_value(value.clone()).ok()
}

fn read_for(
    access: Access,
    operation: &str,
    args: &Value,
    scope: Option<&ReferenceScope>,
) -> Option<Read> {
    match operation {
        equipment_losses::OPERATION if access.equipment_losses => {
            let args: equipment_losses::Selection = parse(args)?;
            if args.micro_stop_threshold_minutes == Some(0)
                || args
                    .threshold_version
                    .as_deref()
                    .is_some_and(|v| v.chars().nth(64).is_some())
            {
                return None;
            }
            Some(Read::EquipmentLosses(args))
        }
        quality_yield::OPERATION if access.quality_yield => {
            let args: quality_yield::Selection = parse(args)?;
            Some(Read::QualityYield(args))
        }
        inventory_operations::OPERATION if access.inventory_operations => {
            let args: inventory_operations::Selection = parse(args)?;
            if [args.item_id.as_deref(), args.location.as_deref()]
                .into_iter()
                .flatten()
                .any(|v| v.chars().nth(128).is_some())
            {
                return None;
            }
            Some(Read::InventoryOperations(args))
        }
        quality_measurements::OPERATION if access.quality_measurements => {
            let args: quality_measurements::Selection = parse(args)?;
            Some(Read::QualityMeasurements(args))
        }
        process_series::OPERATION if access.process_series => {
            let args: process_series::Selection = parse(args)?;
            Some(Read::ProcessSeries(args))
        }
        lot_genealogy::OPERATION if access.lot_genealogy => {
            let args: lot_genealogy::Selection = parse(args)?;
            Some(Read::LotGenealogy(args))
        }
        quality_spc::OPERATION if access.quality_spc => {
            let args: quality_spc::Selection = parse(args)?;
            Some(Read::QualitySpc(args))
        }
        energy_efficiency::OPERATION if access.energy_efficiency => {
            let args: energy_efficiency::Selection = parse(args)?;
            Some(Read::EnergyEfficiency(args))
        }
        lean_value_stream::OPERATION if access.lean_value_stream => {
            let args: lean_value_stream::Selection = parse(args)?;
            Some(Read::LeanValueStream(args))
        }
        shift_capacity::OPERATION if access.shift_capacity => {
            let args: shift_capacity::Selection = parse(args)?;
            (identifier(&args.line) && identifier(&args.shift)).then_some(Read::ShiftCapacity(args))
        }
        shift_attainment::OPERATION if access.shift_attainment => {
            let args: shift_attainment::Selection = parse(args)?;
            (identifier(&args.line) && identifier(&args.shift))
                .then_some(Read::ShiftAttainment(args))
        }
        shift_attainment::LIST if access.shift_attainment => Some(Read::ShiftPlans(parse(args)?)),
        mom_mcp::mes_world::SIM_ROUTE
            if access.analysis
                && scope.is_some()
                && args == &json!({"route_id":"wire-harness","revision":"1"}) =>
        {
            Some(Read::HarnessRoute)
        }
        EQUIPMENT if access.equipment && args.as_object().is_some_and(Map::is_empty) => {
            Some(Read::Equipment)
        }
        ORDER if access.analysis => {
            let args: OrderArgs = parse(args)?;
            identifier(&args.work_order).then_some(Read::Order {
                id: args.work_order,
                at_minute: args.at_minute,
            })
        }
        FIND if access.analysis => {
            let args: FindArgs = parse(args)?;
            order_number(&args.order_number).then_some(Read::Find {
                order_number: args.order_number,
            })
        }
        DELAY if access.analysis => {
            let args: DelayArgs = parse(args)?;
            let reference = match scope {
                Some(scope) => scope.resolve(&args.reference)?,
                None => &args.reference,
            };
            identifier(reference).then(|| Read::Delay {
                reference: reference.to_owned(),
            })
        }
        STANDARD if access.analysis => {
            let args: StandardArgs = parse(args)?;
            [&args.equipment_class, &args.operation, &args.route_version]
                .iter()
                .all(|field| identifier(field))
                .then_some(Read::Standard {
                    equipment_class: args.equipment_class,
                    operation: args.operation,
                    route_version: args.route_version,
                })
        }
        CALENDAR if access.analysis => {
            let args: CalendarArgs = parse(args)?;
            identifier(&args.equipment_id).then_some(Read::Calendar {
                device: args.equipment_id,
                date: args.local_date,
                report_empty_window: args.report_empty_window,
            })
        }
        _ => None,
    }
}

fn error(code: &str, message: &str) -> Value {
    json!({"ok":false,"protocol_version":1,"code":code,"message":message})
}

pub(crate) fn call(
    scenarios: &Scenarios,
    run: &str,
    access: Access,
    args: &Map<String, Value>,
    scope: Option<&ReferenceScope>,
    now: impl FnOnce() -> String,
) -> anyhow::Result<Value> {
    let invalid = || error("INVALID_ARGUMENT", "Invalid operation or arguments");
    let Some(operation) = args
        .get("operation")
        .and_then(Value::as_str)
        .filter(|_| args.len() == 2)
    else {
        return Ok(invalid());
    };
    let Some(read) = args
        .get("arguments")
        .and_then(|args| read_for(access, operation, args, scope))
    else {
        return Ok(invalid());
    };
    let Some(mut data) = scenarios.read_world_analysis(run, read)? else {
        return Ok(error("NOT_VISIBLE", "Production record is not visible"));
    };
    if data["error"] == "INVALID_ARGUMENT" {
        return Ok(invalid());
    }
    if data["error"] == "AMBIGUOUS" {
        return Ok(invalid());
    }
    if data["error"] == "NO_DATA_IN_WINDOW" {
        return Ok(error(
            "NO_DATA_IN_WINDOW",
            "No committed production activity recorded in the requested window",
        ));
    }
    if data["error"] == "WORLD_UNAVAILABLE" {
        return Ok(error(
            "WORLD_UNAVAILABLE",
            "The registered shift facts are incomplete",
        ));
    }
    let as_of =
        if operation == shift_capacity::OPERATION || operation == shift_attainment::OPERATION {
            data["asOf"].as_str().map(str::to_owned).unwrap_or_else(now)
        } else {
            now()
        };
    if let Some(scope) = scope {
        if matches!(operation, FIND | DELAY)
            && let Some(reference) = data["reference"].as_str()
        {
            data["reference"] = json!(scope.issue(reference));
        }
        data["time_base"] = json!(RUN_TIME_BASE);
    }
    let mut context = data
        .as_object_mut()
        .and_then(|data| data.remove("time_context"))
        .unwrap_or_default();
    context["legacy_as_of"] = json!(if operation == shift_capacity::OPERATION
        || operation == shift_attainment::OPERATION
    {
        "business_cutoff"
    } else {
        "captured"
    });
    context["coverage"] =
        crate::world_time::coverage(operation, &args["arguments"], &data, &context);
    let mut result = json!({"ok":true,"protocol_version":1,"operation":operation,"as_of":as_of,
        "data":data,"truncated":false,"time_context":context});
    if scope.is_some() {
        result["time_base"] = json!(RUN_TIME_BASE);
    }
    if serde_json::to_vec(&result)?.len() > MAX_RESPONSE_BYTES {
        return Ok(error(
            "WORLD_UNAVAILABLE",
            "The result exceeds its size limit",
        ));
    }
    Ok(result)
}

pub(crate) fn query_tool() -> Tool {
    let schema = json!({"type":"object","additionalProperties":false,
    "required":["operation","arguments"],"properties":{
        "operation":{"type":"string","maxLength":120},"arguments":{"type":"object"}
    }});
    let mut tool = Tool::new(
        QUERY,
        "Run a named read-only production query.",
        schema.as_object().unwrap().clone(),
    );
    tool.annotations = Some(ToolAnnotations::new().read_only(true).destructive(false));
    tool
}

pub(crate) fn extend_card(capabilities: &mut Value, site: &str, access: Access) {
    mom_mcp::mes_world::extend_run_card(capabilities, site, access, &crate::planning_facts::EVENTS);
}
