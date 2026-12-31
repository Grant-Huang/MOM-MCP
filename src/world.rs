//! World Protocol v1 服务端（只读）。
//!
//! 协议规范：AgentPod 仓库 `docs/WORLD_PROTOCOL.md`；本仓说明见 `docs/WORLD_PROTOCOL.md`。
//! 本服务把"工厂世界"的差异（运行、事件游标、业务读工具）收在内部，对外只给三个工具：
//! `world.describe`、`world.observe`、`world.subscribe`。
//!
//! 约束：
//! - 一个连接绑定一个运行，由启动参数 `--world-run` 决定；协议里没有 run 选择参数，调用方无法读别的运行。
//! - 只读：普通观察使用只读网关，桌面命名查询只使用已授权的固定读操作。
//! - 公开侧只用制造业务语义：对象类型 `work_order`，不出现种子、模型、夹具等。
//! - 底层失败显式报错，不回退到缓存或其他运行。

use chrono::{DateTime, Utc};
use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

use crate::{
    catalog::ScenarioAccess, scenario::Scenarios, world_analysis, world_clock::WorldClock,
};

pub const DESCRIBE: &str = "world.describe";
pub const OBSERVE: &str = "world.observe";
pub const SUBSCRIBE: &str = "world.subscribe";

pub(crate) const PROTOCOL_VERSION: u64 = 1;
pub(crate) const OBJECT_WORK_ORDER: &str = "work_order";
/// Inclusive lower bound for optional `limit` on protocol and manager reads.
pub(crate) const LIMIT_MIN: u64 = 1;
/// Inclusive upper bound for world.observe / world.subscribe / archive page size.
pub(crate) const PROTOCOL_LIMIT_MAX: u64 = 1000;
/// 解析绑定作用域的事件游标：必须是 `<作用域别名>-<纯数字位置>`，作用域不符返回 None（#412）。
fn parse_scoped_cursor(scope: &str, cursor: &str) -> Option<u64> {
    let (prefix, position) = cursor.rsplit_once('-')?;
    if prefix != scope || position.is_empty() || !position.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    position.parse::<u64>().ok()
}

/// Inclusive upper bound for manager desktop read page size (equipment / quality / warehouse / planning).
pub(crate) const MANAGER_LIMIT_MAX: u64 = 100;
/// 单次 observe 默认返回的工单数与协议允许的上限。
const DEFAULT_OBSERVE: usize = 50;
/// 业务读工具 `list_work_orders` 的单页上限。
const LIST_PAGE: usize = 100;
const DEFAULT_EVENTS: u64 = 100;

/// JSON Schema fragment for an integer `limit` used by tools/list and catalog validation.
pub(crate) fn limit_schema(max: u64) -> Value {
    json!({"type":"integer","minimum":LIMIT_MIN,"maximum":max})
}

/// World Card v1.2 query parameter for an integer with inclusive numeric bounds.
pub(crate) fn integer_card_param(name: &str, required: bool, min: u64, max: u64) -> Value {
    json!({"name":name,"type":"integer","required":required,"min_value":min,"max_value":max})
}

/// 一个绑定了运行的世界。
#[derive(Clone)]
pub struct World {
    scenarios: Scenarios,
    run: String,
    cursor_scope: String,
    query_site: Option<String>,
    query_access: world_analysis::Access,
    reference_scope: Option<mom_mcp::mes_world::ReferenceScope>,
    disconnected_queries: Vec<&'static str>,
    lean_value_stream_requested: bool,
    shift_attainment_requested: bool,
    equipment_losses_requested: bool,
    quality_yield_requested: bool,
    inventory_operations_requested: bool,
    quality_measurements_requested: bool,
    process_series_requested: bool,
    process_points: Vec<String>,
    lot_genealogy_requested: bool,
    quality_spc_requested: bool,
    energy_efficiency_requested: bool,
    /// Publishes instants instead of run minutes. Absent on the raw developer entry points.
    clock: Option<std::sync::Arc<WorldClock>>,
}

pub(crate) fn fail(code: &str, message: &str) -> Value {
    json!({"ok": false, "code": code, "message": message})
}

/// Manager desktop reads published on `--world-execute` that AgentPod unwraps as world.query-shaped replies.
pub(crate) fn is_execute_protocol_read(name: &str) -> bool {
    crate::equipment_analysis::is_read(name)
        || crate::quality_analysis::is_read(name)
        || crate::planning::is_read(name)
        || crate::warehouse::is_read(name)
        || crate::lean_analysis::is_read(name)
        || name == crate::catalog::PRODUCTION_TREND
        || name == "read_events"
}

/// Convert frozen production-start seconds plus a committed minute into an RFC3339 timestamp.
/// Mirrors archive / deployment-bridge `as_of` (start + minute*60), never returns a bare minute.
pub(crate) fn rfc3339_at_committed_minute(
    start_seconds: i64,
    committed_minute: u64,
) -> Option<String> {
    let elapsed = i64::try_from(committed_minute)
        .ok()
        .and_then(|minute| minute.checked_mul(60))?;
    let seconds = start_seconds.checked_add(elapsed)?;
    DateTime::<Utc>::from_timestamp(seconds, 0).map(|instant| instant.to_rfc3339())
}

fn execute_read_as_of(body: &Value, start_seconds: Option<i64>) -> String {
    for key in ["as_of", "observed_at"] {
        if let Some(value) = body
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return value.to_owned();
        }
    }
    if let (Some(start), Some(minute)) = (
        start_seconds,
        body.get("committed_minute").and_then(Value::as_u64),
    ) {
        if let Some(as_of) = rfc3339_at_committed_minute(start, minute) {
            return as_of;
        }
    }
    now_rfc3339()
}

/// Wrap a trusted-execute manager read so mcp-world can validate `ok` + `protocol_version`.
/// `data` keeps the ordinary business body (including its inner `ok`) for unwrap compatibility.
/// Envelope `as_of` is always an RFC3339 string (never a bare committed-minute integer).
pub(crate) fn wrap_execute_read(
    operation: &str,
    mut body: Value,
    start_seconds: Option<i64>,
    requested: &Value,
) -> Value {
    if body.get("ok") == Some(&Value::Bool(true)) {
        let as_of = execute_read_as_of(&body, start_seconds);
        let mut context = body
            .as_object_mut()
            .and_then(|body| body.remove("time_context"));
        if let Some(context) = &mut context {
            context["legacy_as_of"] = json!(if body["as_of"].is_string() {
                "operation_defined"
            } else if body["observed_at"].is_string() {
                "source_observed"
            } else if start_seconds
                .zip(body["committed_minute"].as_u64())
                .and_then(|(start, minute)| rfc3339_at_committed_minute(start, minute))
                .is_some()
            {
                "business_cutoff"
            } else {
                "captured"
            });
            context["coverage"] = crate::world_time::coverage(operation, requested, &body, context);
        }
        let mut result = json!({
            "ok": true,
            "protocol_version": PROTOCOL_VERSION,
            "operation": operation,
            "as_of": as_of,
            "data": body,
            "truncated": false,
        });
        if let Some(context) = context {
            result["time_context"] = context;
        }
        return result;
    }
    let code = body["code"].as_str().unwrap_or("WORLD_UNAVAILABLE");
    let message = match (code, body.get("field").and_then(Value::as_str)) {
        ("INVALID_ARGUMENT", Some(field)) => format!("Invalid {field}"),
        ("INVALID_ARGUMENT", None) => "Invalid arguments".into(),
        ("RUN_NOT_FOUND", _) => "Run is not visible".into(),
        ("ACCESS_DENIED", _) => "Access denied".into(),
        ("UNKNOWN_TOOL", _) => "Unknown tool".into(),
        (_, Some(field)) => format!("{code}: {field}"),
        _ => code.to_owned(),
    };
    let mut failure = json!({
        "ok": false,
        "protocol_version": PROTOCOL_VERSION,
        "code": code,
        "message": message,
    });
    // Names the argument to correct, never its value.
    if code == "INVALID_ARGUMENT" && body["field"].is_string() {
        failure["field"] = body["field"].clone();
    }
    failure
}

/// 底层网关的失败码 → 协议错误码。
fn map_failure(source: &Value) -> Value {
    let code = match source["code"].as_str().unwrap_or("") {
        "INVALID_ARGUMENT" => "INVALID_ARGUMENT",
        "ACCESS_DENIED" => "ACCESS_DENIED",
        "INVALID_CURSOR" => "CURSOR_EXPIRED",
        // 运行关闭、不存在或其他内部原因：底层不可用，不回退
        _ => "WORLD_UNAVAILABLE",
    };
    fail(code, "world source rejected the request")
}

pub(crate) fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    DateTime::<Utc>::from_timestamp(secs, 0)
        .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

pub(crate) fn describe_tool() -> Tool {
    read_tool(
        DESCRIBE,
        "Describe what this world offers: access level, object types, event kinds.",
        json!({"type":"object","additionalProperties":false}),
    )
}

pub(crate) fn observe_tool(description: &'static str) -> Tool {
    read_tool(
        OBSERVE,
        description,
        json!({"type":"object","additionalProperties":false,"required":["selection"],"properties":{
            "selection":{"type":"object","additionalProperties":false,"required":["type"],
                "properties":{"type":{"type":"string","minLength":1,"maxLength":64},
                              "id":{"type":"string","minLength":1,"maxLength":256}}},
            "limit":limit_schema(PROTOCOL_LIMIT_MAX)}}),
    )
}

fn read_tool(name: &'static str, description: &'static str, schema: Value) -> Tool {
    let mut tool = Tool::new(name, description, schema.as_object().unwrap().clone());
    tool.annotations = Some(ToolAnnotations::new().read_only(true).destructive(false));
    tool
}

pub(crate) fn observe_selection<'a>(
    args: &'a Map<String, Value>,
    object_type: &str,
) -> Result<(Option<&'a str>, usize), Value> {
    if args.keys().any(|k| k != "selection" && k != "limit") {
        return Err(fail("INVALID_ARGUMENT", "unknown field"));
    }
    let Some(selection) = args.get("selection").and_then(Value::as_object) else {
        return Err(fail("INVALID_ARGUMENT", "selection is required"));
    };
    if selection.keys().any(|k| k != "type" && k != "id") {
        return Err(fail("INVALID_ARGUMENT", "unknown selection field"));
    }
    let Some(kind) = selection
        .get("type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(fail("INVALID_ARGUMENT", "selection.type is required"));
    };
    let id = match selection.get("id") {
        None => None,
        Some(v) => match v.as_str().filter(|s| !s.is_empty()) {
            Some(s) => Some(s),
            None => {
                return Err(fail(
                    "INVALID_ARGUMENT",
                    "selection.id must be a non-empty string",
                ));
            }
        },
    };
    let limit = match args.get("limit") {
        None => DEFAULT_OBSERVE,
        Some(v) => match v
            .as_u64()
            .filter(|n| (LIMIT_MIN..=PROTOCOL_LIMIT_MAX).contains(n))
        {
            Some(n) => n as usize,
            None => return Err(fail("INVALID_ARGUMENT", "limit out of range")),
        },
    };
    if kind != object_type {
        return Err(fail("UNSUPPORTED_CAPABILITY", "object type is not offered"));
    }

    Ok((id, limit))
}

fn desktop_parameters(tool: &str) -> Value {
    let gateway = crate::catalog::gateway(tool).expect("desktop gateway");
    let properties = gateway.input["properties"].as_object().expect("properties");
    let required = gateway.input["required"]
        .as_array()
        .expect("required fields");
    let parameters: Vec<_> = properties
        .iter()
        .filter(|(name, _)| name.as_str() != "run_id")
        .map(|(name, rule)| {
            let mut parameter = json!({"name":name,"type":rule["type"],
                "required":required.iter().any(|key| key == name)});
            for (schema_key, card_key) in [
                ("maxLength", "max_length"),
                ("enum", "enum"),
                ("minimum", "min_value"),
                ("maximum", "max_value"),
            ] {
                if let Some(value) = rule.get(schema_key) {
                    // The integer range of the format is no business limit. Published as one, it
                    // invites callers to ask for a window that ends there, which is refused.
                    if schema_key == "maximum"
                        && value.as_u64().expect("integer maximum")
                            >= mom_mcp::mes_world::MAX_EXACT_INTEGER
                    {
                        continue;
                    }
                    parameter[card_key] = value.clone();
                }
            }
            parameter
        })
        .collect();
    json!(parameters)
}

impl World {
    /// 绑定到指定运行；运行不存在则启动失败（不静默降级）。
    pub fn new(
        mut scenarios: Scenarios,
        run: String,
        equipment: bool,
        reference_scope: Option<mom_mcp::mes_world::ReferenceScope>,
        desktops: mom_mcp::mes_world::DesktopDomains,
    ) -> anyhow::Result<Self> {
        let settings = scenarios.check_world_binding(&run)?;
        let site = settings.as_ref().map(|settings| settings.site().to_owned());
        // Site-bound public reads use the same bound event view as --world-read-run.
        // Without that binding, component fault and repair events stay off the page
        // even though the site card lists them.
        if site.is_some() {
            scenarios = scenarios.bind_read_only_run(Some(run.clone()))?;
        }
        let analysis = reference_scope.is_some();
        anyhow::ensure!(
            !(analysis || equipment) || site.is_some(),
            "Named queries require a site-bound run"
        );
        let query_access = world_analysis::Access {
            analysis,
            equipment,
            shift_capacity: analysis && scenarios.has_shift_capacity(&run)?,
            planning_events: analysis && scenarios.has_planning_interventions(&run)?,
            lean_value_stream: analysis
                && desktops.lean_value_stream
                && scenarios.has_work_order_stages(&run)?,
            shift_attainment: analysis
                && desktops.shift_attainment
                && scenarios.has_shift_capacity(&run)?,
            equipment_losses: analysis && desktops.equipment_losses && {
                let (manufacturing, topology) = scenarios.world_query_sources(&run)?;
                manufacturing && topology
            },
            quality_yield: analysis && desktops.quality_yield && {
                let (manufacturing, _) = scenarios.world_query_sources(&run)?;
                manufacturing
            },
            inventory_operations: analysis
                && desktops.inventory_operations
                && scenarios.has_warehouse_plan(&run)?,
            quality_measurements: analysis && desktops.quality_measurements && {
                let (manufacturing, _) = scenarios.world_query_sources(&run)?;
                manufacturing
            },
            process_series: analysis
                && desktops.process_series
                && scenarios.has_process_sampling(&run)?,
            lot_genealogy: analysis
                && desktops.lot_genealogy
                && scenarios.has_warehouse_plan(&run)?,
            quality_spc: analysis && desktops.quality_spc && {
                let (manufacturing, _) = scenarios.world_query_sources(&run)?;
                manufacturing
            },
            energy_efficiency: analysis
                && desktops.energy_efficiency
                && scenarios.has_process_sampling(&run)?,
        };
        let process_points = if query_access.process_series {
            scenarios.process_points(&run)?
        } else {
            Vec::new()
        };
        let mut disconnected_queries = Vec::new();
        if reference_scope.is_some() {
            scenarios.bind_desktop_reads(&run, desktops)?;
            use mom_mcp::mes_world::{
                CALENDAR, DELAY, EQUIPMENT, FIND, ORDER, SHIFT_CAPACITY, STANDARD,
            };
            let (manufacturing, topology) = scenarios.world_query_sources(&run)?;
            if !manufacturing {
                disconnected_queries.extend([FIND, DELAY, ORDER]);
            }
            if !topology {
                disconnected_queries.extend([EQUIPMENT, CALENDAR, STANDARD]);
            }
            if !query_access.shift_capacity {
                disconnected_queries.push(SHIFT_CAPACITY);
            }
            if desktops.lean_value_stream && !query_access.lean_value_stream {
                disconnected_queries.push(mom_mcp::mes_world::LEAN_VALUE_STREAM);
            }
            if desktops.shift_attainment && !query_access.shift_attainment {
                disconnected_queries.push(mom_mcp::mes_world::SHIFT_ATTAINMENT);
            }
            if desktops.equipment_losses && !query_access.equipment_losses {
                disconnected_queries.push(mom_mcp::mes_world::EQUIPMENT_LOSSES);
            }
            if desktops.quality_yield && !query_access.quality_yield {
                disconnected_queries.push(mom_mcp::mes_world::QUALITY_YIELD);
            }
            if desktops.inventory_operations && !query_access.inventory_operations {
                disconnected_queries.push(mom_mcp::mes_world::INVENTORY_OPERATIONS);
            }
            if desktops.quality_measurements && !query_access.quality_measurements {
                disconnected_queries.push(mom_mcp::mes_world::QUALITY_MEASUREMENTS);
            }
            if desktops.process_series && !query_access.process_series {
                disconnected_queries.push(mom_mcp::mes_world::PROCESS_SERIES);
            }
            if desktops.lot_genealogy && !query_access.lot_genealogy {
                disconnected_queries.push(mom_mcp::mes_world::LOT_GENEALOGY);
            }
            if desktops.quality_spc && !query_access.quality_spc {
                disconnected_queries.push(mom_mcp::mes_world::QUALITY_SPC);
            }
            if desktops.energy_efficiency && !query_access.energy_efficiency {
                disconnected_queries.push(mom_mcp::mes_world::ENERGY_EFFICIENCY);
            }
        }
        // 事件游标绑定运行身份：别名取自单向哈希（稳定、跨运行可区分、不暴露内部路径或原始编号），
        // 跨运行的旧游标一律 CURSOR_EXPIRED（#412）。
        let cursor_scope: String = {
            use sha2::{Digest, Sha256};
            let material = match &reference_scope {
                Some(scope) => format!("{}{run}", scope.cursor_scope_material()),
                None => format!("cursor-scope:{run}"),
            };
            Sha256::digest(material.as_bytes())
                .iter()
                .take(6)
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let clock = settings
            .filter(|_| reference_scope.is_some())
            .map(WorldClock::new)
            .transpose()?
            .map(std::sync::Arc::new);
        let world = Self {
            scenarios,
            run,
            cursor_scope,
            query_site: site.filter(|_| query_access.enabled()),
            query_access,
            reference_scope,
            disconnected_queries,
            lean_value_stream_requested: desktops.lean_value_stream,
            shift_attainment_requested: desktops.shift_attainment,
            equipment_losses_requested: desktops.equipment_losses,
            quality_yield_requested: desktops.quality_yield,
            inventory_operations_requested: desktops.inventory_operations,
            quality_measurements_requested: desktops.quality_measurements,
            process_series_requested: desktops.process_series,
            process_points,
            lot_genealogy_requested: desktops.lot_genealogy,
            quality_spc_requested: desktops.quality_spc,
            energy_efficiency_requested: desktops.energy_efficiency,
            clock,
        };
        let view = world.gateway("get_run", json!({"run_id": world.run}))?;
        anyhow::ensure!(
            view["ok"] == true,
            "Cannot bind the world to the requested run"
        );
        Ok(world)
    }

    /// 协议公开的三个工具（均只读）。
    pub fn tools(&self) -> Vec<Tool> {
        [
            describe_tool(),
            observe_tool("Read the current state of objects in this world as a snapshot, with a cursor for later events."),
            read_tool(
                SUBSCRIBE,
                "Read events published after a cursor. Events carry stable ids; an empty page still returns a cursor.",
                json!({"type":"object","additionalProperties":false,"required":["cursor"],"properties":{
                    "cursor":{"type":"string","minLength":1,"maxLength":64},
                    "limit":limit_schema(PROTOCOL_LIMIT_MAX)}}),
            ),
        ]
            .into_iter()
            .chain(
                self.query_site
                    .as_ref()
                    .map(|_| world_analysis::query_tool()),
            )
            .collect()
    }

    /// 调用一个协议工具。业务失败以 `{ok:false, code}` 返回；`Err` 只表示内部故障。
    pub fn invoke(&self, name: &str, mut args: Map<String, Value>) -> anyhow::Result<Value> {
        let Some(clock) = &self.clock else {
            return self.read(name, args);
        };
        let mut operation = String::new();
        let mut refused = None;
        if name == world_analysis::QUERY
            && let Some(id) = args.get("operation").and_then(Value::as_str)
            && let Some(arguments) = args.get("arguments").and_then(Value::as_object)
        {
            operation = id.to_owned();
            // No operation takes an unnamed argument. Passing one on lets the source answer in its
            // usual order: an operation it does not offer comes before an invalid argument.
            let arguments = clock.arguments(id, arguments).unwrap_or_else(|name| {
                refused = Some(name);
                Map::from_iter([(String::new(), Value::Null)])
            });
            args.insert("arguments".into(), Value::Object(arguments));
        }
        let mut reply = self.read(name, args)?;
        // The source only saw the stand-in, so the argument is named here. A caller's own spelling
        // of an internal name is not echoed.
        if reply["code"] == "INVALID_ARGUMENT"
            && let Some(name) = refused
            && mom_mcp::mes_world::instants::public_name(&name).is_none()
        {
            reply["message"] = json!(format!("Invalid {name}"));
            reply["field"] = json!(name);
        }
        if name != DESCRIBE {
            clock.publish(&operation, &mut reply)?;
        }
        Ok(reply)
    }

    /// Reads the bound run in its own committed minutes.
    fn read(&self, name: &str, args: Map<String, Value>) -> anyhow::Result<Value> {
        match name {
            DESCRIBE if args.is_empty() => Ok(self.describe()),
            DESCRIBE => Ok(fail("INVALID_ARGUMENT", "no arguments expected")),
            OBSERVE | SUBSCRIBE => {
                let mut result = if name == OBSERVE {
                    self.observe(&args)?
                } else {
                    self.subscribe(&args)?
                };
                if self.reference_scope.is_some() && result["ok"] == true {
                    result["time_base"] = json!(mom_mcp::mes_world::RUN_TIME_BASE);
                }
                self.identify_time_context(&mut result);
                Ok(result)
            }
            world_analysis::QUERY if self.query_site.is_some() => {
                if self.reference_scope.is_some()
                    && args.len() == 2
                    && let Some(arguments) = args.get("arguments").and_then(Value::as_object)
                    && let Some(requested) = args.get("operation").and_then(Value::as_str)
                    && let Some(operation) = mom_mcp::mes_world::DESKTOP_OPERATIONS
                        .iter()
                        .find(|entry| entry.id == requested)
                {
                    return self.desktop_query(operation, arguments.clone());
                }
                if args.len() == 2
                    && args.get("arguments").is_some_and(Value::is_object)
                    && let Some(operation) = args.get("operation").and_then(Value::as_str)
                    && (self.disconnected_queries.contains(&operation)
                        || (operation == mom_mcp::mes_world::LEAN_VALUE_STREAM
                            && !self.query_access.lean_value_stream)
                        || ((operation == mom_mcp::mes_world::SHIFT_ATTAINMENT
                            || operation == mom_mcp::mes_world::SHIFT_PLANS)
                            && !self.query_access.shift_attainment)
                        || (operation == mom_mcp::mes_world::EQUIPMENT_LOSSES
                            && !self.query_access.equipment_losses)
                        || (operation == mom_mcp::mes_world::QUALITY_YIELD
                            && !self.query_access.quality_yield)
                        || (operation == mom_mcp::mes_world::INVENTORY_OPERATIONS
                            && !self.query_access.inventory_operations)
                        || (operation == mom_mcp::mes_world::QUALITY_MEASUREMENTS
                            && !self.query_access.quality_measurements)
                        || (operation == mom_mcp::mes_world::PROCESS_SERIES
                            && !self.query_access.process_series)
                        || (operation == mom_mcp::mes_world::LOT_GENEALOGY
                            && !self.query_access.lot_genealogy)
                        || (operation == mom_mcp::mes_world::QUALITY_SPC
                            && !self.query_access.quality_spc)
                        || (operation == mom_mcp::mes_world::ENERGY_EFFICIENCY
                            && !self.query_access.energy_efficiency))
                {
                    return Ok(fail(
                        "UNSUPPORTED_CAPABILITY",
                        "The connected source does not offer this operation",
                    ));
                }
                let mut result = world_analysis::call(
                    &self.scenarios,
                    &self.run,
                    self.query_access,
                    &args,
                    self.reference_scope.as_ref(),
                    now_rfc3339,
                )?;
                if let Some(cursor) = result["data"]["shiftEventCursor"].as_str() {
                    let cursor = format!("{}-{cursor}", self.cursor_scope);
                    result["data"]["shiftEventCursor"] = json!(cursor);
                }
                self.identify_time_context(&mut result);
                Ok(result)
            }
            _ => Ok(fail("UNSUPPORTED_CAPABILITY", "unknown world tool")),
        }
    }

    fn identify_time_context(&self, result: &mut Value) {
        if let Some(context) = result.get_mut("time_context") {
            context["timeline_version"] = json!(self.cursor_scope);
            let token = crate::world_time::consistency_token(context);
            if let Some(coverage) = context
                .get_mut("coverage")
                .filter(|value| value.is_object())
            {
                coverage["consistency_token"] = json!(token);
            }
        }
    }

    fn desktop_query(
        &self,
        operation: &mom_mcp::mes_world::DesktopOperation,
        mut arguments: Map<String, Value>,
    ) -> anyhow::Result<Value> {
        use mom_mcp::mes_world::{MAX_EXACT_INTEGER, RUN_TIME_BASE};
        let failure = |code, message| {
            json!({"ok":false,"protocol_version":PROTOCOL_VERSION,
            "code":code,"message":message})
        };
        if !self.scenarios.desktop_available(operation) {
            return Ok(failure(
                "UNSUPPORTED_CAPABILITY",
                "The connected source does not offer this operation",
            ));
        }
        if arguments.contains_key("run_id")
            || arguments.values().any(|value| {
                value
                    .as_u64()
                    .is_some_and(|value| value > MAX_EXACT_INTEGER)
            })
        {
            return Ok(failure(
                "INVALID_ARGUMENT",
                "Invalid operation or arguments",
            ));
        }
        let spec = crate::catalog::gateway(operation.tool)
            .filter(|spec| spec.read_only(ScenarioAccess::Execute))
            .expect("desktop operation maps to a read-only gateway");
        arguments.insert("run_id".into(), json!(self.run));
        if crate::catalog::validate(&spec.input, &arguments).is_err() {
            return Ok(failure(
                "INVALID_ARGUMENT",
                "Invalid operation or arguments",
            ));
        }
        let mut response =
            self.scenarios
                .invoke(operation.tool, arguments, ScenarioAccess::Execute)?;
        if response["code"] == "RUN_NOT_FOUND" {
            return Ok(failure("NOT_VISIBLE", "Production record is not visible"));
        }
        if response["ok"] == true {
            self.identify_time_context(&mut response);
            response["operation"] = json!(operation.id);
            response["data"]["time_base"] = json!(RUN_TIME_BASE);
            response["time_base"] = json!(RUN_TIME_BASE);
            if serde_json::to_vec(&response)?.len() > world_analysis::MAX_RESPONSE_BYTES {
                return Ok(failure(
                    "WORLD_UNAVAILABLE",
                    "The result exceeds its size limit",
                ));
            }
        }
        Ok(response)
    }

    pub fn is_world_tool(&self, name: &str) -> bool {
        matches!(name, DESCRIBE | OBSERVE | SUBSCRIBE)
            || (name == world_analysis::QUERY && self.query_site.is_some())
    }

    fn describe(&self) -> Value {
        let mut result = json!({
            "ok": true, "protocol_version": PROTOCOL_VERSION,
            "capabilities": {
                // 只读世界通道：可观测、可订阅，没有写。写入阶段另行设计
                "access_mode": "evented",
                "object_types": [OBJECT_WORK_ORDER],
                "time_context_version": 1,
                // 事件种类随场景变化，不在此限定
                "event_kinds": [],
                // 快照由多次读取拼成，与游标不在同一边界；客户端按事件 id 去重
                "snapshot_consistency": "per_source",
                "actions": []
            }
        });
        if let Some(site) = &self.query_site {
            world_analysis::extend_card(&mut result["capabilities"], site, self.query_access);
            if self.reference_scope.is_some() {
                if let Some(operations) = result["capabilities"]["operations"].as_array_mut() {
                    operations.retain(|op| {
                        op["id"]
                            .as_str()
                            .is_none_or(|name| !self.disconnected_queries.contains(&name))
                    });
                }
                let operations = result["capabilities"]["operations"]
                    .as_array_mut()
                    .expect("operations array");
                operations.extend(
                    mom_mcp::mes_world::DESKTOP_OPERATIONS
                        .iter()
                        .filter(|entry| self.scenarios.desktop_available(entry))
                        .map(|entry| entry.card(site, desktop_parameters(entry.tool))),
                );
                if self.scenarios.harness_route_available() {
                    operations.push(mom_mcp::mes_world::simulated_route_card(site));
                }
                mom_mcp::mes_world::complete_run_card(&mut result["capabilities"], site);
                if self.lean_value_stream_requested {
                    let operations = result["capabilities"]["operations"]
                        .as_array_mut()
                        .expect("operations array");
                    if operations
                        .iter()
                        .all(|operation| operation["id"] != mom_mcp::mes_world::LEAN_VALUE_STREAM)
                    {
                        let mut unavailable = mom_mcp::mes_world::lean_value_stream_card(site);
                        unavailable["status"] = json!("not_connected");
                        unavailable["reason"] = json!("source_lacks_capability");
                        operations.push(unavailable);
                        operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                    }
                    mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
                }
                if self.shift_attainment_requested {
                    let operations = result["capabilities"]["operations"]
                        .as_array_mut()
                        .expect("operations array");
                    if operations
                        .iter()
                        .all(|operation| operation["id"] != mom_mcp::mes_world::SHIFT_ATTAINMENT)
                    {
                        let mut unavailable = mom_mcp::mes_world::shift_attainment_card(site);
                        unavailable["status"] = json!("not_connected");
                        unavailable["reason"] = json!("source_lacks_capability");
                        operations.push(unavailable);
                        operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                    }
                    mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
                }
                if self.equipment_losses_requested {
                    let operations = result["capabilities"]["operations"]
                        .as_array_mut()
                        .expect("operations array");
                    if operations
                        .iter()
                        .all(|operation| operation["id"] != mom_mcp::mes_world::EQUIPMENT_LOSSES)
                    {
                        let mut unavailable = mom_mcp::mes_world::equipment_losses_card(site);
                        unavailable["status"] = json!("not_connected");
                        unavailable["reason"] = json!("source_lacks_capability");
                        operations.push(unavailable);
                        operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                    }
                    mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
                }
                if self.quality_yield_requested {
                    let operations = result["capabilities"]["operations"]
                        .as_array_mut()
                        .expect("operations array");
                    if operations
                        .iter()
                        .all(|operation| operation["id"] != mom_mcp::mes_world::QUALITY_YIELD)
                    {
                        let mut unavailable = mom_mcp::mes_world::quality_yield_card(site);
                        unavailable["status"] = json!("not_connected");
                        unavailable["reason"] = json!("source_lacks_capability");
                        operations.push(unavailable);
                        operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                    }
                    mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
                }
                if self.quality_measurements_requested {
                    let operations = result["capabilities"]["operations"]
                        .as_array_mut()
                        .expect("operations array");
                    if operations.iter().all(|operation| {
                        operation["id"] != mom_mcp::mes_world::QUALITY_MEASUREMENTS
                    }) {
                        let mut unavailable = mom_mcp::mes_world::quality_measurements_card(site);
                        unavailable["status"] = json!("not_connected");
                        unavailable["reason"] = json!("source_lacks_capability");
                        operations.push(unavailable);
                        operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                    }
                    mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
                }
                if self.process_series_requested {
                    let operations = result["capabilities"]["operations"]
                        .as_array_mut()
                        .expect("operations array");
                    if operations
                        .iter()
                        .all(|operation| operation["id"] != mom_mcp::mes_world::PROCESS_SERIES)
                    {
                        let mut unavailable = mom_mcp::mes_world::process_series_card(site);
                        unavailable["status"] = json!("not_connected");
                        unavailable["reason"] = json!("source_lacks_capability");
                        operations.push(unavailable);
                        operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                    }
                    mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
                }
                if self.inventory_operations_requested {
                    let operations = result["capabilities"]["operations"]
                        .as_array_mut()
                        .expect("operations array");
                    if operations.iter().all(|operation| {
                        operation["id"] != mom_mcp::mes_world::INVENTORY_OPERATIONS
                    }) {
                        let mut unavailable = mom_mcp::mes_world::inventory_operations_card(site);
                        unavailable["status"] = json!("not_connected");
                        unavailable["reason"] = json!("source_lacks_capability");
                        operations.push(unavailable);
                        operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                    }
                    mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
                }
                if self.energy_efficiency_requested {
                    let operations = result["capabilities"]["operations"]
                        .as_array_mut()
                        .expect("operations array");
                    if operations
                        .iter()
                        .all(|operation| operation["id"] != mom_mcp::mes_world::ENERGY_EFFICIENCY)
                    {
                        let mut unavailable = mom_mcp::mes_world::energy_efficiency_card(site);
                        unavailable["status"] = json!("not_connected");
                        unavailable["reason"] = json!("source_lacks_capability");
                        operations.push(unavailable);
                        operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                    }
                    mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
                }
                if self.quality_spc_requested {
                    let operations = result["capabilities"]["operations"]
                        .as_array_mut()
                        .expect("operations array");
                    if operations
                        .iter()
                        .all(|operation| operation["id"] != mom_mcp::mes_world::QUALITY_SPC)
                    {
                        let mut unavailable = mom_mcp::mes_world::quality_spc_card(site);
                        unavailable["status"] = json!("not_connected");
                        unavailable["reason"] = json!("source_lacks_capability");
                        operations.push(unavailable);
                        operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                    }
                    mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
                }
                if self.lot_genealogy_requested {
                    let operations = result["capabilities"]["operations"]
                        .as_array_mut()
                        .expect("operations array");
                    if operations
                        .iter()
                        .all(|operation| operation["id"] != mom_mcp::mes_world::LOT_GENEALOGY)
                    {
                        let mut unavailable = mom_mcp::mes_world::lot_genealogy_card(site);
                        unavailable["status"] = json!("not_connected");
                        unavailable["reason"] = json!("source_lacks_capability");
                        operations.push(unavailable);
                        operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                    }
                    mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
                }
            }
        }
        // 公开的来源实例别名：同一绑定稳定、不同运行可区分，不暴露内部路径或原始运行编号（#412）。
        // 事件游标以此作用域为前缀，换运行后旧游标必然无法解析（CURSOR_EXPIRED）。
        if !result["capabilities"]["source"].is_object() {
            result["capabilities"]["source"] = json!({"system":"mom-mcp"});
        }
        result["capabilities"]["source"]["instance"] = json!(self.cursor_scope);
        if self.query_access.process_series {
            mom_mcp::mes_world::require_process_point(
                &mut result["capabilities"],
                &self.process_points,
            );
        }
        mom_mcp::mes_world::instants::describe_windows(&mut result["capabilities"]);
        if self.clock.is_some() {
            mom_mcp::mes_world::instants::publish_card(&mut result["capabilities"]);
        }
        if result["capabilities"]["card_revision"].is_string() {
            mom_mcp::mes_world::revise_card(&mut result["capabilities"]);
        }
        result
    }

    fn observe(&self, args: &Map<String, Value>) -> anyhow::Result<Value> {
        let (id, limit) = match observe_selection(args, OBJECT_WORK_ORDER) {
            Ok(selection) => selection,
            Err(error) => return Ok(error),
        };

        // 先取事件游标，再读业务数据：期间若有新事件，客户端续读时会重复收到已体现在快照里的事件
        //（按事件 id 去重即可）；反过来则会漏事件。
        let run = self.gateway("get_run", json!({"run_id": self.run}))?;
        if run["ok"] != true || run["closed"] == true {
            return Ok(fail("WORLD_UNAVAILABLE", "world source is not available"));
        }
        let Some(cursor) = run["event_cursor"].as_u64() else {
            return Ok(fail("WORLD_UNAVAILABLE", "world source returned no cursor"));
        };
        let observed_at = now_rfc3339();
        let captured_at = mom_mcp::mes_world::captured_at();

        let orders = match id {
            Some(id) => match self.business("get_work_order", json!({"work_order": id}))? {
                Ok(order) => vec![order],
                // 不存在与不可见不区分：返回空，不泄露存在性
                Err(e) if e["code"] == "WORK_ORDER_NOT_FOUND" => Vec::new(),
                Err(e) => return Ok(map_failure(&e)),
            },
            None => match self.list_orders(limit)? {
                Ok(v) => v,
                Err(e) => return Ok(map_failure(&e)),
            },
        };
        let mut objects = Vec::with_capacity(orders.len());
        for order in orders {
            let Some(number) = order["work_order"].as_str() else {
                return Ok(fail("INVALID_SOURCE_RESPONSE", "work order without number"));
            };
            let mut state = order.as_object().cloned().unwrap_or_default();
            state.remove("ok");
            objects.push(json!({
                "ref": {"type": OBJECT_WORK_ORDER, "id": number},
                "state": state,
                "observed_at": observed_at,
            }));
        }
        let mut out = json!({
            "ok": true, "protocol_version": PROTOCOL_VERSION,
            "objects": objects, "as_of": observed_at,
            "cursor": format!("{}-{cursor}", self.cursor_scope),
            "consistency": "per_source",
        });
        if let Some(clock) = run["clock"].as_u64() {
            out["clock"] = clock.into();
        }
        let after = self.gateway("get_run", json!({"run_id": self.run}))?;
        if after["ok"] != true || after["closed"] == true {
            return Ok(fail("WORLD_UNAVAILABLE", "world source is not available"));
        }
        let stable = ["clock", "event_cursor", "cursor"]
            .iter()
            .all(|key| after[key] == run[key]);
        out["time_context"] = json!({
            "version":1,"kind":"run","legacy_as_of":"captured","captured_at":captured_at,
            "committed_minute":run["clock"],"business_as_of":run["business_as_of"],
            "anchor":run["time_anchor"],
            "watermark":{"kind":if stable {"run_commit"} else {"run_lower_bound"},
                "event_position":cursor,"business_position":run["cursor"]},
            "coverage":{"kind":"selection"},
        });
        if stable && let Some(target) = run.get("target_minute") {
            out["time_context"]["target_minute"] = target.clone();
        }
        Ok(out)
    }

    fn subscribe(&self, args: &Map<String, Value>) -> anyhow::Result<Value> {
        if args.keys().any(|k| k != "cursor" && k != "limit") {
            return Ok(fail("INVALID_ARGUMENT", "unknown field"));
        }
        let Some(cursor) = args.get("cursor").and_then(Value::as_str) else {
            return Ok(fail("INVALID_ARGUMENT", "cursor is required"));
        };
        let limit = match args.get("limit") {
            None => DEFAULT_EVENTS,
            Some(v) => match v
                .as_u64()
                .filter(|n| (LIMIT_MIN..=PROTOCOL_LIMIT_MAX).contains(n))
            {
                Some(n) => n,
                None => return Ok(fail("INVALID_ARGUMENT", "limit out of range")),
            },
        };
        // 游标绑定本连接的运行与数据源（#412）：格式为 `<运行作用域别名>-<事件位置>`。
        // 作用域不符或无法识别的一律按过期处理，不当成功；客户端应重新 observe。
        let Some(after) = parse_scoped_cursor(&self.cursor_scope, cursor) else {
            return Ok(fail("CURSOR_EXPIRED", "cursor not recognised"));
        };
        // 经专用入口读取：不受公开网关 `after ≤ 10000` 的限制，长运行也能续读
        let page = self.scenarios.world_read_events(
            &self.run,
            after,
            limit,
            self.query_access.planning_events,
        )?;
        if page["ok"] != true {
            return Ok(map_failure(&page));
        }
        let (Some(events), Some(next)) = (page["events"].as_array(), page["event_cursor"].as_u64())
        else {
            return Ok(fail("INVALID_SOURCE_RESPONSE", "event page malformed"));
        };
        let mut out = Vec::with_capacity(events.len());
        for event in events {
            let (Some(position), Some(kind)) = (event["cursor"].as_u64(), event["kind"].as_str())
            else {
                return Ok(fail("INVALID_SOURCE_RESPONSE", "event malformed"));
            };
            let payload = match &event["payload"] {
                Value::Object(_) => event["payload"].clone(),
                other => json!({"value": other}),
            };
            let mut item = json!({
                // 来源事件没有独立 id：用"运行 + 位置"构造，同一位置永远是同一事件
                "id": format!("{}:{position}", self.run),
                "kind": kind,
                "payload": payload,
            });
            // 来源只有虚拟分钟，没有 UTC 时间：放进 clock，不伪造 occurred_at
            if let Some(minute) = event["minute"].as_u64() {
                item["clock"] = minute.into();
            }
            out.push(item);
        }
        // 空页时 event_cursor 等于入参 after：游标不回退
        let mut context = page["time_context"].clone();
        context["coverage"] = json!({"kind":"event_page","after_position":after,
            "through_position":next,"has_more":page["has_more"]});
        Ok(json!({
            "ok": true, "protocol_version": PROTOCOL_VERSION,
            "events": out, "next_cursor": format!("{}-{next}", self.cursor_scope),
            "time_context":context,
        }))
    }

    /// 经只读网关调用一个网关工具。
    fn gateway(&self, name: &str, args: Value) -> anyhow::Result<Value> {
        self.scenarios.invoke(
            name,
            args.as_object().cloned().unwrap_or_default(),
            ScenarioAccess::ReadOnly,
        )
    }

    /// 经只读网关代调一个业务读工具；业务失败放在内层 Err。
    fn business(&self, name: &str, arguments: Value) -> anyhow::Result<Result<Value, Value>> {
        let v = self.gateway(
            "call_tool",
            json!({"run_id": self.run, "name": name, "arguments": arguments}),
        )?;
        Ok(if v["ok"] == false { Err(v) } else { Ok(v) })
    }

    /// 翻页读取工单，直到凑够 `limit` 或没有下一页。
    fn list_orders(&self, limit: usize) -> anyhow::Result<Result<Vec<Value>, Value>> {
        let mut out: Vec<Value> = Vec::new();
        let mut after: Option<String> = None;
        while out.len() < limit {
            let mut args = json!({"limit": LIST_PAGE.min(limit - out.len())});
            if let Some(a) = &after {
                args["after_work_order"] = a.clone().into();
            }
            let page = match self.business("list_work_orders", args)? {
                Ok(p) => p,
                Err(e) => return Ok(Err(e)),
            };
            let Some(orders) = page["orders"].as_array() else {
                return Ok(Err(json!({"ok": false, "code": "INVALID_SOURCE_RESPONSE"})));
            };
            out.extend(orders.iter().cloned());
            match page["next_after_work_order"].as_str() {
                Some(next) if !orders.is_empty() => after = Some(next.to_owned()),
                _ => break,
            }
        }
        Ok(Ok(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execute_read_as_of_prefers_string_fields_over_committed_minute() {
        let body = json!({
            "ok": true,
            "committed_minute": 700,
            "as_of": "2030-01-01T17:40:00Z",
        });
        assert_eq!(
            execute_read_as_of(&body, Some(1_893_456_000)),
            "2030-01-01T17:40:00Z"
        );
        let observed = json!({
            "ok": true,
            "committed_minute": 700,
            "observed_at": "2030-01-01T12:00:00Z",
        });
        assert_eq!(
            execute_read_as_of(&observed, Some(1_893_456_000)),
            "2030-01-01T12:00:00Z"
        );
    }

    #[test]
    fn execute_read_as_of_converts_committed_minute_with_start() {
        // 2030-01-01T06:00:00Z + 700 minutes = 2030-01-01T17:40:00+00:00
        let start = "2030-01-01T06:00:00Z"
            .parse::<DateTime<Utc>>()
            .unwrap()
            .timestamp();
        let body = json!({"ok": true, "committed_minute": 700});
        assert_eq!(
            execute_read_as_of(&body, Some(start)),
            "2030-01-01T17:40:00+00:00"
        );
        let wrapped = wrap_execute_read("read_lean_overview", body, Some(start), &Value::Null);
        assert_eq!(wrapped["as_of"], "2030-01-01T17:40:00+00:00");
        assert!(wrapped["as_of"].as_str().is_some());
        assert_eq!(wrapped["data"]["committed_minute"], 700);
    }

    #[test]
    fn execute_read_as_of_ignores_numeric_as_of_and_falls_back() {
        let start = "2026-01-15T16:00:00Z"
            .parse::<DateTime<Utc>>()
            .unwrap()
            .timestamp();
        let body = json!({"ok": true, "as_of": 700, "committed_minute": 2});
        assert_eq!(
            execute_read_as_of(&body, Some(start)),
            "2026-01-15T16:02:00+00:00"
        );
    }

    #[test]
    fn limit_schema_and_card_param_share_inclusive_bounds() {
        assert_eq!(
            limit_schema(PROTOCOL_LIMIT_MAX),
            json!({"type":"integer","minimum":LIMIT_MIN,"maximum":PROTOCOL_LIMIT_MAX})
        );
        assert_eq!(
            limit_schema(MANAGER_LIMIT_MAX),
            json!({"type":"integer","minimum":LIMIT_MIN,"maximum":MANAGER_LIMIT_MAX})
        );
        assert_eq!(
            integer_card_param("limit", false, LIMIT_MIN, PROTOCOL_LIMIT_MAX),
            json!({
                "name":"limit","type":"integer","required":false,
                "min_value":LIMIT_MIN,"max_value":PROTOCOL_LIMIT_MAX
            })
        );
    }
}
