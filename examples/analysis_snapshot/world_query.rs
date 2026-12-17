//! Opt-in v1.2 discovery and named queries for the scoped work-order snapshot.
use std::fmt::Write;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{Analysis, FIND_WORK_ORDER, WORK_ORDER_DELAY};
use rmcp::model::{Tool, ToolAnnotations};

const DESCRIBE: &str = "world.describe";
const OBSERVE: &str = "world.observe";
const SUBSCRIBE: &str = "world.subscribe";
const QUERY: &str = "world.query";
const PROTOCOL_VERSION: u8 = 1;
const MAX_ENVELOPE_BYTES: usize = 64 * 1024;

struct Operation {
    id: &'static str,
    label: &'static str,
    tool: &'static str,
    parameter: &'static str,
    max_length: usize,
}

const FIND: Operation = Operation {
    id: "mes.work_order.find",
    label: "查找工单",
    tool: FIND_WORK_ORDER,
    parameter: "order_number",
    max_length: 64,
};
const DELAY: Operation = Operation {
    id: "mes.work_order.read_delay",
    label: "读取工单迟交证据",
    tool: WORK_ORDER_DELAY,
    parameter: "reference",
    max_length: 128,
};
const OPERATIONS: [Operation; 2] = [FIND, DELAY];

/// Operations served by the bound-run entry (`--world-analysis-reads`) that a
/// JSON snapshot source cannot back. They stay on the card as `not_connected`
/// so consumers see the capability gap instead of losing it silently (#402).
const RUN_ONLY_IDS: [&str; 6] = [
    "mes.work_order.read_plan",
    "mes.production.read_cycle_standard",
    "mes.equipment.read_calendar",
    "mes.equipment.list",
    "mes.production.read_shift_capacity_snapshot",
    "mes.events.subscribe",
];

fn run_only_operation_cards() -> Vec<Value> {
    let card = |id: &str, label: &str, kind: &str, capability: &str, extra: Value| {
        let mut operation = json!({
            "id":id, "label":label, "kind":kind, "capability":capability,
            "status":"not_connected", "reason":"source_lacks_capability",
            "maturity":"prototype",
            "parameters":[],
            "freshness":{"mode":"snapshot"},
            "scope":{"limits":[{"dimension":"site","value":null,"enforcement":"binding"}]},
        });
        for (key, value) in extra.as_object().expect("extra is an object") {
            operation[key.as_str()] = value.clone();
        }
        operation
    };
    vec![
        card("mes.work_order.read_plan", "读取工单计划与交期", "query", "work_order",
            json!({"parameters":[{"name":"work_order","type":"string","required":true,"max_length":64}]})),
        card("mes.production.read_cycle_standard", "读取标准节拍", "query", "production",
            json!({"parameters":[
                {"name":"equipment_class","type":"string","required":true,"max_length":64},
                {"name":"operation","type":"string","required":true,"max_length":64},
                {"name":"route_version","type":"string","required":true,"max_length":64}]})),
        card("mes.equipment.read_calendar", "读取设备计划日历", "query", "equipment",
            json!({"parameters":[
                {"name":"equipment_id","type":"string","required":true,"max_length":64},
                {"name":"local_date","type":"string","required":true,"max_length":10}]})),
        card("mes.equipment.list", "列出设备", "query", "equipment", json!({"parameters":[]})),
        card("mes.production.read_shift_capacity_snapshot", "读取班次产能快照", "query", "shift_capacity",
            json!({"parameters":[
                {"name":"line","type":"string","required":true,"max_length":64},
                {"name":"shift","type":"string","required":true,"max_length":64},
                {"name":"local_date","type":"string","required":true,"max_length":10}],
                "produces":"shift_capacity_snapshot@1"})),
        card("mes.events.subscribe", "续读制造事件", "subscribe", "events",
            json!({"event_kinds":[]})),
    ]
}

pub(super) fn tools() -> impl Iterator<Item = Tool> {
    let empty = json!({"type":"object","additionalProperties":false});
    [
        (DESCRIBE, "Describe the read-only work-order snapshot.", empty.clone()),
        (OBSERVE, "Object observation is unavailable for this snapshot.", json!({"type":"object"})),
        (SUBSCRIBE, "Event subscription is unavailable for this snapshot.", json!({"type":"object"})),
        (QUERY, "Run a named read-only query from the capability card.",
            json!({"type":"object","additionalProperties":false,"required":["operation","arguments"],
                "properties":{"operation":{"type":"string","maxLength":120},"arguments":{"type":"object"}}})),
    ]
    .into_iter()
    .map(|(name, description, schema)| {
        let mut tool = Tool::new(name, description, schema.as_object().unwrap().clone());
        tool.annotations = Some(ToolAnnotations::new().read_only(true).destructive(false));
        tool
    })
}

pub(super) fn call(analysis: &Analysis, name: &str, args: &Map<String, Value>) -> Option<Value> {
    Some(match name {
        DESCRIBE if args.is_empty() => describe(analysis),
        DESCRIBE => fail("INVALID_ARGUMENT", "Description takes no arguments"),
        OBSERVE | SUBSCRIBE => fail(
            "UNSUPPORTED_CAPABILITY",
            "This snapshot supports named queries only",
        ),
        QUERY => query(analysis, args),
        _ => return None,
    })
}

fn fail(code: &str, message: &str) -> Value {
    json!({"ok":false,"protocol_version":PROTOCOL_VERSION,"code":code,"message":message})
}

fn bounded(result: Value) -> Value {
    // Reject an oversized result as a whole so incomplete stop history cannot pass as evidence.
    match serde_json::to_vec(&result) {
        Ok(bytes) if bytes.len() <= MAX_ENVELOPE_BYTES => result,
        _ => fail(
            "WORLD_UNAVAILABLE",
            "Snapshot response exceeds its size limit",
        ),
    }
}

fn query(analysis: &Analysis, args: &Map<String, Value>) -> Value {
    let invalid = || fail("INVALID_ARGUMENT", "Invalid operation or arguments");
    let Some(id) = args
        .get("operation")
        .and_then(Value::as_str)
        .filter(|_| args.len() == 2)
    else {
        return invalid();
    };
    let Some(arguments) = args.get("arguments").and_then(Value::as_object) else {
        return invalid();
    };
    if RUN_ONLY_IDS.iter().any(|run_only| *run_only == id) {
        return fail(
            "UNSUPPORTED_CAPABILITY",
            "This snapshot source does not provide this operation",
        );
    }
    let Some(operation) = OPERATIONS.iter().find(|operation| operation.id == id) else {
        return invalid();
    };
    if !analysis.supports(operation.tool) {
        return fail(
            "UNSUPPORTED_CAPABILITY",
            "Work-order source mapping is suspended",
        );
    }

    // Never dispatch a client-supplied MCP tool name or read outside the snapshot.
    let Ok(data) = analysis.read_tool(operation.tool, arguments) else {
        return invalid();
    };
    match data["code"].as_str() {
        Some("NOT_VISIBLE") => fail("NOT_VISIBLE", "Production record is not visible"),
        Some("AMBIGUOUS") => fail(
            "INVALID_ARGUMENT",
            "More than one visible work order matches",
        ),
        _ => bounded(json!({
            "ok":true,"protocol_version":PROTOCOL_VERSION,"operation":operation.id,
            "time_base":"snapshot_observed_at",
            "as_of":data["observed_at"],"data":data,"truncated":false
        })),
    }
}

fn describe(analysis: &Analysis) -> Value {
    let data = &analysis.snapshot;
    let mut operations: Vec<_> = OPERATIONS
        .iter()
        .map(|op| operation_card(analysis, op))
        .collect();
    operations.extend(run_only_operation_cards());
    let label = match data.source.as_str() {
        "openmes" => "OpenMES",
        "odoo" => "Odoo",
        "carbon" => "Carbon",
        other => other,
    };
    let mut source = json!({
        "system": data.source, "label": label,
        "version": data.source_version.as_deref().unwrap_or("unknown"),
        "mapping_version": "analysis-snapshot-v1"
    });
    // Sites describe authorization scope. Only the launcher knows which instance was read.
    if let Some(instance) = &data.source_instance {
        source["instance"] = json!(instance);
    }
    let mut capabilities = json!({
        "access_mode":"read_only","object_types":[],"event_kinds":[],"actions":[],
        "snapshot_consistency":"per_source",
        "card_version":"1.2","domain":{"id":"mes","label":"制造执行"},
        "source":source,
        "identifiers":[],"operations":operations
    });
    // The snapshot's business records and observation time are outside the card revision.
    let mut revision = String::with_capacity(64);
    for byte in Sha256::digest(capabilities.to_string().as_bytes()) {
        write!(revision, "{byte:02x}").expect("writing to String cannot fail");
    }
    capabilities["card_revision"] = json!(revision);
    bounded(json!({"ok":true,"protocol_version":PROTOCOL_VERSION,"capabilities":capabilities}))
}

fn operation_card(analysis: &Analysis, operation: &Operation) -> Value {
    let enabled = analysis.supports(operation.tool);
    let mut parameter = json!({
        "name":operation.parameter,"type":"string","required":true,"max_length":operation.max_length,
        "description":if operation.id == FIND.id { "完整工单号" } else { "查找工单返回的引用" }
    });
    let mut fields = vec![
        json!({"name":"reference","type":"string","meaning":"授权快照中的不透明引用，仅用于在当前连接传递，界面请显示工单号"}),
        json!({"name":"site","type":"string","meaning":"快照绑定站点"}),
        json!({"name":"source","type":"string","meaning":"快照的业务来源"}),
        json!({"name":"observed_at","type":"timestamp","meaning":"快照观测时间"}),
    ];
    if operation.id == FIND.id {
        fields.extend([
            json!({"name":"work_order","type":"string","meaning":"来源显示的工单号，供用户核对。跨来源同号须另行核对"}),
            json!({"name":"line","type":"string","meaning":"工单产线别名"}),
        ]);
    } else {
        parameter["from"] = json!({"operation":FIND.id,"field":"reference"});
        fields.extend([
            json!({"name":"evidence","type":"object",
                "meaning":"迟交与停工证据。stops 为停工记录清单，null 表示停工数据不可用，空清单表示来源未记录停工"}),
            json!({"name":"evidence.line","type":"string","meaning":"工单产线别名"}),
            json!({"name":"evidence.due.production.work_order","type":"string",
                "meaning":"迟交证据对应的来源工单号，供用户核对"}),
            json!({"name":"evidence.due.production.deadline","type":"timestamp","nullable":true,
                "meaning":"生产交期","null_means":"没有可用交期"}),
            json!({"name":"evidence.due.production.completed_at","type":"timestamp","nullable":true,
                "meaning":"来源记录的实际完工时间","null_means":"没有完工时间记录"}),
            json!({"name":"evidence.due.outcome","type":"string","meaning":"按交期和完工记录计算的状态"}),
            json!({"name":"evidence.late_seconds","type":"integer","unit":"s","nullable":true,
                "meaning":"按交期与实际完工或观测时点计算的超期时长","null_means":"无法计算或不适用"}),
            json!({"name":"evidence.stop_evidence_status","type":"string","meaning":"停工记录的可用状态"}),
            json!({"name":"evidence.root_cause","type":"string","meaning":"停工记录不单独证明迟交根因"}),
        ]);
    }
    let mut card = json!({
        "id":operation.id,"label":operation.label,"kind":"query","capability":"work_order",
        "status":if enabled { "enabled" } else { "not_connected" },
        "maturity":"prototype","parameters":[parameter],"fields":fields,
        "freshness":{"mode":"snapshot"},
        "scope":{"limits":[{"dimension":"site","value":analysis.snapshot.site,"enforcement":"binding"},
            {"dimension":"record","enforcement":"binding"}]}
    });
    if enabled {
        card["tool"] = json!(operation.tool);
    } else {
        card["reason"] = json!("mapping_suspended");
    }
    card
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNAPSHOT: &[u8] = include_bytes!("../../fixtures/work-order-delay-demo.json");

    fn scoped(data: &Value) -> Analysis {
        let mut analysis = Analysis::load(&serde_json::to_vec(data).unwrap()).unwrap();
        analysis.world_card_v1_2 = true;
        analysis.work_order_assistant = true;
        analysis
    }

    fn run(analysis: &Analysis, operation: &Operation, arguments: Value) -> Value {
        let input = json!({"operation":operation.id,"arguments":arguments});
        query(analysis, input.as_object().unwrap())
    }

    #[test]
    fn card_lists_run_only_operations_as_not_connected() {
        let analysis = scoped(&serde_json::from_slice(SNAPSHOT).unwrap());
        let card = describe(&analysis);
        let operations = card["capabilities"]["operations"].as_array().unwrap();
        for id in RUN_ONLY_IDS {
            let entry = operations
                .iter()
                .find(|operation| operation["id"] == json!(id))
                .unwrap_or_else(|| panic!("{id} missing from the card"));
            assert_eq!(entry["status"], "not_connected");
            assert_eq!(entry["reason"], "source_lacks_capability");
            assert!(entry.get("tool").is_none());
        }
        // The two snapshot-backed operations stay enabled with their tools.
        let find = operations.iter().find(|o| o["id"] == json!(FIND.id)).unwrap();
        assert_eq!(find["status"], "enabled");
        assert_eq!(find["tool"], json!(FIND.tool));
    }

    #[test]
    fn run_only_operations_are_refused_without_touching_the_snapshot() {
        let analysis = scoped(&serde_json::from_slice(SNAPSHOT).unwrap());
        for id in RUN_ONLY_IDS {
            let input = json!({"operation":id,"arguments":{}});
            let response = query(&analysis, input.as_object().unwrap());
            assert_eq!(response["code"], "UNSUPPORTED_CAPABILITY", "{id}");
        }
    }

    #[test]
    fn work_order_reads_carry_the_snapshot_time_base() {
        let analysis = scoped(&serde_json::from_slice(SNAPSHOT).unwrap());
        let found = run(&analysis, &FIND, json!({"order_number":"WO-123"}));
        assert_eq!(found["time_base"], "snapshot_observed_at");
        let reference = json!({"reference":found["data"]["reference"]});
        let delayed = run(&analysis, &DELAY, reference);
        assert_eq!(delayed["time_base"], "snapshot_observed_at");
    }

    #[test]
    fn deployment_fixtures_isolate_site_and_work_order_references() {
        let a = scoped(&serde_json::from_slice(SNAPSHOT).unwrap());
        let b = scoped(
            &serde_json::from_str(include_str!("../../fixtures/work-order-delay-demo-b.json"))
                .unwrap(),
        );
        for (own, other, order, site) in [(&a, &b, "WO-123", "WA"), (&b, &a, "WO-223", "WB")] {
            let args = json!({"order_number":order});
            let found = run(own, &FIND, args.clone());
            assert_eq!(found["ok"], true);
            assert_eq!(run(other, &FIND, args)["code"], "NOT_VISIBLE");
            let reference = json!({"reference":found["data"]["reference"]});
            assert_eq!(run(own, &DELAY, reference.clone())["ok"], true);
            assert_eq!(run(other, &DELAY, reference)["code"], "NOT_VISIBLE");
            let card = describe(own);
            assert_eq!(
                card["capabilities"]["operations"][0]["scope"]["limits"][0]["value"],
                site
            );
        }
    }

    #[test]
    fn world_card_revision_tracks_verified_source_metadata_without_changing_query_data() {
        let mut data: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        let legacy = scoped(&data);
        let old_card = describe(&legacy)["capabilities"].clone();
        assert_eq!(old_card["source"]["label"], "OpenMES");
        assert_eq!(old_card["source"]["version"], "unknown");
        assert!(old_card["source"].get("instance").is_none());

        data["source_instance"] = json!("WA 工厂 / MES 主实例");
        data["source_version"] = json!("fixture-rev-1");
        let configured = scoped(&data);
        let card = describe(&configured)["capabilities"].clone();
        assert_eq!(card["source"]["instance"], "WA 工厂 / MES 主实例");
        assert_eq!(card["source"]["version"], "fixture-rev-1");
        assert_eq!(card["identifiers"], json!([]));
        assert_ne!(card["card_revision"], old_card["card_revision"]);
        for (field, changed) in [
            ("source_instance", "WA 备用"),
            ("source_version", "fixture-rev-2"),
        ] {
            let mut newer = data.clone();
            newer[field] = json!(changed);
            assert_ne!(
                describe(&scoped(&newer))["capabilities"]["card_revision"],
                card["card_revision"]
            );
        }
        let args = json!({"order_number":"WO-123"});
        assert_eq!(
            run(&legacy, &FIND, args.clone()),
            run(&configured, &FIND, args)
        );
    }

    #[test]
    fn world_query_v12_hides_out_of_scope_records_without_claiming_disconnection() {
        let mut data: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        let full = scoped(&data);
        let known = json!({"reference":"ORDER-124"});
        assert_eq!(run(&full, &DELAY, known.clone())["ok"], true);
        data["work_order_delays"] = json!({});
        let restricted = scoped(&data);
        assert_eq!(
            run(&restricted, &DELAY, known),
            run(&restricted, &DELAY, json!({"reference":"ORDER-UNKNOWN"}))
        );
        assert_eq!(
            run(&restricted, &FIND, json!({"order_number":"WO-124"}))["code"],
            "NOT_VISIBLE"
        );
        assert_eq!(describe(&restricted), describe(&full));
        data["site"] = json!("WB");
        assert_ne!(
            describe(&scoped(&data))["capabilities"]["card_revision"],
            describe(&full)["capabilities"]["card_revision"]
        );
    }

    #[test]
    fn world_query_v12_rejects_ambiguous_lookup_and_oversized_evidence() {
        let mut data: Value = serde_json::from_slice(SNAPSHOT).unwrap();
        data["production_due"]["ORDER-124"]["work_order"] = json!("wo-123");
        let analysis = scoped(&data);
        let args = json!({"order_number":"WO-123"});
        assert_eq!(
            analysis
                .read_tool(FIND.tool, args.as_object().unwrap())
                .unwrap()["code"],
            "AMBIGUOUS"
        );
        assert_eq!(
            run(&analysis, &FIND, args),
            fail(
                "INVALID_ARGUMENT",
                "More than one visible work order matches"
            )
        );
        data["source"] = json!("s".repeat(MAX_ENVELOPE_BYTES));
        assert_eq!(
            run(&scoped(&data), &DELAY, json!({"reference":"ORDER-123"}))["code"],
            "WORLD_UNAVAILABLE"
        );
    }
}
