pub(crate) mod flow_evidence;

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::catalog::{Action, Spec, object, text};

pub(crate) const MATERIAL_INPUT_OPERATION: &str = "machining";
const ROUTE: [&str; 3] = [MATERIAL_INPUT_OPERATION, "assembly", "inspection"];
const LOT: &str = "LOT-1";
pub(crate) const QUANTITY: usize = 10;

pub const TOOLS: &[(Action, &str, &str, &str)] = &[
    (
        Action::MesStatus,
        "mes_status",
        "查询制造状态与阻塞原因",
        "production",
    ),
    (
        Action::GetReleaseReadiness,
        "get_release_readiness",
        "预检工单下达条件与阻塞原因",
        "production",
    ),
    (
        Action::ReleaseWorkOrder,
        "release_work_order",
        "下达工单并固化执行定义",
        "production",
    ),
    (
        Action::HoldWorkOrder,
        "hold_work_order",
        "暂停工单执行并记录原因",
        "production",
    ),
    (
        Action::ResumeWorkOrder,
        "resume_work_order",
        "复查阻塞并恢复工单执行",
        "production",
    ),
    (
        Action::CancelWorkOrder,
        "cancel_work_order",
        "取消尚无执行投入的工单",
        "production",
    ),
    (
        Action::CompleteWorkOrder,
        "complete_work_order",
        "确认工单实绩和质量处置已完成",
        "production",
    ),
    (
        Action::CloseWorkOrder,
        "close_work_order",
        "结清并关闭已确认完工的工单",
        "production",
    ),
    (
        Action::ReleaseOrder,
        "release_order",
        "下达工单并冻结工艺版本",
        "production",
    ),
    (
        Action::ReviseRoute,
        "revise_route",
        "更新待下达工单的主数据版本",
        "production",
    ),
    (
        Action::SetEquipment,
        "set_equipment",
        "设置模拟设备状态",
        "production",
    ),
    (
        Action::SetDispatchPriority,
        "set_dispatch_priority",
        "更新工单派工优先级",
        "production",
    ),
    (
        Action::SetOperationTool,
        "set_operation_tool",
        "登记已派工或暂停机加工工序的合格刀具",
        "production",
    ),
    (
        Action::ReassignOperation,
        "reassign_operation",
        "将符合改派条件的工序转到可用工作中心",
        "production",
    ),
    (
        Action::DispatchOperation,
        "dispatch_operation",
        "派工",
        "production",
    ),
    (
        Action::IssueMaterial,
        "issue_material",
        "指定领料批次",
        "inventory",
    ),
    (
        Action::PauseOperation,
        "pause_operation",
        "暂停正在执行的工序",
        "production",
    ),
    (
        Action::ResumeOperation,
        "resume_operation",
        "复查执行条件并恢复工序",
        "production",
    ),
    (
        Action::StartOperation,
        "start_operation",
        "开工",
        "production",
    ),
    (
        Action::PostOperationReport,
        "post_operation_report",
        "分笔登记当前工序生产实绩",
        "production",
    ),
    (
        Action::ListOperationReports,
        "list_operation_reports",
        "查询工序实绩与冲销情况",
        "production",
    ),
    (
        Action::ReverseOperationReport,
        "reverse_operation_report",
        "冲销无下游依赖的工序实绩",
        "production",
    ),
    (
        Action::CompleteOperation,
        "complete_operation",
        "确认实绩达标并完成工序",
        "production",
    ),
    (
        Action::ReportOperation,
        "report_operation",
        "报工并记录用料与实绩",
        "production",
    ),
    (
        Action::InspectUnits,
        "inspect_units",
        "终检并隔离不合格产品",
        "quality",
    ),
    (
        Action::Disposition,
        "disposition",
        "复检放行或报废",
        "quality",
    ),
    (Action::CloseOrder, "close_order", "关单", "production"),
    (
        Action::Trace,
        "trace",
        "按原料批次或成品序列号双向追溯",
        "inventory",
    ),
    (
        Action::ReverseReport,
        "reverse_report",
        "冲销报工并恢复库存",
        "production",
    ),
];

pub fn spec(action: Action) -> Spec {
    let &(_, name, description, domain) = TOOLS.iter().find(|entry| entry.0 == action).unwrap();
    let required: &[&str] = match action {
        Action::MesStatus | Action::GetReleaseReadiness => &["work_order"],
        Action::Trace => &["subject"],
        Action::ReviseRoute => &["route_version", "idempotency_key"],
        Action::SetEquipment => &["equipment_state", "idempotency_key"],
        Action::SetDispatchPriority => &[
            "work_order",
            "priority",
            "expected_cursor",
            "idempotency_key",
        ],
        Action::CancelWorkOrder => &["work_order", "idempotency_key", "expected_cursor", "reason"],
        Action::CompleteWorkOrder | Action::CloseWorkOrder => {
            &["work_order", "idempotency_key", "expected_cursor"]
        }
        Action::ReleaseWorkOrder | Action::ResumeWorkOrder => {
            &["work_order", "idempotency_key", "expected_cursor"]
        }
        Action::HoldWorkOrder => &["work_order", "idempotency_key", "expected_cursor", "reason"],
        Action::ReleaseOrder | Action::CloseOrder => &["work_order", "idempotency_key"],
        Action::IssueMaterial => &["work_order", "batch", "idempotency_key"],
        Action::PauseOperation => &[
            "work_order",
            "operation",
            "reason",
            "expected_cursor",
            "idempotency_key",
        ],
        Action::ResumeOperation => &[
            "work_order",
            "operation",
            "expected_cursor",
            "idempotency_key",
        ],
        Action::SetOperationTool => &[
            "work_order",
            "operation",
            "tool_id",
            "reason",
            "expected_cursor",
            "idempotency_key",
        ],
        Action::ReassignOperation => &[
            "work_order",
            "operation",
            "work_center",
            "expected_cursor",
            "idempotency_key",
        ],
        Action::DispatchOperation | Action::StartOperation | Action::ReportOperation => {
            &["work_order", "operation", "idempotency_key"]
        }
        Action::InspectUnits => &["work_order", "result", "idempotency_key"],
        Action::Disposition => &["work_order", "result", "reason", "idempotency_key"],
        Action::ListOperationReports => &["work_order", "operation"],
        Action::PostOperationReport => &[
            "work_order",
            "operation",
            "quantity",
            "idempotency_key",
            "expected_cursor",
        ],
        Action::ReverseOperationReport => &[
            "work_order",
            "report_id",
            "reason",
            "idempotency_key",
            "expected_cursor",
        ],
        Action::CompleteOperation => &[
            "work_order",
            "operation",
            "idempotency_key",
            "expected_cursor",
        ],
        Action::ReverseReport => &["work_order", "report_id", "reason", "idempotency_key"],
        _ => unreachable!(),
    };
    let mut fields: Map<String, Value> = required
        .iter()
        .map(|field| (field.to_string(), text()))
        .collect();
    for (field, values) in [
        ("operation", &ROUTE[..]),
        (
            "result",
            if action == Action::InspectUnits {
                &["pass", "fail"][..]
            } else {
                &["pass", "scrap"][..]
            },
        ),
    ] {
        if let Some(rule) = fields.get_mut(field) {
            rule["enum"] = json!(values);
        }
    }
    let read = matches!(
        action,
        Action::MesStatus
            | Action::Trace
            | Action::GetReleaseReadiness
            | Action::ListOperationReports
    );
    if let Some(equipment) = fields.get_mut("equipment_state") {
        equipment["enum"] = json!(["available", "down"]);
    }
    if matches!(
        action,
        Action::PostOperationReport | Action::ListOperationReports | Action::CompleteOperation
    ) {
        fields.insert("operation".into(), text());
    }
    if action == Action::SetDispatchPriority {
        fields.insert(
            "priority".into(),
            json!({"type":"integer","minimum":0,"maximum":9}),
        );
    }
    if matches!(
        action,
        Action::DispatchOperation | Action::ReassignOperation
    ) {
        fields.insert("operation".into(), text());
        fields.insert("work_center".into(), text());
    }
    if action == Action::ReviseRoute {
        fields.insert(
            "work_centers".into(),
            json!({"type":"array","minItems":3,"maxItems":3,"items":text()}),
        );
    }
    if matches!(
        action,
        Action::StartOperation | Action::PauseOperation | Action::ResumeOperation
    ) {
        fields.insert("operation".into(), text());
    }
    if matches!(
        action,
        Action::ReportOperation | Action::PostOperationReport
    ) {
        fields.insert(
            "quantity".into(),
            json!({"type":"integer","minimum":1,"maximum":QUANTITY}),
        );
    }
    if action == Action::PostOperationReport {
        fields.insert(
            "material_inputs".into(),
            json!({
                "type":"object","minProperties":1,"maxProperties":50,
                "description":"按发料预留编号填写实际投入数量，使用批次的计量单位",
                "additionalProperties":crate::inventory::quantity_schema()
            }),
        );
    }
    if !read {
        fields.insert(
            "expected_cursor".into(),
            json!({"type":"integer","minimum":0,"maximum":i64::MAX}),
        );
    }
    if action == Action::SetOperationTool {
        fields["operation"]["enum"] = json!([MATERIAL_INPUT_OPERATION]);
        fields.insert("tool_id".into(), crate::inventory::id_schema());
        return Spec {
            name,
            description,
            domain,
            effect: "write",
            input: object(required, Value::Object(fields)),
            output: json!({"oneOf":[object(&["ok","work_order","operation","tool_setup","cursor"],
                json!({"ok":{"const":true},"work_order":text(),"operation":text(),
                    "tool_setup":tool_setup_schema(),"cursor":{"type":"integer","minimum":1}})),
                object(&["ok","code"],json!({"ok":{"const":false},"code":text(),"cursor":{"type":"integer"}}))
            ]}),
            preconditions: &["run_open", "work_order_dispatched_or_paused"],
            side_effect: "record_operation_tool_setup",
            errors: &[
                "INVALID_ARGUMENT",
                "WORK_ORDER_NOT_FOUND",
                "WORK_ORDER_HELD",
                "QUALITY_HOLD",
                "QUALITY_SCRAPPED",
                "OPERATION_OUT_OF_SEQUENCE",
                "INVALID_STATE",
                "TOOL_NOT_QUALIFIED",
                "EQUIPMENT_UNAVAILABLE",
                "VERSION_CONFLICT",
                "IDEMPOTENCY_CONFLICT",
            ],
            visibility: "run",
        };
    }
    if matches!(
        action,
        Action::CancelWorkOrder | Action::CompleteWorkOrder | Action::CloseWorkOrder
    ) {
        return Spec {
            name,
            description,
            domain,
            effect: "write",
            input: object(required, Value::Object(fields)),
            output: json!({"type":"object","required":["ok"],"properties":{
                "ok":{"type":"boolean"},"work_order":text(),"status":text(),"cancel_reason":text(),
                "cursor":{"type":"integer","minimum":0},"code":text()
            }}),
            preconditions: &["run_open", "work_order_lifecycle_conditions_met"],
            side_effect: "update_work_order_lifecycle",
            errors: &[
                "INVALID_ARGUMENT",
                "WORK_ORDER_NOT_FOUND",
                "INVALID_STATE",
                "WORK_ORDER_HELD",
                "ORDER_HAS_EXECUTION",
                "QUALITY_HOLD",
                "COMPLETION_REQUIRED",
                "DELIVERY_REQUIRED",
                "OUTPUT_RECEIPT_REQUIRED",
                "VERSION_CONFLICT",
                "IDEMPOTENCY_CONFLICT",
            ],
            visibility: "run",
        };
    }
    if matches!(action, Action::HoldWorkOrder | Action::ResumeWorkOrder) {
        return Spec {
            name,
            description,
            domain,
            effect: "write",
            input: object(required, Value::Object(fields)),
            output: json!({"type":"object","required":["ok"],"properties":{
                "ok":{"type":"boolean"},"work_order":text(),"status":text(),"hold_reason":text(),
                "cursor":{"type":"integer","minimum":0},"code":text()
            }}),
            preconditions: &["run_open", "work_order_released"],
            side_effect: "update_work_order_execution_hold",
            errors: &[
                "INVALID_ARGUMENT",
                "WORK_ORDER_NOT_FOUND",
                "INVALID_STATE",
                "WORK_ORDER_HELD",
                "QUALITY_HOLD",
                "EQUIPMENT_UNAVAILABLE",
                "MATERIAL_SHORTAGE",
                "VERSION_CONFLICT",
                "IDEMPOTENCY_CONFLICT",
            ],
            visibility: "run",
        };
    }
    if action == Action::ReleaseWorkOrder {
        return Spec {
            name,
            description,
            domain,
            effect: "write",
            input: object(required, Value::Object(fields)),
            output: json!({"type":"object","required":["ok"],"properties":{
                "ok":{"type":"boolean"},"work_order":text(),"status":{"const":"released"},
                "cursor":{"type":"integer","minimum":0},"snapshot":{"type":"object"},"code":text()
            }}),
            preconditions: &["run_open", "work_order_planned", "release_conditions_met"],
            side_effect: "release_order_and_freeze_execution_definition",
            errors: &[
                "INVALID_ARGUMENT",
                "WORK_ORDER_NOT_FOUND",
                "INVALID_STATE",
                "MATERIAL_SHORTAGE",
                "MATERIAL_HELD",
                "CELL_NOT_CAPABLE",
                "VERSION_CONFLICT",
                "IDEMPOTENCY_CONFLICT",
            ],
            visibility: "run",
        };
    }
    if action == Action::GetReleaseReadiness {
        return Spec {
            name,
            description,
            domain,
            effect: "read",
            input: object(required, Value::Object(fields)),
            output: json!({"oneOf":[
                object(&["ok","work_order","ready","blocking","cursor"], json!({
                    "ok":{"const":true},"work_order":text(),"ready":{"type":"boolean"},
                    "blocking":{"enum":[null,"INVALID_STATE","MATERIAL_SHORTAGE","MATERIAL_HELD","CELL_NOT_CAPABLE"]},
                    "cursor":{"type":"integer","minimum":0},"route_version":text(),
                    "eligible_cells":{"type":"array","items":text()},
                    "missing":{"type":"object","additionalProperties":{"type":"integer","minimum":1}}
                })),
                object(&["ok","code"],json!({"ok":{"const":false},"code":text(),"field":text()}))
            ]}),
            preconditions: &["run_open", "tool_enabled_in_scenario"],
            side_effect: "none",
            errors: &["INVALID_ARGUMENT", "WORK_ORDER_NOT_FOUND"],
            visibility: "run",
        };
    }
    if matches!(
        action,
        Action::PostOperationReport
            | Action::ListOperationReports
            | Action::ReverseOperationReport
            | Action::CompleteOperation
    ) {
        let report = object(
            &["id", "order", "step", "quantity", "batch", "reversed"],
            json!({
                "id":text(),"order":text(),"step":{"type":"integer","minimum":0},
                "quantity":{"type":"integer","minimum":1},"batch":{"type":["string","null"]},
                "reversed":{"type":"boolean"},"serial_numbers":{"type":"array","items":text()},
            "components":{"type":"object","additionalProperties":{"type":"integer","minimum":1}},
                "wip_move":crate::wip::movement_schema(),
                "wip_movement_reversals":{"type":"array","items":crate::wip::reversal_schema()},
                "wip_inputs":crate::wip::inputs_schema(),
                "consolidated_into":crate::inventory::id_schema(),
                "tool_setup":tool_setup_schema(),
                "wip_partitions":{"type":"array","items":crate::wip::partition_schema()},
                "material_inputs":{"type":"array","items":object(
                    &["reservation_id","lot_id","quantity","unit"],
                    json!({"reservation_id":text(),"lot_id":text(),"quantity":crate::inventory::quantity_schema(),"unit":text(),
                        "substitute":object(&["required_item_id","qualification_id"],json!({"required_item_id":text(),"qualification_id":text()}))})
                )}
            }),
        );
        let success = match action {
            Action::ListOperationReports => object(
                &["ok", "work_order", "operation", "reports"],
                json!({
                    "ok":{"const":true},"work_order":text(),"operation":text(),
                    "reports":{"type":"array","items":report}
                }),
            ),
            Action::PostOperationReport => object(
                &[
                    "ok",
                    "report",
                    "serial_numbers",
                    "reported_quantity",
                    "remaining",
                    "cursor",
                ],
                json!({
                    "ok":{"const":true},"report":report,"serial_numbers":{"type":"array","items":text()},
                    "reported_quantity":{"type":"integer","minimum":0},"remaining":{"type":"integer","minimum":0},
                    "cursor":{"type":"integer","minimum":0}
                }),
            ),
            Action::CompleteOperation => object(
                &["ok", "work_order", "operation", "status", "cursor"],
                json!({
                    "ok":{"const":true},"work_order":text(),"operation":text(),"status":{"const":"completed"},
                    "cursor":{"type":"integer","minimum":0}
                }),
            ),
            _ => object(
                &["ok", "work_order", "report_id", "reversed", "cursor"],
                json!({
                    "ok":{"const":true},"work_order":text(),"report_id":text(),"reversed":{"const":true},
                    "cursor":{"type":"integer","minimum":0}
                }),
            ),
        };
        return Spec {
            name,
            description,
            domain,
            effect: if read { "read" } else { "write" },
            input: object(required, Value::Object(fields)),
            output: json!({"oneOf":[success,{"type":"object","required":["ok","code"],"properties":{"ok":{"const":false},"code":text()}}]}),
            preconditions: &["run_open", "tool_enabled_in_scenario"],
            side_effect: if read {
                "none"
            } else {
                "update_operation_actuals_or_completion"
            },
            errors: &[
                "INVALID_ARGUMENT",
                "WORK_ORDER_NOT_FOUND",
                "INVALID_STATE",
                "WORK_ORDER_HELD",
                "OPERATION_OUT_OF_SEQUENCE",
                "MATERIAL_SHORTAGE",
                "MATERIAL_HELD",
                "MACHINING_INSPECTION_REQUIRED",
                "FIRST_ARTICLE_QUANTITY_REQUIRED",
                "TOOL_SETUP_REQUIRED",
                "REPORT_EXCEEDS_REMAINING",
                "WIP_INPUTS_REQUIRED",
                "WIP_NOT_AT_OPERATION",
                "WIP_ALREADY_CONSUMED",
                "WIP_QUANTITY_MISMATCH",
                "MATERIAL_INPUTS_REQUIRED",
                "MATERIAL_INPUTS_INCOMPLETE",
                "MATERIAL_ISSUE_NOT_FOUND",
                "MATERIAL_ISSUE_QUANTITY_EXCEEDED",
                "QUALITY_HOLD",
                "QUALITY_SCRAPPED",
                "REPORT_NOT_FOUND",
                "REPORT_HAS_DEPENDENCIES",
                "RESOURCE_BUSY",
                "OPERATION_QUANTITY_INCOMPLETE",
                "VERSION_CONFLICT",
                "IDEMPOTENCY_CONFLICT",
            ],
            visibility: "run",
        };
    }
    Spec {
        name,
        description,
        domain,
        effect: if read { "read" } else { "write" },
        input: object(required, Value::Object(fields)),
        output: json!({"type":"object","required":["ok"],"properties":{"ok":{"type":"boolean"},"code":{"type":"string"}}}),
        preconditions: &["run_open", "tool_enabled_in_scenario"],
        side_effect: if read {
            "none"
        } else {
            "update_manufacturing_state"
        },
        errors: &[
            "MATERIAL_SHORTAGE",
            "MATERIAL_HELD",
            "OPERATION_OUT_OF_SEQUENCE",
            "WORK_CENTER_MISMATCH",
            "COATING_REQUIRED",
            "RESOURCE_BUSY",
            "CELL_NOT_CAPABLE",
            "OPERATION_NOT_DISPATCHABLE",
            "OPERATION_NOT_FOUND",
            "EQUIPMENT_UNAVAILABLE",
            "VERSION_CONFLICT",
            "ROUTE_VERSION_EXISTS",
            "INVALID_STATE",
            "QUALITY_HOLD",
            "IDEMPOTENCY_CONFLICT",
            "TOOL_SETUP_REQUIRED",
            "REPORT_EXCEEDS_REMAINING",
            "REPORT_HAS_DEPENDENCIES",
        ],
        visibility: "run",
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    #[serde(skip)]
    pub(crate) devices_by_center: BTreeMap<String, BTreeSet<String>>,
    #[serde(skip)]
    pub(crate) equipment_asset: Option<String>,
    #[serde(skip)]
    pub(crate) unavailable_devices: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) flow_evidence: Option<flow_evidence::Config>,
    pub initial_stock: usize,
    /// Quantity posted by every raw receipt event. Without it only the first
    /// receipt is posted, which keeps registered scenarios unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_receipt_quantity: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arrival_lot_sizes: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_mix: Option<crate::product_mix::ProductMix>,
    /// Minutes to carry a finished lot to the work center of the next operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handling: Option<Handling>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_start_arrivals: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machining_duration_minutes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assembly_duration_minutes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automatic_inspection: Option<AutomaticInspection>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub equipment_events: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equipment_center: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strict_dispatch: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub issued_report_inputs: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wip_movements: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub finished_output_receipt: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub alternate_centers: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub qualified_tools: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub machining_inspections: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub first_article_facts: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub operation_genealogy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_centers: Option<[String; 3]>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Handling {
    pub to_assembly_minutes: u64,
    pub to_inspection_minutes: u64,
}

impl Setup {
    /// Arrival references retain the committed event cursor across snapshot and replay.
    pub(crate) fn order_quantity(&self, id: &str) -> usize {
        if self.arrival_lot_sizes.is_empty() {
            return QUANTITY;
        }
        arrival_sequence(id).map_or(QUANTITY, |cursor| {
            self.arrival_lot_sizes
                [(cursor.saturating_sub(1) % self.arrival_lot_sizes.len() as u64) as usize]
        })
    }

    fn product(&self, id: &str) -> Option<(&str, &crate::product_mix::Product)> {
        self.product_mix.as_ref()?.of(id)
    }

    pub(crate) fn equipment_asset(&self) -> &str {
        self.equipment_asset
            .as_deref()
            .unwrap_or(mom_model_cnc::LEGACY_ASSET)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AutomaticInspection {
    pub duration_minutes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reject_every: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) quality_facts: Option<crate::quality_facts::Config>,
    pub item_id: String,
    pub revision: i64,
    pub location: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Order {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sampled_completion: Option<i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    assigned_centers: BTreeMap<usize, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    assigned_devices: BTreeMap<usize, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_setup: Option<ToolSetup>,
    #[serde(default, skip_serializing_if = "priority_is_default")]
    priority: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cancel_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completion_confirmed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hold_reason: Option<String>,
    route_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work_centers: Option<[String; 3]>,
    step: usize,
    /// Minute the lot reaches the work center of its current operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    arrives_at: Option<u64>,
    phase: Phase,
    batch: Option<String>,
    units: Vec<String>,
    inspection: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct ToolSetup {
    pub(crate) work_center: String,
    tool_id: String,
    reason: String,
    cursor: i64,
}

impl Order {
    /// A lot dispatched by hand before it arrives counts as delivered.
    fn in_transit(&self, minute: u64) -> bool {
        self.phase == Phase::Ready && self.arrives_at.is_some_and(|arrival| minute < arrival)
    }
}

fn tool_setup_schema() -> Value {
    object(
        &["work_center", "tool_id", "reason", "cursor"],
        json!({
            "work_center":crate::inventory::id_schema(),"tool_id":crate::inventory::id_schema(),
            "reason":text(),"cursor":{"type":"integer","minimum":1}
        }),
    )
}

fn priority_is_default(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    #[default]
    Planned,
    Ready,
    Dispatched,
    Running,
    Paused,
    Complete,
    Closed,
    Cancelled,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Report {
    pub(crate) id: String,
    pub(crate) order: String,
    pub(crate) step: usize,
    pub(crate) batch: Option<String>,
    pub(crate) quantity: usize,
    pub(crate) reversed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) serial_numbers: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) components: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) material_inputs: Vec<MaterialInput>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) material_input_serials: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) rework: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) wip_move: Option<crate::wip::Movement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) wip_movement_reversals: Vec<crate::wip::MovementReversal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) wip_partitions: Vec<crate::wip::Partition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) wip_inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) wip_sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) consolidated_into: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) coating: Option<crate::wip::Coating>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tool_setup: Option<ToolSetup>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct MaterialInput {
    pub(crate) reservation_id: String,
    pub(crate) lot_id: String,
    pub(crate) quantity: String,
    pub(crate) unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) substitute: Option<crate::inventory::QualifiedSubstitute>,
}

#[derive(Deserialize, Serialize)]
struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    flow_evidence: Option<flow_evidence::Ledger>,
    stock: usize,
    route_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work_centers: Option<[String; 3]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    prior_route_versions: Vec<String>,
    orders: BTreeMap<String, Order>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    machining_minutes_remaining: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    assembly_minutes_remaining: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    inspection_minutes_remaining: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "priority_is_default")]
    automatic_inspections: u64,
    #[serde(default, skip_serializing_if = "priority_is_default")]
    automatic_reworks: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    automatic_rework: BTreeMap<String, crate::quality_facts::PendingRework>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    equipment_activity: BTreeMap<String, crate::equipment_analysis::Activity>,
    reports: Vec<Report>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    report_equipment: BTreeMap<String, String>,
    ledger: Vec<Value>,
    receipt_cursor: Option<usize>,
    #[serde(default)]
    equipment_down: bool,
    #[serde(default)]
    equipment_event_cursor: usize,
    #[serde(default)]
    maintenance_pending: bool,
}

impl State {
    fn new(setup: &Setup, orders: &[String]) -> Self {
        Self {
            flow_evidence: None,
            stock: setup.initial_stock,
            route_version: "route-1".into(),
            work_centers: setup.work_centers.clone(),
            prior_route_versions: Vec::new(),
            orders: orders
                .iter()
                .map(|id| (id.clone(), Order::default()))
                .collect(),
            machining_minutes_remaining: BTreeMap::new(),
            assembly_minutes_remaining: BTreeMap::new(),
            inspection_minutes_remaining: BTreeMap::new(),
            automatic_inspections: 0,
            automatic_reworks: 0,
            automatic_rework: BTreeMap::new(),
            equipment_activity: BTreeMap::new(),
            reports: vec![],
            report_equipment: BTreeMap::new(),
            ledger: vec![],
            receipt_cursor: None,
            equipment_down: false,
            equipment_event_cursor: 0,
            maintenance_pending: false,
        }
    }
}

// A legacy issue binds the batch without decrementing stock until reporting.
// Keep unreported issues unavailable to other orders in automatic-start runs.
fn available_stock(state: &State, setup: &Setup, order: &str) -> usize {
    state
        .stock
        .saturating_sub(legacy_reserved_stock(state, setup, order))
}

fn legacy_reserved_stock(state: &State, setup: &Setup, order: &str) -> usize {
    if !setup.auto_start_arrivals {
        return 0;
    }
    state
        .orders
        .iter()
        .filter(|(id, current)| {
            id.as_str() != order && current.step == 0 && current.batch.as_deref() == Some(LOT)
        })
        .map(|(id, _)| {
            setup
                .order_quantity(id)
                .saturating_sub(reported_quantity(&state.reports, id, 0))
        })
        .sum()
}

pub(crate) fn operation_reports(tx: &Transaction<'_>, run: &str) -> anyhow::Result<Vec<Report>> {
    let stored: Option<String> = tx
        .query_row("SELECT state FROM mes_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(value) = stored else {
        return Ok(Vec::new());
    };
    let state: State = serde_json::from_str(&value)?;
    Ok(state.reports)
}

fn load(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
) -> anyhow::Result<State> {
    let stored: Option<String> = tx
        .query_row("SELECT state FROM mes_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    let mut state: State = match stored {
        Some(value) => serde_json::from_str(&value)?,
        None => return Ok(State::new(setup, orders)),
    };
    for id in orders {
        state.orders.entry(id.clone()).or_default();
    }
    Ok(state)
}

fn store(tx: &Transaction<'_>, run: &str, state: &State) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO mes_runs VALUES (?1,?2) ON CONFLICT(run) DO UPDATE SET state=excluded.state",
        params![run, serde_json::to_string(state)?],
    )?;
    Ok(())
}

#[derive(Serialize)]
pub(crate) struct PreheatState {
    pub(crate) raw_stock: usize,
    work_in_process: usize,
    waiting_orders: usize,
    equipment_down: bool,
    maintenance_pending: bool,
    #[serde(skip)]
    pub(crate) idle_without_material: bool,
}

pub(crate) fn preheat_state(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
) -> anyhow::Result<PreheatState> {
    let state = load(tx, run, setup, orders)?;
    let waiting_orders = state
        .orders
        .values()
        .filter(|order| {
            matches!(
                order.phase,
                Phase::Planned | Phase::Ready | Phase::Dispatched
            )
        })
        .count();
    let work_in_process = state
        .orders
        .values()
        .filter(|order| {
            matches!(
                order.phase,
                Phase::Ready | Phase::Dispatched | Phase::Running | Phase::Paused
            ) || (order.phase == Phase::Complete && order.inspection.as_deref() == Some("fail"))
        })
        .count();
    Ok(PreheatState {
        raw_stock: state.stock,
        work_in_process,
        waiting_orders,
        equipment_down: state.equipment_down,
        maintenance_pending: state.maintenance_pending,
        idle_without_material: state.stock == 0
            && state.machining_minutes_remaining.is_empty()
            && state.assembly_minutes_remaining.is_empty()
            && state.inspection_minutes_remaining.is_empty(),
    })
}

pub(crate) fn arrival_sequence(id: &str) -> Option<u64> {
    id.strip_prefix(crate::scenario::ARRIVAL_ORDER_PREFIX)?
        .parse()
        .ok()
}

fn planning_group<'a>(
    state: &'a State,
    id: &str,
    order: &'a Order,
) -> Option<(bool, usize, &'a str)> {
    if order.hold_reason.is_some() {
        return None;
    }
    match order.phase {
        Phase::Planned if arrival_sequence(id).is_some() => {
            Some((true, 0, state.work_centers.as_ref()?[0].as_str()))
        }
        Phase::Ready => Some((false, order.step, operation_center(order, order.step)?)),
        _ => None,
    }
}

fn planning_queue(state: &State, subject: &str, order: &Order) -> Vec<String> {
    let Some(target) = planning_group(state, subject, order) else {
        return Vec::new();
    };
    let mut queue: Vec<_> = state
        .orders
        .iter()
        .filter(|(id, order)| planning_group(state, id, order) == Some(target))
        .map(|(id, order)| (std::cmp::Reverse(order.priority), arrival_sequence(id), id))
        .collect();
    queue.sort_unstable();
    queue.into_iter().map(|(_, _, id)| id.clone()).collect()
}

pub(crate) fn planning_position(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    id: &str,
) -> anyhow::Result<Option<(u64, Vec<String>)>> {
    let state = load(tx, run, setup, orders)?;
    Ok(state
        .orders
        .get(id)
        .map(|order| (order.priority, planning_queue(&state, id, order))))
}

pub(crate) fn insert_urgent_order(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    id: &str,
    priority: u64,
) -> anyhow::Result<Vec<crate::planning_facts::RankChange>> {
    let mut state = load(tx, run, setup, orders)?;
    let urgent = Order {
        priority,
        ..Order::default()
    };
    let before = planning_queue(&state, id, &urgent);
    state.orders.insert(id.to_owned(), urgent);
    let after = planning_queue(&state, id, &state.orders[id]);
    store(tx, run, &state)?;
    Ok(crate::planning_facts::rank_changes(&before, &after))
}

fn available_dispatch(
    state: &State,
    setup: &Setup,
    id: &str,
    primary: &str,
    operation: &str,
    dispatch_rejection: &impl Fn(&Map<String, Value>) -> anyhow::Result<Option<Value>>,
) -> anyhow::Result<Option<Value>> {
    let centers = std::iter::once(primary).chain(
        setup
            .alternate_centers
            .get(primary)
            .into_iter()
            .flatten()
            .map(String::as_str),
    );
    for center in centers {
        if !setup.devices_by_center.contains_key(center)
            || center_down(setup, state.equipment_down, Some(center))
            || device_assignment(state, setup, center, id).is_err()
        {
            continue;
        }
        let dispatch = json!({"work_order":id,"operation":operation,"work_center":center});
        if dispatch_rejection(dispatch.as_object().unwrap())?.is_none() {
            return Ok(Some(dispatch));
        }
    }
    Ok(None)
}

pub(crate) fn project_operation_starts(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    minute: i64,
    dispatch_rejection: impl Fn(&Map<String, Value>) -> anyhow::Result<Option<Value>>,
) -> anyhow::Result<()> {
    let mut state = load(tx, run, setup, orders)?;
    let held: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM scenario_holds WHERE run=?1 AND batch=?2)",
        params![run, LOT],
        |row| row.get(0),
    )?;
    if held {
        return Ok(());
    }
    let mut candidates: Vec<_> = state
        .orders
        .iter()
        .filter(|(_, order)| order.phase == Phase::Planned && order.hold_reason.is_none())
        .filter_map(|(id, order)| {
            let arrival = arrival_sequence(id)?;
            Some((std::cmp::Reverse(order.priority), arrival, id.clone()))
        })
        .collect();
    candidates.sort_unstable();
    let initial_cursor: i64 = tx.query_row(
        "SELECT cursor FROM scenario_runs WHERE id=?1",
        [run],
        |row| row.get(0),
    )?;
    let mut cursor = initial_cursor;
    for step in [1, 2] {
        let timers = if step == 1 {
            &state.assembly_minutes_remaining
        } else {
            &state.inspection_minutes_remaining
        };
        let mut queue: Vec<_> = timers
            .keys()
            .filter(|id| {
                let order = &state.orders[*id];
                order.phase == Phase::Ready
                    && order.step == step
                    && order.hold_reason.is_none()
                    && !order.in_transit(minute as u64)
            })
            .filter_map(|id| {
                Some((
                    std::cmp::Reverse(state.orders[id].priority),
                    arrival_sequence(id)?,
                    id.clone(),
                ))
            })
            .collect();
        queue.sort_unstable();
        for (_, arrival, id) in queue {
            let order = &state.orders[&id];
            let Some(primary) = order
                .work_centers
                .as_ref()
                .map(|centers| centers[step].as_str())
            else {
                continue;
            };
            if crate::quality::blocking(tx, run, &id)?.is_some() {
                continue;
            }
            let Some(dispatch) = available_dispatch(
                &state,
                setup,
                &id,
                primary,
                ROUTE[step],
                &dispatch_rejection,
            )?
            else {
                continue;
            };
            let before = order.clone();
            let ledger_size = state.ledger.len();
            let assigned = apply(
                &mut state,
                held,
                setup,
                Action::DispatchOperation,
                dispatch.as_object().unwrap(),
                cursor + 1,
            );
            let start = json!({"work_order":id,"operation":ROUTE[step]});
            if assigned["ok"] != true
                || (step == 1
                    && apply(
                        &mut state,
                        held,
                        setup,
                        Action::StartOperation,
                        start.as_object().unwrap(),
                        cursor + 2,
                    )["ok"]
                        != true)
            {
                state.orders.insert(id, before);
                state.ledger.truncate(ledger_size);
                continue;
            }
            cursor += 1;
            state.ledger[ledger_size]["minute"] = json!(minute);
            state.ledger[ledger_size]["arrival_cursor"] = json!(arrival);
            if step == 1 {
                cursor += 1;
                state
                    .ledger
                    .push(json!({"kind":"operation_start","work_order":id,
            "operation":ROUTE[step],"cursor":cursor,"minute":minute,"arrival_cursor":arrival}));
            }
        }
    }
    for (_, arrival, id) in candidates {
        if available_stock(&state, setup, &id) < setup.order_quantity(&id) {
            break;
        }
        if crate::quality::blocking(tx, run, &id)?.is_some() {
            continue;
        }
        let Some(primary) = state
            .work_centers
            .as_ref()
            .map(|centers| centers[0].as_str())
        else {
            break;
        };
        let Some(dispatch) = available_dispatch(
            &state,
            setup,
            &id,
            primary,
            MATERIAL_INPUT_OPERATION,
            &dispatch_rejection,
        )?
        else {
            continue;
        };
        let before = state.orders[&id].clone();
        let ledger_size = state.ledger.len();
        let mut next = cursor;
        for (action, args, kind) in [
            (
                Action::ReleaseWorkOrder,
                json!({"work_order":id}),
                Some("work_order_release"),
            ),
            (Action::DispatchOperation, dispatch, None),
            (
                Action::IssueMaterial,
                json!({"work_order":id,"batch":LOT}),
                Some("operation_material_issue"),
            ),
            (
                Action::StartOperation,
                json!({"work_order":id,"operation":MATERIAL_INPUT_OPERATION}),
                Some("operation_start"),
            ),
        ] {
            let result = apply(
                &mut state,
                held,
                setup,
                action,
                args.as_object().unwrap(),
                next + 1,
            );
            if result["ok"] != true {
                state.orders.insert(id.clone(), before);
                state.ledger.truncate(ledger_size);
                break;
            }
            next += 1;
            if let Some(kind) = kind {
                let mut entry = json!({"kind":kind,"work_order":id,"cursor":next});
                if action == Action::IssueMaterial {
                    entry["batch"] = json!(LOT);
                    entry["quantity"] = json!(setup.order_quantity(&id));
                }
                state.ledger.push(entry);
            }
        }
        if next == cursor + 4 {
            let product = setup.product(&id).map(|(_, product)| product);
            if let Some(duration) = product
                .and_then(|product| product.machining_duration_minutes)
                .or(setup.machining_duration_minutes)
            {
                state
                    .machining_minutes_remaining
                    .insert(id.clone(), duration);
            }
            if let Some(duration) = product
                .and_then(|product| product.assembly_duration_minutes)
                .or(setup.assembly_duration_minutes)
            {
                state
                    .assembly_minutes_remaining
                    .insert(id.clone(), duration);
            }
            if let Some(inspection) = &setup.automatic_inspection {
                state
                    .inspection_minutes_remaining
                    .insert(id, inspection.duration_minutes);
            }
            for entry in &mut state.ledger[ledger_size..] {
                entry["minute"] = json!(minute);
                entry["arrival_cursor"] = json!(arrival);
            }
            cursor = next;
        }
    }
    if cursor != initial_cursor {
        store(tx, run, &state)?;
        tx.execute(
            "UPDATE scenario_runs SET cursor=?2 WHERE id=?1",
            params![run, cursor],
        )?;
    }
    Ok(())
}

pub(crate) fn equipment_evidence(
    tx: &Transaction<'_>,
    run: &str,
) -> anyhow::Result<crate::equipment_analysis::Evidence> {
    let saved: Option<String> = tx
        .query_row("SELECT state FROM mes_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(saved
        .as_deref()
        .map(serde_json::from_str::<State>)
        .transpose()?
        .map_or_else(crate::equipment_analysis::Evidence::default, |state| {
            crate::equipment_analysis::Evidence {
                activity: state.equipment_activity,
                released_routes: state
                    .orders
                    .into_iter()
                    .filter_map(|(id, order)| Some((id, order.route_version?)))
                    .collect(),
            }
        }))
}

pub(crate) fn has_window_activity(
    tx: &Transaction<'_>,
    run: &str,
    window: std::ops::Range<u64>,
) -> anyhow::Result<bool> {
    let saved: Option<String> = tx
        .query_row("SELECT state FROM mes_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(saved) = saved else { return Ok(false) };
    let state: State = serde_json::from_str(&saved)?;
    Ok(state
        .equipment_activity
        .values()
        .any(|activity| activity.overlaps(&window))
        || state.ledger.iter().any(|entry| {
            entry["minute"]
                .as_u64()
                .is_some_and(|minute| window.contains(&minute))
        }))
}

pub(crate) struct TimedCompletions {
    pub completions: Vec<crate::simulation::OperationCompletion>,
    pub worked: BTreeSet<String>,
    pub quality: Vec<crate::quality_facts::Fact>,
}

pub(crate) fn project_operation_completions(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    minute: i64,
    event_cursor: usize,
    operation: crate::simulation::TimedOperation,
    dispatch_rejection: &impl Fn(&Map<String, Value>) -> anyhow::Result<Option<Value>>,
    inspection_point: Option<&crate::process_sampling::Point>,
) -> anyhow::Result<TimedCompletions> {
    use crate::simulation::TimedOperation;
    let step = match operation {
        TimedOperation::Machining => 0,
        TimedOperation::Assembly => 1,
        TimedOperation::Inspection => 2,
    };
    let active_phase = if operation == TimedOperation::Inspection {
        Phase::Dispatched
    } else {
        Phase::Running
    };
    let mut state = load(tx, run, setup, orders)?;
    let held: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM scenario_holds WHERE run=?1 AND batch=?2)",
        params![run, LOT],
        |row| row.get(0),
    )?;
    let initial_cursor: i64 = tx.query_row(
        "SELECT cursor FROM scenario_runs WHERE id=?1",
        [run],
        |row| row.get(0),
    )?;
    let mut cursor = initial_cursor;
    let mut completions = Vec::new();
    let mut quality = Vec::new();
    let mut reinspection_ledger = Vec::new();
    let mut worked = BTreeSet::new();
    let timers = match operation {
        TimedOperation::Machining => &state.machining_minutes_remaining,
        TimedOperation::Assembly => &state.assembly_minutes_remaining,
        TimedOperation::Inspection => &state.inspection_minutes_remaining,
    };
    let active: Vec<_> = timers
        .keys()
        .filter(|id| {
            let order = &state.orders[*id];
            order.phase == active_phase && order.step == step && order.hold_reason.is_none()
        })
        .cloned()
        .collect();
    let mut tracking_started = false;
    if let Some(centers) = &setup.work_centers {
        for device in setup
            .devices_by_center
            .iter()
            .filter(|(center, _)| eligible_center(setup, &centers[step], center))
            .flat_map(|(_, devices)| devices)
        {
            if !state.equipment_activity.contains_key(device) {
                state.equipment_activity.insert(
                    device.clone(),
                    crate::equipment_analysis::Activity::new(minute as u64),
                );
                tracking_started = true;
            }
        }
    }
    for id in active {
        let order = &state.orders[&id];
        let (Some(center), Some(device)) = (
            operation_center(order, step),
            order.assigned_devices.get(&step),
        ) else {
            continue;
        };
        let args = json!({"work_order":id,"operation":ROUTE[step],"work_center":center});
        if held
            || operation_down(setup, state.equipment_down, order, step)
            || crate::quality::blocking(tx, run, &id)?.is_some()
            || dispatch_rejection(args.as_object().unwrap())?.is_some()
        {
            continue;
        }
        // A scheduled loss only affects a machine that would actually work.
        // A short stop does not wear the component. A speed loss consumes a
        // spindle minute without completing a nominal minute of work.
        let loss = setup
            .flow_evidence
            .as_ref()
            .filter(|_| step == 0)
            .and_then(|config| config.loss(device, (minute as u64).saturating_sub(1)));
        if loss == Some(flow_evidence::Loss::ShortStop) {
            continue;
        }
        worked.insert(device.clone());
        if let Some(activity) = state.equipment_activity.get_mut(device) {
            activity.record(minute as u64);
        }
        if loss == Some(flow_evidence::Loss::SpeedLoss) {
            continue;
        }
        let timers = match operation {
            TimedOperation::Machining => &mut state.machining_minutes_remaining,
            TimedOperation::Assembly => &mut state.assembly_minutes_remaining,
            TimedOperation::Inspection => &mut state.inspection_minutes_remaining,
        };
        let remaining = timers[&id];
        if remaining > 1 {
            timers.insert(id, remaining - 1);
            continue;
        }
        let quantity = if operation == TimedOperation::Inspection {
            reported_quantity(&state.reports, &id, 1)
        } else {
            setup.order_quantity(&id) - reported_quantity(&state.reports, &id, step)
        };
        let mut completion = crate::simulation::OperationCompletion {
            work_order: id.clone(),
            work_center: center.into(),
            device: device.clone(),
            quantity,
            result: None,
            lot_id: None,
        };
        let ledger_start = state.ledger.len();
        let reinspection =
            operation == TimedOperation::Inspection && state.automatic_rework.contains_key(&id);
        let fact_offset = quality.len();
        if operation == TimedOperation::Inspection {
            let shift = match (
                inspection_point,
                state.orders.get_mut(&id).unwrap().sampled_completion.take(),
            ) {
                (Some(point), Some(at)) if !reinspection => point.inspection_shift(tx, run, at)?,
                _ => 0,
            };
            cursor = finish_automatic_inspection(
                tx,
                run,
                setup,
                &mut state,
                &mut completion,
                cursor,
                &mut quality,
                shift,
            )?;
        } else {
            if operation == TimedOperation::Machining
                && let Some(point) = inspection_point
            {
                state.orders.get_mut(&id).unwrap().sampled_completion =
                    (point.equipment_id == completion.device).then_some(minute);
            }
            if quantity != 0 {
                let args = json!({"work_order":id,"operation":ROUTE[step],"quantity":quantity});
                let response = apply(
                    &mut state,
                    held,
                    setup,
                    Action::PostOperationReport,
                    args.as_object().unwrap(),
                    cursor + 1,
                );
                anyhow::ensure!(
                    response["ok"] == true,
                    "scheduled {} report rejected: {response}",
                    ROUTE[step]
                );
                cursor += 1;
            }
            let args = json!({"work_order":id,"operation":ROUTE[step]});
            let response = apply(
                &mut state,
                held,
                setup,
                Action::CompleteOperation,
                args.as_object().unwrap(),
                cursor + 1,
            );
            anyhow::ensure!(
                response["ok"] == true,
                "scheduled {} completion rejected: {response}",
                ROUTE[step]
            );
            cursor += 1;
            if let Some(handling) = &setup.handling {
                let minutes = if step == 0 {
                    handling.to_assembly_minutes
                } else {
                    handling.to_inspection_minutes
                };
                state.orders.get_mut(&id).unwrap().arrives_at = Some(minute as u64 + minutes);
            }
        }
        for entry in &mut state.ledger[ledger_start..] {
            entry["work_order"] = json!(id);
            entry["minute"] = json!(minute);
            entry["event_cursor"] = json!(event_cursor);
        }
        if reinspection {
            reinspection_ledger.push((ledger_start..state.ledger.len(), fact_offset));
        } else {
            completions.push(completion);
        }
    }
    for (entries, fact_offset) in reinspection_ledger {
        let cursor = event_cursor + usize::from(!completions.is_empty()) + fact_offset;
        for entry in &mut state.ledger[entries] {
            entry["event_cursor"] = json!(cursor);
        }
    }
    if !worked.is_empty() || tracking_started {
        store(tx, run, &state)?;
    }
    if cursor != initial_cursor {
        tx.execute(
            "UPDATE scenario_runs SET cursor=?2 WHERE id=?1",
            params![run, cursor],
        )?;
    }
    Ok(TimedCompletions {
        completions,
        worked,
        quality,
    })
}

fn finish_automatic_inspection(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    state: &mut State,
    completion: &mut crate::simulation::OperationCompletion,
    mut cursor: i64,
    facts: &mut Vec<crate::quality_facts::Fact>,
    shift: u8,
) -> anyhow::Result<i64> {
    use crate::quality_facts::{Fact, Kind, PendingRework};
    let inspection = setup
        .automatic_inspection
        .as_ref()
        .expect("configured automatic inspection");
    let id = &completion.work_order;
    anyhow::ensure!(
        completion.quantity == setup.order_quantity(id),
        "inspected output is incomplete"
    );
    let rework = state.automatic_rework.remove(id);
    let material_batch = inspection
        .quality_facts
        .as_ref()
        .and(state.orders[id].batch.as_ref())
        .cloned();
    let rejected = if let Some(rework) = &rework {
        rework.scrap
    } else {
        state.automatic_inspections += 1;
        inspection
            .reject_every
            .is_some_and(|interval| state.automatic_inspections.is_multiple_of(interval))
    };
    let plan = inspection
        .quality_facts
        .as_ref()
        .and_then(|c| c.sampling_v1.as_ref());
    let number = rework
        .as_ref()
        .and_then(|r| r.sample_number)
        .unwrap_or(state.automatic_inspections);
    let sample =
        plan.map(|p| p.measure_with_shift(number, rework.as_ref().map(|r| r.scrap), shift));
    let rejected = sample.as_ref().map_or(rejected, |s| !s.failures.is_empty());
    let result = if rejected { "fail" } else { "pass" };
    let args = json!({"work_order":id,"result":result});
    let response = apply(
        state,
        false,
        setup,
        Action::InspectUnits,
        args.as_object().unwrap(),
        cursor + 1,
    );
    anyhow::ensure!(
        response["ok"] == true,
        "automatic inspection rejected: {response}"
    );
    cursor += 1;
    state.ledger.last_mut().expect("inspection ledger entry")["cursor"] = json!(cursor);
    completion.result = Some(result.into());
    let inspection_id = cursor;
    if !rejected {
        let (posted_cursor, lot) =
            post_inspected_output(tx, run, setup, state, inspection, completion, cursor)?;
        cursor = posted_cursor;
        completion.lot_id = Some(lot);
    }

    if let Some(config) = &inspection.quality_facts {
        let inspection_id = format!("QI-{inspection_id}");
        let context = json!({"work_order":id,"operation":ROUTE[2],
            "work_center_id":completion.work_center,"equipment_id":completion.device,
            "wip_batch_id":Value::Null,"material_batch_id":material_batch,"quantity":completion.quantity});
        let mut evidence = context.clone();
        evidence["inspection_id"] = json!(inspection_id);
        evidence["stage"] = json!(if rework.is_some() {
            "reinspection"
        } else {
            "first"
        });
        evidence["inspection_type"] = json!("final");
        evidence["reinspection_of"] = json!(rework.as_ref().map(|r| &r.first_inspection_id));
        evidence["result"] = json!(result);
        evidence["failed_characteristics"] =
            if rejected && !config.failed_characteristics.is_empty() {
                json!(config.failed_characteristics)
            } else {
                Value::Null
            };
        if let (Some(plan), Some(sample)) = (plan, sample) {
            // Only a first inspection counts defects. The phenomena never decide the result.
            if let Some(catalog) = config
                .defect_phenomena
                .as_ref()
                .filter(|_| rework.is_none())
            {
                evidence["defect_phenomena"] = catalog.observe(number, &sample.failures);
            }
            evidence["measurement"] = sample.evidence;
            evidence["failed_characteristics"] = json!(sample.failures);
            if number == 1 && rework.is_none() {
                evidence["gauge_study"] = plan.study();
            }
        }
        evidence["lot_id"] = json!(completion.lot_id);
        facts.push(Fact {
            kind: Kind::Inspection,
            payload: evidence,
        });
        if let Some(rework) = &rework {
            let mut resolution = context;
            resolution["first_inspection_id"] = json!(rework.first_inspection_id);
            resolution["inspection_id"] = json!(inspection_id);
            resolution["disposition"] = json!(if rejected { "scrap" } else { "pass" });
            facts.push(Fact {
                kind: Kind::ReworkCompleted,
                payload: resolution.clone(),
            });
            if rejected {
                let args = json!({"work_order":id,"result":"scrap","reason":"REINSPECTION_FAILED"});
                let response = apply(
                    state,
                    false,
                    setup,
                    Action::Disposition,
                    args.as_object().unwrap(),
                    cursor + 1,
                );
                anyhow::ensure!(
                    response["ok"] == true,
                    "scheduled scrap rejected: {response}"
                );
                cursor += 1;
                facts.push(Fact {
                    kind: Kind::Scrapped,
                    payload: resolution,
                });
            }
        } else if rejected {
            state.automatic_reworks += 1;
            let order = state.orders.get_mut(id).expect("timed order");
            // Keep the qualified inspection and rework station assigned until the final check.
            order.phase = Phase::Dispatched;
            state.automatic_rework.insert(
                id.clone(),
                PendingRework {
                    sample_number: plan.map(|_| number),
                    first_inspection_id: inspection_id.clone(),
                    scrap: config
                        .scrap_every
                        .is_some_and(|n| state.automatic_reworks.is_multiple_of(n.get())),
                },
            );
            state.inspection_minutes_remaining.insert(
                id.clone(),
                config.rework_minutes + inspection.duration_minutes,
            );
            let mut started = context;
            started["first_inspection_id"] = json!(inspection_id);
            facts.push(Fact {
                kind: Kind::ReworkStarted,
                payload: started,
            });
        }
    }
    Ok(cursor)
}

fn post_inspected_output(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    state: &mut State,
    inspection: &AutomaticInspection,
    completion: &crate::simulation::OperationCompletion,
    mut cursor: i64,
) -> anyhow::Result<(i64, String)> {
    let id = &completion.work_order;
    let args = json!({"work_order":id});
    let response = apply(
        state,
        false,
        setup,
        Action::CompleteWorkOrder,
        args.as_object().unwrap(),
        cursor + 1,
    );
    anyhow::ensure!(
        response["ok"] == true,
        "automatic work-order completion rejected: {response}"
    );
    cursor += 1;
    state
        .ledger
        .push(json!({"kind":"work_order_complete","work_order":id,"cursor":cursor}));
    cursor += 1;
    let (receipt, lot) = crate::finished_output::post_automatic(
        tx,
        run,
        id,
        setup
            .product(id)
            .map_or(inspection.item_id.as_str(), |(item, _)| item),
        inspection,
        &state.orders[id].units,
        cursor,
        setup.order_quantity(id),
    )?;
    state
        .ledger
        .push(json!({"kind":"finished_output_receipt","work_order":id,
        "receipt_id":receipt,"lot_id":lot,"quantity":completion.quantity,"cursor":cursor}));
    Ok((cursor, lot))
}

pub(crate) fn equipment_activity(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    config: &crate::equipment_facts::Config,
    minute: u64,
) -> anyhow::Result<BTreeMap<String, crate::equipment_facts::Activity>> {
    use crate::equipment_facts::{Activity, IdleReason};
    let idle = |reason: Option<IdleReason>| Activity::Idle {
        reason: reason.filter(|_| config.idle_reasons),
    };
    let state = load(tx, run, setup, orders)?;
    let material_held: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM scenario_holds WHERE run=?1 AND batch=?2)",
        params![run, LOT],
        |row| row.get(0),
    )?;
    let mut active = BTreeMap::new();
    let mut waiting = BTreeSet::new();
    let mut blocked = BTreeSet::new();
    // Where an undispatched order already stands. Why it was not sent to an idle device there
    // is not recorded, so that device's idle time stays without a reason.
    let undispatched: BTreeSet<&str> = state
        .orders
        .iter()
        .filter(|(id, order)| match order.phase {
            // Arrivals are released on dispatch. Any other planned order needs a release first.
            Phase::Planned => arrival_sequence(id).is_some(),
            Phase::Ready => !order.in_transit(minute),
            _ => false,
        })
        .filter_map(|(_, order)| {
            order
                .work_centers
                .as_ref()
                .or(state.work_centers.as_ref())?
                .get(order.step)
        })
        .map(String::as_str)
        .collect();
    for (id, order) in &state.orders {
        if let (Phase::Running | Phase::Paused | Phase::Dispatched, Some(device)) =
            (&order.phase, order.assigned_devices.get(&order.step))
        {
            if config.devices.contains_key(device) {
                let activity = if material_held
                    || order.phase == Phase::Paused
                    || order.hold_reason.is_some()
                    || crate::quality::blocking(tx, run, id)?.is_some()
                {
                    Activity::Blocked
                } else if order.phase == Phase::Running {
                    Activity::Running
                } else {
                    idle(Some(IdleReason::DispatchedNotStarted))
                };
                active.insert(device.as_str(), activity);
            }
        } else if order.phase == Phase::Planned
            && arrival_sequence(id).is_some()
            && let Some(center) = state
                .work_centers
                .as_ref()
                .map(|centers| centers[0].as_str())
        {
            if material_held
                || order.hold_reason.is_some()
                || crate::quality::blocking(tx, run, id)?.is_some()
            {
                blocked.insert(center);
                blocked.extend(
                    setup
                        .alternate_centers
                        .get(center)
                        .into_iter()
                        .flatten()
                        .map(String::as_str),
                );
            } else if available_stock(&state, setup, id) < setup.order_quantity(id) {
                waiting.insert(center);
                waiting.extend(
                    setup
                        .alternate_centers
                        .get(center)
                        .into_iter()
                        .flatten()
                        .map(String::as_str),
                );
            }
        }
    }
    Ok(config
        .devices
        .keys()
        .map(|asset| {
            let center = setup
                .devices_by_center
                .iter()
                .find(|(_, devices)| devices.contains(asset))
                .map(|(center, _)| center.as_str());
            let activity = active.remove(asset.as_str()).unwrap_or_else(|| {
                if center.is_some_and(|center| waiting.contains(center)) {
                    Activity::WaitingMaterial {
                        material: LOT.into(),
                    }
                } else if center.is_some_and(|center| blocked.contains(center)) {
                    Activity::Blocked
                } else {
                    idle(
                        center
                            .filter(|center| {
                                !undispatched
                                    .iter()
                                    .any(|primary| eligible_center(setup, primary, center))
                            })
                            .map(|_| IdleReason::NoDispatchableOrder),
                    )
                }
            });
            (asset.clone(), activity)
        })
        .collect())
}

pub(crate) fn work_order_stages(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    minute: u64,
    off_shift: &impl Fn(&str) -> anyhow::Result<bool>,
) -> anyhow::Result<BTreeMap<String, crate::work_order_stage_facts::Observation>> {
    use crate::work_order_stage_facts::{Observation, Stage};
    let state = load(tx, run, setup, orders)?;
    let material_held: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM scenario_holds WHERE run=?1 AND batch=?2)",
        params![run, LOT],
        |row| row.get(0),
    )?;
    let mut stages = BTreeMap::new();
    for (id, order) in &state.orders {
        if matches!(
            order.phase,
            Phase::Complete | Phase::Closed | Phase::Cancelled
        ) {
            continue;
        }
        let quality_blocked = crate::quality::blocking(tx, run, id)?.is_some();
        let center = operation_center(order, order.step).map(str::to_owned);
        // Automatic runs reserve inspection time when machining starts. The
        // current operation determines when the order actually reaches inspection.
        let stage = if state.automatic_rework.contains_key(id) {
            Some(Stage::Rework)
        } else if !quality_blocked && order.in_transit(minute) {
            Some(Stage::Handling)
        } else if quality_blocked
            || (order.step == 2
                && matches!(
                    order.phase,
                    Phase::Ready | Phase::Dispatched | Phase::Running | Phase::Paused
                ))
        {
            Some(Stage::WaitingQuality)
        } else if order.phase == Phase::Running
            && order.hold_reason.is_none()
            && !material_held
            && !operation_down(setup, state.equipment_down, order, order.step)
        {
            Some(Stage::Processing)
        } else if material_held
            || (order.phase == Phase::Planned
                && available_stock(&state, setup, id) < setup.order_quantity(id))
            || (!setup.issued_report_inputs
                && order.step == 0
                && matches!(
                    order.phase,
                    Phase::Ready | Phase::Dispatched | Phase::Running | Phase::Paused
                )
                && available_stock(&state, setup, id)
                    < setup.order_quantity(id) - reported_quantity(&state.reports, id, 0))
        {
            Some(Stage::WaitingMaterial)
        } else if matches!(
            order.phase,
            Phase::Ready | Phase::Dispatched | Phase::Paused
        ) || operation_down(setup, state.equipment_down, order, order.step)
            || center
                .as_deref()
                .is_some_and(|center| device_assignment(&state, setup, center, id).is_err())
        {
            Some(Stage::WaitingEquipment)
        } else {
            None
        };
        // A started operation keeps its device overnight, but nobody works on it.
        let stage = match (stage, &center) {
            (Some(Stage::Processing | Stage::Rework), Some(center)) if off_shift(center)? => {
                Some(Stage::WaitingEquipment)
            }
            (stage, _) => stage,
        };
        if let Some(stage) = stage {
            stages.insert(
                id.clone(),
                Observation {
                    work_order: id.clone(),
                    stage: Some(stage),
                    work_center: center,
                },
            );
        }
    }
    Ok(stages)
}

pub fn project_receipts(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    events: &[mom_des::Event],
) -> anyhow::Result<()> {
    let mut receipts = events
        .iter()
        .filter(|event| event.kind == "receipt_arrival")
        .peekable();
    if receipts.peek().is_none() {
        return Ok(());
    }
    let mut state = load(tx, run, setup, orders)?;
    let repeating = setup.raw_receipt_quantity;
    let quantity = repeating.unwrap_or(QUANTITY);
    let mut posted = false;
    for event in receipts {
        // The scan may cover the retained timeline again, so a posted event is skipped.
        let due = match state.receipt_cursor {
            None => true,
            Some(last) => repeating.is_some() && event.cursor > last,
        };
        if !due {
            continue;
        }
        state.stock += quantity;
        state.receipt_cursor = Some(event.cursor);
        tx.execute(
            "UPDATE scenario_runs SET cursor=cursor+1 WHERE id=?1",
            [run],
        )?;
        let cursor: i64 = tx.query_row(
            "SELECT cursor FROM scenario_runs WHERE id=?1",
            [run],
            |row| row.get(0),
        )?;
        state.ledger.push(json!({
            "kind":"receipt",
            "batch":LOT,
            "delta":quantity,
            "event_cursor":event.cursor,
            "minute":event.minute,
            "cursor":cursor
        }));
        posted = true;
    }
    if posted {
        store(tx, run, &state)?;
    }
    Ok(())
}

pub fn project_equipment(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    events: &[mom_des::Event],
) -> anyhow::Result<()> {
    if !setup.equipment_events {
        return Ok(());
    }
    let mut state = load(tx, run, setup, orders)?;
    let after = state.equipment_event_cursor;
    let mut updates = 0;
    for event in events.iter().filter(|event| event.cursor > after) {
        if crate::equipment_facts::is_component_event(event) {
            if event.kind == crate::equipment_facts::REPAIR_STARTED {
                continue;
            }
        } else if event.payload["asset"] == setup.equipment_asset() {
            match event.kind.as_str() {
                "cnc_equipment_stopped" => state.equipment_down = true,
                "cnc_repair_completed" => {
                    state.equipment_down = false;
                    state.maintenance_pending = false;
                }
                _ => continue,
            }
        } else {
            continue;
        }
        state.equipment_event_cursor = event.cursor;
        state.ledger.push(json!({"kind":event.kind,"asset":event.payload["asset"],"event_cursor":event.cursor,"minute":event.minute}));
        updates += 1;
    }
    if updates > 0 {
        store(tx, run, &state)?;
        tx.execute(
            "UPDATE scenario_runs SET cursor=cursor+?2 WHERE id=?1",
            params![run, updates],
        )?;
    }
    Ok(())
}

pub fn request_maintenance(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
) -> anyhow::Result<Result<(), &'static str>> {
    let mut state = load(tx, run, setup, orders)?;
    if !state.equipment_down {
        return Ok(Err("INVALID_STATE"));
    }
    if state.maintenance_pending {
        return Ok(Err("MAINTENANCE_PENDING"));
    }
    state.maintenance_pending = true;
    store(tx, run, &state)?;
    Ok(Ok(()))
}

fn error(code: &str) -> Value {
    json!({"ok":false,"code":code})
}

pub(crate) fn order_priority(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    id: &str,
) -> anyhow::Result<Option<u64>> {
    Ok(load(tx, run, setup, orders)?
        .orders
        .get(id)
        .map(|order| order.priority))
}

pub fn order_status(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    id: &str,
) -> anyhow::Result<Option<Value>> {
    let state = load(tx, run, setup, orders)?;
    Ok(state.orders.get(id).map(|order| {
        let mut result = json!({"ok":true,"run_id":run,"work_order":id,"status":order.phase});
        if let Some(centers) = &order.work_centers {
            result["snapshot"] = json!({"route_version":order.route_version,"operations":ROUTE,"work_centers":centers});
        }
        if let Some(reason) = &order.hold_reason {
            result["status"] = json!("held");
            result["hold_reason"] = json!(reason);
        }
        if let Some(reason) = &order.cancel_reason {
            result["cancel_reason"] = json!(reason);
        }
        if order.completion_confirmed == Some(true) {
            result["completion_confirmed"] = json!(true);
        }
        result
    }))
}

fn operation_center(order: &Order, step: usize) -> Option<&str> {
    order
        .assigned_centers
        .get(&step)
        .or_else(|| order.work_centers.as_ref()?.get(step))
        .map(String::as_str)
}

fn center_down(setup: &Setup, down: bool, center: Option<&str>) -> bool {
    if center
        .and_then(|center| setup.devices_by_center.get(center))
        .is_some_and(|devices| {
            !devices.is_empty()
                && devices.iter().all(|device| {
                    setup.unavailable_devices.contains(device)
                        || (down && setup.equipment_asset.as_ref() == Some(device))
                })
        })
    {
        return true;
    }
    if !down {
        return false;
    }
    if let Some(asset) = &setup.equipment_asset {
        return center
            .and_then(|center| setup.devices_by_center.get(center))
            .is_some_and(|devices| devices.len() == 1 && devices.contains(asset));
    }
    setup
        .equipment_center
        .as_deref()
        .is_none_or(|affected| center == Some(affected))
}

fn operation_down(setup: &Setup, down: bool, order: &Order, step: usize) -> bool {
    if order
        .assigned_devices
        .get(&step)
        .is_some_and(|device| setup.unavailable_devices.contains(device))
    {
        return true;
    }
    if let (Some(asset), Some(assigned)) =
        (&setup.equipment_asset, order.assigned_devices.get(&step))
    {
        return down && assigned == asset;
    }
    center_down(setup, down, operation_center(order, step))
}

fn occupants<'a>(
    state: &'a State,
    setup: &Setup,
    center: &'a str,
    except: &'a str,
) -> impl Iterator<Item = (&'a str, Option<&'a str>)> {
    let track_devices = setup.devices_by_center.contains_key(center);
    state
        .orders
        .iter()
        .filter(move |(id, order)| {
            id.as_str() != except
                && matches!(
                    order.phase,
                    Phase::Dispatched | Phase::Running | Phase::Paused
                )
                && (if track_devices {
                    operation_center(order, order.step)
                } else {
                    order.assigned_centers.get(&order.step).map(String::as_str)
                }) == Some(center)
        })
        .map(|(id, order)| {
            (
                id.as_str(),
                order.assigned_devices.get(&order.step).map(String::as_str),
            )
        })
}

fn device_assignment<'a>(
    state: &'a State,
    setup: &'a Setup,
    center: &'a str,
    except: &'a str,
) -> Result<Option<&'a str>, &'a str> {
    let mut active = occupants(state, setup, center, except).peekable();
    let Some(devices) = setup.devices_by_center.get(center) else {
        return active.next().map_or(Ok(None), |(id, _)| Err(id));
    };
    let mut available = devices.iter().filter(|device| {
        !setup.unavailable_devices.contains(*device)
            && !(state.equipment_down && setup.equipment_asset.as_ref() == Some(*device))
    });
    let Some((first, _)) = active.peek().copied() else {
        return Ok(available.next().map(String::as_str));
    };
    let mut occupied = BTreeSet::new();
    for (id, device) in active {
        let Some(device) = device else {
            // A run persisted before device allocation only knows the center.
            return Err(id);
        };
        occupied.insert(device);
    }
    available
        .find(|device| !occupied.contains(device.as_str()))
        .map(|device| Some(device.as_str()))
        .ok_or(first)
}

pub(crate) fn eligible_center(setup: &Setup, primary: &str, candidate: &str) -> bool {
    primary == candidate
        || setup
            .alternate_centers
            .get(primary)
            .is_some_and(|alternates| alternates.iter().any(|center| center == candidate))
}

pub fn operations(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    filter: Option<&str>,
) -> anyhow::Result<Vec<crate::operations::Operation>> {
    let state = load(tx, run, setup, orders)?;
    let quality_hold: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM scenario_holds WHERE run=?1 AND batch=?2)",
        params![run, LOT],
        |row| row.get(0),
    )?;
    let mut rows = Vec::new();
    for (id, order) in &state.orders {
        if filter.is_some_and(|filter| filter != id) {
            continue;
        }
        for (index, operation) in ROUTE.iter().enumerate() {
            let (status, blocking) = if index < order.step
                || matches!(order.phase, Phase::Complete | Phase::Closed)
            {
                if index == 2 && order.inspection.as_deref() == Some("fail") {
                    ("blocked", Some("QUALITY_HOLD"))
                } else {
                    ("completed", None)
                }
            } else if order.phase == Phase::Cancelled {
                ("cancelled", None)
            } else if index > order.step {
                ("pending", Some("PREDECESSOR_INCOMPLETE"))
            } else if order.hold_reason.is_some() {
                ("held", Some("WORK_ORDER_HELD"))
            } else if order.phase == Phase::Planned {
                let blocking = if setup.auto_start_arrivals
                    && id.starts_with(crate::scenario::ARRIVAL_ORDER_PREFIX)
                {
                    release_blocker(
                        &order.phase,
                        available_stock(&state, setup, id),
                        setup.order_quantity(id),
                        quality_hold,
                    )
                    .unwrap_or("ORDER_NOT_RELEASED")
                } else {
                    "ORDER_NOT_RELEASED"
                };
                ("pending", Some(blocking))
            } else {
                let phase = match order.phase {
                    Phase::Ready => "ready",
                    Phase::Dispatched => "dispatched",
                    Phase::Running => "running",
                    Phase::Paused => "paused",
                    _ => unreachable!("operation phase handled above"),
                };
                let blocking = if quality_hold {
                    Some("QUALITY_HOLD")
                } else if operation_down(setup, state.equipment_down, order, index) && index < 2 {
                    Some("EQUIPMENT_UNAVAILABLE")
                } else if !setup.issued_report_inputs
                    && index == 0
                    && available_stock(&state, setup, id)
                        < setup.order_quantity(id) - reported_quantity(&state.reports, id, 0)
                {
                    Some("MATERIAL_SHORTAGE")
                } else {
                    None
                };
                (phase, blocking)
            };
            let center = order.assigned_centers.get(&index).cloned().or_else(|| {
                order
                    .work_centers
                    .as_ref()
                    .map(|centers| centers[index].clone())
            });
            let blocking = blocking.or_else(|| {
                (status == "ready"
                    && center.as_deref().is_some_and(|center| {
                        device_assignment(&state, setup, center, id).is_err()
                    }))
                .then_some("RESOURCE_BUSY")
            });
            rows.push(crate::operations::Operation {
                work_order: id.clone(),
                operation,
                sequence: index + 1,
                status,
                blocking,
                work_center: center,
                priority: order.priority,
                due: 0,
            });
        }
    }
    Ok(rows)
}

pub fn resource_capability(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    center: &str,
) -> anyhow::Result<Option<Value>> {
    let state = load(tx, run, setup, orders)?;
    let mut operations = Vec::new();
    for (index, operation) in ROUTE.iter().enumerate() {
        if state
            .work_centers
            .as_ref()
            .is_some_and(|centers| eligible_center(setup, &centers[index], center))
            || state.orders.values().any(|order| {
                order
                    .work_centers
                    .as_ref()
                    .is_some_and(|centers| eligible_center(setup, &centers[index], center))
            })
        {
            operations.push(*operation);
        }
    }
    if operations.is_empty() {
        return Ok(None);
    }
    let occupied_by = device_assignment(&state, setup, center, "").err();
    let available = !center_down(setup, state.equipment_down, Some(center))
        || operations
            .iter()
            .all(|operation| *operation == "inspection");
    Ok(Some(
        json!({"work_center":center,"operations":operations,"configurations":[],
        "available":available && occupied_by.is_none(),"occupied_by":occupied_by}),
    ))
}

pub(crate) fn has_operation_issue(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    operation: &str,
    require_remaining: bool,
) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM stock_operation_issues i
         JOIN stock_reservations r ON r.run=i.run AND r.reservation=i.reservation
         LEFT JOIN stock_effective_return_totals t ON t.run=r.run AND t.reservation=r.reservation
         WHERE i.run=?1 AND r.work_order=?2 AND i.operation=?3
         AND r.status='issued' AND (NOT ?4 OR r.quantity > COALESCE(t.quantity,0)))",
        params![run, order, operation, require_remaining],
        |row| row.get(0),
    )
}

pub(crate) fn reported_material_quantity(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    reservation: &str,
) -> anyhow::Result<i64> {
    let saved: Option<String> = tx
        .query_row("SELECT state FROM mes_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(saved) = saved else {
        return crate::assembly::reported_material_quantity(tx, run, order, reservation);
    };
    let state: State = serde_json::from_str(&saved)?;
    Ok(material_used(&state.reports, order, reservation))
}

pub(crate) fn material_used(reports: &[Report], order: &str, reservation: &str) -> i64 {
    reports
        .iter()
        .filter(|report| !report.reversed && report.order == order)
        .flat_map(|report| &report.material_inputs)
        .filter(|input| input.reservation_id == reservation)
        .map(|input| {
            crate::inventory::parse_quantity(&input.quantity).expect("validated material quantity")
        })
        .sum()
}

pub(crate) fn report_material_inputs(
    tx: &Transaction<'_>,
    run: &str,
    reports: &[Report],
    order: &str,
    args: &Map<String, Value>,
) -> rusqlite::Result<Result<Vec<MaterialInput>, &'static str>> {
    let Some(inputs) = args.get("material_inputs").and_then(Value::as_object) else {
        return Ok(Err("MATERIAL_INPUTS_REQUIRED"));
    };
    if inputs.is_empty() || inputs.len() > 50 {
        return Ok(Err("INVALID_ARGUMENT"));
    }
    let mut result = Vec::new();
    for (reservation, value) in inputs {
        use crate::inventory::{parse_quantity, quantity};
        let Some(requested) = value.as_str().and_then(parse_quantity) else {
            return Ok(Err("INVALID_ARGUMENT"));
        };
        if !crate::scenario::identifier(reservation) {
            return Ok(Err("INVALID_ARGUMENT"));
        }
        let issue = tx
            .query_row(
                "SELECT r.lot,s.unit,r.quantity-COALESCE(t.quantity,0),EXISTS(
                 SELECT 1 FROM stock_effective_lot_holds h WHERE h.run=r.run AND h.batch=r.lot)
             FROM stock_operation_issues i
             JOIN stock_reservations r ON r.run=i.run AND r.reservation=i.reservation
             JOIN stock_lot_origins s ON s.run=r.run AND s.lot=r.lot
             LEFT JOIN stock_effective_return_totals t ON t.run=r.run AND t.reservation=r.reservation
             WHERE i.run=?1 AND r.work_order=?2 AND i.operation=?3 AND i.reservation=?4
               AND r.status='issued'",
                params![run, order, args["operation"].as_str().unwrap(), reservation],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, bool>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((lot_id, unit, issued, held)) = issue else {
            return Ok(Err("MATERIAL_ISSUE_NOT_FOUND"));
        };
        if held {
            return Ok(Err("MATERIAL_HELD"));
        }
        let used = material_used(reports, order, reservation);
        if unit == "each" && requested % crate::inventory::QUANTITY_SCALE != 0 {
            return Ok(Err("INVALID_ARGUMENT"));
        }
        if requested > issued - used {
            return Ok(Err("MATERIAL_ISSUE_QUANTITY_EXCEEDED"));
        }
        result.push(MaterialInput {
            reservation_id: reservation.clone(),
            lot_id,
            quantity: quantity(requested),
            unit,
            substitute: None,
        });
    }
    Ok(Ok(result))
}

pub fn invoke(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
    action: Action,
    args: &Map<String, Value>,
    cursor: i64,
) -> anyhow::Result<(Value, bool)> {
    let mut state = load(tx, run, setup, orders)?;
    if action == Action::ReconcileWorkOrder {
        let id = args["work_order"].as_str().unwrap();
        if !crate::scenario::identifier(id) {
            return Ok((error("INVALID_ARGUMENT"), false));
        }
        let Some(order) = state.orders.get(id) else {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        };
        let mut summary =
            crate::wip::reconcile(tx, run, id, order.hold_reason.is_some(), &state.reports)?;
        if !setup.finished_output_receipt {
            return Ok((summary, false));
        }
        let quality = if let Some(code) = crate::quality::blocking(tx, run, id)? {
            code
        } else if order.hold_reason.is_some() {
            "WORK_ORDER_HELD".into()
        } else {
            match order.inspection.as_deref() {
                Some("fail") => "QUALITY_HOLD",
                Some("scrap") => "QUALITY_SCRAPPED",
                Some("pass") => "released",
                _ => "pending",
            }
            .into()
        };
        let settlement = crate::reconciliation::read(
            tx,
            run,
            id,
            &state.reports,
            &quality,
            order.completion_confirmed == Some(true),
            order.phase == Phase::Closed,
            cursor,
        )?;
        if settlement["differences"]
            .as_array()
            .is_some_and(|differences| !differences.is_empty())
        {
            summary["balanced"] = json!(false);
        }
        summary["settlement"] = settlement;
        return Ok((summary, false));
    }
    if action.is_genealogy_action() {
        if let Some(order) = args.get("work_order").and_then(Value::as_str)
            && !state.orders.contains_key(order)
        {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        }
        return Ok((
            crate::genealogy::read(
                tx,
                run,
                action,
                &state.reports,
                args,
                if setup.operation_genealogy {
                    crate::genealogy::Detail::Operations
                } else {
                    crate::genealogy::Detail::Standard
                },
            )?,
            false,
        ));
    }
    if action == Action::GetWip {
        let order = args["work_order"].as_str().unwrap();
        if !crate::scenario::identifier(order) {
            return Ok((error("INVALID_ARGUMENT"), false));
        }
        let Some(current) = state.orders.get(order) else {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        };
        return Ok((
            crate::wip::read(
                tx,
                run,
                order,
                current.hold_reason.is_some(),
                &state.reports,
                args,
            )?,
            false,
        ));
    }
    if action == Action::ListOperationReports {
        let order = args["work_order"].as_str().unwrap();
        if !state.orders.contains_key(order) {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        }
        let operation = args["operation"].as_str().unwrap();
        let Some(step) = ROUTE.iter().position(|candidate| *candidate == operation) else {
            return Ok((error("OPERATION_OUT_OF_SEQUENCE"), false));
        };
        let reports: Vec<_> = state
            .reports
            .iter()
            .filter(|report| {
                report.order == order && report.step == step && report.wip_sources.is_empty()
            })
            .collect();
        return Ok((
            json!({"ok":true,"work_order":order,"operation":operation,"reports":reports}),
            false,
        ));
    }
    if action == Action::Trace {
        let subject = args["subject"].as_str().unwrap();
        let links: Vec<_> = state
            .orders
            .iter()
            .filter_map(|(id, order)| {
                let batch = order.batch.as_deref()?;
                let units: Vec<_> = order
                    .units
                    .iter()
                    .filter(|unit| subject == batch || subject == unit.as_str())
                    .collect();
                (!units.is_empty())
                    .then(|| json!({"work_order":id,"batch":batch,"serial_numbers":units}))
            })
            .collect();
        return Ok((json!({"ok":true,"links":links}), false));
    }
    let held: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM scenario_holds WHERE run=?1 AND batch=?2)",
        params![run, LOT],
        |row| row.get(0),
    )?;
    if action == Action::GetReleaseReadiness {
        let id = args["work_order"].as_str().unwrap();
        let Some(order) = state.orders.get(id) else {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        };
        let blocking = release_blocker(
            &order.phase,
            available_stock(&state, setup, id),
            setup.order_quantity(id),
            held,
        );
        return Ok((
            json!({"ok":true,"work_order":id,"ready":blocking.is_none(),
            "blocking":blocking,"route_version":state.route_version,"cursor":cursor}),
            false,
        ));
    }
    if action == Action::MesStatus {
        let id = args["work_order"].as_str().unwrap();
        let Some(order) = state.orders.get(id) else {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        };
        let stock = available_stock(&state, setup, id);
        let equipment_down = operation_down(setup, state.equipment_down, order, order.step);
        let blocking = if order.hold_reason.is_some() {
            Some("WORK_ORDER_HELD")
        } else if held || order.inspection.as_deref() == Some("fail") {
            Some("QUALITY_HOLD")
        } else if order.phase == Phase::Planned && stock < setup.order_quantity(id) {
            Some("MATERIAL_SHORTAGE")
        } else if equipment_down
            && (order.phase == Phase::Dispatched
                || (setup.equipment_events
                    && matches!(order.phase, Phase::Running | Phase::Paused)))
        {
            Some("EQUIPMENT_UNAVAILABLE")
        } else {
            None
        };
        let tool_required = order.step == 0 && !setup.qualified_tools.is_empty();
        let available = if order.hold_reason.is_some() {
            vec!["resume_work_order"]
        } else {
            match order.phase {
                Phase::Planned if !held && stock >= setup.order_quantity(id) => {
                    vec!["release_order"]
                }
                Phase::Ready => {
                    let mut actions = vec!["dispatch_operation"];
                    if order.step > 0 {
                        actions.push("reverse_report");
                    }
                    actions
                }
                Phase::Dispatched if order.step == 2 && !held => vec!["inspect_units"],
                Phase::Dispatched if !held => {
                    let mut actions = Vec::new();
                    if !setup.issued_report_inputs
                        && order.step == 0
                        && stock >= setup.order_quantity(id)
                    {
                        actions.push("issue_material");
                    }
                    let can_start = if setup.issued_report_inputs {
                        match order.step {
                            0 => has_operation_issue(tx, run, id, MATERIAL_INPUT_OPERATION, true)?,
                            1 if setup.wip_movements => {
                                crate::wip::has_available(tx, run, &state.reports, id)?
                            }
                            _ => true,
                        }
                    } else {
                        order.batch.is_some()
                    };
                    if !equipment_down {
                        if tool_required {
                            actions.push("set_operation_tool");
                        }
                        if can_start && (!tool_required || order.tool_setup.is_some()) {
                            actions.push("start_operation");
                        }
                    }
                    actions
                }
                Phase::Running if setup.equipment_events && equipment_down => {
                    vec!["pause_operation"]
                }
                Phase::Paused
                    if setup.equipment_center.is_some() && equipment_down && order.step == 0 =>
                {
                    vec!["reassign_operation"]
                }
                Phase::Paused if setup.equipment_events && equipment_down => vec![],
                Phase::Paused if tool_required => {
                    let mut actions = vec!["set_operation_tool"];
                    if order.tool_setup.is_some() {
                        actions.push("resume_operation");
                    }
                    actions
                }
                Phase::Paused => vec!["resume_operation"],
                Phase::Running
                    if !held
                        && reported_quantity(&state.reports, id, order.step)
                            == setup.order_quantity(id) =>
                {
                    vec!["complete_operation"]
                }
                Phase::Running
                    if !held && (setup.issued_report_inputs || order.step != 0 || stock > 0) =>
                {
                    vec!["report_operation"]
                }
                Phase::Complete if order.inspection.as_deref() == Some("fail") => {
                    vec!["disposition"]
                }
                Phase::Complete if !held || order.inspection.as_deref() == Some("scrap") => {
                    if !setup.finished_output_receipt {
                        vec!["close_order"]
                    } else if order.completion_confirmed.is_none() {
                        vec!["complete_work_order"]
                    } else if order.inspection.as_deref() == Some("scrap")
                        || crate::finished_output::active(tx, run, id)?
                    {
                        vec!["close_work_order"]
                    } else {
                        vec!["receive_work_order_output"]
                    }
                }
                Phase::Complete => vec!["disposition"],
                _ => Vec::new(),
            }
        };
        let reports: Vec<_> = state
            .reports
            .iter()
            .filter(|report| report.order == id && report.wip_sources.is_empty())
            .collect();
        return Ok((
            json!({"ok":true,"work_order":id,"state":order,"on_hand":state.stock,"location":"RAW-01",
            "blocking":blocking,"available_actions":available,"equipment_down":equipment_down,"route_master":state.route_version,"ledger":state.ledger,"reports":reports,"cursor":cursor}),
            false,
        ));
    }

    let key = args["idempotency_key"].as_str().unwrap();
    let request = json!({"action":action,"arguments":args}).to_string();
    let saved: Option<(String, String)> = tx
        .query_row(
            "SELECT request,response FROM scenario_requests WHERE run=?1 AND key=?2",
            params![run, key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((original, response)) = saved {
        return Ok((
            if original == request {
                serde_json::from_str(&response)?
            } else {
                error("IDEMPOTENCY_CONFLICT")
            },
            false,
        ));
    }
    if args
        .get("expected_cursor")
        .and_then(Value::as_i64)
        .is_some_and(|expected| expected != cursor)
    {
        return Ok((
            json!({"ok":false,"code":"VERSION_CONFLICT","cursor":cursor}),
            false,
        ));
    }
    if !setup.qualified_tools.is_empty()
        && matches!(action, Action::SetOperationTool | Action::ResumeOperation)
        && let Some(order) = args["work_order"].as_str()
        && let Some(code) = crate::quality::blocking(tx, run, order)?
    {
        return Ok((error(&code), false));
    }
    if setup.equipment_center.is_some()
        && action == Action::ReassignOperation
        && let Some(code) = crate::quality::blocking(tx, run, args["work_order"].as_str().unwrap())?
    {
        return Ok((error(&code), false));
    }
    if setup.machining_inspections
        && matches!(
            action,
            Action::PostOperationReport | Action::CompleteOperation
        )
        && args["operation"] == MATERIAL_INPUT_OPERATION
        && let Some(order) = state.orders.get(args["work_order"].as_str().unwrap())
        && order.phase == Phase::Running
        && order.step == 0
    {
        let order_id = args["work_order"].as_str().unwrap();
        if let Some(code) = crate::quality::blocking(tx, run, order_id)? {
            return Ok((error(&code), false));
        }
        let reports: Vec<_> = active_machining_reports(&state, order_id).collect();
        if let Some(last) = reports.last()
            && !crate::quality::machining_passed(tx, run, &last.id)?
        {
            return Ok((error("MACHINING_INSPECTION_REQUIRED"), false));
        }
        if action == Action::PostOperationReport
            && !reports.iter().any(|report| {
                report.tool_setup.as_ref().map(|tool| tool.cursor)
                    == order.tool_setup.as_ref().map(|tool| tool.cursor)
            })
            && args["quantity"] != 1
        {
            return Ok((error("FIRST_ARTICLE_QUANTITY_REQUIRED"), false));
        }
    }
    if setup.operation_genealogy
        && matches!(
            action,
            Action::DispatchOperation | Action::ReassignOperation
        )
        && args["operation"] == "assembly"
        && let Some(order_id) = args["work_order"].as_str()
        && state
            .orders
            .get(order_id)
            .is_some_and(|order| order.step == 1)
        && crate::wip::lots(&state.reports, order_id)
            .any(|lot| lot.inactive().is_none() && !lot.is_coated())
    {
        return Ok((error("COATING_REQUIRED"), false));
    }
    let mut response = if action == Action::ReceiveWorkOrderOutput {
        let order_id = args["work_order"].as_str().unwrap();
        let Some(order) = state.orders.get(order_id) else {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        };
        if let Some(code) = crate::quality::blocking(tx, run, order_id)? {
            return Ok((error(&code), false));
        }
        if held || order.hold_reason.is_some() {
            return Ok((error("MATERIAL_HELD"), false));
        }
        if order.phase != Phase::Complete || order.completion_confirmed != Some(true) {
            return Ok((error("COMPLETION_REQUIRED"), false));
        }
        if order.inspection.as_deref() != Some("pass") {
            return Ok((error("OUTPUT_NOT_RELEASED"), false));
        }
        crate::finished_output::receive(
            tx,
            run,
            &state.reports,
            args,
            cursor + 1,
            setup.order_quantity(order_id),
        )?
    } else if action == Action::MoveWip {
        let order_id = args["work_order"].as_str().unwrap();
        let Some(order) = state.orders.get(order_id) else {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        };
        if !matches!(
            order.phase,
            Phase::Ready | Phase::Dispatched | Phase::Running | Phase::Paused
        ) || order.step != 1
        {
            return Ok((error("WIP_DESTINATION_NOT_ELIGIBLE"), false));
        }
        crate::wip::move_lot(
            tx,
            run,
            order_id,
            order.hold_reason.is_some(),
            &mut state.reports,
            args,
            cursor + 1,
        )?
    } else if action == Action::CompleteCoating {
        let order_id = args["work_order"].as_str().unwrap();
        let Some(order) = state.orders.get(order_id) else {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        };
        if order.step != 1
            || !matches!(
                order.phase,
                Phase::Ready | Phase::Dispatched | Phase::Running | Phase::Paused
            )
        {
            return Ok((error("WIP_NOT_AVAILABLE"), false));
        }
        crate::wip::complete_coating(
            tx,
            run,
            &mut state.reports,
            args,
            cursor + 1,
            order.hold_reason.is_some(),
        )?
    } else if action == Action::ConsolidateWip {
        let order_id = args["work_order"].as_str().unwrap();
        let Some(order) = state.orders.get(order_id) else {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        };
        if matches!(
            order.phase,
            Phase::Complete | Phase::Closed | Phase::Cancelled
        ) {
            return Ok((error("WIP_NOT_AVAILABLE"), false));
        }
        crate::wip::consolidate(
            tx,
            run,
            &mut state.reports,
            args,
            cursor + 1,
            order.hold_reason.is_some(),
        )?
    } else if matches!(action, Action::SplitWip | Action::MergeWip) {
        let order_id = args["work_order"].as_str().unwrap();
        let Some(order) = state.orders.get(order_id) else {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        };
        if matches!(
            order.phase,
            Phase::Complete | Phase::Closed | Phase::Cancelled
        ) {
            return Ok((error("WIP_NOT_AVAILABLE"), false));
        }
        crate::wip::partition_lot(
            tx,
            run,
            &mut state.reports,
            args,
            cursor + 1,
            action,
            order.hold_reason.is_some(),
        )?
    } else if action == Action::ReverseWipMovement {
        let order = args["work_order"].as_str().unwrap();
        if !state.orders.contains_key(order) {
            return Ok((error("WORK_ORDER_NOT_FOUND"), false));
        }
        crate::wip::reverse_lot(order, &mut state.reports, args, cursor + 1)
    } else if action == Action::ReviseRoute {
        let version = args["route_version"].as_str().unwrap();
        if state.work_centers.is_some()
            && (version == state.route_version
                || state
                    .prior_route_versions
                    .iter()
                    .any(|previous| previous == version))
        {
            return Ok((error("ROUTE_VERSION_EXISTS"), false));
        }
        if let Some(centers) = args.get("work_centers") {
            if state.work_centers.is_none() {
                return Ok((error("INVALID_ARGUMENT"), false));
            }
            let centers: [String; 3] = serde_json::from_value(centers.clone())?;
            if !centers.iter().all(|id| crate::scenario::identifier(id)) {
                return Ok((error("INVALID_ARGUMENT"), false));
            }
            state.work_centers = Some(centers);
        }
        if state.work_centers.is_some() {
            state.prior_route_versions.push(state.route_version.clone());
        }
        state.route_version = version.into();
        json!({"ok":true,"route_version":state.route_version})
    } else if action == Action::InspectUnits
        && setup
            .automatic_inspection
            .as_ref()
            .is_some_and(|inspection| inspection.quality_facts.is_some())
    {
        return Ok((error("INSPECTION_SCHEDULED"), false));
    } else if action == Action::SetEquipment {
        state.equipment_down = args["equipment_state"] == "down";
        state
            .ledger
            .push(json!({"kind":"equipment_state","equipment_state":args["equipment_state"]}));
        json!({"ok":true,"equipment_down":state.equipment_down})
    } else {
        apply(&mut state, held, setup, action, args, cursor + 1)
    };
    if response["ok"] != true {
        return Ok((response, false));
    }
    if action == Action::CloseWorkOrder {
        let order_id = args["work_order"].as_str().unwrap();
        let automatic_output = setup.automatic_inspection.is_some()
            && state.ledger.iter().any(|entry| {
                entry["kind"] == "finished_output_receipt" && entry["work_order"] == order_id
            });
        if (setup.finished_output_receipt || automatic_output)
            && state.orders[order_id].inspection.as_deref() != Some("scrap")
            && !crate::finished_output::settle(tx, run, order_id)?
        {
            return Ok((error("OUTPUT_RECEIPT_REQUIRED"), false));
        }
    }
    if action == Action::Disposition && args["result"] == "pass" {
        tx.execute(
            "DELETE FROM scenario_holds WHERE run=?1 AND batch=?2",
            params![run, LOT],
        )?;
    }
    if setup.issued_report_inputs
        && action == Action::CancelWorkOrder
        && has_operation_issue(
            tx,
            run,
            args["work_order"].as_str().unwrap(),
            MATERIAL_INPUT_OPERATION,
            false,
        )?
    {
        return Ok((error("ORDER_HAS_EXECUTION"), false));
    }
    if setup.issued_report_inputs
        && matches!(action, Action::StartOperation | Action::PostOperationReport)
    {
        let order = args["work_order"].as_str().unwrap();
        if let Some(code) = crate::quality::blocking(tx, run, order)? {
            return Ok((error(&code), false));
        }
        if args["operation"] == MATERIAL_INPUT_OPERATION {
            if action == Action::StartOperation
                && !has_operation_issue(tx, run, order, MATERIAL_INPUT_OPERATION, true)?
            {
                return Ok((error("MATERIAL_NOT_ISSUED"), false));
            }
            if action == Action::PostOperationReport {
                let inputs = match report_material_inputs(tx, run, &state.reports, order, args)? {
                    Ok(inputs) => inputs,
                    Err(code) => return Ok((error(code), false)),
                };
                let report = state.reports.last_mut().expect("successful report");
                report.material_inputs = inputs;
                response["report"] = json!(report);
            }
        } else if args.contains_key("material_inputs") {
            return Ok((error("INVALID_ARGUMENT"), false));
        }
    }
    if setup.wip_movements && matches!(action, Action::StartOperation | Action::PostOperationReport)
    {
        let order = args["work_order"].as_str().unwrap();
        if args["operation"] == crate::wip::DESTINATION {
            if action == Action::StartOperation {
                if !crate::wip::has_available(tx, run, &state.reports, order)? {
                    return Ok((error("WIP_NOT_AT_OPERATION"), false));
                }
            } else {
                let quantity = args["quantity"].as_u64().unwrap() as usize;
                let (inputs, serials) = match crate::wip::select_inputs(
                    tx,
                    run,
                    &state.reports,
                    order,
                    args,
                    quantity,
                )? {
                    Ok(inputs) => inputs,
                    Err(code) => return Ok((error(code), false)),
                };
                let report = state.reports.last_mut().expect("successful report");
                report.wip_inputs = inputs;
                report.serial_numbers = serials;
                response["report"] = json!(report);
            }
        } else if args.contains_key("wip_inputs") {
            return Ok((error("INVALID_ARGUMENT"), false));
        }
    }
    response["cursor"] = (cursor + 1).into();
    store(tx, run, &state)?;
    tx.execute(
        "UPDATE scenario_runs SET cursor=cursor+1 WHERE id=?1",
        [run],
    )?;
    tx.execute(
        "INSERT INTO scenario_requests VALUES (?1,?2,?3,?4)",
        params![run, key, request, response.to_string()],
    )?;
    Ok((response, true))
}

pub(crate) fn quality_lot_uses(
    tx: &Transaction<'_>,
    run: &str,
) -> anyhow::Result<BTreeMap<String, BTreeSet<String>>> {
    let raw: Option<String> = tx
        .query_row("SELECT state FROM mes_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(raw) = raw else {
        return Ok(BTreeMap::new());
    };
    let state: State = serde_json::from_str(&raw)?;
    let mut uses = BTreeMap::<String, BTreeSet<String>>::new();
    for report in state.reports.iter().filter(|report| !report.reversed) {
        for lot in report
            .batch
            .iter()
            .chain(report.material_inputs.iter().map(|input| &input.lot_id))
        {
            uses.entry(lot.clone())
                .or_default()
                .insert(report.order.clone());
        }
    }
    for (id, order) in state.orders {
        if let Some(lot) = order.batch {
            uses.entry(lot).or_default().insert(id);
        }
    }
    Ok(uses)
}

fn active_machining_reports<'a>(
    state: &'a State,
    order: &'a str,
) -> impl Iterator<Item = &'a Report> {
    state.reports.iter().filter(move |report| {
        report.order == order && report.step == 0 && !report.reversed && report.tool_setup.is_some()
    })
}

#[derive(Default, Serialize)]
pub(crate) struct FirstArticleContext {
    pub work_center: Option<String>,
    pub equipment_id: Option<String>,
    pub wip_batch_id: Option<String>,
}

pub(crate) fn first_article_context(
    tx: &Transaction<'_>,
    run: &str,
    report_id: &str,
    setup: &Setup,
) -> anyhow::Result<FirstArticleContext> {
    let raw: Option<String> = tx
        .query_row("SELECT state FROM mes_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(raw) = raw else {
        return Ok(FirstArticleContext::default());
    };
    let state: State = serde_json::from_str(&raw)?;
    let Some(report) = state
        .reports
        .iter()
        .find(|report| report.id == report_id && !report.reversed)
    else {
        return Ok(FirstArticleContext::default());
    };
    let center = report
        .tool_setup
        .as_ref()
        .map(|tool| tool.work_center.clone());
    // Resolve the assignment in effect when the report's tool was mounted.
    let assigned = report.tool_setup.as_ref().and_then(|tool| {
        state
            .ledger
            .iter()
            .rev()
            .find(|entry| {
                entry["work_order"] == report.order
                    && entry["operation"] == MATERIAL_INPUT_OPERATION
                    && entry["cursor"]
                        .as_i64()
                        .is_some_and(|cursor| cursor <= tool.cursor)
                    && matches!(
                        entry["kind"].as_str(),
                        Some(
                            "operation_dispatch"
                                | "operation_reassign"
                                | "operation_recovery_reassign"
                        )
                    )
            })
            .and_then(|entry| entry["device"].as_str())
            .map(str::to_owned)
    });
    let equipment = assigned.or_else(|| {
        center
            .as_ref()
            .and_then(|center| setup.devices_by_center.get(center))
            .filter(|devices| devices.len() == 1)
            .and_then(|devices| devices.first().cloned())
    });
    let wip_batch_id = setup
        .wip_movements
        .then(|| {
            crate::wip::lots(&state.reports, &report.order)
                .find(|lot| lot.id() == report.id)
                .map(|lot| lot.id().to_owned())
        })
        .flatten();
    Ok(FirstArticleContext {
        work_center: center,
        equipment_id: equipment,
        wip_batch_id,
    })
}

pub(crate) fn machining_quality_context(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    report_id: &str,
    wip_lots: bool,
) -> anyhow::Result<Option<Value>> {
    let saved: Option<String> = tx
        .query_row("SELECT state FROM mes_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(saved) = saved else {
        return Ok(None);
    };
    let state: State = serde_json::from_str(&saved)?;
    let Some(report) = state
        .reports
        .iter()
        .find(|report| report.order == order && report.id == report_id)
    else {
        return Ok(None);
    };
    let batch = wip_lots
        .then(|| {
            crate::wip::lots(&state.reports, order)
                .find(|lot| lot.id() == report_id)
                .map(|lot| lot.id())
        })
        .flatten();
    Ok(Some(
        json!({"work_order":order,"operation":ROUTE[0],"report_id":report_id,
        "equipment_id":state.report_equipment.get(report_id),"wip_batch_id":batch,
        "quantity":report.quantity}),
    ))
}

pub(crate) fn machining_inspection_kind(
    tx: &Transaction<'_>,
    run: &str,
    order: &str,
    report_id: &str,
) -> anyhow::Result<Option<&'static str>> {
    let stored: Option<String> = tx
        .query_row("SELECT state FROM mes_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let state: State = serde_json::from_str(&stored)?;
    let Some(report) =
        active_machining_reports(&state, order).find(|report| report.id == report_id)
    else {
        return Ok(None);
    };
    let setup = report.tool_setup.as_ref().unwrap().cursor;
    let first = active_machining_reports(&state, order)
        .find(|report| report.tool_setup.as_ref().unwrap().cursor == setup)
        .is_some_and(|first| first.id == report_id);
    Ok(Some(if first { "first_article" } else { "in_process" }))
}

fn release_blocker(
    phase: &Phase,
    stock: usize,
    required: usize,
    held: bool,
) -> Option<&'static str> {
    if *phase != Phase::Planned {
        Some("INVALID_STATE")
    } else if stock < required {
        Some("MATERIAL_SHORTAGE")
    } else if held {
        Some("MATERIAL_HELD")
    } else {
        None
    }
}

fn apply(
    state: &mut State,
    held: bool,
    setup: &Setup,
    action: Action,
    args: &Map<String, Value>,
    revision: i64,
) -> Value {
    let id = args["work_order"].as_str().unwrap();
    let stock = available_stock(state, setup, id);
    let assignment = args
        .get("work_center")
        .and_then(Value::as_str)
        .map_or(Ok(None), |center| {
            device_assignment(state, setup, center, id)
                .map(|device| device.map(str::to_owned))
                .map_err(str::to_owned)
        });
    let reverse_busy = matches!(
        action,
        Action::ReverseReport | Action::ReverseOperationReport
    ) && state.orders.get(id).is_some_and(|order| {
        order.phase == Phase::Ready
            && order.step.checked_sub(1).is_some_and(|step| {
                let center = order
                    .assigned_centers
                    .get(&step)
                    .map(String::as_str)
                    .or_else(|| {
                        operation_center(order, step)
                            .filter(|center| setup.devices_by_center.contains_key(*center))
                    });
                center.is_some_and(|center| {
                    let previous = order.assigned_devices.get(&step).map(String::as_str);
                    occupants(state, setup, center, id).any(|(_, occupied)| {
                        previous.is_none() || occupied.is_none() || occupied == previous
                    })
                })
            })
    });
    let Some(order) = state.orders.get_mut(id) else {
        return error("WORK_ORDER_NOT_FOUND");
    };
    if state.automatic_rework.contains_key(id)
        && matches!(action, Action::ReassignOperation | Action::CancelWorkOrder)
    {
        return error("REWORK_IN_PROGRESS");
    }
    if order.hold_reason.is_some()
        && !matches!(action, Action::ResumeWorkOrder | Action::CancelWorkOrder)
    {
        return error("WORK_ORDER_HELD");
    }
    if matches!(
        action,
        Action::DispatchOperation
            | Action::ReassignOperation
            | Action::SetOperationTool
            | Action::StartOperation
            | Action::PauseOperation
            | Action::ResumeOperation
            | Action::ReportOperation
            | Action::PostOperationReport
            | Action::CompleteOperation
    ) && ROUTE.get(order.step).copied() != args["operation"].as_str()
    {
        return error("OPERATION_OUT_OF_SEQUENCE");
    }
    let equipment_down = operation_down(setup, state.equipment_down, order, order.step);
    let recovering = setup.equipment_center.is_some()
        && order.step == 0
        && order.phase == Phase::Paused
        && equipment_down;
    match action {
        Action::HoldWorkOrder
            if matches!(
                order.phase,
                Phase::Ready | Phase::Dispatched | Phase::Running
            ) =>
        {
            let reason = args["reason"].as_str().unwrap();
            order.hold_reason = Some(reason.into());
            return json!({"ok":true,"work_order":id,"status":"held","hold_reason":reason});
        }
        Action::ResumeWorkOrder if order.hold_reason.is_some() => {
            if held {
                return error("QUALITY_HOLD");
            }
            if equipment_down
                && matches!(
                    order.phase,
                    Phase::Dispatched | Phase::Running | Phase::Paused
                )
            {
                return error("EQUIPMENT_UNAVAILABLE");
            }
            if !setup.issued_report_inputs
                && order.step == 0
                && stock < setup.order_quantity(id) - reported_quantity(&state.reports, id, 0)
            {
                return error("MATERIAL_SHORTAGE");
            }
            order.hold_reason = None;
            return json!({"ok":true,"work_order":id,"status":order.phase});
        }
        Action::CancelWorkOrder if !matches!(order.phase, Phase::Closed | Phase::Cancelled) => {
            if !matches!(
                order.phase,
                Phase::Planned | Phase::Ready | Phase::Dispatched
            ) || order.batch.is_some()
                || order.step > 0
                || state.reports.iter().any(|report| report.order == id)
            {
                return error("ORDER_HAS_EXECUTION");
            }
            let reason = args["reason"].as_str().unwrap();
            order.phase = Phase::Cancelled;
            order.hold_reason = None;
            order.cancel_reason = Some(reason.into());
            return json!({"ok":true,"work_order":id,"status":"cancelled","cancel_reason":reason});
        }
        Action::CompleteWorkOrder | Action::CloseWorkOrder if order.phase == Phase::Complete => {
            if order.inspection.as_deref() == Some("fail")
                || (held && order.inspection.as_deref() != Some("scrap"))
            {
                return error("QUALITY_HOLD");
            }
            if action == Action::CompleteWorkOrder && order.completion_confirmed.is_none() {
                order.completion_confirmed = Some(true);
                return json!({"ok":true,"work_order":id,"status":"completed"});
            }
            if action == Action::CloseWorkOrder {
                if order.completion_confirmed.is_none() {
                    return error("COMPLETION_REQUIRED");
                }
                order.phase = Phase::Closed;
                return json!({"ok":true,"work_order":id,"status":"closed"});
            }
            return error("INVALID_STATE");
        }
        Action::ReleaseOrder | Action::ReleaseWorkOrder => {
            if let Some(code) = release_blocker(&order.phase, stock, setup.order_quantity(id), held)
            {
                return if code == "MATERIAL_SHORTAGE" {
                    shortage_for(setup.order_quantity(id), stock)
                } else {
                    error(code)
                };
            }
            order.route_version = Some(state.route_version.clone());
            order.work_centers = state.work_centers.clone();
            order.phase = Phase::Ready;
            if action == Action::ReleaseWorkOrder {
                let mut snapshot = json!({"route_version":order.route_version});
                if let Some(centers) = &order.work_centers {
                    snapshot["work_centers"] = json!(centers);
                    snapshot["operations"] = json!(ROUTE);
                }
                return json!({"ok":true,"work_order":id,"status":"released","snapshot":snapshot});
            }
        }
        Action::SetDispatchPriority
            if matches!(
                order.phase,
                Phase::Planned | Phase::Ready | Phase::Dispatched
            ) =>
        {
            order.priority = args["priority"].as_u64().unwrap();
            return json!({"ok":true,"work_order":id,"priority":order.priority});
        }
        Action::DispatchOperation | Action::ReassignOperation
            if (action == Action::DispatchOperation && order.phase == Phase::Ready)
                || (action == Action::ReassignOperation
                    && (order.phase == Phase::Dispatched || recovering)
                    && !setup.alternate_centers.is_empty()) =>
        {
            if let Some(centers) = &order.work_centers {
                let primary = &centers[order.step];
                let center = args
                    .get("work_center")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !eligible_center(setup, primary, center) {
                    return json!({"ok":false,"code":"WORK_CENTER_MISMATCH","required_work_center":primary});
                }
                if setup.strict_dispatch {
                    if held {
                        return error("QUALITY_HOLD");
                    }
                    if center_down(setup, state.equipment_down, Some(center)) && order.step < 2 {
                        return error("EQUIPMENT_UNAVAILABLE");
                    }
                    if !setup.issued_report_inputs
                        && order.step == 0
                        && stock
                            < setup.order_quantity(id) - reported_quantity(&state.reports, id, 0)
                    {
                        return error("MATERIAL_SHORTAGE");
                    }
                }
                let previous_center = operation_center(order, order.step).map(str::to_owned);
                let mut device = None;
                if !setup.alternate_centers.is_empty()
                    || setup.devices_by_center.contains_key(center)
                {
                    match assignment {
                        Ok(assigned) => device = assigned,
                        Err(owner) => {
                            return json!({"ok":false,"code":"RESOURCE_BUSY","occupied_by":owner});
                        }
                    }
                    if action == Action::ReassignOperation
                        && order
                            .assigned_centers
                            .get(&order.step)
                            .is_some_and(|assigned| assigned == center)
                    {
                        return error("INVALID_STATE");
                    }
                    order.assigned_centers.insert(order.step, center.into());
                    match &device {
                        Some(device) => {
                            order.assigned_devices.insert(order.step, device.clone());
                        }
                        None => {
                            order.assigned_devices.remove(&order.step);
                        }
                    }
                    if order.step == 0 {
                        order.tool_setup = None;
                    }
                }
                let kind = if recovering {
                    "operation_recovery_reassign"
                } else if action == Action::ReassignOperation {
                    "operation_reassign"
                } else {
                    "operation_dispatch"
                };
                let mut entry = json!({"kind":kind,"work_order":id,
                    "operation":ROUTE[order.step],"work_center":center,"route_version":order.route_version,"cursor":revision});
                if let Some(device) = device {
                    entry["device"] = json!(device);
                }
                if recovering {
                    entry["previous_work_center"] = json!(previous_center);
                }
                state.ledger.push(entry);
            } else if args.contains_key("work_center") {
                return error("INVALID_ARGUMENT");
            }
            if !recovering {
                order.phase = Phase::Dispatched;
            }
        }
        Action::IssueMaterial if order.phase == Phase::Dispatched && order.step == 0 => {
            if args["batch"] != LOT {
                return error("MATERIAL_NOT_FOUND");
            }
            if held {
                return error("MATERIAL_HELD");
            }
            if stock < setup.order_quantity(id) {
                return shortage_for(setup.order_quantity(id), stock);
            }
            order.batch = Some(LOT.into());
        }
        Action::SetOperationTool if matches!(order.phase, Phase::Dispatched | Phase::Paused) => {
            let tool = args["tool_id"].as_str().unwrap();
            let reason = args["reason"].as_str().unwrap();
            if !crate::scenario::identifier(tool) || reason.trim().is_empty() {
                return error("INVALID_ARGUMENT");
            }
            if equipment_down {
                return error("EQUIPMENT_UNAVAILABLE");
            }
            let Some(center) = order.assigned_centers.get(&order.step) else {
                return error("INVALID_STATE");
            };
            if !setup
                .qualified_tools
                .get(center)
                .is_some_and(|tools| tools.iter().any(|id| id == tool))
            {
                return error("TOOL_NOT_QUALIFIED");
            }
            order.tool_setup = Some(ToolSetup {
                work_center: center.clone(),
                tool_id: tool.to_owned(),
                reason: reason.to_owned(),
                cursor: revision,
            });
            state
                .ledger
                .push(json!({"kind":"operation_tool_setup","work_order":id,
                "operation":MATERIAL_INPUT_OPERATION,"tool_setup":order.tool_setup}));
            return json!({"ok":true,"work_order":id,"operation":MATERIAL_INPUT_OPERATION,"tool_setup":order.tool_setup});
        }
        Action::PauseOperation if order.phase == Phase::Running => {
            order.phase = Phase::Paused;
            state.ledger.push(
                json!({"kind":"operation_pause","work_order":id,"operation":ROUTE[order.step],
                "reason":args["reason"],"cursor":revision}),
            );
        }
        Action::ResumeOperation if order.phase == Phase::Paused => {
            if order.step == 0 && !setup.qualified_tools.is_empty() && order.tool_setup.is_none() {
                return error("TOOL_SETUP_REQUIRED");
            }
            if held {
                return error("QUALITY_HOLD");
            }
            if equipment_down {
                return error("EQUIPMENT_UNAVAILABLE");
            }
            if !setup.issued_report_inputs
                && order.step == 0
                && stock < setup.order_quantity(id) - reported_quantity(&state.reports, id, 0)
            {
                return error("MATERIAL_SHORTAGE");
            }
            order.phase = Phase::Running;
            state.ledger.push(json!({"kind":"operation_resume","work_order":id,"operation":ROUTE[order.step],"cursor":revision}));
        }
        Action::StartOperation if order.phase == Phase::Dispatched => {
            if order.step == 0 && !setup.qualified_tools.is_empty() && order.tool_setup.is_none() {
                return error("TOOL_SETUP_REQUIRED");
            }
            if equipment_down {
                return error("EQUIPMENT_UNAVAILABLE");
            }
            if !setup.issued_report_inputs && order.batch.is_none() {
                return error("MATERIAL_NOT_ISSUED");
            }
            if held {
                return error("MATERIAL_HELD");
            }
            if order.step == 2 {
                return error("USE_INSPECTION");
            }
            order.phase = Phase::Running;
        }
        Action::ReportOperation | Action::PostOperationReport if order.phase == Phase::Running => {
            if order.step == 0 && !setup.qualified_tools.is_empty() && order.tool_setup.is_none() {
                return error("TOOL_SETUP_REQUIRED");
            }
            if setup.equipment_events && equipment_down {
                return error("EQUIPMENT_UNAVAILABLE");
            }
            if held {
                return error("MATERIAL_HELD");
            }
            let completed = reported_quantity(&state.reports, id, order.step);
            let remaining = setup.order_quantity(id) - completed;
            let quantity = args
                .get("quantity")
                .and_then(Value::as_u64)
                .map_or(remaining, |value| value as usize);
            if quantity > remaining {
                return json!({"ok":false,"code":"REPORT_EXCEEDS_REMAINING","remaining":remaining});
            }
            if !setup.issued_report_inputs && order.step == 0 && stock < quantity {
                return shortage_for(quantity, stock);
            }
            let serial_numbers = if order.step == 0 {
                let used: usize = state
                    .reports
                    .iter()
                    .filter(|report| {
                        report.order == id && report.step == 0 && report.wip_sources.is_empty()
                    })
                    .map(|report| report.quantity)
                    .sum();
                (used + 1..=used + quantity)
                    .map(|n| format!("{id}-{n:02}"))
                    .collect()
            } else {
                vec![]
            };
            let report = Report {
                id: format!("report-{revision}"),
                order: id.into(),
                step: order.step,
                quantity,
                batch: order.batch.clone(),
                reversed: false,
                serial_numbers,
                components: BTreeMap::new(),
                material_inputs: Vec::new(),
                material_input_serials: Default::default(),
                rework: false,
                wip_move: None,
                wip_movement_reversals: Vec::new(),
                wip_partitions: Vec::new(),
                wip_inputs: Vec::new(),
                wip_sources: Vec::new(),
                consolidated_into: None,
                coating: None,
                tool_setup: (order.step == 0)
                    .then(|| order.tool_setup.clone())
                    .flatten(),
            };
            if order.step == 0 {
                if setup.first_article_facts
                    && let Some(device) = order.assigned_devices.get(&0)
                {
                    state
                        .report_equipment
                        .insert(report.id.clone(), device.clone());
                }
                order.units.extend(report.serial_numbers.iter().cloned());
                if !setup.issued_report_inputs {
                    state.stock -= quantity;
                    state.ledger.push(json!({"kind":"consumption","report_id":report.id,"batch":LOT,"delta":-(quantity as i64),"cursor":revision}));
                }
            }
            let outstanding = remaining - quantity;
            if outstanding == 0 && action == Action::ReportOperation {
                if order.step == 0 {
                    state.machining_minutes_remaining.remove(id);
                } else if order.step == 1 {
                    state.assembly_minutes_remaining.remove(id);
                }
                order.step += 1;
                order.phase = Phase::Ready;
            }
            let response = json!({"ok":true,"report":report,"serial_numbers":order.units,
                "reported_quantity":completed+quantity,"remaining":outstanding});
            state.reports.push(report);
            return response;
        }
        Action::CompleteOperation if order.phase == Phase::Running => {
            if setup.equipment_events && equipment_down {
                return error("EQUIPMENT_UNAVAILABLE");
            }
            if held {
                return error("MATERIAL_HELD");
            }
            let remaining =
                setup.order_quantity(id) - reported_quantity(&state.reports, id, order.step);
            if remaining > 0 {
                return json!({"ok":false,"code":"OPERATION_QUANTITY_INCOMPLETE","remaining":remaining});
            }
            let operation = ROUTE[order.step];
            state.ledger.push(json!({"kind":"operation_complete","work_order":id,"operation":operation,"cursor":revision}));
            if order.step == 0 {
                state.machining_minutes_remaining.remove(id);
            } else if order.step == 1 {
                state.assembly_minutes_remaining.remove(id);
            }
            order.step += 1;
            order.phase = Phase::Ready;
            return json!({"ok":true,"work_order":id,"operation":operation,"status":"completed"});
        }
        Action::InspectUnits if order.phase == Phase::Dispatched && order.step == 2 => {
            if held {
                return error("MATERIAL_HELD");
            }
            state.inspection_minutes_remaining.remove(id);
            order.inspection = Some(args["result"].as_str().unwrap().into());
            order.phase = Phase::Complete;
            state
                .ledger
                .push(json!({"kind":"inspection","order":id,"result":args["result"]}));
        }
        Action::Disposition
            if order.phase == Phase::Complete
                && (order.inspection.as_deref() == Some("fail") || held) =>
        {
            order.inspection = Some(args["result"].as_str().unwrap().into());
            state.ledger.push(json!({"kind":"disposition","order":id,"result":args["result"],"reason":args["reason"]}));
        }
        Action::CloseOrder if order.phase == Phase::Complete => {
            if order.inspection.as_deref() == Some("fail")
                || (held && order.inspection.as_deref() != Some("scrap"))
            {
                return error("QUALITY_HOLD");
            }
            order.phase = Phase::Closed;
        }
        Action::ReverseReport | Action::ReverseOperationReport => {
            if action == Action::ReverseReport
                && !matches!(order.phase, Phase::Ready | Phase::Running)
            {
                return error("INVALID_STATE");
            }
            let Some(index) = state
                .reports
                .iter()
                .position(|report| report.id == args["report_id"] && report.order == id)
            else {
                return error("REPORT_NOT_FOUND");
            };
            let report = &state.reports[index];
            let same_step = order.phase == Phase::Running && order.step == report.step;
            let previous_step = order.phase == Phase::Ready && order.step == report.step + 1;
            let later_report = state.reports[index + 1..]
                .iter()
                .any(|later| later.order == id && later.step == report.step && !later.reversed);
            if report.reversed
                || !report.wip_sources.is_empty()
                || report.consolidated_into.is_some()
                || crate::wip::active_partition(report).is_some()
                || report.wip_move.is_some()
                || !(same_step || previous_step)
                || later_report
            {
                return error("REPORT_HAS_DEPENDENCIES");
            }
            if reverse_busy {
                return error("RESOURCE_BUSY");
            }
            let report = &mut state.reports[index];
            let delta = if report.step == 0 {
                order.units.truncate(order.units.len() - report.quantity);
                if setup.issued_report_inputs {
                    0
                } else {
                    state.stock += report.quantity;
                    report.quantity
                }
            } else {
                0
            };
            state
                .ledger
                .push(json!({"kind":"reversal","report_id":report.id,
                "reason":args["reason"],"batch":report.batch,"delta":delta,"cursor":revision}));
            report.reversed = true;
            order.step = report.step;
            order.phase = Phase::Running;
            if action == Action::ReverseOperationReport {
                return json!({"ok":true,"work_order":id,"report_id":report.id,"reversed":true});
            }
        }
        _ => return error("INVALID_STATE"),
    }
    json!({"ok":true,"work_order":id,"state":order})
}

fn reported_quantity(reports: &[Report], order: &str, step: usize) -> usize {
    reports
        .iter()
        .filter(|report| {
            report.order == order
                && report.step == step
                && !report.reversed
                && report.wip_sources.is_empty()
        })
        .map(|report| report.quantity)
        .sum()
}

fn shortage_for(required: usize, on_hand: usize) -> Value {
    json!({"ok":false,"code":"MATERIAL_SHORTAGE","batch":LOT,"missing":required-on_hand,"location":"RAW-01"})
}

pub(crate) struct PlanningOrder {
    pub id: String,
    pub priority: u64,
    pub quantity: usize,
    pub phase: &'static str,
    pub inspection: Option<String>,
    pub released_at: Option<u64>,
    pub qualified_at: Option<u64>,
    pub unqualified_at: Option<u64>,
    pub operation_centers: [Option<String>; ROUTE.len()],
    pub assembly_completed_at: Option<u64>,
    pub on_final_inspection: bool,
}

impl PlanningOrder {
    pub(crate) fn scrapped(&self) -> bool {
        self.inspection.as_deref() == Some("scrap")
    }

    /// Final quality decision recorded and no work left. Cancelled orders are not finished.
    pub(crate) fn finished(&self) -> bool {
        (self.scrapped() || self.inspection.as_deref() == Some("pass"))
            && matches!(self.phase, "complete" | "closed")
    }
}

pub(crate) struct WarehouseRaw {
    pub on_hand: i64,
    pub reserved: i64,
    pub quality_held: i64,
    pub held: bool,
    pub ledger: Vec<Value>,
}

fn raw_held(tx: &Transaction<'_>, run: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM stock_effective_lot_holds WHERE run=?1 AND batch=?2)",
        params![run, LOT],
        |row| row.get(0),
    )
}

pub(crate) fn warehouse_raw(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
) -> anyhow::Result<WarehouseRaw> {
    let state = load(tx, run, setup, orders)?;
    let held = raw_held(tx, run)?;
    let on_hand = state.stock as i64 * 1000;
    let reserved = legacy_reserved_stock(&state, setup, "") as i64 * 1000;
    Ok(WarehouseRaw {
        on_hand,
        reserved,
        held,
        quality_held: if held { (on_hand - reserved).max(0) } else { 0 },
        ledger: state.ledger,
    })
}

pub(crate) struct WarehouseReadiness {
    pub issued: i64,
    pub own_reserved: i64,
    pub available: i64,
    pub quality_held: i64,
}

pub(crate) struct WarehouseOrder {
    pub id: String,
    pub priority: u64,
    pub planned: i64,
    pub frozen: bool,
    pub legacy: Option<WarehouseReadiness>,
}

pub(crate) fn warehouse_orders(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
) -> anyhow::Result<Vec<WarehouseOrder>> {
    let state = load(tx, run, setup, orders)?;
    let mut frozen = BTreeSet::new();
    let mut query = tx.prepare("SELECT work_order FROM order_definition_snapshots WHERE run=?1")?;
    for id in query.query_map([run], |row| row.get::<_, String>(0))? {
        frozen.insert(id?);
    }
    let held = raw_held(tx, run)?;
    let on_hand = state.stock as i64 * 1000;
    let reserved = legacy_reserved_stock(&state, setup, "") as i64 * 1000;
    let quality_held = if held { (on_hand - reserved).max(0) } else { 0 };
    let available = on_hand - reserved - quality_held;
    let mut candidates = Vec::new();
    for (id, order) in &state.orders {
        if matches!(
            order.phase,
            Phase::Cancelled | Phase::Complete | Phase::Closed
        ) {
            continue;
        }
        let planned = setup.order_quantity(id) as i64;
        let issued = reported_quantity(&state.reports, id, 0) as i64 * 1000;
        let legacy = (setup.auto_start_arrivals
            && arrival_sequence(id).is_some()
            && order.step == 0)
            .then(|| WarehouseReadiness {
                issued,
                own_reserved: if !held && order.batch.as_deref() == Some(LOT) {
                    planned * 1000 - issued
                } else {
                    0
                },
                available,
                quality_held,
            });
        candidates.push(WarehouseOrder {
            id: id.clone(),
            priority: order.priority,
            planned,
            frozen: frozen.contains(id),
            legacy,
        });
    }
    Ok(candidates)
}

pub(crate) fn planning_orders(
    tx: &Transaction<'_>,
    run: &str,
    setup: &Setup,
    orders: &[String],
) -> anyhow::Result<Vec<PlanningOrder>> {
    let state = load(tx, run, setup, orders)?;
    let mut released = BTreeMap::new();
    let mut assembled = BTreeMap::new();
    let mut qualified = BTreeMap::new();
    let mut unqualified = BTreeMap::new();
    for entry in &state.ledger {
        let (Some(id), Some(minute)) = (entry["work_order"].as_str(), entry["minute"].as_u64())
        else {
            continue;
        };
        match entry["kind"].as_str() {
            Some("work_order_release") => {
                released.entry(id).or_insert(minute);
            }
            Some("operation_complete") if entry["operation"] == ROUTE[1] => {
                assembled.insert(id, minute);
            }
            Some("finished_output_receipt") => {
                qualified.entry(id).or_insert(minute);
            }
            Some("disposition") if entry["result"] == "scrap" => {
                unqualified.entry(id).or_insert(minute);
            }
            _ => {}
        }
    }
    Ok(state
        .orders
        .into_iter()
        .map(|(id, order)| {
            let phase = match order.phase {
                Phase::Planned => "planned",
                Phase::Ready => "ready",
                Phase::Dispatched => "dispatched",
                Phase::Running => "running",
                Phase::Paused => "paused",
                Phase::Complete => "complete",
                Phase::Closed => "closed",
                Phase::Cancelled => "cancelled",
            };
            PlanningOrder {
                operation_centers: std::array::from_fn(|step| {
                    operation_center(&order, step).map(str::to_owned)
                }),
                assembly_completed_at: assembled.get(id.as_str()).copied(),
                priority: order.priority,
                quantity: setup.order_quantity(&id),
                phase,
                released_at: released.get(id.as_str()).copied(),
                qualified_at: qualified.get(id.as_str()).copied(),
                unqualified_at: unqualified.get(id.as_str()).copied(),
                inspection: order.inspection,
                on_final_inspection: setup.automatic_inspection.is_some()
                    && order.work_centers.is_some()
                    && order.step == 2
                    && !matches!(order.phase, Phase::Planned | Phase::Cancelled),
                id,
            }
        })
        .collect())
}
