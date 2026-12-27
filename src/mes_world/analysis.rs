//! Optional analysis descriptors for the 18 desktop reads and shift capacity.
//! Operation ids stay the card ids. A single read is not a complete analysis.

use serde_json::{Value, json};

use super::{
    DESKTOP_OPERATIONS, ENERGY_EFFICIENCY, EQUIPMENT_LOSSES, INVENTORY_OPERATIONS,
    LEAN_VALUE_STREAM, LOT_GENEALOGY, PROCESS_SERIES, QUALITY_MEASUREMENTS, QUALITY_SPC,
    QUALITY_YIELD, SHIFT_ATTAINMENT, SHIFT_CAPACITY,
};

pub const CONTRACT: &str = "analysis_read@1";

pub fn attach(operation: &mut Value) {
    let Some(id) = operation.get("id").and_then(Value::as_str) else {
        return;
    };
    if id != SHIFT_CAPACITY
        && id != LEAN_VALUE_STREAM
        && id != SHIFT_ATTAINMENT
        && id != EQUIPMENT_LOSSES
        && id != QUALITY_YIELD
        && id != INVENTORY_OPERATIONS
        && id != QUALITY_MEASUREMENTS
        && id != PROCESS_SERIES
        && id != LOT_GENEALOGY
        && id != QUALITY_SPC
        && id != ENERGY_EFFICIENCY
        && !DESKTOP_OPERATIONS.iter().any(|entry| entry.id == id)
    {
        return;
    }
    let parameters = operation
        .get("parameters")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let fields = operation
        .get("fields")
        .cloned()
        .unwrap_or_else(|| json!([]));
    operation["analysis"] = describe(id, &parameters, &fields);
}

fn describe(id: &str, parameters: &Value, fields: &Value) -> Value {
    let required = parameters
        .as_array()
        .into_iter()
        .flatten()
        .filter(|parameter| parameter["required"] == true)
        .filter_map(|parameter| parameter["name"].as_str())
        .collect::<Vec<_>>();
    let mut analysis = json!({
        "contract": CONTRACT,
        "question": question(id),
        "grain": grain(id),
        "required_parameters": required,
        "outputs": "fields",
        "evidence": evidence(id),
        "pagination": pagination(fields),
        "complete_analysis": false,
        "authorization": "discovery_status"
    });
    if analysis["evidence"] == json!([]) {
        analysis["evidence"] = json!("fields");
    }
    analysis
}

fn question(id: &str) -> &'static str {
    match id {
        "mes.equipment.read_overview" => "当前设备状态、效率和待处理异常是什么",
        "mes.equipment.read_state_intervals" => "设备在窗口内经历了哪些状态区间",
        "mes.quality.read_overview" => "窗口内检验结果和返工实绩是什么",
        "mes.quality.read_cohort" => "检验结果按阶段和日期如何分组",
        "mes.quality.read_disposition_queue" => "哪些工单仍待质量处置",
        "mes.quality.read_observation" => "指定工单有哪些检验和处置记录",
        "mes.quality.read_batch_impact" => "哪些批次受到质量影响",
        "mes.warehouse.read_overview" => "当前库存按单位如何汇总",
        "mes.warehouse.read_stock_position" => "物料可发数量和批次是什么",
        "mes.warehouse.read_inventory_window" => "窗口内收发存是否对得上账面",
        "mes.warehouse.read_material_readiness" => "指定工单的物料是否齐套",
        "mes.warehouse.read_inventory_cycle_count" => "盘点差异是多少",
        "mes.planning.read_overview" => "计划交付和超期情况如何",
        "mes.planning.read_orders" => "计划工单队列里有哪些在制和待交工单",
        "mes.planning.read_changes" => "指定工单发生过哪些交期或优先级变更",
        "mes.production.read_trend" => "已提交产量和在制如何随时间变化",
        "mes.lean.read_overview" => "等待和流动时间主要耗在哪里",
        "mes.lean.read_work_order_flow" => "指定工单各阶段用了多少流动时间",
        SHIFT_CAPACITY => "该产线班次的需求、节拍、设备和人员能否支撑计划",
        LEAN_VALUE_STREAM => "窗口内价值流时间、需求节拍和瓶颈证据是什么",
        SHIFT_ATTAINMENT => "该产线班次的计划达成、小时进度和交付偏差是什么",
        EQUIPMENT_LOSSES => "窗口内设备效率损失、故障恢复和未恢复事件是什么",
        QUALITY_YIELD => "窗口内缺陷分布、DPU、DPMO 和可比工序滚动良率是什么",
        INVENTORY_OPERATIONS => "窗口内库存周转、消耗分类、呆滞和缺料是什么",
        QUALITY_MEASUREMENTS => "窗口内连续测量、规格分段和量具研究是什么",
        LOT_GENEALOGY => "批次上下游、受影响工单和来料不合格件是什么",
        QUALITY_SPC => "窗口内控制图、过程能力和同口径对比是什么",
        ENERGY_EFFICIENCY => "窗口内能耗、峰值负荷、单位良品消耗和成本边界是什么",
        _ => "读取已授权的制造事实",
    }
}

fn grain(id: &str) -> &'static str {
    match id {
        SHIFT_CAPACITY | SHIFT_ATTAINMENT => "产线、班次和本站开始日期",
        LEAN_VALUE_STREAM => "站点与查询窗口",
        EQUIPMENT_LOSSES => "站点、设备和查询窗口",
        QUALITY_YIELD => "站点、工序、设备和查询窗口",
        INVENTORY_OPERATIONS => "站点、物料、库位与查询窗口",
        QUALITY_MEASUREMENTS => "站点、特性、工单和查询窗口",
        LOT_GENEALOGY => "站点、批次与当前已提交水位",
        QUALITY_SPC => "站点、特性、工单和查询窗口",
        ENERGY_EFFICIENCY => "站点、设备和查询窗口",
        "mes.quality.read_observation"
        | "mes.warehouse.read_material_readiness"
        | "mes.planning.read_changes"
        | "mes.lean.read_work_order_flow" => "指定工单",
        "mes.equipment.read_state_intervals"
        | "mes.quality.read_overview"
        | "mes.quality.read_cohort"
        | "mes.warehouse.read_inventory_window"
        | "mes.production.read_trend" => "站点与查询窗口",
        _ => "站点与当前已提交水位",
    }
}

fn evidence(id: &str) -> Value {
    let mut rules = Vec::new();
    if matches!(id, "mes.quality.read_overview" | "mes.quality.read_cohort") {
        for path in [
            "rework.quantity",
            "rework.attempts",
            "rework.occupation_minutes",
        ] {
            rules.push(json!({
                "path": path,
                "coverage": "rework.coverage",
                "available": "AUTOMATIC_FINAL_INSPECTION",
                "unavailable": "REWORK_FACTS_UNAVAILABLE",
                "missing": null,
                "zero_is_measured": true
            }));
        }
    }
    if id == SHIFT_CAPACITY {
        rules.push(json!({
            "path": "personnel",
            "missing": "omitted_or_null",
            "null_means": "未登记班组人数或资格时不把产能当成已核实"
        }));
    }
    if id == QUALITY_MEASUREMENTS {
        rules.push(json!({
            "path": "merged",
            "missing": null,
            "null_means": "缺少单位或单位不能追溯转换时不合并测量"
        }));
        rules.push(json!({
            "path": "msa.components",
            "missing": null,
            "null_means": "研究不平衡，或缺少试次、评价人、校准信息时只保留原始记录"
        }));
        rules.push(json!({
            "path": "measurement_count",
            "missing": null,
            "null_means": "只有二值检验、没有连续读数时不从合格标志反推",
            "zero_is_measured": true
        }));
    }
    if id == QUALITY_SPC {
        rules.push(json!({
            "path": "capability.cp",
            "missing": null,
            "null_means": "样本不足、零方差、混合规格、缺规格或组内波动不可得时不计算能力指数"
        }));
        rules.push(json!({
            "path": "capability.certified",
            "missing": false,
            "null_means": "本读取不发布过程合格认证"
        }));
        rules.push(json!({
            "path": "measurement_count",
            "missing": null,
            "null_means": "只有二值检验、没有连续读数时不从合格标志反推",
            "zero_is_measured": true
        }));
    }
    if id == QUALITY_YIELD {
        rules.push(json!({
            "path": "dpmo",
            "missing": null,
            "null_means": "缺少适用机会数时不计算 DPMO，也不转换西格玛等级"
        }));
        rules.push(json!({
            "path": "phenomena",
            "missing": null,
            "null_means": "未登记缺陷现象字典或窗口内无首次检验，不表示没有缺陷",
            "zero_is_measured": true
        }));
        rules.push(json!({
            "path": "rty",
            "missing": null,
            "null_means": "工序路线不可比或首过证据不足时不连乘"
        }));
        rules.push(json!({
            "path": "dpu",
            "missing": null,
            "null_means": "窗口内无受检件时不计算 DPU",
            "zero_is_measured": true
        }));
    }
    if id == SHIFT_ATTAINMENT {
        rules.push(json!({
            "path": "otif",
            "missing": null,
            "null_means": "缺少订单行、承诺日期、足量交付或签收依据时不计算客户 OTIF"
        }));
        rules.push(json!({
            "path": "attainment_rate",
            "missing": null,
            "null_means": "计划量为零时不计算达成率",
            "zero_is_measured": true
        }));
    }
    json!(rules)
}

fn pagination(fields: &Value) -> Value {
    fields
        .as_array()
        .into_iter()
        .flatten()
        .find(|field| matches!(field["name"].as_str(), Some("next_cursor" | "next_offset")))
        .map(|field| field["name"].clone())
        .unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analysis_descriptor_reuses_card_parameters_and_stays_incomplete() {
        let mut operation = json!({
            "id": "mes.quality.read_overview",
            "parameters": [
                {"name": "from_minute", "required": true},
                {"name": "limit", "required": false}
            ],
            "fields": [
                {"name": "committed_minute", "type": "integer", "nullable": false, "unit": "run_virtual_minute"},
                {"name": "next_offset", "type": "integer", "nullable": true, "null_means": "已到末页"},
                {"name": "rework.quantity", "type": "integer", "nullable": true}
            ]
        });
        attach(&mut operation);
        let analysis = &operation["analysis"];
        assert_eq!(analysis["contract"], CONTRACT);
        assert_eq!(analysis["required_parameters"], json!(["from_minute"]));
        assert_eq!(analysis["complete_analysis"], false);
        assert_eq!(analysis["pagination"], "next_offset");
        assert_eq!(analysis["outputs"], "fields");
        assert_eq!(analysis["evidence"][0]["path"], "rework.quantity");
        assert!(analysis["evidence"].as_array().unwrap().iter().any(|rule| {
            rule["path"] == "rework.quantity" && rule["unavailable"] == "REWORK_FACTS_UNAVAILABLE"
        }));
    }
}
