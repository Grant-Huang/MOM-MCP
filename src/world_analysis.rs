//! Named read-only queries over a single authorized production run.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use rmcp::model::{Tool, ToolAnnotations};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{scenario::Scenarios, shift_capacity};

pub(crate) const QUERY: &str = "world.query";
pub(crate) const ORDER: &str = "mes.work_order.read_plan";
pub(crate) const ORDER_LABEL: &str = "读取工单计划与交期";
pub(crate) const FIND: &str = "mes.work_order.find";
pub(crate) const FIND_LABEL: &str = "查找工单";
pub(crate) const DELAY: &str = "mes.work_order.read_delay";
pub(crate) const DELAY_LABEL: &str = "读取工单迟交证据";
pub(crate) const STANDARD: &str = "mes.production.read_cycle_standard";
pub(crate) const STANDARD_LABEL: &str = "读取标准节拍";
pub(crate) const CALENDAR: &str = "mes.equipment.read_calendar";
pub(crate) const CALENDAR_LABEL: &str = "读取设备计划日历";
pub(crate) const EQUIPMENT: &str = "mes.equipment.list";
pub(crate) const EQUIPMENT_LABEL: &str = "列出设备";
pub(crate) const SHIFT_CAPACITY_LABEL: &str = "读取班次产能快照";
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub(crate) struct Access {
    pub analysis: bool,
    pub equipment: bool,
    pub shift_capacity: bool,
    pub planning_events: bool,
}

impl Access {
    pub(crate) fn enabled(self) -> bool {
        self.analysis || self.equipment
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    #[serde(default)]
    due: BTreeMap<String, Vec<Due>>,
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

    pub(crate) fn capacity_cycle_seconds(
        &self,
        class: &str,
        operation: &str,
        route_version: &str,
        unit: &str,
    ) -> Option<(f64, &str)> {
        let row = self.standards.iter().find(|row| {
            row.equipment_class == class
                && row.operation == operation
                && row.route_version == route_version
                && row.quantity_unit == unit
        })?;
        Some((
            row.standard_cycle_seconds as f64 / row.cycle_quantity as f64,
            &row.standard_source_ref,
        ))
    }

    pub(crate) fn due_history(&self, id: &str) -> &[Due] {
        self.due.get(id).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn due_at(&self, id: &str, minute: u64) -> Option<u64> {
        self.due_revision_at(id, minute)?.1
    }

    pub(crate) fn due_revision_at(&self, id: &str, minute: u64) -> Option<(u64, Option<u64>)> {
        self.due
            .get(id)?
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

fn read_for(access: Access, operation: &str, args: &Value) -> Option<Read> {
    match operation {
        shift_capacity::OPERATION if access.shift_capacity => {
            let args: shift_capacity::Selection = parse(args)?;
            (identifier(&args.line) && identifier(&args.shift)).then_some(Read::ShiftCapacity(args))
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
            identifier(&args.reference).then_some(Read::Delay {
                reference: args.reference,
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
        .and_then(|args| read_for(access, operation, args))
    else {
        return Ok(invalid());
    };
    let Some(data) = scenarios.read_world_analysis(run, read)? else {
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
    let as_of = if operation == shift_capacity::OPERATION {
        data["asOf"].as_str().map(str::to_owned).unwrap_or_else(now)
    } else {
        now()
    };
    let result = json!({"ok":true,"protocol_version":1,"operation":operation,"as_of":as_of,"data":data,"truncated":false});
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

fn text_param(name: &str) -> Value {
    json!({"name":name,"type":"string","required":true,"max_length":128})
}

fn empty_window_param() -> Value {
    json!({"name":"report_empty_window","type":"boolean","required":false,
        "description":"仅在已授权且完整提交的窗口无活动时返回 NO_DATA_IN_WINDOW"})
}

fn field(name: &str, kind: &str, meaning: &str, nullable: bool) -> Value {
    json!({"name":name,"type":kind,"meaning":meaning,"nullable":nullable})
}

fn operation(
    site: &str,
    id: &str,
    label: &str,
    capability: &str,
    parameters: Value,
    fields: Value,
) -> Value {
    json!({"id":id,"label":label,"kind":"query","capability":capability,"status":"enabled",
        "parameters":parameters,"fields":fields,"freshness":{"mode":"live"},
        "scope":{"limits":[{"dimension":"site","value":site,"enforcement":"binding"},
            {"dimension":"run","enforcement":"binding"}]}})
}

pub(crate) fn extend_card(capabilities: &mut Value, site: &str, access: Access) {
    capabilities["card_version"] = json!("1.2");
    capabilities["domain"] = json!({"id":"mes","label":"制造执行"});
    capabilities["source"] = json!({"system":"mom-mcp","label":"MOM-MCP",
        "version":env!("CARGO_PKG_VERSION"),"mapping_version":"production-reads-v1"});
    capabilities["identifiers"] = json!([]);
    // Explicitly keep the observation and subscription operations available on the upgraded card.
    let mut operations = vec![
        json!({"id":"mes.work_order.observe_get","label":"观察指定工单","kind":"observe","capability":"work_order","object_type":"work_order","mode":"get","status":"enabled"}),
        json!({"id":"mes.work_order.observe_list","label":"观察工单列表","kind":"observe","capability":"work_order","object_type":"work_order","mode":"list","status":"enabled"}),
        json!({"id":"mes.events.subscribe","label":"续读制造事件","kind":"subscribe","capability":"events","event_kinds":[
            "work_order_arrival","cnc_equipment_stopped","cnc_repair_started","cnc_repair_completed",
            "cnc_component_health_warning","cnc_changeover_started","cnc_changeover_completed"
        ],"status":"enabled"}),
    ];
    if access.planning_events {
        let event_kinds = operations[2]["event_kinds"].as_array_mut().unwrap();
        event_kinds.extend(crate::planning_facts::EVENTS.map(Value::from));
        capabilities["event_kinds"] = json!(event_kinds);
    }
    if access.shift_capacity {
        let mut capacity = operation(
            site,
            shift_capacity::OPERATION,
            SHIFT_CAPACITY_LABEL,
            "shift_capacity",
            json!([
                text_param("line"),
                text_param("shift"),
                text_param("local_date"),
                empty_window_param()
            ]),
            json!([
                field("shift", "object", "班次起止时刻与站点时区", false),
                field(
                    "shiftEventCursor",
                    "string",
                    "从班次起点续读本运行的事件游标",
                    true
                ),
                field("demand", "object", "已登记需求与计划版本", false),
                field("processes", "array", "工序及已登记标准工时", false),
                field("devices", "array", "设备与已提交日历扣减", false),
                field("personnel", "object", "已登记班组人数与资格", true),
                field("currentAllocation", "object", "已登记的班次分配", true)
            ]),
        );
        capacity["produces"] = json!(shift_capacity::CONTRACT);
        operations.push(capacity);
    }
    if access.analysis {
        let mut find = operation(
            site,
            FIND,
            FIND_LABEL,
            "work_order",
            json!([{
                "name":"order_number","type":"string","required":true,"max_length":64,
                "description":"完整工单号"
            }]),
            json!([
                field(
                    "reference",
                    "string",
                    "绑定运行内的工单引用，仅用于本连接传递",
                    false
                ),
                field(
                    "work_order",
                    "string",
                    "来源显示的工单号，供用户核对",
                    false
                ),
                field(
                    "line",
                    "string",
                    "工单产线别名；绑定运行暂无此证据时为 null",
                    true
                ),
                field("site", "string", "连接绑定站点", false),
                field("source", "string", "业务来源", false),
                field(
                    "committed_minute",
                    "integer",
                    "运行已提交水位，按虚拟分钟计",
                    false
                )
            ]),
        );
        let mut delay = operation(
            site,
            DELAY,
            DELAY_LABEL,
            "work_order",
            json!([{
                "name":"reference","type":"string","required":true,"max_length":128,
                "description":"查找工单返回的引用",
                "from":{"operation":FIND,"field":"reference"}
            }]),
            json!([
                field("reference", "string", "绑定运行内的工单引用", false),
                field("site", "string", "连接绑定站点", false),
                field("source", "string", "业务来源", false),
                field(
                    "committed_minute",
                    "integer",
                    "计算迟交所用的已提交水位",
                    false
                ),
                field(
                    "time_base",
                    "string",
                    "时间基；绑定运行固定为 run_virtual_minute",
                    false
                ),
                field(
                    "evidence",
                    "object",
                    "迟交证据。时间以运行虚拟分钟计；stops 为 null 表示工单停工史不可用",
                    false
                ),
                field(
                    "evidence.due.production.deadline_minute",
                    "integer",
                    "有效交期，按运行虚拟分钟计",
                    true
                ),
                field(
                    "evidence.due.production.completed_minute",
                    "integer",
                    "合格完工分钟；缺证据时为 null",
                    true
                ),
                field(
                    "evidence.due.outcome",
                    "string",
                    "按交期与完工记录计算的状态",
                    false
                ),
                field(
                    "evidence.late_seconds",
                    "integer",
                    "由超期分钟换算的秒数；缺交期或完工证据时为 null",
                    true
                ),
                field(
                    "evidence.stop_evidence_status",
                    "string",
                    "工单停工记录可用状态；绑定运行固定为 unavailable",
                    false
                ),
                field(
                    "evidence.missing",
                    "array",
                    "当前回包缺少、且未估算的证据项",
                    false
                ),
                field(
                    "evidence.root_cause",
                    "string",
                    "停工记录不单独证明迟交根因",
                    false
                )
            ]),
        );
        find["maturity"] = json!("prototype");
        delay["maturity"] = json!("prototype");
        operations.extend([
            find,
            delay,
            operation(
                site,
                ORDER,
                ORDER_LABEL,
                "work_order",
                json!([
                    text_param("work_order"), {"name":"at_minute","type":"integer","required":false}
                ]),
                json!([
                    field("work_order", "string", "工单编号", false),
                    field("planned_quantity", "integer", "计划生产数量", false),
                    field("quantity_unit", "string", "计划数量单位", false),
                    field("priority", "integer", "当前已提交优先级", false),
                    field("due_minute", "integer", "有效交期，按运行虚拟分钟计", true),
                    field(
                        "time_base",
                        "string",
                        "时间基；绑定运行固定为 run_virtual_minute",
                        false
                    )
                ]),
            ),
            operation(
                site,
                STANDARD,
                STANDARD_LABEL,
                "production_standard",
                json!([
                    text_param("equipment_class"),
                    text_param("operation"),
                    text_param("route_version")
                ]),
                json!([
                    field(
                        "standard_cycle_seconds",
                        "integer",
                        "已批准标准循环秒数",
                        true
                    ),
                    field("cycle_quantity", "integer", "每循环计划产出", true),
                    field("quantity_unit", "string", "循环产出单位", true),
                    field(
                        "standard_source_ref",
                        "string",
                        "已批准的工艺标准版本",
                        true
                    )
                ]),
            ),
            operation(
                site,
                CALENDAR,
                CALENDAR_LABEL,
                "equipment_calendar",
                json!([
                    text_param("equipment_id"),
                    text_param("local_date"),
                    empty_window_param()
                ]),
                json!([
                    field("equipment_id", "string", "设备编号", false),
                    field("timezone", "string", "冻结站点时区", false),
                    field(
                        "shift_windows",
                        "array",
                        "当地日期内的班次窗口，按运行分钟计",
                        false
                    ),
                    field(
                        "planned_stop_windows",
                        "array",
                        "当地日期内的计划停机窗口，按运行分钟计",
                        true
                    )
                ]),
            ),
        ]);
    }
    if access.equipment {
        operations.push(operation(
            site,
            EQUIPMENT,
            EQUIPMENT_LABEL,
            "equipment",
            json!([]),
            json!([
                field("run_id", "string", "绑定运行编号", false),
                field("equipment", "array", "按设备编号排序的设备清单", false),
                field("equipment.equipment_id", "string", "设备编号", false),
                field(
                    "equipment.equipment_type",
                    "string",
                    "核准配置中的机型",
                    true
                ),
                field("equipment.work_center_id", "string", "所属工位编号", false)
            ]),
        ));
    }
    capabilities["operations"] = json!(operations);
    let revision: String = Sha256::digest(capabilities.to_string())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    capabilities["card_revision"] = json!(revision);
}
