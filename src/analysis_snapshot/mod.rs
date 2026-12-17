//! Offline MCP candidate. A trusted launcher supplies one already scoped, redacted snapshot.
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use clap::Parser;
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

mod decision;
use crate::streamable_http;
mod native;
mod operations;
mod work_order;
mod world_query;
use decision::{CycleCount, DemandBalance, PreventiveBacklog, QualityCohort};
use native::{MaintenanceObservation, ProductionDue, QualityObservation, StockPosition};
use operations::{Flow, Inventory, Maintenance};
use work_order::{DelayEvidence, valid_order_number};

const MATERIAL: &str = "read_material_readiness";
const LOT: &str = "read_batch_impact";
const EQUIPMENT: &str = "read_equipment_efficiency";
const FLOW: &str = "read_work_order_flow";
const MAINTENANCE: &str = "read_equipment_maintenance";
const INVENTORY: &str = "read_inventory_window";
const DEMAND: &str = "read_demand_supply_balance";
const QUALITY: &str = "read_quality_cohort";
const PREVENTIVE: &str = "read_preventive_backlog";
const CYCLE_COUNT: &str = "read_inventory_cycle_count";

const DUE: &str = "read_production_due";
const QUALITY_OBSERVATION: &str = "read_quality_observation";
const STOCK_POSITION: &str = "read_stock_position";

const MAINTENANCE_OBSERVATION: &str = "read_maintenance_observation";

const FIND_WORK_ORDER: &str = "find_work_order";
const WORK_ORDER_DELAY: &str = "read_work_order_delay";

const TOOLS: [(&str, &str); 16] = [
    (
        FIND_WORK_ORDER,
        "Find a work order by its exact displayed order number. Returns the reference for read_work_order_delay.",
    ),
    (
        WORK_ORDER_DELAY,
        "Read a work order's deadline, actual completion and recorded production stops. Stop evidence alone does not establish root cause.",
    ),
    (
        MAINTENANCE_OBSERVATION,
        "Read one equipment maintenance request or work-center dispatch.",
    ),
    (
        DUE,
        "Read a work order's manufacturing deadline and recorded completion outcome.",
    ),
    (
        QUALITY_OBSERVATION,
        "Read a batch quality check or a nonconformance record.",
    ),
    (
        STOCK_POSITION,
        "Read on-hand and reserved stock for one inventory position at a location.",
    ),
    (
        MATERIAL,
        "Read material required, available and short for one work order and location.",
    ),
    (
        LOT,
        "Read a material batch's status, issuable quantity and affected work orders.",
    ),
    (
        EQUIPMENT,
        "Read the inputs and ratios for a production window on one line or equipment.",
    ),
    (
        FLOW,
        "Read one work order's processing, waits, changeover, rework and delivery timing.",
    ),
    (
        MAINTENANCE,
        "Read equipment failures, outage time and restoration metrics for one window.",
    ),
    (
        INVENTORY,
        "Read one item's stock balances, movements, receipt age and historical coverage at a location.",
    ),
    (
        DEMAND,
        "Compare firm demand with eligible opening stock, receipts and good production in one fulfillment window.",
    ),
    (
        QUALITY,
        "Read first-pass results, rework, scrap and final yield for one inspection cohort.",
    ),
    (
        PREVENTIVE,
        "Read overdue and completed preventive maintenance tasks as of a cutoff.",
    ),
    (
        CYCLE_COUNT,
        "Compare one physical inventory count to its aligned book balance.",
    ),
];

#[derive(Parser)]
struct Args {
    /// One authorized business snapshot to serve over standard input/output.
    snapshot: PathBuf,
    /// Offer only order lookup and delay evidence on the employee connection.
    #[arg(long)]
    work_order_assistant: bool,
    /// Enable the v1.2 card explicitly, including on a dedicated stdio connection.
    #[arg(long)]
    world_card_v1_2: bool,
    /// Expose only ordinary tools on HTTP or work-order assistant connections.
    #[arg(long, conflicts_with_all = ["world_card_v1_2", "world_work_orders_disconnected"])]
    no_world_card_v1_2: bool,
    /// Declare that the work-order source mapping is suspended for this connection.
    #[arg(long)]
    world_work_orders_disconnected: bool,
    #[command(flatten)]
    http: streamable_http::Options,
}

impl Args {
    fn world_card_enabled(&self) -> bool {
        // The v1.2 contract advertises only the work-order tools. Generic stdio
        // clients retain their broader analysis surface unless explicitly scoped.
        !self.no_world_card_v1_2
            && (self.http.http_listen.is_some()
                || self.work_order_assistant
                || self.world_card_v1_2
                || self.world_work_orders_disconnected)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    source: String,
    // Public provenance supplied by the launcher for this authorized snapshot.
    source_instance: Option<String>,
    source_version: Option<String>,
    site: String,
    observed_at: chrono::DateTime<chrono::FixedOffset>,
    material: BTreeMap<String, Material>,
    lots: BTreeMap<String, Lot>,
    equipment: BTreeMap<String, Equipment>,
    #[serde(default)]
    flow: BTreeMap<String, Flow>,
    #[serde(default)]
    maintenance: BTreeMap<String, Maintenance>,
    #[serde(default)]
    inventory: BTreeMap<String, Inventory>,
    #[serde(default)]
    demand: BTreeMap<String, DemandBalance>,
    #[serde(default)]
    quality: BTreeMap<String, QualityCohort>,
    #[serde(default)]
    preventive: BTreeMap<String, PreventiveBacklog>,
    #[serde(default)]
    cycle_counts: BTreeMap<String, CycleCount>,
    #[serde(default)]
    production_due: BTreeMap<String, ProductionDue>,
    #[serde(default)]
    // An explicitly empty work-order projection still represents an authorized scope.
    work_order_delays: Option<BTreeMap<String, DelayEvidence>>,
    #[serde(default)]
    quality_observations: BTreeMap<String, QualityObservation>,
    #[serde(default)]
    stock_positions: BTreeMap<String, StockPosition>,
    #[serde(default)]
    maintenance_observations: BTreeMap<String, MaintenanceObservation>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Material {
    work_order: String,
    material: String,
    location: String,
    unit: String,
    required: u64,
    /// Free to issue in the same stock scope, after holds and reservations.
    available: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Lot {
    material: String,
    status: String,
    booked_quantity: u64,
    issuable_quantity: Option<u64>,
    unit: String,
    /// Null indicates that the source did not supply complete order lineage.
    affected_work_orders: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Equipment {
    resource: String,
    scope: ResourceScope,
    from: chrono::DateTime<chrono::FixedOffset>,
    until: chrono::DateTime<chrono::FixedOffset>,
    planned_seconds: Option<u64>,
    running_seconds: Option<u64>,
    ideal_seconds_per_piece: Option<u64>,
    total_pieces: Option<u64>,
    good_pieces: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ResourceScope {
    Equipment,
    WorkCenter,
    Line,
}

impl Equipment {
    fn figures(&self) -> Value {
        let ratio = |part: Option<u64>, whole: Option<u64>| {
            let (part, whole) = (part?, whole?);
            (whole > 0 && part <= whole).then(|| part as f64 / whole as f64)
        };
        // Denominators and input counts describe the same asset and time window.
        let length = (self.until - self.from).num_seconds();
        let fits = |seconds| i64::try_from(seconds).is_ok_and(|seconds| seconds <= length);
        let valid_plan = self.planned_seconds.is_none_or(fits);
        let valid_runtime = self.running_seconds.is_none_or(|span| {
            fits(span) && self.planned_seconds.is_none_or(|planned| span <= planned)
        });
        let availability = (valid_plan && valid_runtime)
            .then(|| ratio(self.running_seconds, self.planned_seconds))
            .flatten();
        let ideal_runtime = self
            .ideal_seconds_per_piece
            .filter(|&seconds| seconds > 0)
            .zip(self.total_pieces)
            .and_then(|(seconds, pieces)| seconds.checked_mul(pieces));
        let performance = valid_runtime
            .then(|| ratio(ideal_runtime, self.running_seconds))
            .flatten();
        let quality = ratio(self.good_pieces, self.total_pieces);
        let oee = availability
            .zip(performance)
            .zip(quality)
            .map(|((a, p), q)| a * p * q);
        json!({"availability":availability,"performance":performance,"quality":quality,"oee":oee})
    }
}

#[derive(Clone)]
struct Analysis {
    snapshot: Arc<Snapshot>,
    work_order_assistant: bool,
    world_card_v1_2: bool,
    world_work_orders_disconnected: bool,
}

impl Analysis {
    fn load(snapshot: &[u8]) -> anyhow::Result<Self> {
        let mut data: Snapshot = serde_json::from_slice(snapshot)?;
        anyhow::ensure!(
            !data.site.trim().is_empty() && !data.source.trim().is_empty(),
            "Missing site or source"
        );
        anyhow::ensure!(
            [&data.source_instance, &data.source_version]
                .into_iter()
                .flatten()
                .all(|value| !value.is_empty()
                    && value.trim() == value
                    && value.chars().count() <= 128
                    && !value.chars().any(char::is_control)),
            "Invalid public source instance or version"
        );
        anyhow::ensure!(
            data.equipment
                .values()
                .all(|window| window.from < window.until && window.until <= data.observed_at),
            "Invalid or unclosed production window"
        );
        for flow in data.flow.values_mut() {
            flow.validate(data.observed_at)?;
        }
        for maintenance in data.maintenance.values() {
            maintenance.validate(data.observed_at)?;
        }
        for inventory in data.inventory.values() {
            inventory.validate(data.observed_at)?;
        }
        for demand in data.demand.values() {
            demand.validate(data.observed_at)?;
        }
        for quality in data.quality.values() {
            quality.validate(data.observed_at)?;
        }
        for preventive in data.preventive.values() {
            preventive.validate(data.observed_at)?;
        }
        for count in data.cycle_counts.values() {
            count.validate(data.observed_at)?;
        }
        for due in data.production_due.values() {
            due.validate(data.observed_at)?;
        }
        for observation in data.quality_observations.values() {
            observation.validate(data.observed_at)?;
        }
        for observation in data.maintenance_observations.values() {
            observation.validate(data.observed_at)?;
        }
        for (reference, delay) in data.work_order_delays.iter().flatten() {
            let due = data.production_due.get(reference).ok_or_else(|| {
                anyhow::anyhow!("Work-order delay evidence has no deadline record")
            })?;
            anyhow::ensure!(
                valid_order_number(reference),
                "Invalid delay record reference"
            );
            delay.validate(due, data.observed_at)?;
        }
        Ok(Self {
            snapshot: Arc::new(data),
            work_order_assistant: false,
            world_card_v1_2: false,
            world_work_orders_disconnected: false,
        })
    }

    fn supports(&self, name: &str) -> bool {
        if self.work_order_assistant && !matches!(name, FIND_WORK_ORDER | WORK_ORDER_DELAY) {
            return false;
        }
        match name {
            FIND_WORK_ORDER | WORK_ORDER_DELAY if self.world_card_v1_2 => {
                !self.world_work_orders_disconnected
            }
            FIND_WORK_ORDER | WORK_ORDER_DELAY => self
                .snapshot
                .work_order_delays
                .as_ref()
                .is_some_and(|orders| !orders.is_empty()),
            DUE => !self.snapshot.production_due.is_empty(),
            QUALITY_OBSERVATION => !self.snapshot.quality_observations.is_empty(),
            STOCK_POSITION => !self.snapshot.stock_positions.is_empty(),
            MAINTENANCE_OBSERVATION => !self.snapshot.maintenance_observations.is_empty(),
            _ => TOOLS.iter().any(|(tool, _)| *tool == name),
        }
    }

    fn find_work_order(&self, order_number: &str) -> Value {
        let data = &self.snapshot;
        let mut matches =
            data.work_order_delays
                .iter()
                .flatten()
                .filter_map(|(reference, detail)| {
                    let due = &data.production_due[reference];
                    due.work_order()
                        .eq_ignore_ascii_case(order_number)
                        .then_some((reference, due, detail))
                });
        match (matches.next(), matches.next()) {
            (Some((reference, due, detail)), None) => json!({
                "reference":reference,"work_order":due.work_order(),"line":detail.line,
                "site":data.site,"source":data.source,"observed_at":data.observed_at
            }),
            (Some(_), Some(_)) => {
                json!({"code":"AMBIGUOUS","message":"More than one visible work order matches"})
            }
            _ => not_visible(),
        }
    }

    // Both protocols use the same validation and only read this connection's scoped snapshot.
    fn read_tool(&self, name: &str, args: &Map<String, Value>) -> Result<Value, ErrorData> {
        if name == FIND_WORK_ORDER {
            let number = args
                .get("order_number")
                .and_then(Value::as_str)
                .filter(|value| args.len() == 1 && valid_order_number(value))
                .ok_or_else(|| {
                    ErrorData::invalid_params("An exact work order number is required", None)
                })?;
            return Ok(self.find_work_order(number));
        }
        let reference = args
            .get("reference")
            .and_then(Value::as_str)
            .filter(|value| {
                args.len() == 1 && !value.trim().is_empty() && value.chars().count() <= 128
            })
            .ok_or_else(|| {
                ErrorData::invalid_params("A single production reference is required", None)
            })?;
        Ok(self.read(name, reference).unwrap_or_else(not_visible))
    }

    fn read(&self, name: &str, reference: &str) -> Option<Value> {
        let data = &self.snapshot;
        let evidence = match name {
            MATERIAL => {
                let material = data.material.get(reference)?;
                let shortage = material
                    .available
                    .map(|available| material.required.saturating_sub(available));
                let coverage = match shortage {
                    None => "unknown",
                    Some(0) => "covered",
                    Some(_) => "short",
                };
                json!({"material":material,"shortage":shortage,"coverage":coverage})
            }
            LOT => json!({"batch":data.lots.get(reference)?}),
            EQUIPMENT => {
                let window = data.equipment.get(reference)?;
                json!({"window":window,"ratios":window.figures()})
            }
            FLOW => data.flow.get(reference)?.evidence(data.observed_at),
            MAINTENANCE => data.maintenance.get(reference)?.evidence(),
            INVENTORY => data.inventory.get(reference)?.evidence(),
            DEMAND => data.demand.get(reference)?.evidence(),
            QUALITY => data.quality.get(reference)?.evidence(),
            PREVENTIVE => data.preventive.get(reference)?.evidence(),
            WORK_ORDER_DELAY => data
                .work_order_delays
                .as_ref()?
                .get(reference)?
                .evidence(data.production_due.get(reference)?, data.observed_at),
            DUE => data
                .production_due
                .get(reference)?
                .evidence(data.observed_at),
            QUALITY_OBSERVATION => json!({"observation":data.quality_observations.get(reference)?}),
            STOCK_POSITION => data.stock_positions.get(reference)?.evidence(),
            MAINTENANCE_OBSERVATION => {
                json!({"observation":data.maintenance_observations.get(reference)?})
            }
            CYCLE_COUNT => data.cycle_counts.get(reference)?.evidence(),
            _ => return None,
        };
        Some(
            json!({"reference":reference,"site":data.site,"source":data.source,
            "observed_at":data.observed_at,"evidence":evidence}),
        )
    }
}

fn not_visible() -> Value {
    json!({"code":"NOT_VISIBLE","message":"Production record is not visible"})
}

impl ServerHandler for Analysis {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("manufacturing-analysis", env!("CARGO_PKG_VERSION")),
        )
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let input = json!({"type":"object","additionalProperties":false,"required":["reference"],
            "properties":{"reference":{"type":"string","minLength":1,"maxLength":128}}});
        let mut tools: Vec<_> = TOOLS
            .into_iter()
            .filter(|(name, _)| self.supports(name))
            .map(|(name, description)| {
                let parameters = if name == FIND_WORK_ORDER {
                    json!({"type":"object","additionalProperties":false,"required":["order_number"],
                        "properties":{"order_number":{"type":"string","minLength":1,"maxLength":64,
                            "pattern":"^[A-Za-z0-9][A-Za-z0-9._/-]*$"}}})
                } else {
                    input.clone()
                };
                let mut tool =
                    Tool::new(name, description, parameters.as_object().unwrap().clone());
                tool.annotations = Some(ToolAnnotations::new().read_only(true).destructive(false));
                tool
            })
            .collect();
        if self.world_card_v1_2 {
            tools.extend(world_query::tools());
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.as_ref();
        let args = request.arguments.unwrap_or_default();
        if self.world_card_v1_2
            && let Some(result) = world_query::call(self, name, &args)
        {
            return Ok(CallToolResult::structured(result).into());
        }
        if !self.supports(name) {
            return Err(ErrorData::invalid_params("Unknown tool", None));
        }
        let result = self.read_tool(name, &args)?;
        Ok(CallToolResult::structured(result).into())
    }
}

/// Load once so the time basis and reads always refer to the same projection.
pub fn work_order_world(path: PathBuf) -> anyhow::Result<(impl ServerHandler + Clone, String)> {
    let mut service = Analysis::load(&std::fs::read(path)?)?;
    anyhow::ensure!(
        service.snapshot.work_order_delays.is_some(),
        "Missing work-order projection"
    );
    service.world_card_v1_2 = true;
    service.work_order_assistant = true;
    let observed = service.snapshot.observed_at.to_rfc3339();
    Ok((service, observed))
}

/// Allowlisted startup receipt shared only with the paired local workbench.
#[derive(Serialize, Deserialize)]
pub struct Publication {
    id: [u8; 8],
    source: PublicSource,
    observed_at: chrono::DateTime<chrono::FixedOffset>,
    world_query: bool,
}

#[derive(Serialize, Deserialize)]
enum PublicSource {
    Odoo,
    OpenMES,
    Carbon,
    Unknown,
}

pub async fn run_cli() -> anyhow::Result<()> {
    let args = Args::parse();
    let snapshot = std::fs::read(&args.snapshot)?;
    let mut service = Analysis::load(&snapshot)?;
    service.world_card_v1_2 = args.world_card_enabled();
    service.world_work_orders_disconnected = args.world_work_orders_disconnected;
    service.work_order_assistant =
        args.work_order_assistant || args.http.http_listen.is_some() || service.world_card_v1_2;
    if service.world_card_v1_2 {
        anyhow::ensure!(
            service.snapshot.work_order_delays.is_some()
                || args.world_work_orders_disconnected
                || args.world_card_v1_2,
            "Default work-order card requires a work-order delay projection in the snapshot"
        );
    }
    if let Some(listen) = args.http.http_listen {
        // Remote access is currently scoped to the verified employee work-order workflow.
        anyhow::ensure!(
            service.world_card_v1_2 || service.supports(WORK_ORDER_DELAY),
            "HTTP requires work-order delay evidence"
        );
        use sha2::{Digest, Sha256};
        let receipt = Publication {
            id: Sha256::digest(&snapshot)[..8].try_into().unwrap(),
            source: match service.snapshot.source.as_str() {
                "odoo" => PublicSource::Odoo,
                "openmes" => PublicSource::OpenMES,
                "carbon" => PublicSource::Carbon,
                _ => PublicSource::Unknown,
            },
            observed_at: service.snapshot.observed_at,
            world_query: service.world_card_v1_2,
        };
        return streamable_http::serve_with_ready(service, listen, args.http, move || {
            if std::env::var_os("MOM_EMIT_PUBLICATION").is_some() {
                println!("{}", serde_json::to_string(&receipt).unwrap());
            }
        })
        .await;
    }
    service
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNAPSHOT: &[u8] = include_bytes!("../../fixtures/analysis-snapshot.json");

    #[test]
    fn separates_production_above_due_from_shortfall_and_unknown_demand() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let balance = |reference| {
            analysis.read(DEMAND, reference).unwrap()["evidence"]["quantity_balance"].clone()
        };
        assert_eq!(
            balance("GEAR-A-DAY"),
            json!({"due_quantity_uncovered":"0",
            "eligible_quantity_above_due":"30","new_production_above_remaining_due":"30"})
        );
        assert_eq!(balance("GEAR-B-DAY")["due_quantity_uncovered"], "30");
        assert_eq!(
            balance("GEAR-B-DAY")["new_production_above_remaining_due"],
            "0"
        );
        assert_eq!(balance("GEAR-C-DAY"), Value::Null);
        let mut data: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        data["demand"]["GEAR-A-DAY"]["other_eligible_receipts"] = json!(100);
        let analysis = Analysis::load(&serde_json::to_vec(&data).unwrap()).unwrap();
        let balance = &analysis.read(DEMAND, "GEAR-A-DAY").unwrap()["evidence"]["quantity_balance"];
        assert_eq!(balance["eligible_quantity_above_due"], "110");
        assert_eq!(balance["new_production_above_remaining_due"], "100");
    }

    #[test]
    fn distinguishes_first_pass_and_final_yields_with_coverage() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let metrics =
            |reference| analysis.read(QUALITY, reference).unwrap()["evidence"]["metrics"].clone();
        let known = metrics("GEAR-A-MILL");
        assert_eq!(known["first_result_count"], 98);
        assert_eq!(known["first_result_coverage"], 0.98);
        assert_eq!(known["closed_count"], 97);
        assert_eq!(known["reworked_count"], 9);
        assert_eq!(known["scrapped_count"], 3);
        assert!((known["first_pass_yield_observed"].as_f64().unwrap() - 88.0 / 98.0).abs() < 1e-12);
        assert!((known["final_yield_observed"].as_f64().unwrap() - 94.0 / 97.0).abs() < 1e-12);
        let unknown = metrics("GEAR-B-MILL");
        assert_eq!(unknown["first_result_coverage"], 0.0);
        assert_eq!(unknown["first_pass_yield_observed"], Value::Null);
        assert_eq!(unknown["closed_count"], 4);
        assert_eq!(unknown["final_yield_observed"], 0.75);
        let mut data: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        data["quality"]["GEAR-A-MILL"]["outcomes"]["passed_after_rework"] = json!(7);
        assert!(Analysis::load(&serde_json::to_vec(&data).unwrap()).is_err());
    }

    #[test]
    fn preventive_backlog_uses_the_cutoff_and_keeps_older_open_tasks() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let metrics = |reference| {
            analysis.read(PREVENTIVE, reference).unwrap()["evidence"]["metrics"].clone()
        };
        let open = metrics("MILL-01-PM");
        assert_eq!(open["completed_on_time"], 1);
        assert_eq!(open["completed_late"], 1);
        assert_eq!(open["cancelled"], 1);
        assert_eq!(open["due_now"], 1);
        let overdue = open["overdue_open"].as_array().unwrap();
        assert_eq!(overdue.len(), 2);
        assert_eq!(overdue[0]["task_ref"], "PM-01");
        assert_eq!(overdue[0]["overdue_seconds"], 27 * 3600);
        assert_eq!(overdue[1]["task_ref"], "PM-02");
        assert_eq!(overdue[1]["overdue_seconds"], 2 * 3600);
        assert_eq!(metrics("MILL-02-PM"), Value::Null);
        let mut data: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        data["preventive"]["MILL-01-PM"]["due_tasks"][1]["task_ref"] = json!("PM-01");
        assert!(Analysis::load(&serde_json::to_vec(&data).unwrap()).is_err());
    }

    #[test]
    fn aligns_physical_counts_only_when_movement_is_known() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let count = |reference| analysis.read(CYCLE_COUNT, reference).unwrap()["evidence"].clone();
        let steel = count("STEEL-A-COUNT");
        assert_eq!(steel["book_at_count"], "144");
        assert_eq!(steel["physical_variance"], "-5");
        assert_eq!(steel["status"], "shortage");
        assert_eq!(count("INSERT-B-COUNT")["physical_variance"], Value::Null);
        assert_eq!(count("INSERT-B-COUNT")["status"], "unknown");

        let mut data: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        let same_instant = &mut data["cycle_counts"]["INSERT-B-COUNT"];
        same_instant["book_as_of"] = json!("2030-01-01T02:00:00Z");
        same_instant["counted_on_hand"] = json!(0);
        let analysis = Analysis::load(&serde_json::to_vec(&data).unwrap()).unwrap();
        assert_eq!(
            analysis.read(CYCLE_COUNT, "INSERT-B-COUNT").unwrap()["evidence"]["physical_variance"],
            "-20"
        );
        data["cycle_counts"]["INSERT-B-COUNT"]["movement_to_count"] = json!(1);
        assert!(Analysis::load(&serde_json::to_vec(&data).unwrap()).is_err());
        data["cycle_counts"]["INSERT-B-COUNT"]["counted_at"] = Value::Null;
        let missing_time = Analysis::load(&serde_json::to_vec(&data).unwrap())
            .unwrap()
            .read(CYCLE_COUNT, "INSERT-B-COUNT")
            .unwrap()["evidence"]
            .clone();
        assert_eq!(missing_time["book_at_count"], Value::Null);
        assert_eq!(missing_time["physical_variance"], Value::Null);
        let source_count = &mut data["cycle_counts"]["INSERT-B-COUNT"];
        source_count["movement_to_count"] = Value::Null;
        source_count["recorded_book_at_count"] = json!(18);
        let source_basis = Analysis::load(&serde_json::to_vec(&data).unwrap())
            .unwrap()
            .read(CYCLE_COUNT, "INSERT-B-COUNT")
            .unwrap()["evidence"]
            .clone();
        assert_eq!(source_basis["book_at_count"], "18");
        assert_eq!(source_basis["physical_variance"], "-18");
        assert_eq!(source_basis["count"]["counted_at"], Value::Null);
        data["cycle_counts"]["INSERT-B-COUNT"]["movement_to_count"] = json!(1);
        assert!(Analysis::load(&serde_json::to_vec(&data).unwrap()).is_err());
    }

    #[test]
    fn treats_unclassified_time_and_missing_flow_as_gaps() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let complete = analysis.read(FLOW, "WO-101").unwrap()["evidence"].clone();
        assert_eq!(complete["elapsed_seconds"], 21600.0);
        assert_eq!(complete["overdue_seconds"], 1800.0);
        assert_eq!(complete["on_time"], false);
        assert_eq!(complete["time_breakdown"]["unclassified_seconds"], 1200.0);
        assert_eq!(
            complete["time_breakdown"]["observed_waiting_seconds"],
            6000.0
        );
        assert_eq!(
            complete["time_breakdown"]["by_activity_seconds"]["processing"],
            9600.0
        );
        assert_eq!(
            complete["time_breakdown"]["by_work_center_seconds"]["QC"]["waiting_for_quality"],
            2400.0
        );
        let open = analysis.read(FLOW, "WO-102").unwrap()["evidence"].clone();
        assert_eq!(open["on_time"], Value::Null);
        assert_eq!(open["overdue_seconds"], 3600.0);
        assert_eq!(open["time_breakdown"], Value::Null);

        let mut snapshot: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        let segments = snapshot["flow"]["WO-101"]["segments"]
            .as_array_mut()
            .unwrap();
        segments.reverse();
        let sorted = Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
        assert_eq!(sorted.read(FLOW, "WO-101").unwrap()["evidence"], complete);
        snapshot["flow"]["WO-101"]["segments"][0]["from"] = json!("2030-01-01T12:50:00+08:00");
        assert!(Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).is_err());
    }

    #[test]
    fn counts_overlapping_stops_once_and_averages_completed_restorations() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let metrics = |reference| {
            analysis.read(MAINTENANCE, reference).unwrap()["evidence"]["metrics"].clone()
        };
        let noisy = metrics("MILL-01-SHIFT");
        assert_eq!(noisy["observed_failure_downtime_seconds"], 4200.0);
        assert_eq!(noisy["reported_seconds_by_reason"]["coolant"], 600.0);
        assert_eq!(noisy["open_failure_count"], 1);
        assert_eq!(noisy["mean_time_to_restore_seconds"], 1500.0);
        assert_eq!(noisy["observed_operating_seconds_per_failure"], 7200.0);
        assert_eq!(metrics("MILL-02-SHIFT")["failure_count"], 0);
        assert_eq!(
            metrics("MILL-02-SHIFT")["observed_operating_seconds_per_failure"],
            Value::Null
        );
        assert_eq!(metrics("MILL-03-SHIFT"), Value::Null);
        let mut snapshot: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        snapshot["maintenance"]["MILL-01-SHIFT"]["failures"][0]["stopped_at"] =
            json!("2030-01-01T07:40:00+08:00");
        let carry_in = Analysis::load(&serde_json::to_vec(&snapshot).unwrap())
            .unwrap()
            .read(MAINTENANCE, "MILL-01-SHIFT")
            .unwrap()["evidence"]["metrics"]
            .clone();
        assert_eq!(carry_in["carry_in_failure_count"], 1);
        assert_eq!(carry_in["failure_count"], 2);
        assert_eq!(carry_in["observed_failure_downtime_seconds"], 7800.0);
        assert_eq!(carry_in["mean_time_to_restore_seconds"], 3900.0);
        assert_eq!(
            carry_in["observed_operating_seconds_per_failure"],
            Value::Null
        );
        let mut earlier: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        let window = &mut earlier["maintenance"]["MILL-01-SHIFT"];
        window["until"] = json!("2030-01-01T09:30:00+08:00");
        window["operating_seconds"] = Value::Null;
        window["failures"].as_array_mut().unwrap().truncate(1);
        let carry_out = Analysis::load(&serde_json::to_vec(&earlier).unwrap())
            .unwrap()
            .read(MAINTENANCE, "MILL-01-SHIFT")
            .unwrap()["evidence"]["metrics"]
            .clone();
        assert_eq!(carry_out["observed_failure_downtime_seconds"], 1800.0);
        assert_eq!(carry_out["open_failure_count"], 1);
        assert_eq!(carry_out["mean_time_to_restore_seconds"], Value::Null);
        snapshot["maintenance"]["MILL-01-SHIFT"]["failures"][1]["failure_ref"] = json!("F-1");
        assert!(Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).is_err());
    }

    #[test]
    fn reconciles_stock_and_preserves_unknown_age_at_band_boundaries() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let steel = analysis.read(INVENTORY, "STEEL-A-WH-1-WEEK").unwrap()["evidence"].clone();
        assert_eq!(steel["closing_variance"], "0");
        assert_eq!(steel["net_on_hand_change"], "-30");
        assert_eq!(
            steel["age_quantities"],
            json!({"under_30_days":70,"from_30_to_89_days":45,"at_least_90_days":20,"unknown_age":15})
        );
        assert!(
            (steel["historical_coverage_days"].as_f64().unwrap() - 96.0 * 7.0 / 90.0).abs() < 1e-12
        );
        let insert = analysis.read(INVENTORY, "INSERT-B-WH-2-WEEK").unwrap()["evidence"].clone();
        assert_eq!(insert["closing_variance"], "1");
        assert_eq!(insert["historical_coverage_days"], Value::Null);
        assert_eq!(insert["age_quantities"], Value::Null);

        let mut snapshot: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        let window = &mut snapshot["inventory"]["INSERT-B-WH-2-WEEK"];
        window["closing_on_hand"] = json!(-5);
        window["closing_issuable"] = json!(0);
        window["movements"]["production_issues"] = json!(45);
        let negative = Analysis::load(&serde_json::to_vec(&snapshot).unwrap())
            .unwrap()
            .read(INVENTORY, "INSERT-B-WH-2-WEEK")
            .unwrap()["evidence"]
            .clone();
        assert_eq!(negative["closing_variance"], "0");
        assert_eq!(negative["negative_closing_balance"], true);
        assert_eq!(negative["historical_coverage_days"], Value::Null);
        snapshot["inventory"]["STEEL-A-WH-1-WEEK"]["layers"][0]["quantity"] = json!(151);
        assert!(Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).is_err());
    }

    #[test]
    fn retains_the_previous_snapshot_shape() {
        let mut snapshot: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        for collection in [
            "flow",
            "maintenance",
            "inventory",
            "demand",
            "quality",
            "preventive",
            "cycle_counts",
        ] {
            snapshot.as_object_mut().unwrap().remove(collection);
        }
        let analysis = Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
        assert!(analysis.read(EQUIPMENT, "MILL-01-DAY").is_some());
        assert!(analysis.read(FLOW, "WO-101").is_none());
        assert!(analysis.read(DEMAND, "GEAR-A-DAY").is_none());
    }

    #[test]
    fn preserves_zero_stock_and_unknown_availability() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        for (reference, shortage, coverage) in [
            ("NEED-101", json!(40), "short"),
            ("NEED-102", json!(30), "short"),
            ("NEED-103", json!(0), "covered"),
            ("NEED-104", Value::Null, "unknown"),
        ] {
            let result = analysis.read(MATERIAL, reference).unwrap();
            assert_eq!(result["evidence"]["shortage"], shortage);
            assert_eq!(result["evidence"]["coverage"], coverage);
        }
    }

    #[test]
    fn keeps_booked_stock_distinct_from_issuable_stock_and_lineage() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let batch = |reference| analysis.read(LOT, reference).unwrap()["evidence"]["batch"].clone();
        assert_eq!(batch("LOT-A")["booked_quantity"], 120);
        assert_eq!(batch("LOT-A")["issuable_quantity"], 0);
        assert_eq!(
            batch("LOT-A")["affected_work_orders"],
            json!(["WO-101", "WO-102"])
        );
        assert_eq!(batch("LOT-B")["affected_work_orders"], json!([]));
        assert_eq!(batch("LOT-C")["affected_work_orders"], Value::Null);
        assert!(analysis.read(LOT, "another-site:LOT-A").is_none());
    }

    #[test]
    fn computes_oee_only_with_complete_consistent_denominators() {
        let analysis = Analysis::load(SNAPSHOT).unwrap();
        let ratios =
            |reference| analysis.read(EQUIPMENT, reference).unwrap()["evidence"]["ratios"].clone();
        let complete = ratios("MILL-01-DAY");
        assert_eq!(complete["availability"], 0.8);
        assert_eq!(complete["quality"], 0.95);
        assert!((complete["oee"].as_f64().unwrap() - 19.0 / 30.0).abs() < 1e-12);
        assert_eq!(ratios("MILL-02-DAY")["performance"], Value::Null);
        assert_eq!(ratios("MILL-02-DAY")["oee"], Value::Null);
        assert_eq!(ratios("MILL-03-DAY")["availability"], 0.0);
        assert_eq!(ratios("MILL-03-DAY")["oee"], Value::Null);

        let mut snapshot: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        snapshot["equipment"]["MILL-01-DAY"]["good_pieces"] = json!(101);
        let analysis = Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
        let ratios = &analysis.read(EQUIPMENT, "MILL-01-DAY").unwrap()["evidence"]["ratios"];
        assert_eq!(ratios["quality"], Value::Null);
        assert_eq!(ratios["oee"], Value::Null);
        snapshot["equipment"]["MILL-01-DAY"]["until"] = json!("2030-01-01T17:00:00+08:00");
        assert!(Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).is_err());
    }

    #[test]
    fn rejects_runtime_longer_than_the_window_or_planned_time() {
        for (planned, running) in [(Value::Null, 30000), (json!(27000), 28000)] {
            let mut snapshot: Value = serde_json::from_slice(SNAPSHOT).unwrap();
            let window = &mut snapshot["equipment"]["MILL-01-DAY"];
            window["planned_seconds"] = planned;
            window["running_seconds"] = json!(running);
            let analysis = Analysis::load(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
            let ratios = &analysis.read(EQUIPMENT, "MILL-01-DAY").unwrap()["evidence"]["ratios"];
            assert_eq!(ratios["performance"], Value::Null);
            assert_eq!(ratios["oee"], Value::Null);
        }
    }

    #[test]
    fn native_cutoffs_are_exclusive_for_calendar_deadlines_and_closed_records_validate() {
        let mut snapshot: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        snapshot["observed_at"] = json!("2026-05-16T12:00:00Z");
        snapshot["production_due"] = json!({"JOB": {
            "work_order":"JOB", "basis":"job_due_calendar_day", "deadline":"2026-05-16T00:00:00+08:00",
            "completed_at":"2026-05-15T16:00:00Z", "cancelled":false,
        }});
        // Isolate the new record from fixtures with observation times outside the test window.
        let mut source = json!({"source":"carbon","site":"WA","material":{},"lots":{},"equipment":{},
            "observed_at":snapshot["observed_at"],"production_due":snapshot["production_due"]});
        let report = Analysis::load(&serde_json::to_vec(&source).unwrap()).unwrap();
        assert!(report.supports(DUE));
        assert!(!report.supports(STOCK_POSITION));
        assert_eq!(
            report.read(DUE, "JOB").unwrap()["evidence"]["outcome"],
            "completed_late"
        );
        assert!(report.read(DUE, "OTHER").is_none());
        source["maintenance_observations"] = json!({"TASK": {
            "kind":"dispatch","work_center":"WC","source":"Reactive","status":"Completed",
            "planned_start_at":null,"started_at":"2026-05-15T16:00:00Z","ended_at":"2026-05-15T16:30:00Z",
            "completed_at":"2026-05-15T16:20:00Z"
        }});
        assert!(Analysis::load(&serde_json::to_vec(&source).unwrap()).is_err());
    }

    #[test]
    fn duplicate_order_numbers_require_disambiguation_without_references() {
        let mut data: Value =
            serde_json::from_str(include_str!("../../fixtures/work-order-delay-demo.json"))
                .unwrap();
        data["production_due"]["ORDER-124"]["work_order"] = json!("wo-123");
        let service = Analysis::load(&serde_json::to_vec(&data).unwrap()).unwrap();
        let found = service.find_work_order("WO-123");
        assert_eq!(found["code"], "AMBIGUOUS");
        assert!(found.get("reference").is_none());
        assert_eq!(service.find_work_order("WO-UNKNOWN"), not_visible());

        data["production_due"]
            .as_object_mut()
            .unwrap()
            .remove("ORDER-124");
        assert!(Analysis::load(&serde_json::to_vec(&data).unwrap()).is_err());
    }

    #[tokio::test]
    async fn discovers_only_read_tools_and_rejects_scope_overrides() {
        use rmcp::transport::async_rw::AsyncRwTransport;
        let (server, client) = tokio::io::duplex(4096);
        let (server_in, server_out) = tokio::io::split(server);
        let (client_in, client_out) = tokio::io::split(client);
        let (server, client) = tokio::join!(
            Analysis::load(SNAPSHOT)
                .unwrap()
                .serve(AsyncRwTransport::new(server_in, server_out)),
            ().serve(AsyncRwTransport::new(client_in, client_out)),
        );
        let server = server.unwrap();
        let client = client.unwrap();
        let listed = client.peer().list_tools(None).await.unwrap();
        assert_eq!(
            listed
                .tools
                .iter()
                .map(|tool| tool.name.as_ref())
                .collect::<Vec<_>>(),
            [
                MATERIAL,
                LOT,
                EQUIPMENT,
                FLOW,
                MAINTENANCE,
                INVENTORY,
                DEMAND,
                QUALITY,
                PREVENTIVE,
                CYCLE_COUNT
            ]
        );
        assert!(listed.tools.iter().all(|tool| {
            tool.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true)
        }));
        let read = |name: &str, args: Value| {
            client.peer().call_tool(
                CallToolRequestParams::new(name.to_owned())
                    .with_arguments(args.as_object().unwrap().clone()),
            )
        };
        let known = read(MATERIAL, json!({"reference":"NEED-102"}))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(known["evidence"]["shortage"], 30);
        for (name, reference, field) in [
            (FLOW, "WO-101", "overdue_seconds"),
            (MAINTENANCE, "MILL-01-SHIFT", "metrics"),
            (INVENTORY, "STEEL-A-WH-1-WEEK", "closing_variance"),
            (DEMAND, "GEAR-A-DAY", "quantity_balance"),
            (QUALITY, "GEAR-A-MILL", "metrics"),
            (PREVENTIVE, "MILL-01-PM", "metrics"),
            (CYCLE_COUNT, "STEEL-A-COUNT", "physical_variance"),
        ] {
            let reply = read(name, json!({"reference":reference}))
                .await
                .unwrap()
                .structured_content
                .unwrap();
            assert_eq!(reply["reference"], reference);
            assert!(!reply["evidence"][field].is_null());
        }
        let hidden = read(LOT, json!({"reference":"other-site:LOT-A"}))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(hidden["code"], "NOT_VISIBLE");
        assert!(
            read(LOT, json!({"reference":"LOT-A","site":"other-site"}))
                .await
                .is_err()
        );
        assert!(
            read("release_batch", json!({"reference":"LOT-A"}))
                .await
                .is_err()
        );
        client.cancel().await.unwrap();
        server.waiting().await.unwrap();
    }
}
