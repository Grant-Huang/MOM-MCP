//! Capability metadata and source-bound work-order references for a MES world.

mod analysis;
mod fields;
pub mod instants;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const ORDER: &str = "mes.work_order.read_plan";
pub const ORDER_LABEL: &str = "读取工单计划与交期";
pub const FIND: &str = "mes.work_order.find";
pub const FIND_LABEL: &str = "查找工单";
pub const DELAY: &str = "mes.work_order.read_delay";
pub const DELAY_LABEL: &str = "读取工单迟交证据";
pub const STANDARD: &str = "mes.production.read_cycle_standard";
pub const STANDARD_LABEL: &str = "读取标准节拍";
pub const CALENDAR: &str = "mes.equipment.read_calendar";
pub const CALENDAR_LABEL: &str = "读取设备计划日历";
pub const EQUIPMENT: &str = "mes.equipment.list";
pub const EQUIPMENT_LABEL: &str = "列出设备";
pub const EQUIPMENT_CONTRACT: &str = "equipment_list@1";
pub const SHIFT_CAPACITY_LABEL: &str = "读取班次产能快照";
pub const SHIFT_CAPACITY: &str = "mes.production.read_shift_capacity_snapshot";
pub const SHIFT_CAPACITY_CONTRACT: &str = "shift_capacity_snapshot@1";
pub const LEAN_VALUE_STREAM_LABEL: &str = "读取价值流时间与需求节拍";
pub const LEAN_VALUE_STREAM: &str = "mes.lean.read_value_stream";
pub const LEAN_VALUE_STREAM_CONTRACT: &str = "lean_value_stream@1";
pub const SHIFT_ATTAINMENT_LABEL: &str = "读取班次达成与交付偏差";
pub const SHIFT_ATTAINMENT: &str = "mes.production.read_shift_attainment";
pub const SHIFT_ATTAINMENT_CONTRACT: &str = "shift_attainment@1";
pub const SHIFT_PLANS_LABEL: &str = "列出已登记的产线班次";
pub const SHIFT_PLANS: &str = "mes.production.list_shift_plans";
pub const SHIFT_PLANS_CONTRACT: &str = "shift_plans@1";
pub const EQUIPMENT_LOSSES_LABEL: &str = "读取设备效率损失与故障恢复";
pub const EQUIPMENT_LOSSES: &str = "mes.equipment.read_losses";
pub const EQUIPMENT_LOSSES_CONTRACT: &str = "equipment_losses@1";
pub const QUALITY_YIELD_LABEL: &str = "读取缺陷分布与过程良率";
pub const QUALITY_YIELD: &str = "mes.quality.read_yield";
pub const QUALITY_YIELD_CONTRACT: &str = "quality_yield@1";
pub const INVENTORY_OPERATIONS_LABEL: &str = "读取库存周转与缺料预警";
pub const INVENTORY_OPERATIONS: &str = "mes.warehouse.read_inventory_operations";
pub const INVENTORY_OPERATIONS_CONTRACT: &str = "inventory_operations@1";
pub const QUALITY_MEASUREMENTS_LABEL: &str = "读取连续测量、规格和量具研究";
pub const QUALITY_MEASUREMENTS: &str = "mes.quality.read_measurements";
pub const QUALITY_MEASUREMENTS_CONTRACT: &str = "quality_measurements@1";
pub const PROCESS_SERIES_LABEL: &str = "读取工艺时序、报警与检验关联";
pub const PROCESS_SERIES: &str = "mes.equipment.read_process_series";
pub const PROCESS_SERIES_CONTRACT: &str = "process_series@1";
pub const LOT_GENEALOGY_LABEL: &str = "读取批次谱系与来料绩效";
pub const LOT_GENEALOGY: &str = "mes.quality.read_lot_genealogy";
pub const LOT_GENEALOGY_CONTRACT: &str = "lot_genealogy@1";
pub const QUALITY_SPC_LABEL: &str = "读取控制图、过程能力和同口径对比";
pub const QUALITY_SPC: &str = "mes.quality.read_spc";
pub const QUALITY_SPC_CONTRACT: &str = "quality_spc@1";
pub const ENERGY_EFFICIENCY_LABEL: &str = "读取窗口能耗、峰值负荷和单位良品消耗";
pub const ENERGY_EFFICIENCY: &str = "mes.equipment.read_energy_efficiency";
pub const ENERGY_EFFICIENCY_CONTRACT: &str = "energy_efficiency@1";
pub const INVENTORY_CYCLE_COUNT: &str = "mes.warehouse.read_inventory_cycle_count";
pub const MAX_EXACT_INTEGER: u64 = 9_007_199_254_740_991;
pub const RUN_TIME_BASE: &str = "run_virtual_minute";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DesktopDomain {
    Equipment,
    Quality,
    Warehouse,
    Planning,
    Lean,
}

#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DesktopDomains {
    pub equipment: bool,
    pub quality: bool,
    pub warehouse: bool,
    pub planning: bool,
    pub lean: bool,
    pub lean_value_stream: bool,
    pub shift_attainment: bool,
    pub equipment_losses: bool,
    pub quality_yield: bool,
    pub inventory_operations: bool,
    pub quality_measurements: bool,
    pub process_series: bool,
    pub lot_genealogy: bool,
    pub quality_spc: bool,
    pub energy_efficiency: bool,
}

impl DesktopDomains {
    pub fn enabled(self, domain: DesktopDomain) -> bool {
        match domain {
            DesktopDomain::Equipment => self.equipment,
            DesktopDomain::Quality => self.quality,
            DesktopDomain::Warehouse => self.warehouse,
            DesktopDomain::Planning => self.planning,
            DesktopDomain::Lean => self.lean,
        }
    }
}

pub struct DesktopOperation {
    pub id: &'static str,
    pub tool: &'static str,
    label: &'static str,
    pub domain: DesktopDomain,
    /// Contract a client may match instead of our operation id. Declared where clients rely on the shape.
    pub produces: Option<&'static str>,
}

pub const DESKTOP_OPERATIONS: &[DesktopOperation] = &{
    use DesktopDomain::*;
    [
        DesktopOperation {
            id: "mes.equipment.read_overview",
            tool: "read_equipment_overview",
            label: "读取设备总览",
            domain: Equipment,
            produces: Some("equipment_overview@1"),
        },
        DesktopOperation {
            id: "mes.equipment.read_state_intervals",
            tool: "read_equipment_state_intervals",
            label: "读取设备状态区间",
            domain: Equipment,
            produces: Some("equipment_state_intervals@1"),
        },
        DesktopOperation {
            id: "mes.quality.read_overview",
            tool: "read_quality_overview",
            label: "读取质量总览",
            domain: Quality,
            produces: Some("quality_overview@1"),
        },
        DesktopOperation {
            id: "mes.quality.read_cohort",
            tool: "read_quality_cohort",
            label: "读取质量分组",
            domain: Quality,
            produces: Some("quality_cohort@1"),
        },
        DesktopOperation {
            id: "mes.quality.read_disposition_queue",
            tool: "read_quality_disposition_queue",
            label: "读取质量待处置工单",
            domain: Quality,
            produces: None,
        },
        DesktopOperation {
            id: "mes.quality.read_observation",
            tool: "read_quality_observation",
            label: "读取工单检验和处置",
            domain: Quality,
            produces: None,
        },
        DesktopOperation {
            id: "mes.quality.read_batch_impact",
            tool: "read_batch_impact",
            label: "读取批次影响",
            domain: Quality,
            produces: None,
        },
        DesktopOperation {
            id: "mes.warehouse.read_overview",
            tool: "read_warehouse_overview",
            label: "读取仓库总览",
            domain: Warehouse,
            produces: None,
        },
        DesktopOperation {
            id: "mes.warehouse.read_stock_position",
            tool: "read_stock_position",
            label: "读取库存可发与批次",
            domain: Warehouse,
            produces: None,
        },
        DesktopOperation {
            id: "mes.warehouse.read_inventory_window",
            tool: "read_inventory_window",
            label: "读取库存收发存",
            domain: Warehouse,
            produces: Some("inventory_window@1"),
        },
        DesktopOperation {
            id: "mes.warehouse.read_material_readiness",
            tool: "read_material_readiness",
            label: "读取工单齐套",
            domain: Warehouse,
            produces: None,
        },
        DesktopOperation {
            id: INVENTORY_CYCLE_COUNT,
            tool: "read_inventory_cycle_count",
            label: "读取盘点差异",
            domain: Warehouse,
            produces: Some("inventory_cycle_count@1"),
        },
        DesktopOperation {
            id: "mes.planning.read_overview",
            tool: "read_planning_overview",
            label: "读取计划总览",
            domain: Planning,
            produces: Some("planning_overview@1"),
        },
        DesktopOperation {
            id: "mes.planning.read_orders",
            tool: "read_planning_orders",
            label: "读取计划工单队列",
            domain: Planning,
            produces: Some("planning_orders@1"),
        },
        DesktopOperation {
            id: "mes.planning.read_changes",
            tool: "read_planning_changes",
            label: "读取交期和优先级变更",
            domain: Planning,
            produces: None,
        },
        DesktopOperation {
            id: "mes.production.read_trend",
            tool: "read_production_trend",
            label: "读取已提交生产趋势",
            domain: Planning,
            produces: None,
        },
        DesktopOperation {
            id: "mes.lean.read_overview",
            tool: "read_lean_overview",
            label: "读取精益总览",
            domain: Lean,
            produces: Some("lean_overview@1"),
        },
        DesktopOperation {
            id: "mes.lean.read_work_order_flow",
            tool: "read_work_order_flow",
            label: "读取工单流动时间",
            domain: Lean,
            produces: None,
        },
    ]
};

impl DesktopOperation {
    pub fn label(&self) -> &'static str {
        self.label
    }

    pub fn domain_key(&self) -> &'static str {
        match self.domain {
            DesktopDomain::Equipment => "equipment",
            DesktopDomain::Quality => "quality",
            DesktopDomain::Warehouse => "warehouse",
            DesktopDomain::Planning => "planning",
            DesktopDomain::Lean => "lean",
        }
    }

    pub fn card(&self, site: &str, parameters: Value) -> Value {
        let capability = match self.domain {
            DesktopDomain::Equipment => "equipment",
            DesktopDomain::Quality => "quality",
            DesktopDomain::Warehouse => "warehouse",
            DesktopDomain::Planning => "planning",
            DesktopDomain::Lean => "lean",
        };
        let mut card = operation(
            site,
            self.id,
            self.label,
            capability,
            parameters,
            json!(fields::desktop(self.tool)),
        );
        if let Some(contract) = self.produces {
            card["produces"] = json!(contract);
        }
        analysis::attach(&mut card);
        card
    }
}

#[derive(Clone, Copy)]
pub struct Access {
    pub analysis: bool,
    pub equipment: bool,
    pub shift_capacity: bool,
    pub planning_events: bool,
    pub lean_value_stream: bool,
    pub shift_attainment: bool,
    pub equipment_losses: bool,
    pub quality_yield: bool,
    pub inventory_operations: bool,
    pub quality_measurements: bool,
    pub process_series: bool,
    pub lot_genealogy: bool,
    pub quality_spc: bool,
    pub energy_efficiency: bool,
}

impl Access {
    pub fn enabled(self) -> bool {
        self.analysis || self.equipment
    }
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

pub const SIM_ROUTE: &str = "mes.production.read_simulated_route";

pub fn simulated_route_card(site: &str) -> Value {
    let mut op = operation(
        site,
        SIM_ROUTE,
        "线束仿真工艺（仅演示）",
        "simulated_route",
        json!([text_param("route_id"), text_param("revision")]),
        json!([
            field("route_id", "string", "仿真路线编号", false),
            field("revision", "string", "仿真场景版本", false),
            field("status", "string", "仿真标记", false),
            field("complete", "boolean", "模型关系完整", false),
            field("start", "string", "入口", false),
            field("nodes", "array", "工序", false),
            field("edges", "array", "有向条件", false)
        ]),
    );
    op["produces"] = json!("simulated_process_route@1");
    op["maturity"] = json!("prototype");
    op
}

pub fn extend_run_card(
    capabilities: &mut Value,
    site: &str,
    access: Access,
    planning_events: &[&str],
) {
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
        event_kinds.extend(planning_events.iter().copied().map(Value::from));
        capabilities["event_kinds"] = json!(event_kinds);
    }
    if access.shift_capacity {
        let mut capacity = operation(
            site,
            SHIFT_CAPACITY,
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
        capacity["produces"] = json!(SHIFT_CAPACITY_CONTRACT);
        analysis::attach(&mut capacity);
        operations.push(capacity);
    }
    if access.lean_value_stream {
        let mut stream = operation(
            site,
            LEAN_VALUE_STREAM,
            LEAN_VALUE_STREAM_LABEL,
            "lean_value_stream",
            json!([
                {"name":"from_minute","type":"integer","required":false,"min_value":0},
                {"name":"to_minute","type":"integer","required":false,"min_value":1},
                {"name":"net_available_minutes","type":"number","required":false},
                {"name":"demand_quantity","type":"number","required":false},
                {"name":"value_add_stages","type":"array","required":false},
                {"name":"product_family","type":"string","required":false,"max_length":128,
                    "description":"只看一个产品族；可选值见 product_families.family。换型按设备计，不随产品族筛选"}
            ]),
            json!([
                field(
                    "processing_minutes",
                    "integer",
                    "加工分钟；缺工序事实时为 null",
                    true
                ),
                field(
                    "queue_minutes",
                    "integer",
                    "排队等待分钟；缺工序事实时为 null",
                    true
                ),
                field("flow_minutes", "integer", "墙钟流动分钟", true),
                field("work_minutes", "integer", "工序工时之和", true),
                field(
                    "value_add_ratio",
                    "number",
                    "完整分类且有增值规则时的增值比",
                    true
                ),
                field(
                    "takt_minutes",
                    "number",
                    "净可用分钟除以需求；零需求时为 null",
                    true
                ),
                field(
                    "bottleneck",
                    "object",
                    "窗口内等待证据指向的工序或工位",
                    true
                ),
                field(
                    "steps",
                    "array",
                    "按实际流经顺序排列的工作中心；缺工序事实时为空",
                    false
                ),
                field("steps.sequence", "integer", "流经顺序", false),
                field("steps.work_center", "string", "工作中心", false),
                field("steps.processing_minutes", "integer", "加工分钟", false),
                field(
                    "steps.waiting_minutes",
                    "integer",
                    "等物料、设备和检验的分钟",
                    false
                ),
                field("steps.rework_minutes", "integer", "返工分钟", false),
                field(
                    "steps.processing_minutes_per_order",
                    "number",
                    "每张工单平均加工分钟",
                    false
                ),
                field(
                    "steps.waiting_minutes_per_order",
                    "number",
                    "每张工单平均等待分钟",
                    false
                ),
                field(
                    "steps.handling_minutes",
                    "integer",
                    "累计运入本工序的搬运分钟；场景未登记搬运时为 null",
                    true
                ),
                field(
                    "steps.handling_minutes_per_order",
                    "number",
                    "每张工单平均运入本工序的搬运分钟；场景未登记搬运时为 null",
                    true
                ),
                field(
                    "steps.wip_order_count",
                    "integer",
                    "窗口末仍停留的工单数",
                    false
                ),
                field(
                    "product_family",
                    "string",
                    "本次筛选的产品族；未筛选时为 null",
                    true
                ),
                field(
                    "product_families",
                    "array",
                    "各产品族同一窗口的对比，不受筛选影响；场景未登记产品时为空",
                    false
                ),
                field("product_families.family", "string", "产品族", false),
                field("product_families.products", "array", "族内成品料号", false),
                field(
                    "product_families.order_count",
                    "integer",
                    "窗口内流动的工单数",
                    false
                ),
                field(
                    "product_families.completed_order_count",
                    "integer",
                    "窗口内完工的工单数",
                    false
                ),
                field(
                    "product_families.processing_minutes",
                    "integer",
                    "累计加工分钟",
                    false
                ),
                field(
                    "product_families.waiting_minutes",
                    "integer",
                    "累计等待分钟",
                    false
                ),
                field(
                    "product_families.rework_minutes",
                    "integer",
                    "累计返工分钟",
                    false
                ),
                field(
                    "product_families.processing_minutes_per_order",
                    "number",
                    "每张工单平均加工分钟；没有工单时为 null",
                    true
                ),
                field(
                    "product_families.waiting_minutes_per_order",
                    "number",
                    "每张工单平均等待分钟；没有工单时为 null",
                    true
                ),
                field(
                    "product_families.handling_minutes",
                    "integer",
                    "累计搬运分钟；场景未登记搬运时为 null",
                    true
                ),
                field(
                    "product_families.handling_minutes_per_order",
                    "number",
                    "每张工单平均搬运分钟；没有工单或场景未登记搬运时为 null",
                    true
                ),
                field(
                    "product_families.cycle_p50_minutes",
                    "integer",
                    "完工周期中位数；没有完工时为 null",
                    true
                ),
                field(
                    "product_families.cycle_p90_minutes",
                    "integer",
                    "完工周期 P90；没有完工时为 null",
                    true
                ),
                field(
                    "handling_minutes",
                    "integer",
                    "窗口内工序间搬运分钟合计；场景未登记搬运时为 null",
                    true
                ),
                field("changeover_minutes", "integer", "窗口内换型停机分钟", true),
                field(
                    "changeover_internal_minutes",
                    "integer",
                    "必须停机才能做的换型分钟；有换型未登记时为 null",
                    true
                ),
                field(
                    "changeover_external_minutes",
                    "integer",
                    "目前停机做、但可以提前准备的换型分钟；有换型未登记时为 null",
                    true
                ),
                field("changeovers", "array", "换型时长及前后零件", false),
                field("changeovers.equipment_id", "string", "设备", false),
                field("changeovers.minutes", "integer", "换型停机分钟", false),
                field("gaps", "array", "缺少且未估算的证据", false)
            ]),
        );
        stream["produces"] = json!(LEAN_VALUE_STREAM_CONTRACT);
        analysis::attach(&mut stream);
        operations.push(stream);
    }
    if access.shift_attainment {
        let mut attainment = operation(
            site,
            SHIFT_ATTAINMENT,
            SHIFT_ATTAINMENT_LABEL,
            "shift_attainment",
            json!([
                text_param("line"),
                text_param("shift"),
                text_param("local_date"),
                {"name":"plan_as_of_minute","type":"integer","required":false},
                {"name":"limit","type":"integer","required":false,"min_value":1,"max_value":50},
                {"name":"offset","type":"integer","required":false,"min_value":0},
                {"name":"hourly_plan_assumption","type":"string","required":false,
                    "description":"仅接受 linear；线性分摊整班计划时必须标明该假设"}
            ]),
            json!([
                field("plan_quantity", "number", "冻结班次计划量", false),
                field("qualified_quantity", "number", "班次窗内已合格数量", false),
                field(
                    "pending_inspection_quantity",
                    "number",
                    "已完工待检数量",
                    false
                ),
                field(
                    "attainment_rate",
                    "number",
                    "合格量除以计划量；计划为零时为 null",
                    true
                ),
                field("gap_quantity", "number", "计划量减合格量", false),
                field(
                    "hourly_plan_basis",
                    "string",
                    "小时计划依据：仅整班计划或线性假设",
                    false
                ),
                field("buckets", "array", "按班次已排分钟切分的小时桶", false),
                field("orders", "array", "范围内工单明细分页", false),
                field("next_offset", "integer", "下一页偏移；末页为 null", true),
                field("delivery", "object", "未完成逾期与已完工迟交", false),
                field("capacity", "object", "可用分钟、需求标准分钟与负荷", false),
                field(
                    "otif",
                    "number",
                    "客户准时足量交付；缺签收证据时为 null",
                    true
                ),
                field("otif_status", "string", "OTIF 证据状态", false),
                field("gaps", "array", "当前回包缺少且未估算的证据", false)
            ]),
        );
        attainment["produces"] = json!(SHIFT_ATTAINMENT_CONTRACT);
        analysis::attach(&mut attainment);
        operations.push(attainment);
        // Callers cannot guess registered line and shift ids, so list them beside the read.
        let mut plans = operation(
            site,
            SHIFT_PLANS,
            SHIFT_PLANS_LABEL,
            "shift_attainment",
            json!([
                {"name":"limit","type":"integer","required":false,"min_value":1,"max_value":100},
                {"name":"offset","type":"integer","required":false,"min_value":0}
            ]),
            json!([
                field(
                    "items",
                    "array",
                    "已登记的产线班次；最近开始的在前，未开始的在后",
                    false
                ),
                field("items[].line", "string", "产线编号", false),
                field("items[].shift", "string", "班次编号", false),
                field(
                    "items[].local_date",
                    "string",
                    "班次在本站的开始日期",
                    false
                ),
                field("items[].product", "string", "计划产品编号", false),
                field("items[].plan_quantity", "number", "冻结班次计划量", false),
                field("items[].start_minute", "integer", "班次开始时刻", false),
                field("items[].end_minute", "integer", "班次结束的运行分钟", false),
                field(
                    "items[].status",
                    "string",
                    "ended 已结束、in_progress 进行中、upcoming 未开始",
                    false
                ),
                field("total", "integer", "已登记班次总数", false),
                field("next_offset", "integer", "下一页偏移；末页为 null", true)
            ]),
        );
        plans["produces"] = json!(SHIFT_PLANS_CONTRACT);
        operations.push(plans);
    }
    if access.equipment_losses {
        let mut losses = operation(
            site,
            EQUIPMENT_LOSSES,
            EQUIPMENT_LOSSES_LABEL,
            "equipment_losses",
            json!([
                {"name":"from_minute","type":"integer","required":false,"min_value":0},
                {"name":"to_minute","type":"integer","required":false,"min_value":1},
                {"name":"equipment_id","type":"string","required":false,"max_length":128},
                {"name":"micro_stop_threshold_minutes","type":"integer","required":false,"min_value":1},
                {"name":"threshold_version","type":"string","required":false,"max_length":64}
            ]),
            json!([
                field("items", "array", "各设备的效率因子、损失和故障恢复", false),
                field(
                    "measured",
                    "object",
                    "只汇总证据完整的设备：oee 与三因子、计入台数、总台数、计划时间占比和未计入原因；须连同覆盖台数展示，不代表全站；设备超过 100 台时为 null",
                    true
                ),
                field("weighting", "string", "混合产品按标准时间加权", false),
                field(
                    "predictive_maintenance",
                    "object",
                    "无传感器或寿命模型结论时不可用",
                    false
                )
            ]),
        );
        losses["produces"] = json!(EQUIPMENT_LOSSES_CONTRACT);
        analysis::attach(&mut losses);
        operations.push(losses);
    }
    if access.quality_yield {
        let mut yield_read = operation(
            site,
            QUALITY_YIELD,
            QUALITY_YIELD_LABEL,
            "quality_yield",
            json!([
                {"name":"from_minute","type":"integer","required":false,"min_value":0},
                {"name":"to_minute","type":"integer","required":false,"min_value":1},
                {"name":"operation","type":"string","required":false,"max_length":128},
                {"name":"equipment_id","type":"string","required":false,"max_length":128},
                {"name":"work_order","type":"string","required":false,"max_length":128}
            ]),
            json!([
                field("dpu", "number", "缺陷数除以受检件；无受检件时为 null", true),
                field("dpmo", "number", "百万机会缺陷数；缺机会时为 null", true),
                field(
                    "rty",
                    "number",
                    "同路线可比工序首过连乘；不可比时为 null",
                    true
                ),
                field("pareto", "array", "不合格尺寸及累计占比", false),
                field(
                    "phenomena",
                    "object",
                    "按登记字典统计的缺陷现象排行，附产品、设备和班次分层；未登记字典时为 null",
                    true
                ),
                field("funnel", "object", "首次检验、返工、报废和结案良率", false),
                field(
                    "layers",
                    "object",
                    "按工序、设备、批次、产品和班次分层",
                    false
                ),
                field(
                    "disposition_aging",
                    "object",
                    "窗口内未结处置的账龄；已完成返工不计入",
                    false
                ),
                field(
                    "sigma_level",
                    "number",
                    "缺机会定义时不转换西格玛等级",
                    true
                ),
                field("gaps", "array", "当前回包缺少且未估算的证据", false)
            ]),
        );
        yield_read["produces"] = json!(QUALITY_YIELD_CONTRACT);
        analysis::attach(&mut yield_read);
        operations.push(yield_read);
    }
    if access.inventory_operations {
        let mut inventory = operation(
            site,
            INVENTORY_OPERATIONS,
            INVENTORY_OPERATIONS_LABEL,
            "inventory_operations",
            json!([
                {"name":"from_minute","type":"integer","required":false,"min_value":0},
                {"name":"to_minute","type":"integer","required":false,"min_value":0},
                {"name":"item_id","type":"string","required":false,"max_length":128},
                {"name":"location","type":"string","required":false,"max_length":128}
            ]),
            json!([
                field(
                    "items",
                    "array",
                    "各物料库位的收发存、周转和波动分类",
                    false
                ),
                field(
                    "quantity_abc",
                    "object",
                    "同类同单位净消耗量 ABC；定档看计入前累计占比，展示计入后累计占比",
                    false
                ),
                field(
                    "amount_abc",
                    "object",
                    "按登记单价折算的同币种金额 ABC 与金额周转；未登记策略时为 null，任一物料缺单价时不分级",
                    true
                ),
                field(
                    "stock_policy",
                    "object",
                    "按登记的补货提前期和服务水平计算的安全库存、再订货点与可用天数；未登记时为 null，算不出时逐项给出原因",
                    true
                ),
                field(
                    "first_shortage",
                    "object",
                    "当前已提交水位上的首个缺料",
                    true
                ),
                field(
                    "demand_buckets",
                    "array",
                    "按交期逐桶净算的确认在途、未覆盖需求和预计可用量",
                    true
                ),
                field(
                    "first_warning",
                    "object",
                    "预计可用量首次为负的交期、物料和工单",
                    true
                ),
                field(
                    "unfilled_usage",
                    "array",
                    "因可用量不足被整笔拒绝的计划领用，按物料和库位汇总；不在消耗量内，有记录时需求、ABC 和安全库存偏低或失真",
                    false
                ),
                field("unfilled_usage.item_id", "string", "物料编号", false),
                field("unfilled_usage.location", "string", "库位编号", false),
                field("unfilled_usage.unit", "string", "计量单位", false),
                field("unfilled_usage.count", "integer", "被拒次数", false),
                field("unfilled_usage.quantity", "string", "被拒数量合计", false),
                field(
                    "unfilled_usage.last_minute",
                    "integer",
                    "最近一次被拒的分钟",
                    false
                ),
                field("gaps", "array", "缺少且未估算的证据", false)
            ]),
        );
        inventory["produces"] = json!(INVENTORY_OPERATIONS_CONTRACT);
        analysis::attach(&mut inventory);
        operations.push(inventory);
    }
    if access.quality_measurements {
        let mut measurements = operation(
            site,
            QUALITY_MEASUREMENTS,
            QUALITY_MEASUREMENTS_LABEL,
            "quality_measurements",
            json!([
                {"name":"from_minute","type":"integer","required":false,"min_value":0},
                {"name":"to_minute","type":"integer","required":false,"min_value":1},
                {"name":"characteristic","type":"string","required":false,"max_length":128},
                {"name":"operation","type":"string","required":false,"max_length":128},
                {"name":"equipment_id","type":"string","required":false,"max_length":128},
                {"name":"work_order","type":"string","required":false,"max_length":128},
                {"name":"unit","type":"string","required":false,"max_length":16},
                {"name":"limit","type":"integer","required":false,"min_value":1,"max_value":50},
                {"name":"offset","type":"integer","required":false,"min_value":0}
            ]),
            json!([
                field("series", "array", "按时间、样本和特性排序的连续测量", false),
                field("specs", "array", "按测量时点匹配的规格分段", false),
                field(
                    "merged",
                    "object",
                    "可追溯单位转换后的合并结果；缺单位时为 null",
                    true
                ),
                field(
                    "msa",
                    "object",
                    "平衡交叉量具研究的方法、方差分量和限制",
                    true
                ),
                field("next_offset", "integer", "下一页偏移；末页为 null", true),
                field("gaps", "array", "当前回包缺少且未估算的证据", false)
            ]),
        );
        measurements["produces"] = json!(QUALITY_MEASUREMENTS_CONTRACT);
        analysis::attach(&mut measurements);
        operations.push(measurements);
    }
    if access.process_series {
        let mut series = operation(
            site,
            PROCESS_SERIES,
            PROCESS_SERIES_LABEL,
            "process_series",
            json!([
                {"name":"from_minute","type":"integer","required":false,"min_value":0},
                {"name":"to_minute","type":"integer","required":false,"min_value":1},
                {"name":"point_id","type":"string","required":false,"max_length":128},
                {"name":"equipment_id","type":"string","required":false,"max_length":128},
                {"name":"work_order","type":"string","required":false,"max_length":128},
                {"name":"limit","type":"integer","required":false,"min_value":1,"max_value":50},
                {"name":"offset","type":"integer","required":false,"min_value":0}
            ]),
            json!([
                field("series", "array", "按时间排列的工艺采样，缺采不插值", false),
                field("peak", "number", "窗口内保留的短时峰值", true),
                field(
                    "missing_intervals",
                    "array",
                    "未用前后值补齐的缺采区间",
                    false
                ),
                field("alarms", "array", "去重后的报警区间，原始开闭另列", false),
                field(
                    "associations",
                    "array",
                    "报警与工单的匹配依据；重叠时工单为 null",
                    false
                ),
                field("spec_segments", "array", "按检验时点分段的规格版本", false),
                field(
                    "product_segments",
                    "array",
                    "按设备换型时点分段的产品；换型中产品为空",
                    false
                ),
                field(
                    "inspection_links",
                    "array",
                    "检验与加工时点原值、告警和产品的下钻依据",
                    false
                ),
                field("next_offset", "integer", "下一页偏移；末页为 null", true),
                field("gaps", "array", "当前回包缺少且未估算的证据", false)
            ]),
        );
        series["produces"] = json!(PROCESS_SERIES_CONTRACT);
        analysis::attach(&mut series);
        operations.push(series);
    }
    if access.lot_genealogy {
        let mut genealogy = operation(
            site,
            LOT_GENEALOGY,
            LOT_GENEALOGY_LABEL,
            "lot_genealogy",
            json!([
                {"name":"lot_id","type":"string","required":false,"max_length":128},
                {"name":"depth","type":"integer","required":false,"min_value":1},
                {"name":"limit","type":"integer","required":false,"min_value":2},
                {"name":"after_edge_id","type":"string","required":false,"max_length":128}
            ]),
            json!([
                field("lots", "array", "可见批次、供应商批和检验占用", false),
                field(
                    "edges",
                    "array",
                    "投入、退料、拆并、返工、产出和耗用关系",
                    false
                ),
                field("edge_count", "integer", "去重后的可见谱系边总数", false),
                field(
                    "next_after_edge_id",
                    "string",
                    "下一页游标；末页为 null",
                    true
                ),
                field(
                    "incoming",
                    "object",
                    "来料不合格件 PPM；检验未完成、抽样分母未知或非全检时为 null",
                    true
                ),
                field("gaps", "array", "缺少且未估算的证据", false)
            ]),
        );
        genealogy["produces"] = json!(LOT_GENEALOGY_CONTRACT);
        analysis::attach(&mut genealogy);
        operations.push(genealogy);
    }
    if access.quality_spc {
        let mut spc = operation(
            site,
            QUALITY_SPC,
            QUALITY_SPC_LABEL,
            "quality_spc",
            json!([
                {"name":"attribute_offset","type":"integer","required":false,"min_value":0},
                {"name":"from_minute","type":"integer","required":false,"min_value":0},
                {"name":"to_minute","type":"integer","required":false,"min_value":1},
                {"name":"baseline_from_minute","type":"integer","required":false,"min_value":0},
                {"name":"baseline_to_minute","type":"integer","required":false,"min_value":1},
                {"name":"before_from_minute","type":"integer","required":false,"min_value":0},
                {"name":"before_to_minute","type":"integer","required":false,"min_value":1},
                {"name":"after_from_minute","type":"integer","required":false,"min_value":0},
                {"name":"after_to_minute","type":"integer","required":false,"min_value":1},
                {"name":"characteristic","type":"string","required":false,"max_length":128},
                {"name":"operation","type":"string","required":false,"max_length":128},
                {"name":"equipment_id","type":"string","required":false,"max_length":128},
                {"name":"work_order","type":"string","required":false,"max_length":128},
                {"name":"unit","type":"string","required":false,"max_length":16}
            ]),
            json!([
                field(
                    "chart",
                    "object",
                    "按样本结构选择的控制图、中心线、控制限和触发点",
                    false
                ),
                field(
                    "capability",
                    "object",
                    "组内与总体能力指数及限制；不发布合格认证",
                    false
                ),
                field("specification", "object", "规格限；与控制限分列", false),
                field(
                    "control_limits",
                    "object",
                    "控制限；监控期不重估冻结基线",
                    false
                ),
                field("attributes", "object", "p、np、c、u 属性图", false),
                field(
                    "comparison",
                    "object",
                    "改善前后同口径对比；口径变更不宣称改善",
                    true
                ),
                field("gaps", "array", "当前回包缺少且未估算的证据", false)
            ]),
        );
        spc["produces"] = json!(QUALITY_SPC_CONTRACT);
        analysis::attach(&mut spc);
        operations.push(spc);
    }
    if access.energy_efficiency {
        let mut energy = operation(
            site,
            ENERGY_EFFICIENCY,
            ENERGY_EFFICIENCY_LABEL,
            "energy_efficiency",
            json!([
                {"name":"from_minute","type":"integer","required":false,"min_value":0},
                {"name":"to_minute","type":"integer","required":false,"min_value":1},
                {"name":"output_from_minute","type":"integer","required":false,"min_value":0},
                {"name":"output_to_minute","type":"integer","required":false,"min_value":1},
                {"name":"equipment_id","type":"string","required":false,"max_length":128}
            ]),
            json!([
                field("energy_kwh", "number", "窗口内父表合计电量，单位 kWh", true),
                field(
                    "estimated_kwh",
                    "number",
                    "缺表计时由功率采样估算的电量",
                    true
                ),
                field("peak_kw", "number", "窗口内有效样本的峰值负荷", true),
                field(
                    "unallocated_child_kwh",
                    "number",
                    "子表电量，不计入站点合计",
                    false
                ),
                field("good_pieces", "integer", "同一产出窗口的合格件数", true),
                field(
                    "kwh_per_good_piece",
                    "number",
                    "单位良品消耗；零产出或范围不一致时为 null",
                    true
                ),
                field("running_kwh", "number", "运行活动对应的窗口电量", true),
                field("idle_kwh", "number", "待机、等料、阻塞和换型电量", true),
                field("stopped_kwh", "number", "故障、维修和计划停机电量", true),
                field(
                    "unallocated_activity_kwh",
                    "number",
                    "缺少活动记录、未归入上述三类的电量",
                    true
                ),
                field("cost", "number", "分时成本；缺价表时为 null", true),
                field("meters", "array", "各表计窗口电量与复位标记", false),
                field("gaps", "array", "当前回包缺少且未估算的证据", false)
            ]),
        );
        energy["produces"] = json!(ENERGY_EFFICIENCY_CONTRACT);
        analysis::attach(&mut energy);
        operations.push(energy);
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
                    "本次读数所在截面的业务时刻",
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
                    "迟交证据。stops 为 null 表示工单停工史不可用",
                    false
                ),
                field(
                    "evidence.due.production.deadline_minute",
                    "integer",
                    "有效交期",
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
                    field("due_minute", "integer", "有效交期", true),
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
                    field("shift_windows", "array", "当地日期内的班次窗口", false),
                    field(
                        "planned_stop_windows",
                        "array",
                        "当地日期内的计划停机窗口",
                        true
                    )
                ]),
            ),
        ]);
    }
    if access.equipment {
        let mut equipment = operation(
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
        );
        equipment["produces"] = json!(EQUIPMENT_CONTRACT);
        operations.push(equipment);
    }
    capabilities["operations"] = json!(operations);
    revise_card(capabilities);
}

pub fn revise_card(capabilities: &mut Value) {
    capabilities
        .as_object_mut()
        .expect("capabilities object")
        .remove("card_revision");
    let revision: String = Sha256::digest(capabilities.to_string())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    capabilities["card_revision"] = json!(revision);
}

pub fn inventory_operations_card(site: &str) -> Value {
    let mut capabilities = json!({});
    extend_run_card(
        &mut capabilities,
        site,
        Access {
            analysis: false,
            equipment: false,
            shift_capacity: false,
            planning_events: false,
            lean_value_stream: false,
            shift_attainment: false,
            equipment_losses: false,
            quality_yield: false,
            inventory_operations: true,
            quality_measurements: false,
            process_series: false,
            lot_genealogy: false,
            quality_spc: false,
            energy_efficiency: false,
        },
        &[],
    );
    let mut operation = capabilities["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|operation| operation["id"] == INVENTORY_OPERATIONS)
        .cloned()
        .expect("inventory operations card");
    fields::extend_run_query(&mut operation);
    analysis::attach(&mut operation);
    operation
}

pub fn lot_genealogy_card(site: &str) -> Value {
    let mut capabilities = json!({});
    extend_run_card(
        &mut capabilities,
        site,
        Access {
            analysis: false,
            equipment: false,
            shift_capacity: false,
            planning_events: false,
            lean_value_stream: false,
            shift_attainment: false,
            equipment_losses: false,
            quality_yield: false,
            inventory_operations: false,
            quality_measurements: false,
            lot_genealogy: true,
            process_series: false,
            quality_spc: false,
            energy_efficiency: false,
        },
        &[],
    );
    let mut operation = capabilities["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|operation| operation["id"] == LOT_GENEALOGY)
        .cloned()
        .expect("lot genealogy card");
    fields::extend_run_query(&mut operation);
    analysis::attach(&mut operation);
    operation
}

pub fn equipment_losses_card(site: &str) -> Value {
    let mut capabilities = json!({});
    extend_run_card(
        &mut capabilities,
        site,
        Access {
            analysis: false,
            equipment: false,
            shift_capacity: false,
            planning_events: false,
            lean_value_stream: false,
            shift_attainment: false,
            equipment_losses: true,
            quality_yield: false,
            inventory_operations: false,
            quality_measurements: false,
            process_series: false,
            lot_genealogy: false,
            quality_spc: false,
            energy_efficiency: false,
        },
        &[],
    );
    let mut operation = capabilities["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|operation| operation["id"] == EQUIPMENT_LOSSES)
        .cloned()
        .expect("equipment losses card");
    fields::extend_run_query(&mut operation);
    analysis::attach(&mut operation);
    operation
}

pub fn lean_value_stream_card(site: &str) -> Value {
    let mut capabilities = json!({});
    extend_run_card(
        &mut capabilities,
        site,
        Access {
            analysis: false,
            equipment: false,
            shift_capacity: false,
            planning_events: false,
            lean_value_stream: true,
            shift_attainment: false,
            equipment_losses: false,
            quality_yield: false,
            inventory_operations: false,
            quality_measurements: false,
            process_series: false,
            lot_genealogy: false,
            quality_spc: false,
            energy_efficiency: false,
        },
        &[],
    );
    let mut operation = capabilities["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|operation| operation["id"] == LEAN_VALUE_STREAM)
        .cloned()
        .expect("lean value stream card");
    fields::extend_run_query(&mut operation);
    analysis::attach(&mut operation);
    operation
}

pub fn shift_attainment_card(site: &str) -> Value {
    let mut capabilities = json!({});
    extend_run_card(
        &mut capabilities,
        site,
        Access {
            analysis: false,
            equipment: false,
            shift_capacity: false,
            planning_events: false,
            shift_attainment: true,
            lean_value_stream: false,
            equipment_losses: false,
            quality_yield: false,
            inventory_operations: false,
            quality_measurements: false,
            process_series: false,
            lot_genealogy: false,
            quality_spc: false,
            energy_efficiency: false,
        },
        &[],
    );
    let mut operation = capabilities["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|operation| operation["id"] == SHIFT_ATTAINMENT)
        .cloned()
        .expect("shift attainment card");
    fields::extend_run_query(&mut operation);
    analysis::attach(&mut operation);
    operation
}

pub fn quality_yield_card(site: &str) -> Value {
    let mut capabilities = json!({});
    extend_run_card(
        &mut capabilities,
        site,
        Access {
            analysis: false,
            equipment: false,
            shift_capacity: false,
            planning_events: false,
            lean_value_stream: false,
            shift_attainment: false,
            equipment_losses: false,
            quality_yield: true,
            inventory_operations: false,
            quality_measurements: false,
            process_series: false,
            lot_genealogy: false,
            quality_spc: false,
            energy_efficiency: false,
        },
        &[],
    );
    let mut operation = capabilities["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|operation| operation["id"] == QUALITY_YIELD)
        .cloned()
        .expect("quality yield card");
    fields::extend_run_query(&mut operation);
    analysis::attach(&mut operation);
    operation
}

pub fn quality_measurements_card(site: &str) -> Value {
    let mut capabilities = json!({});
    extend_run_card(
        &mut capabilities,
        site,
        Access {
            analysis: false,
            equipment: false,
            shift_capacity: false,
            planning_events: false,
            lean_value_stream: false,
            shift_attainment: false,
            equipment_losses: false,
            quality_yield: false,
            inventory_operations: false,
            quality_measurements: true,
            process_series: false,
            lot_genealogy: false,
            quality_spc: false,
            energy_efficiency: false,
        },
        &[],
    );
    let mut operation = capabilities["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|operation| operation["id"] == QUALITY_MEASUREMENTS)
        .cloned()
        .expect("quality measurements card");
    fields::extend_run_query(&mut operation);
    analysis::attach(&mut operation);
    operation
}

pub fn quality_spc_card(site: &str) -> Value {
    let mut capabilities = json!({});
    extend_run_card(
        &mut capabilities,
        site,
        Access {
            analysis: false,
            equipment: false,
            shift_capacity: false,
            planning_events: false,
            lean_value_stream: false,
            shift_attainment: false,
            equipment_losses: false,
            quality_yield: false,
            inventory_operations: false,
            quality_measurements: false,
            quality_spc: true,
            energy_efficiency: false,
            process_series: false,
            lot_genealogy: false,
        },
        &[],
    );
    let mut operation = capabilities["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|operation| operation["id"] == QUALITY_SPC)
        .cloned()
        .expect("quality spc card");
    fields::extend_run_query(&mut operation);
    analysis::attach(&mut operation);
    operation
}

/// 有多个采样点时读取必须指明点位。卡片据此标为必填并列出可选值，避免客户端省略后被拒。
/// 只有一个采样点时读取会自动选中，卡片保持不变。
pub fn require_process_point(capabilities: &mut Value, points: &[String]) {
    if points.len() < 2 {
        return;
    }
    let Some(operation) = capabilities["operations"]
        .as_array_mut()
        .and_then(|items| items.iter_mut().find(|item| item["id"] == PROCESS_SERIES))
    else {
        return;
    };
    let Some(parameter) = operation["parameters"]
        .as_array_mut()
        .and_then(|items| items.iter_mut().find(|item| item["name"] == "point_id"))
    else {
        return;
    };
    parameter["required"] = json!(true);
    parameter["enum"] = json!(points);
    // 分析说明里也列有必填参数，按新参数重算，两处保持一致
    analysis::attach(operation);
}

pub fn process_series_card(site: &str) -> Value {
    let mut capabilities = json!({});
    extend_run_card(
        &mut capabilities,
        site,
        Access {
            analysis: false,
            equipment: false,
            shift_capacity: false,
            planning_events: false,
            lean_value_stream: false,
            shift_attainment: false,
            equipment_losses: false,
            quality_yield: false,
            inventory_operations: false,
            quality_measurements: false,
            process_series: true,
            lot_genealogy: false,
            quality_spc: false,
            energy_efficiency: false,
        },
        &[],
    );
    let mut operation = capabilities["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|operation| operation["id"] == PROCESS_SERIES)
        .cloned()
        .expect("process series card");
    fields::extend_run_query(&mut operation);
    analysis::attach(&mut operation);
    operation
}

pub fn energy_efficiency_card(site: &str) -> Value {
    let mut capabilities = json!({});
    extend_run_card(
        &mut capabilities,
        site,
        Access {
            analysis: false,
            equipment: false,
            shift_capacity: false,
            planning_events: false,
            lean_value_stream: false,
            shift_attainment: false,
            equipment_losses: false,
            quality_yield: false,
            inventory_operations: false,
            quality_measurements: false,
            process_series: false,
            lot_genealogy: false,
            quality_spc: false,
            energy_efficiency: true,
        },
        &[],
    );
    let mut operation = capabilities["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|operation| operation["id"] == ENERGY_EFFICIENCY)
        .cloned()
        .expect("energy efficiency card");
    fields::extend_run_query(&mut operation);
    analysis::attach(&mut operation);
    operation
}

/// Append unavailable operations from the same manifest the run uses for discovery.
pub fn complete_run_card(capabilities: &mut Value, site: &str) {
    let mut manifest = json!({});
    extend_run_card(
        &mut manifest,
        site,
        Access {
            analysis: true,
            equipment: true,
            shift_capacity: true,
            planning_events: false,
            lean_value_stream: false,
            shift_attainment: false,
            equipment_losses: false,
            quality_yield: false,
            inventory_operations: false,
            quality_measurements: false,
            process_series: false,
            lot_genealogy: false,
            quality_spc: false,
            energy_efficiency: false,
        },
        &[],
    );
    let operations = capabilities["operations"]
        .as_array_mut()
        .expect("operations array");
    let templates = manifest["operations"].as_array().expect("manifest array");
    for entry in templates.iter().cloned().chain(
        DESKTOP_OPERATIONS
            .iter()
            .map(|entry| entry.card(site, json!([]))),
    ) {
        if operations
            .iter()
            .all(|current| current["id"] != entry["id"])
        {
            let mut unavailable = entry;
            unavailable["status"] = json!("not_connected");
            unavailable["reason"] = json!("source_lacks_capability");
            operations.push(unavailable);
        }
    }
    for operation in operations.iter_mut() {
        if matches!(operation["id"].as_str(), Some(FIND | DELAY)) {
            if let Some(parameters) = operation["parameters"].as_array_mut() {
                for parameter in parameters.iter_mut().filter(|p| p["name"] == "reference") {
                    parameter["max_length"] = json!(256);
                }
            }
        }
        if operation["kind"] == "query"
            && !DESKTOP_OPERATIONS
                .iter()
                .any(|entry| operation["id"] == entry.id)
        {
            fields::extend_run_query(operation);
        }
        analysis::attach(operation);
    }
    operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    revise_card(capabilities);
}

#[derive(Clone)]
pub struct ReferenceScope(String);

impl ReferenceScope {
    pub fn run(database: &std::path::Path, run: &str) -> std::io::Result<Self> {
        let database = database.canonicalize()?;
        let source = [
            database.as_os_str().as_encoded_bytes(),
            &[0],
            run.as_bytes(),
        ]
        .concat();
        let digest: String = Sha256::digest(source)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok(Self(format!("run.{digest}.")))
    }

    pub fn issue(&self, reference: &str) -> String {
        format!("{}{reference}", self.0)
    }

    pub fn resolve<'a>(&self, reference: &'a str) -> Option<&'a str> {
        reference.strip_prefix(&self.0)
    }

    /// 事件游标的作用域材料：同库同运行的绑定稳定，不同运行可区分（#412）。
    pub fn cursor_scope_material(&self) -> &str {
        &self.0
    }
}

/// Wall-clock collection time, separate from a run or source business cutoff.
pub fn captured_at() -> String {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    chrono::DateTime::from_timestamp(elapsed.as_secs() as i64, elapsed.subsec_nanos())
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// Context for sources that do not expose a local DES commit watermark.
pub fn source_time_context(kind: &str, captured: &Value, observed: &Value, legacy: &str) -> Value {
    json!({
        "version":1, "kind":kind, "legacy_as_of":legacy,
        "captured_at":captured, "source_observed_at":observed,
        "coverage":{"kind":"operation_scope"},
    })
}
