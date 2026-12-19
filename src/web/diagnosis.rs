//! Trusted per-operation diagnosis. Public discovery stays minimal.
use std::fs;

use axum::{
    Json, Router,
    extract::Query,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use mom_mcp::mes_world::{DESKTOP_OPERATIONS, DesktopDomains};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::simulation::Simulation;

#[derive(Deserialize)]
struct Window {
    operation: Option<String>,
    from_minute: Option<u64>,
    to_minute: Option<u64>,
    quality_operation: Option<String>,
}

struct Reply(StatusCode, Value);

impl IntoResponse for Reply {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

pub(super) fn router() -> Router {
    Router::new()
        .route("/api/worlds/diagnosis", get(diagnose))
        .route_layer(axum::middleware::from_fn(super::preheat::local_only))
}

async fn diagnose(Query(window): Query<Window>) -> Reply {
    match report(&window) {
        Ok(value) => Reply(StatusCode::OK, value),
        Err(code) => Reply(StatusCode::BAD_REQUEST, json!({"ok":false,"code":code})),
    }
}

fn report(window: &Window) -> Result<Value, &'static str> {
    if let Some(operation) = window.operation.as_deref()
        && !DESKTOP_OPERATIONS.iter().any(|entry| entry.id == operation)
    {
        return Err("INVALID_ARGUMENT");
    }
    let checked_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let source_status = source_status();
    let client = client_policy();
    let bound = load_binding();
    let clock = bound.as_ref().map(|run| run.clock).unwrap_or(0);
    let from = window.from_minute.unwrap_or(0);
    let to = window.to_minute.unwrap_or(clock.saturating_add(1));
    if from >= to || to > clock.saturating_add(1) || to - from > 7 * 1440 {
        return Err("INVALID_ARGUMENT");
    }
    let quality_operation = window.quality_operation.as_deref();
    let mut items = Vec::new();
    for operation in DESKTOP_OPERATIONS {
        if window
            .operation
            .as_deref()
            .is_some_and(|wanted| wanted != operation.id)
        {
            continue;
        }
        items.push(operation_item(
            operation,
            bound.as_ref(),
            &source_status,
            &client,
            from,
            to,
            quality_operation,
            &checked_at,
        ));
        if matches!(
            operation.id,
            "mes.quality.read_overview" | "mes.quality.read_cohort"
        ) {
            items.extend(rework_fields(
                operation.id,
                bound.as_ref(),
                &source_status,
                from,
                to,
                quality_operation,
                &checked_at,
            ));
        }
    }
    Ok(json!({
        "checked_at": checked_at,
        "source_status": source_status,
        "client_policy": if client.is_some() { "recorded" } else { "unverified" },
        "client_note": if client.is_some() {
            "已对照 AgentPod 策略证据。"
        } else {
            "到 AgentPod 对照有效操作。当前不能判定客户端关闭。"
        },
        "items": items,
        "local_simulation": true,
        "deployment_verified": false,
    }))
}

struct BoundRun {
    definition: Value,
    requested: DesktopDomains,
    clock: u64,
    events: Vec<(u64, String)>,
}

fn load_binding() -> Option<BoundRun> {
    let path = std::env::var_os("MOM_WORLD_BINDING")?;
    let binding: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let mes = binding.get("mes")?;
    if mes.get("kind")?.as_str()? != "run" {
        return None;
    }
    let db = mes.get("db")?.as_str()?;
    let run = mes.get("run")?.as_str()?;
    let requested: DesktopDomains =
        serde_json::from_value(mes.get("desktops").cloned().unwrap_or(json!({})))
            .unwrap_or_default();
    let connection = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let definition: String = connection
        .query_row(
            "SELECT d.definition FROM scenario_runs r
             JOIN scenario_definitions d ON d.id=r.scenario AND d.version=r.version
             WHERE r.id=?1 AND NOT r.closed",
            [run],
            |row| row.get(0),
        )
        .optional()
        .ok()??;
    let state: Option<String> = connection
        .query_row("SELECT state FROM des_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()
        .ok()?;
    let simulation = state
        .as_deref()
        .map(serde_json::from_str::<Simulation>)
        .transpose()
        .ok()?;
    let (clock, events) = simulation.map_or((0, Vec::new()), |simulation| {
        (
            simulation.timeline.clock,
            simulation
                .timeline
                .events
                .into_iter()
                .map(|event| (event.minute, event.kind))
                .collect(),
        )
    });
    Some(BoundRun {
        definition: serde_json::from_str(&definition).ok()?,
        requested,
        clock,
        events,
    })
}

fn source_status() -> String {
    let Some(report) = std::env::var_os("MOM_WORLD_REPORT") else {
        return "unconfigured".into();
    };
    let Ok(bytes) = fs::read(report) else {
        return "unverified".into();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return "unverified".into();
    };
    value["mes"]["status"]
        .as_str()
        .unwrap_or("unverified")
        .to_owned()
}

fn client_policy() -> Option<Vec<String>> {
    let path = std::env::var_os("MOM_AGENTPOD_POLICY")?;
    let value: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let operations = value.get("operations")?.as_array()?;
    Some(
        operations
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
    )
}

fn manufacturing(definition: &Value) -> bool {
    definition
        .get("manufacturing")
        .is_some_and(Value::is_object)
}

fn connected(operation: &mom_mcp::mes_world::DesktopOperation, run: &BoundRun) -> bool {
    let definition = &run.definition;
    let manufacturing = manufacturing(definition);
    let enabled = match operation.domain {
        mom_mcp::mes_world::DesktopDomain::Equipment => {
            run.requested.equipment
                && manufacturing
                && definition
                    .get("production_flow")
                    .is_some_and(Value::is_object)
        }
        mom_mcp::mes_world::DesktopDomain::Quality => run.requested.quality && manufacturing,
        mom_mcp::mes_world::DesktopDomain::Warehouse => {
            run.requested.warehouse
                && definition
                    .get("warehouse_plan")
                    .is_some_and(Value::is_object)
        }
        mom_mcp::mes_world::DesktopDomain::Planning => {
            run.requested.planning
                && manufacturing
                && definition["analysis_plan"]["due"]
                    .as_object()
                    .is_some_and(|due| !due.is_empty())
        }
        mom_mcp::mes_world::DesktopDomain::Lean => {
            run.requested.lean && manufacturing && definition["work_order_stages"] == true
        }
    };
    enabled
        && (operation.tool != "read_production_trend"
            || definition["manufacturing"]["automatic_inspection"].is_object())
}

fn missing_prerequisite(
    operation: &mom_mcp::mes_world::DesktopOperation,
    definition: &Value,
) -> bool {
    let manufacturing = manufacturing(definition);
    match operation.domain_key() {
        "equipment" => {
            !manufacturing
                || !definition
                    .get("production_flow")
                    .is_some_and(Value::is_object)
        }
        "quality" => !manufacturing,
        "warehouse" => !definition
            .get("warehouse_plan")
            .is_some_and(Value::is_object),
        "planning" if operation.tool == "read_production_trend" => {
            !definition["analysis_plan"]["due"]
                .as_object()
                .is_some_and(|due| !due.is_empty())
                || !definition["manufacturing"]["automatic_inspection"].is_object()
        }
        "planning" => {
            !manufacturing
                || !definition["analysis_plan"]["due"]
                    .as_object()
                    .is_some_and(|due| !due.is_empty())
        }
        "lean" => !manufacturing || definition["work_order_stages"] != true,
        _ => false,
    }
}

fn authorized(operation: &mom_mcp::mes_world::DesktopOperation, requested: DesktopDomains) -> bool {
    requested.enabled(operation.domain)
}

fn has_event(run: &BoundRun, kind: &str) -> bool {
    run.events.iter().any(|(_, event)| event == kind)
}

fn event_in_window(run: &BoundRun, kind: &str, from: u64, to: u64) -> bool {
    run.events
        .iter()
        .any(|(minute, event)| event == kind && (from..to).contains(minute))
}

fn rework_configured(definition: &Value) -> bool {
    definition["manufacturing"]["automatic_inspection"]
        .get("quality_facts")
        .is_some_and(Value::is_object)
}

fn item(
    id: &str,
    label: &str,
    domain: &str,
    field: Option<&str>,
    public_status: &str,
    cause: &str,
    owner: &str,
    action: &str,
    evidence: &str,
    checked_at: &str,
    client: &str,
) -> Value {
    json!({
        "id": id,
        "label": label,
        "domain": domain,
        "field": field,
        "public_status": public_status,
        "public_reason": if public_status == "not_connected" { json!("source_lacks_capability") } else { Value::Null },
        "cause": cause,
        "owner": owner,
        "action": action,
        "evidence": evidence,
        "checked_at": checked_at,
        "client": client,
    })
}

fn client_state(client: &Option<Vec<String>>, operation: &str) -> &'static str {
    match client {
        None => "unverified",
        Some(operations) if operations.iter().any(|id| id == operation) => "enabled",
        Some(_) => "disabled",
    }
}

fn operation_item(
    operation: &mom_mcp::mes_world::DesktopOperation,
    run: Option<&BoundRun>,
    source_status: &str,
    client: &Option<Vec<String>>,
    from: u64,
    to: u64,
    _quality_operation: Option<&str>,
    checked_at: &str,
) -> Value {
    let client_state = client_state(client, operation.id);
    let label = operation.label();
    let domain = operation.domain_key();
    if source_status == "offline" {
        return item(
            operation.id,
            label,
            domain,
            None,
            "unknown",
            "source_offline",
            "来源",
            "核对当前来源及监听器。连接保持原绑定。",
            "来源核验报告为离线。",
            checked_at,
            client_state,
        );
    }
    let Some(run) = run else {
        return item(
            operation.id,
            label,
            domain,
            None,
            "unknown",
            "unconfigured",
            "部署",
            "配置绑定并以联合启动方式运行。",
            "当前没有可核验的运行绑定。",
            checked_at,
            client_state,
        );
    };
    let available = connected(operation, run);
    let public_status = if available {
        "enabled"
    } else {
        "not_connected"
    };
    if !authorized(operation, run.requested) {
        return item(
            operation.id,
            label,
            domain,
            None,
            public_status,
            "deployment_unauthorized",
            "部署",
            "申请该业务域的部署授权。",
            "绑定未开启该业务域。",
            checked_at,
            client_state,
        );
    }
    if missing_prerequisite(operation, &run.definition) || !available {
        return item(
            operation.id,
            label,
            domain,
            None,
            public_status,
            "missing_config",
            "建模",
            "补齐冻结场景前提后登记新版本，并生成新运行。",
            "已授权，但冻结场景缺少该读取的前提。",
            checked_at,
            client_state,
        );
    }
    let prerequisite = match operation.id {
        "mes.lean.read_overview" | "mes.lean.read_work_order_flow" => {
            Some("work_order_stage_changed")
        }
        "mes.production.read_trend" => Some("inspection_operations_completed"),
        "mes.warehouse.read_inventory_cycle_count" => None,
        _ => None,
    };
    if let Some(kind) = prerequisite {
        if !has_event(run, kind) {
            return item(
                operation.id,
                label,
                domain,
                None,
                public_status,
                "facts_not_generated",
                "运行",
                "推进当前运行，或按该冻结版本生成新运行。",
                "场景已具备条件，当前运行尚未提交对应事实。",
                checked_at,
                client_state,
            );
        }
        if !event_in_window(run, kind, from, to) {
            return item(
                operation.id,
                label,
                domain,
                None,
                public_status,
                "window_empty",
                "查询",
                "调整查询窗口，使窗口覆盖已提交事实。",
                "运行已有对应事实，当前窗口没有记录。",
                checked_at,
                client_state,
            );
        }
    }
    if operation.id == "mes.warehouse.read_inventory_cycle_count" {
        let counts = run.definition["warehouse_plan"]["cycle_counts"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if counts.is_empty() {
            return item(
                operation.id,
                label,
                domain,
                None,
                public_status,
                "missing_config",
                "建模",
                "在仓库计划中登记盘点后生成新运行。",
                "仓库计划没有盘点记录。",
                checked_at,
                client_state,
            );
        }
        let due = counts.iter().any(|count| {
            count["minute"]
                .as_u64()
                .is_some_and(|minute| minute <= run.clock)
        });
        let in_window = counts.iter().any(|count| {
            count["minute"]
                .as_u64()
                .is_some_and(|minute| (from..to).contains(&minute) && minute <= run.clock)
        });
        if !due {
            return item(
                operation.id,
                label,
                domain,
                None,
                public_status,
                "facts_not_generated",
                "运行",
                "推进运行到盘点分钟之后。",
                "盘点时点尚未到达，当前运行没有盘点事实。",
                checked_at,
                client_state,
            );
        }
        if !in_window {
            return item(
                operation.id,
                label,
                domain,
                None,
                public_status,
                "window_empty",
                "查询",
                "调整查询窗口以覆盖盘点分钟。",
                "盘点已提交，当前窗口没有盘点记录。",
                checked_at,
                client_state,
            );
        }
    }
    if client_state == "disabled" {
        return item(
            operation.id,
            label,
            domain,
            None,
            public_status,
            "client_disabled",
            "AgentPod",
            "在 AgentPod 打开该有效操作后复核。",
            "AgentPod 策略证据未包含该操作。",
            checked_at,
            client_state,
        );
    }
    item(
        operation.id,
        label,
        domain,
        None,
        public_status,
        "available",
        "运行",
        "按当前窗口复核业务读数。",
        "公开发现为已接入，当前窗口可读取。",
        checked_at,
        client_state,
    )
}

fn rework_fields(
    operation: &str,
    run: Option<&BoundRun>,
    source_status: &str,
    from: u64,
    to: u64,
    quality_operation: Option<&str>,
    checked_at: &str,
) -> Vec<Value> {
    let fields = [
        ("rework.quantity", "返工件数"),
        ("rework.attempts", "返工次数"),
        ("rework.occupation_minutes", "返工占用分钟"),
    ];
    let quality = DESKTOP_OPERATIONS
        .iter()
        .find(|entry| entry.id == operation)
        .expect("quality operation");
    fields
        .into_iter()
        .map(|(field, label)| {
            if source_status == "offline" {
                return item(
                    operation,
                    label,
                    "quality",
                    Some(field),
                    "unknown",
                    "source_offline",
                    "来源",
                    "核对当前来源及监听器。连接保持原绑定。",
                    "来源离线，返工指标未核实。",
                    checked_at,
                    "unverified",
                );
            }
            let Some(run) = run else {
                return item(
                    operation,
                    label,
                    "quality",
                    Some(field),
                    "unknown",
                    "unconfigured",
                    "部署",
                    "配置绑定并以联合启动方式运行。",
                    "当前没有可核验的运行绑定。",
                    checked_at,
                    "unverified",
                );
            };
            let card = if connected(quality, run) {
                "enabled"
            } else {
                "not_connected"
            };
            if card != "enabled" {
                let cause = if !run.requested.quality {
                    "deployment_unauthorized"
                } else {
                    "missing_config"
                };
                return item(
                    operation,
                    label,
                    "quality",
                    Some(field),
                    card,
                    cause,
                    if cause == "deployment_unauthorized" { "部署" } else { "建模" },
                    if cause == "deployment_unauthorized" {
                        "申请质量域的部署授权。"
                    } else {
                        "补齐制造运行后生成新运行。"
                    },
                    "质量总览尚未接入，返工字段随卡片不可用。",
                    checked_at,
                    "unverified",
                );
            }
            if !rework_configured(&run.definition) {
                return item(
                    operation,
                    label,
                    "quality",
                    Some(field),
                    card,
                    "missing_config",
                    "建模",
                    "在自动终检中登记返工事实后生成新运行。",
                    "质量总览已接入。返工覆盖为 REWORK_FACTS_UNAVAILABLE，数量和次数为未知，不能填零。",
                    checked_at,
                    "unverified",
                );
            }
            if quality_operation.is_some_and(|name| name != "inspection") {
                return item(
                    operation,
                    label,
                    "quality",
                    Some(field),
                    card,
                    "scope_filter",
                    "查询",
                    "取消非终检工序过滤，或改回终检工序。",
                    "当前工序范围不含终检，返工覆盖为 REWORK_FACTS_UNAVAILABLE。",
                    checked_at,
                    "unverified",
                );
            }
            let inspections = has_event(run, "inspection_operations_completed");
            let rework_starts = run
                .events
                .iter()
                .filter(|(minute, kind)| {
                    kind == "quality_rework_started" && (from..to).contains(minute)
                })
                .count();
            let inspections_in_window =
                event_in_window(run, "inspection_operations_completed", from, to);
            if !inspections {
                return item(
                    operation,
                    label,
                    "quality",
                    Some(field),
                    card,
                    "facts_not_generated",
                    "运行",
                    "推进当前运行，直到终检事实提交。",
                    "返工事实已配置，当前运行尚未提交终检。",
                    checked_at,
                    "unverified",
                );
            }
            if !inspections_in_window && rework_starts == 0 {
                return item(
                    operation,
                    label,
                    "quality",
                    Some(field),
                    card,
                    "window_empty",
                    "查询",
                    "调整查询窗口，使窗口覆盖终检或返工。",
                    "运行已有终检，当前窗口没有终检记录。",
                    checked_at,
                    "unverified",
                );
            }
            if rework_starts == 0 {
                return item(
                    operation,
                    label,
                    "quality",
                    Some(field),
                    card,
                    "measured_zero",
                    "运行",
                    "按实测零复核，不要改成未知。",
                    "窗口内已有终检，返工次数为实测零。",
                    checked_at,
                    "unverified",
                );
            }
            item(
                operation,
                label,
                "quality",
                Some(field),
                card,
                "available",
                "运行",
                "按返工实绩复核件数、次数和占用。",
                "窗口内已有返工实绩。",
                checked_at,
                "unverified",
            )
        })
        .collect()
}
