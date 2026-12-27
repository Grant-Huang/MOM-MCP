//! Business result metadata for the bound-run World Card.
use serde_json::{Value, json};

use super::{CALENDAR, DELAY, SHIFT_ATTAINMENT, SHIFT_CAPACITY, field};

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Int,
    Number,
    Bool,
    Array,
    Object,
    Minute,
    Duration,
    FractionalMinutes,
    FractionalSeconds,
    Days,
    Ratio,
    Timestamp,
}

use Kind::*;

type Definition = (&'static str, Kind, &'static str);

#[derive(Default)]
struct Fields(Vec<Value>);

impl Fields {
    fn add(&mut self, prefix: &str, entries: &[Definition]) {
        self.extend(prefix, entries, None);
    }

    fn nullable(&mut self, prefix: &str, entries: &[Definition], reason: &str) {
        self.extend(prefix, entries, Some(reason));
    }

    fn extend(&mut self, prefix: &str, entries: &[Definition], reason: Option<&str>) {
        for &(name, kind, meaning) in entries {
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}.{name}")
            };
            let (ty, unit) = match kind {
                Text => ("string", None),
                Int => ("integer", None),
                Number => ("number", None),
                Bool => ("boolean", None),
                Array => ("array", None),
                Object => ("object", None),
                Minute => ("integer", Some("run_virtual_minute")),
                Duration => ("integer", Some("min")),
                FractionalMinutes => ("number", Some("min")),
                FractionalSeconds => ("number", Some("s")),
                Days => ("number", Some("day")),
                Ratio => ("number", Some("ratio")),
                Timestamp => ("string", Some("RFC3339")),
            };
            let mut entry = field(&path, ty, meaning, reason.is_some());
            if let Some(unit) = unit {
                entry["unit"] = json!(unit);
            }
            if let Some(reason) = reason {
                entry["null_means"] = json!(reason);
            }
            self.0.push(entry);
        }
    }

    fn items(&mut self) {
        self.add("", &[("items", Array, "当前页业务明细")]);
        self.nullable("", &[("next_offset", Int, "下一页偏移")], "已到末页");
    }

    fn window(&mut self) {
        self.add(
            "",
            &[
                ("from_minute", Minute, "查询窗口起点"),
                ("to_minute", Minute, "查询窗口终点"),
            ],
        );
    }
}

const NO_EVIDENCE: &str = "缺少同一范围内的来源证据";
const NO_RATIO: &str = "缺少计算证据或分母为零";
const OPTIONAL_ROW: &str = "当前明细类型不适用或缺少证据";

pub(super) fn desktop(tool: &str) -> Vec<Value> {
    let mut fields = Fields::default();
    fields.add(
        "",
        &[
            ("time_base", Text, "固定为 run_virtual_minute"),
            ("committed_minute", Minute, "本次读数所在截面的业务时刻"),
        ],
    );
    match tool {
        "read_equipment_overview" => equipment_overview(&mut fields),
        "read_equipment_state_intervals" => equipment_intervals(&mut fields),
        "read_production_trend" => production_trend(&mut fields),
        "read_planning_overview" | "read_planning_orders" | "read_planning_changes" => {
            planning(&mut fields, tool)
        }
        "read_quality_overview"
        | "read_quality_cohort"
        | "read_quality_disposition_queue"
        | "read_quality_observation"
        | "read_batch_impact" => quality(&mut fields, tool),
        "read_warehouse_overview"
        | "read_stock_position"
        | "read_inventory_window"
        | "read_material_readiness"
        | "read_inventory_cycle_count" => warehouse(&mut fields, tool),
        "read_lean_overview" | "read_work_order_flow" => lean(&mut fields, tool),
        _ => unreachable!("unregistered desktop query {tool}"),
    }
    fields.0
}

fn efficiency(fields: &mut Fields, prefix: &str) {
    fields.nullable(
        prefix,
        &[
            ("availability", Ratio, "可用率"),
            ("performance", Ratio, "性能率"),
            ("quality", Ratio, "质量率"),
            ("oee", Ratio, "综合设备效率"),
        ],
        NO_RATIO,
    );
    fields.nullable(
        prefix,
        &[
            ("planned_minutes", Duration, "计划生产时间"),
            ("operating_minutes", Duration, "运行时间"),
            (
                "ideal_production_seconds",
                FractionalSeconds,
                "理想产出所需时间",
            ),
            ("inspected_quantity", Int, "已检数量"),
            ("first_pass_quantity", Int, "首检通过数量"),
        ],
        NO_EVIDENCE,
    );
}

fn equipment_overview(fields: &mut Fields) {
    fields.window();
    fields.add(
        "",
        &[
            ("site_id", Text, "站点"),
            ("event_cursor", Int, "事件水位"),
            ("groups", Array, "站点、产线或工位汇总"),
            ("items", Array, "设备明细"),
        ],
    );
    fields.nullable("", &[("next_cursor", Text, "设备明细续页游标")], "已到末页");
    fields.add(
        "groups",
        &[
            ("equipment_count", Int, "设备数"),
            ("completed_quantity", Int, "完工数量"),
            ("fault_minutes", Duration, "故障时间"),
            ("unrecovered_fault_count", Int, "未恢复故障数"),
            (
                "quantity_during_peer_fault",
                Int,
                "同工位其他设备故障期间的产量",
            ),
            ("efficiency", Object, "效率与计算依据"),
        ],
    );
    fields.nullable(
        "groups",
        &[
            ("line_id", Text, "产线编号"),
            ("work_center_id", Text, "工位编号"),
        ],
        "汇总层级不适用或未配置",
    );
    fields.nullable(
        "groups",
        &[("preventive_backlog_count", Int, "到期未完成的预防维护数")],
        NO_EVIDENCE,
    );
    efficiency(fields, "groups.efficiency");
    fields.add(
        "items",
        &[
            ("equipment_id", Text, "设备编号"),
            ("work_center_id", Text, "工位编号"),
            ("efficiency", Object, "效率与计算依据"),
            ("reliability", Object, "故障与恢复统计"),
            ("states", Object, "设备状态占用"),
            ("output", Object, "产量统计"),
            ("maintenance", Object, "维修与预防维护"),
        ],
    );
    fields.nullable(
        "items",
        &[("current_state", Text, "截面时刻的设备状态，与查询窗口无关")],
        NO_EVIDENCE,
    );
    fields.nullable(
        "items",
        &[
            ("equipment_type", Text, "设备机型"),
            ("line_id", Text, "产线编号"),
        ],
        "未配置",
    );
    efficiency(fields, "items.efficiency");
    fields.add(
        "items.reliability",
        &[
            ("fault_history_available", Bool, "是否有故障历史"),
            ("fault_minutes", Duration, "故障时间"),
            ("fault_starts", Int, "故障次数"),
            ("recovered_count", Int, "已恢复故障数"),
            ("unrecovered", Array, "查询截止仍未恢复的故障"),
            ("faults", Array, "窗口内故障"),
        ],
    );
    fields.nullable(
        "items.reliability",
        &[
            ("operating_minutes", Duration, "运行时间"),
            (
                "planned_fault_overlap_minutes",
                Duration,
                "故障与计划时间的重叠",
            ),
        ],
        NO_EVIDENCE,
    );
    fields.nullable(
        "items.reliability",
        &[
            ("mtbf_minutes", FractionalMinutes, "平均故障间隔"),
            ("mttr_minutes", FractionalMinutes, "平均修复时间"),
        ],
        NO_RATIO,
    );
    for prefix in ["items.reliability.faults", "items.reliability.unrecovered"] {
        fields.add(
            prefix,
            &[
                ("event_cursor", Int, "故障事件游标"),
                ("start_minute", Minute, "故障开始"),
            ],
        );
        fields.nullable(
            prefix,
            &[
                ("component_id", Text, "部件编号"),
                ("fault_type", Text, "故障类型"),
                ("reason", Text, "故障原因"),
            ],
            NO_EVIDENCE,
        );
    }
    fields.nullable(
        "items.reliability.faults",
        &[("end_minute", Minute, "故障恢复")],
        "截止时未恢复",
    );
    fields.add(
        "items.states",
        &[
            ("minutes", Object, "各状态分钟"),
            (
                "share_of_observed_minutes",
                Object,
                "各状态占已观测时间的比例",
            ),
            ("unobserved_minutes", Duration, "无观测覆盖时间"),
        ],
    );
    const STATES: &[Definition] = &[
        ("running", Duration, "运行"),
        ("idle", Duration, "空闲"),
        ("starved", Duration, "待料"),
        ("blocked", Duration, "堵塞"),
        ("changeover", Duration, "换型"),
        ("fault", Duration, "故障"),
        ("repair", Duration, "维修"),
        ("planned_stop", Duration, "计划停机"),
    ];
    fields.add("items.states.minutes", STATES);
    for &(state, _, label) in STATES {
        fields.nullable(
            "items.states.share_of_observed_minutes",
            &[(state, Ratio, label)],
            "没有观测时间",
        );
    }
    fields.add(
        "items.output",
        &[
            ("completed_quantity", Int, "完工数量"),
            (
                "quantity_during_peer_fault",
                Int,
                "同工位其他设备故障期间的产量",
            ),
        ],
    );
    fields.add(
        "items.maintenance",
        &[
            ("repair_starts_by_type", Object, "按类型统计开始的维修"),
            ("in_progress", Array, "截止时尚未完成的维修"),
        ],
    );
    fields.add(
        "items.maintenance.repair_starts_by_type",
        &[
            ("corrective", Int, "纠正性维修次数"),
            ("preventive", Int, "预防性维护次数"),
            ("unknown", Int, "类型未知的次数"),
        ],
    );
    fields.add(
        "items.maintenance.in_progress",
        &[
            ("event_cursor", Int, "维修事件游标"),
            ("start_minute", Minute, "维修开始"),
        ],
    );
    fields.nullable(
        "items.maintenance.in_progress",
        &[
            ("repair_id", Text, "维修编号"),
            ("repair_type", Text, "维修类型"),
        ],
        NO_EVIDENCE,
    );
    fields.nullable(
        "items.maintenance",
        &[("preventive_backlog", Array, "到期未完成的预防维护")],
        "未登记预防维护计划",
    );
    fields.add(
        "items.maintenance.preventive_backlog",
        &[
            ("task_id", Text, "维护任务编号"),
            ("due_minute", Minute, "维护到期"),
            ("overdue_minutes", Duration, "维护超期时长"),
        ],
    );
}

fn equipment_intervals(fields: &mut Fields) {
    fields.window();
    fields.add(
        "",
        &[
            ("event_cursor", Int, "事件水位"),
            ("items", Array, "设备状态及覆盖缺口区间"),
        ],
    );
    fields.nullable("", &[("next_cursor", Text, "区间续页游标")], "已到末页");
    fields.add(
        "items",
        &[
            ("equipment_id", Text, "设备编号"),
            ("start_minute", Minute, "区间开始"),
        ],
    );
    fields.nullable(
        "items",
        &[("end_minute", Minute, "区间结束")],
        "状态仍在持续",
    );
    fields.nullable(
        "items",
        &[
            ("state", Text, "设备状态"),
            ("ongoing", Bool, "状态是否仍在持续"),
            ("gap_reason", Text, "无状态证据的原因"),
            ("reason_missing", Bool, "是否缺少状态原因证据"),
            ("reason", Object, "故障、待料、换型或待机的业务原因"),
        ],
        OPTIONAL_ROW,
    );
    fields.nullable(
        "items.reason",
        &[
            ("component_id", Text, "故障部件"),
            ("fault_type", Text, "故障类型"),
            ("material_id", Text, "等待的物料"),
            ("from_part", Text, "换型前产品"),
            ("to_part", Text, "换型后产品"),
            (
                "idle_reason",
                Text,
                "no_dispatchable_order 没有可派工单、dispatched_not_started 已派工未开工",
            ),
        ],
        OPTIONAL_ROW,
    );
}

fn production_trend(fields: &mut Fields) {
    fields.add(
        "",
        &[
            ("next_after_minute", Minute, "下一页起点"),
            ("has_more", Bool, "是否还有已提交数据"),
            ("trend", Object, "已提交生产趋势"),
        ],
    );
    fields.add("trend", &[("series", Array, "按 key 区分的时间序列")]);
    fields.add("trend.series", &[
        ("key", Text, "序列标识。取值为 good_output_cum、wip_order_count、overdue_open_order_count 或 missing_due_order_count"),
        ("label", Text, "序列显示名称"),
        ("unit", Text, "数值单位，件或单"),
        ("points", Array, "二元组数组。每点为 [RFC 3339 时刻, 整数值或 null]，null 表示该时刻缺少证据"),
    ]);
}

fn delivery(fields: &mut Fields) {
    fields.add(
        "delivery",
        &[
            ("due_orders", Int, "到期工单数"),
            ("on_time_orders", Int, "按期合格完工数"),
            ("due_open", Int, "到期未结工单数"),
            ("missing_due", Int, "缺少交期的工单数"),
            ("completion_time_unknown", Int, "缺少完工时点的工单数"),
        ],
    );
    fields.nullable(
        "delivery",
        &[("on_time_rate", Ratio, "准交率")],
        "没有可计算的到期工单",
    );
}

fn planning(fields: &mut Fields, tool: &str) {
    fields.add(
        "",
        &[
            ("site_id", Text, "站点"),
            ("business_cursor", Int, "业务水位"),
        ],
    );
    match tool {
        "read_planning_overview" => {
            fields.add(
                "",
                &[
                    ("from_minute", Minute, "趋势窗口起点"),
                    ("bucket_minutes", Duration, "时间分桶宽度"),
                    ("delivery", Object, "交期和达成情况"),
                    ("backlog", Object, "当前工单积压"),
                    ("buckets", Array, "按时窗统计工单负荷"),
                ],
            );
            delivery(fields);
            fields.add(
                "backlog",
                &[
                    ("overdue_open", Int, "超期未完工单"),
                    ("urgent_open", Int, "未完成急单"),
                    ("start_blocked", Int, "无法开工的工单"),
                    ("work_in_process", Int, "在制工单"),
                    ("awaiting_dispatch", Int, "待派工工单"),
                    ("awaiting_release", Int, "待下达工单"),
                    ("readiness_unknown", Int, "开工条件未知的工单"),
                ],
            );
            fields.add(
                "buckets",
                &[
                    ("from_minute", Minute, "时间桶起点"),
                    ("to_minute", Minute, "时间桶终点"),
                    ("arrivals", Int, "桶内到达工单数"),
                    ("due", Int, "桶内到期工单数"),
                    ("qualified_completions", Int, "桶内合格完工数"),
                ],
            );
            fields.nullable(
                "buckets",
                &[
                    ("work_in_process", Int, "桶末在制"),
                    ("overdue_open", Int, "桶末超期未完"),
                    ("awaiting_release", Int, "桶末待下达"),
                ],
                "历史记录不足以回推桶末状态",
            );
        }
        "read_planning_orders" => {
            fields.items();
            fields.add(
                "items",
                &[
                    ("work_order", Text, "工单编号"),
                    ("outcome", Text, "交期达成状态"),
                    ("phase", Text, "当前工单阶段"),
                    ("planned_quantity", Int, "计划数量"),
                    ("priority", Int, "优先级"),
                    ("urgent", Bool, "是否为急单"),
                ],
            );
            fields.nullable(
                "items",
                &[
                    ("work_center", Text, "当前工位"),
                    ("operation", Text, "当前工序"),
                    ("due_minute", Minute, "有效交期"),
                    ("arrived_minute", Minute, "工单到达"),
                    ("released_minute", Minute, "工单下达"),
                    ("qualified_minute", Minute, "合格完工"),
                    ("delay_minutes", Duration, "非负超期时间"),
                    ("deviation_minutes", Duration, "相对交期的有符号偏差"),
                    ("queue_age_minutes", Duration, "已排队时间"),
                    ("blocking", Text, "阻塞代码"),
                    ("cause", Text, "阻塞原因"),
                    ("current_stage", Text, "已记录的精益阶段"),
                    ("urgency_source", Text, "急单依据"),
                    ("start_blocked", Bool, "是否确认不能开工"),
                    (
                        "material_requirements",
                        Array,
                        "首道工序齐套明细，数量按明细单位以十进制字符串表示",
                    ),
                ],
                OPTIONAL_ROW,
            );
            fields.nullable("items.material_requirements", REQUIREMENTS, OPTIONAL_ROW);
            fields.nullable(
                "items.material_requirements",
                &[("alternate", Object, "核准的替代料")],
                OPTIONAL_ROW,
            );
            fields.add(
                "items.material_requirements.alternate",
                &[
                    ("item_id", Text, "替代料编号"),
                    ("revision", Int, "替代料修订"),
                    ("qualification_id", Text, "替代资格编号"),
                ],
            );
        }
        _ => {
            fields.items();
            fields.add("", &[("at_minute", Minute, "查到此时刻")]);
            fields.nullable(
                "",
                &[
                    ("due_at_minute", Minute, "查询时点的交期"),
                    ("current_due", Minute, "当前交期"),
                ],
                "未登记交期",
            );
            fields.add(
                "items",
                &[
                    ("kind", Text, "交期、优先级或急单变更类型"),
                    ("work_order", Text, "变更工单编号"),
                    ("effective_minute", Minute, "生效时间"),
                ],
            );
            fields.nullable(
                "items",
                &[
                    ("event_cursor", Int, "变更事件游标"),
                    ("business_cursor", Int, "确认变更的业务游标"),
                    ("priority", Int, "变更后优先级"),
                    ("due_minute", Minute, "变更后交期"),
                    ("previous_due_minute", Minute, "变更前交期"),
                    ("impact", Object, "派工队列影响"),
                ],
                OPTIONAL_ROW,
            );
            fields.nullable(
                "items.impact",
                &[
                    ("work_center", Text, "受影响工位"),
                    ("previous_priority", Int, "变更前优先级"),
                    ("priority", Int, "变更后优先级"),
                    ("before_rank", Int, "变更前队列位置"),
                    ("after_rank", Int, "变更后队列位置"),
                    ("affected_orders", Array, "受影响的其他工单"),
                ],
                OPTIONAL_ROW,
            );
            fields.add(
                "items.impact.affected_orders",
                &[
                    ("work_order", Text, "受影响工单编号"),
                    ("before_rank", Int, "原队列位置"),
                    ("after_rank", Int, "新队列位置"),
                ],
            );
        }
    }
}

fn quality_counts(fields: &mut Fields, prefix: &str) {
    fields.add(
        prefix,
        &[
            ("observations", Int, "质量观察数"),
            ("quantity_with_evidence", Int, "有数量证据的件数"),
            ("unknown_quantity_observations", Int, "数量未知的观察数"),
            ("first_passed_quantity", Int, "首检合格件数"),
            ("first_known_quantity", Int, "已知首检结果件数"),
            ("first_missing_quantity", Int, "缺少首检结果件数"),
            ("closed_passed_quantity", Int, "结案合格件数"),
            ("closed_known_quantity", Int, "已知结案结果件数"),
            ("scrapped_quantity", Int, "报废件数"),
            ("failed_inspections", Int, "失败检验次数"),
            (
                "failed_without_characteristics",
                Int,
                "缺少不合格特性编码的失败次数",
            ),
            (
                "failed_characteristics",
                Object,
                "按不合格特性编码索引的计数",
            ),
        ],
    );
    fields.nullable(
        prefix,
        &[
            ("first_pass_yield", Ratio, "首过率"),
            ("final_yield", Ratio, "结案良率"),
            ("first_result_coverage", Ratio, "首检结果覆盖率"),
        ],
        NO_RATIO,
    );
}

fn rework(fields: &mut Fields, prefix: &str, outcomes: &str) {
    fields.add(prefix, &[("coverage", Text, "返工事实覆盖范围或缺口代码")]);
    fields.nullable(
        prefix,
        &[
            ("occupation_minutes", Duration, "返工占机时间"),
            ("quantity", Int, "返工件数"),
            ("attempts", Int, "返工次数"),
            ("outcomes", Object, "返工处置结局"),
        ],
        "未覆盖返工事实",
    );
    fields.add(
        outcomes,
        &[
            ("passed", Int, "返工通过数"),
            ("failed", Int, "返工未通过数"),
            ("scrapped", Int, "返工报废数"),
            ("pending", Int, "仍待处理数"),
        ],
    );
}

fn quality(fields: &mut Fields, tool: &str) {
    fields.add(
        "",
        &[
            ("site_id", Text, "站点"),
            ("business_cursor", Int, "业务水位"),
            ("event_cursor", Int, "事件水位"),
        ],
    );
    fields.items();
    if matches!(tool, "read_quality_overview" | "read_quality_cohort") {
        fields.window();
        fields.add(
            "",
            &[
                ("quality", Object, "质量证据汇总"),
                ("rework", Object, "返工证据汇总"),
                ("by_stage", Object, "按检验阶段索引，值与 quality 同结构"),
                ("undated_observations", Int, "缺少时间的观察数"),
            ],
        );
        fields.nullable(
            "",
            &[("gate_denial_count", Int, "首件质量门拒绝次数")],
            "未覆盖首件检验事实",
        );
        if tool == "read_quality_overview" {
            fields.add(
                "",
                &[
                    ("outstanding_checks", Int, "待处置检查数"),
                    ("outstanding_orders", Int, "待处置工单数"),
                    ("isolated_lots", Int, "当前隔离批次数"),
                ],
            );
        }
        quality_counts(fields, "quality");
        rework(fields, "rework", "rework.outcomes");
        fields.add(
            "items",
            &[
                ("stage", Text, "检验阶段"),
                ("local_date", Text, "当地日期"),
                ("quality", Object, "分组质量证据"),
                ("rework", Object, "分组返工证据"),
            ],
        );
        fields.nullable(
            "items",
            &[
                ("equipment_id", Text, "设备编号"),
                ("operation", Text, "工序编号"),
                ("shift_id", Text, "班次编号"),
            ],
            NO_EVIDENCE,
        );
        quality_counts(fields, "items.quality");
        rework(fields, "items.rework", "items.rework.outcomes");
    } else if tool == "read_batch_impact" {
        fields.add(
            "items",
            &[
                ("lot_id", Text, "批次编号"),
                ("held", Bool, "批次当前是否处于隔离"),
                ("affected_work_orders", Array, "受影响工单编号列表"),
                ("unaffected_work_orders", Array, "未受影响工单编号列表"),
            ],
        );
        fields.nullable(
            "items",
            &[
                ("hold_id", Text, "隔离记录编号"),
                ("hold_active", Bool, "该隔离记录是否生效"),
                ("held_cursor", Int, "隔离生效业务游标"),
                ("released_cursor", Int, "解除隔离业务游标"),
                ("held_minute", Minute, "隔离生效"),
                ("released_minute", Minute, "解除隔离"),
                ("inventory", Object, "该批库存证据"),
            ],
            OPTIONAL_ROW,
        );
        fields.add(
            "items.inventory",
            &[
                ("item_id", Text, "物料编号"),
                ("unit", Text, "库存单位"),
                ("on_hand", Text, "在手量，十进制字符串"),
                ("available", Text, "可发量，十进制字符串"),
            ],
        );
    } else {
        fields.add(
            "items",
            &[
                ("work_order", Text, "工单编号"),
                ("stage", Text, "检验阶段"),
                ("failed_characteristics", Array, "失败特性编码列表"),
                ("reinspections", Array, "复检记录"),
            ],
        );
        fields.nullable(
            "items",
            &[
                ("inspection_id", Text, "检验编号"),
                ("operation", Text, "工序"),
                ("equipment_id", Text, "设备编号"),
                ("work_center", Text, "工位编号"),
                ("quantity", Int, "检验件数"),
                ("open_status", Text, "未结处置状态"),
                ("first_result", Text, "首次检验结果"),
                ("first_minute", Minute, "首次检验时点"),
                ("final_result", Text, "最终处置结果"),
                ("final_minute", Minute, "最终处置时点"),
            ],
            OPTIONAL_ROW,
        );
        fields.add(
            "items.reinspections",
            &[
                ("inspection_id", Text, "复检编号"),
                ("status", Text, "复检状态"),
                ("failed_characteristics", Array, "失败特性编码列表"),
            ],
        );
        fields.nullable(
            "items.reinspections",
            &[("minute", Minute, "完成复检时点")],
            "未完成或没有时间记录",
        );
        if tool == "read_quality_disposition_queue" {
            fields.add(
                "items",
                &[
                    ("blocks_work_order", Bool, "是否阻塞工单"),
                    ("first_article_not_recovered", Bool, "首件失败是否尚未恢复"),
                ],
            );
            fields.nullable(
                "items",
                &[("age_minutes", Duration, "在队列中等待的时长")],
                "缺少开始等候的时点",
            );
        }
    }
}

const REQUIREMENTS: &[Definition] = &[
    ("item_id", Text, "物料编号"),
    ("revision", Int, "物料修订"),
    ("unit", Text, "数量单位"),
    ("required", Text, "需求量，十进制字符串"),
    ("reserved", Text, "预留量，十进制字符串"),
    ("issued", Text, "已领量，十进制字符串"),
    ("available", Text, "可发量，十进制字符串"),
    ("shortage", Text, "短缺量，十进制字符串"),
];

fn stock_summary(fields: &mut Fields, prefix: &str) {
    fields.add(
        prefix,
        &[("unit", Text, "库存单位"), ("positions", Int, "库存位置数")],
    );
    fields.nullable(
        prefix,
        &[
            ("on_hand", Text, "在手量，十进制字符串"),
            ("reserved", Text, "预留量，十进制字符串"),
            ("quality_held", Text, "隔离量，十进制字符串"),
            ("available", Text, "可发量，十进制字符串"),
        ],
        NO_EVIDENCE,
    );
}

fn warehouse(fields: &mut Fields, tool: &str) {
    fields.window();
    fields.items();
    fields.add(
        "",
        &[
            ("site_id", Text, "站点"),
            ("business_cursor", Int, "业务水位"),
        ],
    );
    if tool == "read_material_readiness" {
        fields.add(
            "items",
            &[
                ("work_order", Text, "工单编号"),
                ("priority", Int, "优先级"),
            ],
        );
        fields.nullable(
            "items",
            &[
                ("due_minute", Minute, "工单交期"),
                ("blocked", Bool, "是否确认缺料"),
                ("requirements", Array, "物料需求与可发证据"),
            ],
            NO_EVIDENCE,
        );
        fields.nullable("items.requirements", REQUIREMENTS, OPTIONAL_ROW);
        fields.nullable(
            "items.requirements",
            &[
                ("location", Text, "库位编号"),
                ("quality_held", Text, "隔离量，十进制字符串"),
            ],
            OPTIONAL_ROW,
        );
        return;
    }
    fields.add("items", &[("position", Object, "库存位置标识")]);
    fields.add(
        "items.position",
        &[
            ("item_id", Text, "物料编号"),
            ("revision", Int, "物料修订"),
            ("location", Text, "库位编号"),
            ("unit", Text, "库存单位"),
        ],
    );
    if tool == "read_inventory_cycle_count" {
        fields.add(
            "items",
            &[
                ("count_id", Text, "盘点编号"),
                ("minute", Minute, "盘点时点"),
                ("counted", Text, "实盘数量，十进制字符串"),
            ],
        );
        fields.nullable(
            "items",
            &[
                ("book", Text, "确认时冻结的账面数量，十进制字符串"),
                ("physical_variance", Text, "实盘减确认账面，十进制字符串"),
                (
                    "movements_before_count",
                    Text,
                    "确认前净移动量，十进制字符串",
                ),
                ("book_variance", Text, "账面差异，十进制字符串"),
            ],
            NO_EVIDENCE,
        );
        fields.add(
            "items",
            &[
                ("confirmation_basis", Text, "盘点账面按确认时提交顺序冻结"),
                ("order_status", Text, "冻结或提交顺序不足"),
                ("corrections", Array, "确认后关联原凭证的冲销更正"),
            ],
        );
        return;
    }
    fields.add(
        "items",
        &[("window", Object, "窗口收发存，数量为十进制字符串")],
    );
    fields.add(
        "items.window",
        &[
            (
                "closing_is_ledger_balance",
                Bool,
                "期末量是否对应已确认账面余额",
            ),
            ("undated_movements", Int, "无时间凭证的移动次数"),
        ],
    );
    fields.nullable(
        "items.window",
        &[
            ("opening", Text, "期初量"),
            ("received", Text, "收货量"),
            ("issued", Text, "发料量"),
            ("returned", Text, "退回量"),
            ("transferred_in", Text, "调入量"),
            ("transferred_out", Text, "调出量"),
            ("adjustments", Text, "调整净量"),
            ("closing", Text, "期末量"),
            ("book_variance", Text, "账面差异"),
        ],
        NO_EVIDENCE,
    );
    if tool == "read_inventory_window" {
        return;
    }
    fields.add(
        "items",
        &[
            ("as_of_minute", Minute, "库存观测时点"),
            ("batches", Array, "批次余额"),
        ],
    );
    fields.nullable(
        "items",
        &[
            ("on_hand", Text, "在手量，十进制字符串"),
            ("reserved", Text, "预留量，十进制字符串"),
            ("quality_held", Text, "隔离量，十进制字符串"),
            ("available", Text, "可发量，十进制字符串"),
            ("negative_on_hand", Bool, "在手量是否为负数"),
            ("negative_available", Bool, "可发量是否为负数"),
            ("age", Object, "按库龄分段的数量，十进制字符串"),
        ],
        NO_EVIDENCE,
    );
    fields.nullable(
        "items",
        &[("coverage_days", Days, "可发库存覆盖天数")],
        "缺少余额或有效消耗",
    );
    fields.add(
        "items.age",
        &[
            ("under_one_day", Text, "不足一日"),
            ("one_to_seven_days", Text, "一日至不足七日"),
            ("seven_days_or_more", Text, "七日及以上"),
            ("unknown", Text, "库龄未知"),
        ],
    );
    fields.add(
        "items.batches",
        &[
            ("lot_id", Text, "批次编号"),
            ("on_hand", Text, "在手量，十进制字符串"),
            ("reserved", Text, "预留量，十进制字符串"),
            ("pending_inspection", Text, "待检量，十进制字符串"),
            ("quality_held", Text, "隔离量，十进制字符串"),
            ("isolated", Bool, "批次是否隔离"),
            ("affected_work_orders", Array, "受影响工单编号列表"),
        ],
    );
    fields.nullable(
        "items.batches",
        &[
            ("available", Text, "可发量，十进制字符串"),
            ("arrival_minute", Minute, "批次到达"),
            ("age_minutes", Duration, "批次库龄"),
        ],
        NO_EVIDENCE,
    );
    if tool == "read_warehouse_overview" {
        fields.add("", &[("summary_by_unit", Array, "按单位汇总库存")]);
        fields.add("", &[("blocked_orders", Int, "已确认缺料工单数")]);
        fields.nullable(
            "",
            &[("calendar_postings", Object, "全局到货和补货过账计数")],
            "按物料或库位过滤时不返回全局计数",
        );
        fields.add(
            "calendar_postings",
            &[
                ("posted", Int, "已过账记录数"),
                ("rejected", Int, "拒绝过账记录数"),
            ],
        );
        stock_summary(fields, "summary_by_unit");
    }
}

fn stage_totals(fields: &mut Fields, prefix: &str, kind: Kind) {
    fields.nullable(
        prefix,
        &[
            ("processing", kind, "加工"),
            ("waiting_material", kind, "等料"),
            ("waiting_equipment", kind, "等待设备"),
            ("waiting_quality", kind, "待检"),
            ("rework", kind, "返工"),
            ("handling", kind, "工序间搬运"),
        ],
        "当前窗口没有此阶段记录，键省略",
    );
}

fn lean(fields: &mut Fields, tool: &str) {
    fields.window();
    if tool == "read_work_order_flow" {
        fields.add(
            "",
            &[
                ("work_order", Text, "工单编号"),
                ("flow", Object, "工单流动证据"),
            ],
        );
        fields.add(
            "flow",
            &[
                ("elapsed_minutes", Duration, "窗口内已观察流动时长"),
                ("observed_waiting_minutes", Duration, "已观察等待时长"),
                ("unclassified_minutes", Duration, "未归类时长"),
                ("by_activity_minutes", Object, "按阶段汇总分钟"),
                ("segments", Array, "工单阶段区段"),
            ],
        );
        fields.nullable(
            "flow",
            &[
                ("released_minute", Minute, "已记录的流动开始时点"),
                ("completed_minute", Minute, "合格完工时点"),
            ],
            NO_EVIDENCE,
        );
        stage_totals(fields, "flow.by_activity_minutes", Duration);
        fields.add(
            "flow.segments",
            &[
                ("stage", Text, "已记录阶段"),
                ("from_minute", Minute, "区段起点"),
                ("until_minute", Minute, "区段终点"),
            ],
        );
        fields.nullable(
            "flow.segments",
            &[("work_center", Text, "工位编号")],
            NO_EVIDENCE,
        );
        return;
    }
    fields.add(
        "",
        &[
            ("waiting", Object, "各阶段等待结构"),
            ("bottleneck", Object, "可核对的等待及瓶颈证据"),
            ("gaps", Object, "证据缺口代码"),
        ],
    );
    fields.nullable(
        "",
        &[
            ("delivery", Object, "已授权的准交证据"),
            ("oee", Object, "已授权的设备效率"),
            ("available", Array, "已授权的按单位库存可发量"),
            ("coverage_days", Array, "已授权的库存覆盖天数"),
            ("fpy", Object, "已授权的首过率证据"),
            ("wip", Object, "已授权的在制和积压统计"),
        ],
        "见 gaps 中对应的证据缺口",
    );
    fields.add(
        "waiting",
        &[
            ("by_activity_minutes", Object, "按已观察阶段汇总分钟"),
            ("observed_waiting_minutes", Duration, "累计等待时长"),
            ("changeover_minutes", Duration, "换型时长"),
            ("classified_minutes", Duration, "归类的总时长"),
            ("work_order_count", Int, "有工单阶段记录的工单数"),
        ],
    );
    stage_totals(fields, "waiting.by_activity_minutes", Duration);
    fields.nullable(
        "waiting.by_activity_minutes",
        &[("changeover", Duration, "换型时长")],
        "没有换型记录，键省略",
    );
    delivery(fields);
    efficiency(fields, "oee");
    stock_summary(fields, "available");
    fields.add("coverage_days", &[("coverage_days", Days, "库存覆盖天数")]);
    fields.nullable(
        "coverage_days",
        &[
            ("item_id", Text, "物料编号"),
            ("location", Text, "库位编号"),
        ],
        NO_EVIDENCE,
    );
    fields.nullable(
        "fpy",
        &[
            ("first_pass_yield", Ratio, "首过率"),
            ("first_passed_quantity", Int, "首检合格件数"),
            ("first_known_quantity", Int, "已知首检结果件数"),
        ],
        NO_EVIDENCE,
    );
    fields.add(
        "wip",
        &[
            ("due_open", Int, "到期未结工单数"),
            ("overdue_open_order_count", Int, "超期未完工单数"),
            ("start_blocked", Int, "不可开工数"),
            ("work_in_process", Int, "在制工单数"),
        ],
    );
    fields.add(
        "bottleneck",
        &[
            ("waiting_material_minutes", Duration, "等料时长"),
            ("waiting_equipment_minutes", Duration, "等待设备时长"),
            ("waiting_quality_minutes", Duration, "待检时长"),
            ("rework_minutes", Duration, "返工时长"),
            ("changeover_minutes", Duration, "换型时长"),
            (
                "equipment_waiting_material_minutes",
                Duration,
                "设备待料时长",
            ),
            ("equipment_blocked_minutes", Duration, "设备堵塞时长"),
            ("open_orders_by_stage", Object, "按阶段统计未结束的工单数"),
        ],
    );
    fields.nullable(
        "bottleneck",
        &[("disposition_queue_orders", Int, "待处置工单数")],
        "未获质量域证据，键省略",
    );
    stage_totals(fields, "bottleneck.open_orders_by_stage", Int);
    fields.nullable(
        "gaps",
        &[
            ("oee", Text, "设备效率证据缺口"),
            ("available", Text, "可发库存证据缺口"),
            ("coverage_days", Text, "覆盖天数证据缺口"),
            ("fpy", Text, "首过率证据缺口"),
            ("wip", Text, "在制证据缺口"),
            ("delivery", Text, "准交证据缺口"),
        ],
        "没有该项缺口",
    );
}

pub(super) fn extend_run_query(operation: &mut Value) {
    let mut added = Fields::default();
    match operation["id"].as_str() {
        Some(CALENDAR) => {
            added.add(
                "shift_windows",
                &[
                    ("shift_id", Text, "班次编号"),
                    ("work_center_id", Text, "工位编号"),
                    ("start_minute", Minute, "班次窗口起点"),
                    ("end_minute", Minute, "班次窗口终点"),
                ],
            );
            added.add(
                "planned_stop_windows",
                &[
                    ("start_minute", Minute, "计划停机起点"),
                    ("end_minute", Minute, "计划停机终点"),
                ],
            );
        }
        Some(DELAY) => {
            added.add("evidence", &[("due", Object, "交期与完工证据")]);
            added.add(
                "evidence.due",
                &[
                    ("production", Object, "制造交付记录"),
                    ("deadline_exclusive", Bool, "是否排除交期边界"),
                ],
            );
            added.add(
                "evidence.due.production",
                &[
                    ("work_order", Text, "工单编号"),
                    ("basis", Text, "交期依据"),
                    ("cancelled", Bool, "工单是否取消"),
                ],
            );
            added.nullable(
                "evidence.due.production",
                &[
                    ("deadline", Timestamp, "来源实际时钟交期"),
                    ("completed_at", Timestamp, "来源实际时钟完工时点"),
                ],
                "绑定运行没有该时点",
            );
            added.nullable(
                "evidence",
                &[
                    ("line", Text, "产线别名"),
                    ("stops", Array, "该工单的停工记录"),
                ],
                "绑定运行未提供此项历史证据",
            );
        }
        Some(SHIFT_CAPACITY) => shift_capacity(&mut added),
        Some(SHIFT_ATTAINMENT) => shift_attainment(&mut added),
        _ => {}
    }
    let entries = operation["fields"]
        .as_array_mut()
        .expect("query fields array");
    entries.extend(added.0);
    if !entries.iter().any(|field| field["name"] == "time_base") {
        entries.push(field(
            "time_base",
            "string",
            "固定为 run_virtual_minute",
            false,
        ));
    }
    for entry in entries.iter_mut() {
        let name = entry["name"].as_str().unwrap_or_default();
        let (unit, reason) = match name {
            "committed_minute"
            | "due_minute"
            | "evidence.due.production.deadline_minute"
            | "evidence.due.production.completed_minute" => {
                (Some("run_virtual_minute"), NO_EVIDENCE)
            }
            "evidence.late_seconds" | "standard_cycle_seconds" => (Some("s"), NO_EVIDENCE),
            "planned_stop_windows" => (None, "未登记计划停机窗口"),
            "shiftEventCursor" => (None, "班次尚未开始，键省略"),
            "personnel" | "currentAllocation" => (None, "未登记完整班次配置，键省略"),
            _ => (None, NO_EVIDENCE),
        };
        if let Some(unit) = unit {
            entry["unit"] = json!(unit);
        }
        if entry["nullable"] == true && entry.get("null_means").is_none() {
            entry["null_means"] = json!(reason);
        }
    }
    entries.sort_by_key(|entry| match entry["name"].as_str() {
        Some("time_base") => 0,
        Some("committed_minute") => 1,
        _ => 2,
    });
}

fn shift_attainment(fields: &mut Fields) {
    fields.add(
        "",
        &[
            ("site", Text, "站点"),
            ("line", Text, "产线"),
            ("asOf", Timestamp, "已提交观测时点"),
            ("shift", Object, "班次与本站开始日期"),
            ("product", Object, "产品和工艺版本"),
            ("scope", Object, "查询范围与计划版本"),
            ("committed_minute", Int, "运行已提交水位"),
            ("plan_as_of_minute", Int, "计划快照时点"),
        ],
    );
    fields.nullable(
        "buckets",
        &[
            ("planned_quantity", Number, "该小时计划量"),
            ("available_minutes", Number, "该小时可用分钟"),
            ("demand_standard_minutes", Number, "该小时需求标准分钟"),
            ("gap_quantity", Number, "该小时计划与合格差额"),
        ],
        "整班计划未登记小时量，且未声明线性分摊假设",
    );
}

fn shift_capacity(fields: &mut Fields) {
    fields.add(
        "",
        &[
            ("snapshotId", Text, "班次快照标识"),
            ("site", Text, "站点"),
            ("line", Text, "产线"),
            ("asOf", Timestamp, "快照观测时点"),
            ("calendarVersion", Text, "冻结日历版本"),
            ("product", Object, "产品和工艺版本"),
            ("sources", Array, "读数来源"),
        ],
    );
    fields.add(
        "shift",
        &[
            ("id", Text, "班次编号"),
            ("start", Timestamp, "班次外沿起点"),
            ("end", Timestamp, "班次外沿终点"),
            ("scheduledMinutes", Int, "按区间展开后的排班分钟数"),
            ("intervals", Array, "UTC 班次区间集合"),
            ("timezone", Text, "班次时区"),
        ],
    );
    fields.add(
        "shift.intervals",
        &[
            ("start", Timestamp, "区间起点"),
            ("end", Timestamp, "区间终点"),
        ],
    );
    fields.add(
        "product",
        &[
            ("id", Text, "产品编号"),
            ("routingVersion", Text, "工艺版本"),
            ("unit", Text, "生产数量单位"),
        ],
    );
    fields.add(
        "demand",
        &[
            ("quantity", Number, "班次需求量"),
            ("unit", Text, "需求数量单位"),
        ],
    );
    fields.nullable(
        "demand",
        &[
            ("planVersion", Text, "需求计划版本"),
            ("dueAt", Timestamp, "班次关联工单交期"),
        ],
        "未登记，键省略",
    );
    fields.add(
        "processes",
        &[
            ("id", Text, "工序编号"),
            ("kind", Text, "类型为 machine 或 labor"),
        ],
    );
    fields.nullable(
        "processes",
        &[
            ("name", Text, "工序名称"),
            ("deviceIds", Array, "参与的设备编号"),
            ("standardTimeSource", Text, "工时标准来源"),
            ("cycleTime", Object, "设备标准节拍"),
            ("laborTime", Object, "单位产量标准人时"),
            ("parallelDevices", Bool, "设备是否并行"),
            ("parallelPeople", Bool, "人员是否并行"),
            ("devicesPerPerson", Object, "每人可负责设备数"),
        ],
        "当前工序类型不适用或未登记，键省略",
    );
    fields.add(
        "processes.cycleTime",
        &[
            ("value", Number, "每单位产量秒数"),
            ("unit", Text, "节拍单位 sec/unit"),
        ],
    );
    fields.add(
        "processes.laborTime",
        &[
            ("value", Number, "每单位产量人分钟"),
            ("unit", Text, "工时单位 person-min/unit"),
        ],
    );
    fields.add(
        "processes.devicesPerPerson",
        &[("value", Int, "每人管理设备数")],
    );
    fields.nullable(
        "processes.devicesPerPerson",
        &[("evidence", Text, "人机配比来源")],
        "未登记，键省略",
    );
    fields.add(
        "devices",
        &[("id", Text, "设备编号"), ("calendar", Object, "设备日历")],
    );
    fields.add(
        "devices.calendar",
        &[
            ("available", Array, "班次可用区间"),
            ("deductions", Array, "故障与计划扣减"),
        ],
    );
    fields.add(
        "devices.calendar.available",
        &[
            ("start", Duration, "从班次起点计的开始偏移"),
            ("end", Duration, "从班次起点计的结束偏移"),
        ],
    );
    fields.add(
        "devices.calendar.deductions",
        &[
            ("start", Timestamp, "扣减起点"),
            ("end", Timestamp, "扣减终点"),
            ("kind", Text, "扣减类型"),
        ],
    );
    fields.add("personnel", &[("pools", Array, "人员班组")]);
    fields.nullable(
        "personnel",
        &[("qualificationSource", Text, "班组资格来源")],
        "未登记，键省略",
    );
    fields.add(
        "personnel.pools",
        &[
            ("id", Text, "班组编号"),
            ("headcount", Int, "班组人数"),
            ("calendar", Object, "班组日历"),
        ],
    );
    fields.nullable(
        "personnel.pools",
        &[("skills", Array, "可承担工序的技能编号")],
        "未登记，键省略",
    );
    fields.add(
        "personnel.pools.calendar",
        &[("available", Array, "班次内可用区间")],
    );
    fields.add(
        "personnel.pools.calendar.available",
        &[
            ("start", Duration, "从班次起点计的开始偏移"),
            ("end", Duration, "从班次起点计的结束偏移"),
        ],
    );
    fields.add(
        "currentAllocation",
        &[(
            "processes",
            Object,
            "按工序编号索引，值含 headcount，设备工序可能还有 enabledDevices",
        )],
    );
    fields.add(
        "sources",
        &[
            ("name", Text, "来源名称"),
            ("asOf", Timestamp, "来源观测时点"),
        ],
    );
}
