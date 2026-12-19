//! Trusted modeling rules, drafts and scenario version registration.
use std::{
    fs,
    path::{Path, PathBuf},
};

use axum::{
    Json, Router,
    extract::{Path as RoutePath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};

const FIVE_DOMAIN: &str = include_str!("../../fixtures/wa-five-domain.json");
const INCOMPLETE: &str = include_str!("../../fixtures/wa-cnc.json");

#[derive(Clone)]
struct Modeling {
    db: PathBuf,
}

#[derive(Debug)]
struct Error(StatusCode, Value);

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

fn fail(status: StatusCode, code: &str) -> Error {
    Error(status, json!({"ok":false,"code":code}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    baseline: String,
    scenario_id: String,
    version: u32,
    title: String,
    equipment: bool,
    quality: bool,
    warehouse: bool,
    planning: bool,
    lean: bool,
    work_order_stages: bool,
    equipment_events: bool,
    arrival_min_minutes: f64,
    arrival_max_minutes: f64,
    due_minute: u64,
    machining_duration_minutes: u64,
    reject_every: u64,
    rework_minutes: u64,
    scrap_every: u64,
    item_id: String,
    location: String,
    count_minute: u64,
    counted: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftWrite {
    draft_id: String,
    rules: Rules,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompareRequest {
    left: String,
    right: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishRequest {
    draft_id: String,
}

pub(super) fn router(db: PathBuf) -> Router {
    let state = Modeling { db };
    Router::new()
        .route("/api/modeling", get(catalog))
        .route("/api/modeling/validate", post(validate))
        .route("/api/modeling/drafts", post(save_draft))
        .route("/api/modeling/drafts/{draft_id}", get(read_draft))
        .route("/api/modeling/compare", post(compare))
        .route("/api/modeling/publish", post(publish))
        .with_state(state)
        .route_layer(axum::middleware::from_fn(super::preheat::local_only))
}

fn modeling_dir(db: &Path) -> PathBuf {
    let mut path = db.as_os_str().to_os_string();
    path.push(".modeling");
    PathBuf::from(path)
}

fn draft_path(db: &Path, draft_id: &str) -> Result<PathBuf, Error> {
    if !crate::scenario::identifier(draft_id) {
        return Err(fail(StatusCode::BAD_REQUEST, "INVALID_DRAFT"));
    }
    Ok(modeling_dir(db).join(format!("{draft_id}.json")))
}

fn baseline_definition(db: &Path, baseline: &str) -> Result<Value, Error> {
    if baseline == "wa-five-domain" {
        return serde_json::from_str(FIVE_DOMAIN)
            .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "BASELINE"));
    }
    if baseline == "wa-cnc" {
        return serde_json::from_str(INCOMPLETE)
            .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "BASELINE"));
    }
    if let Some(draft_id) = baseline.strip_prefix("draft:") {
        let saved = read_saved(db, draft_id)?;
        return Ok(saved["definition"].clone());
    }
    if let Some(reference) = baseline.strip_prefix("version:") {
        let (scenario, version) = reference
            .rsplit_once('@')
            .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "UNKNOWN_BASELINE"))?;
        let version: u32 = version
            .parse()
            .map_err(|_| fail(StatusCode::BAD_REQUEST, "UNKNOWN_BASELINE"))?;
        return registered_definition(db, scenario, version);
    }
    Err(fail(StatusCode::BAD_REQUEST, "UNKNOWN_BASELINE"))
}

fn registered_definition(db: &Path, scenario: &str, version: u32) -> Result<Value, Error> {
    let connection = Connection::open(db)
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))?;
    let source: String = connection
        .query_row(
            "SELECT definition FROM scenario_definitions WHERE id=?1 AND version=?2",
            rusqlite::params![scenario, version],
            |row| row.get(0),
        )
        .map_err(|_| fail(StatusCode::NOT_FOUND, "VERSION_NOT_FOUND"))?;
    serde_json::from_str(&source)
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))
}

fn issue(field: &str, message: &str, repair: &str) -> Value {
    json!({"field":field,"message":message,"repair":repair})
}

fn rules_from_definition(definition: &Value) -> Value {
    let manufacturing = &definition["manufacturing"];
    let inspection = &manufacturing["automatic_inspection"];
    let facts = &inspection["quality_facts"];
    let warehouse = &definition["warehouse_plan"];
    let count = warehouse["cycle_counts"]
        .get(0)
        .cloned()
        .unwrap_or(json!({}));
    let arrival = definition["event_rules"]
        .as_array()
        .and_then(|rules| {
            rules
                .iter()
                .find(|rule| rule["event"] == "work_order_arrival")
        })
        .cloned()
        .unwrap_or(json!({}));
    let due = definition["analysis_plan"]["due"]["WO-1"]
        .get(0)
        .and_then(|row| row["due_minute"].as_u64())
        .unwrap_or(0);
    json!({
        "equipment": definition.get("equipment_facts").is_some(),
        "quality": inspection.is_object(),
        "warehouse": warehouse.is_object(),
        "planning": due > 0,
        "lean": definition["work_order_stages"] == true,
        "work_order_stages": definition["work_order_stages"] == true,
        "equipment_events": manufacturing["equipment_events"] == true,
        "arrival_min_minutes": arrival["delay"]["min_minutes"],
        "arrival_max_minutes": arrival["delay"]["max_minutes"],
        "due_minute": due,
        "machining_duration_minutes": manufacturing["machining_duration_minutes"],
        "reject_every": inspection["reject_every"],
        "rework_minutes": facts["rework_minutes"].as_u64().unwrap_or(0),
        "scrap_every": facts["scrap_every"].as_u64().unwrap_or(0),
        "item_id": warehouse["legacy_raw"]["item_id"].as_str().unwrap_or("WA-RAW"),
        "location": warehouse["legacy_raw"]["location"].as_str().unwrap_or(""),
        "count_minute": count["minute"].as_u64().unwrap_or(0),
        "counted": count["counted"].as_str().unwrap_or(""),
    })
}

fn apply_rules(db: &Path, rules: &Rules) -> Result<(Value, Vec<Value>), Error> {
    let mut definition = baseline_definition(db, &rules.baseline)?;
    let mut errors = Vec::new();
    if !crate::scenario::identifier(&rules.scenario_id) {
        errors.push(issue(
            "scenario_id",
            "场景编号无效。",
            "使用字母、数字、连字符或下划线，长度不超过 64。",
        ));
    }
    if rules.version == 0 {
        errors.push(issue(
            "version",
            "场景版本必须大于 0。",
            "填写新的正整数版本。",
        ));
    }
    if rules.title.trim().is_empty() || rules.title.len() > 160 {
        errors.push(issue(
            "title",
            "场景标题无效。",
            "填写不超过 160 字的标题。",
        ));
    }
    definition["scenario_id"] = json!(rules.scenario_id);
    definition["version"] = json!(rules.version);
    definition["title"] = json!(rules.title);
    definition["work_order_stages"] = json!(rules.lean && rules.work_order_stages);
    if rules.lean && !rules.work_order_stages {
        errors.push(issue(
            "work_order_stages",
            "精益读取需要工单阶段。",
            "勾选工单阶段后再启用精益。",
        ));
    }
    if let Some(manufacturing) = definition.get_mut("manufacturing") {
        manufacturing["equipment_events"] = json!(rules.equipment_events);
        manufacturing["machining_duration_minutes"] = json!(rules.machining_duration_minutes);
        if rules.machining_duration_minutes == 0
            || rules.machining_duration_minutes > mom_des::MAX_STEP_MINUTES
        {
            errors.push(issue(
                "machining_duration_minutes",
                "加工时长超出允许范围。",
                "填写 1 到 10080 之间的分钟数。",
            ));
        }
        if rules.quality {
            if !manufacturing["automatic_inspection"].is_object() {
                errors.push(issue(
                    "reject_every",
                    "质量读取需要自动终检。",
                    "先为该工厂配置自动终检，再设置拒收间隔。",
                ));
            } else {
                manufacturing["automatic_inspection"]["reject_every"] = json!(rules.reject_every);
                if rules.reject_every == 0 {
                    errors.push(issue(
                        "reject_every",
                        "终检拒收间隔必须大于 0。",
                        "填写每隔多少件拒收一次。",
                    ));
                }
                if rules.rework_minutes > 0 {
                    let facts = json!({
                        "rework_minutes": rules.rework_minutes,
                        "scrap_every": if rules.scrap_every == 0 { Value::Null } else { json!(rules.scrap_every) },
                        "failed_characteristics": manufacturing["automatic_inspection"]["quality_facts"]["failed_characteristics"]
                            .as_array()
                            .cloned()
                            .unwrap_or_else(|| vec![json!("DIAMETER")]),
                    });
                    let mut facts = facts;
                    if rules.scrap_every == 0 {
                        facts.as_object_mut().unwrap().remove("scrap_every");
                    }
                    let parsed: Result<crate::quality_facts::Config, _> =
                        serde_json::from_value(facts.clone());
                    let duration = manufacturing["automatic_inspection"]["duration_minutes"]
                        .as_u64()
                        .unwrap_or(0);
                    if parsed
                        .as_ref()
                        .map(|config| config.valid(duration))
                        .unwrap_or(false)
                    {
                        manufacturing["automatic_inspection"]["quality_facts"] = facts;
                    } else {
                        errors.push(issue(
                            "rework_minutes",
                            "返工时长或报废规则无效。",
                            "返工分钟须大于 0，并与终检时长之和不超过 10080。",
                        ));
                    }
                } else if let Some(inspection) =
                    manufacturing["automatic_inspection"].as_object_mut()
                {
                    inspection.remove("quality_facts");
                }
            }
        } else if let Some(inspection) = manufacturing.get_mut("automatic_inspection") {
            inspection
                .as_object_mut()
                .map(|inspection| inspection.remove("quality_facts"));
        }
    } else {
        errors.push(issue(
            "quality",
            "当前基线没有制造配置。",
            "改选带制造流程的 W-A 基线。",
        ));
    }
    if let Some(rules_list) = definition["event_rules"].as_array_mut() {
        if let Some(arrival) = rules_list
            .iter_mut()
            .find(|rule| rule["event"] == "work_order_arrival")
        {
            arrival["delay"]["min_minutes"] = json!(rules.arrival_min_minutes);
            arrival["delay"]["max_minutes"] = json!(rules.arrival_max_minutes);
        }
    }
    if !(rules.arrival_min_minutes.is_finite()
        && rules.arrival_max_minutes.is_finite()
        && rules.arrival_min_minutes > 0.0
        && rules.arrival_min_minutes <= rules.arrival_max_minutes)
    {
        errors.push(issue(
            "arrival_min_minutes",
            "工单到达间隔无效。",
            "最小间隔须大于 0，且不超过最大间隔。",
        ));
    }
    if rules.equipment {
        if !rules.equipment_events {
            errors.push(issue(
                "equipment_events",
                "设备事实需要工艺设备事件。",
                "启用设备事件，并保持报警关闭。",
            ));
        }
        let devices = definition["production_flow"]["devices"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let selected: Vec<_> = ["VMC-01", "VMC-02", "VMC-03"]
            .into_iter()
            .filter(|id| devices.iter().any(|device| device["id"] == *id))
            .map(|id| (id.to_string(), json!({})))
            .collect();
        if selected.is_empty() {
            errors.push(issue(
                "equipment",
                "工厂结构中没有可登记的加工设备。",
                "先在基线中保留 VMC 设备。",
            ));
        } else {
            definition["equipment_facts"] =
                json!({"devices": selected.into_iter().collect::<serde_json::Map<_,_>>()});
        }
        definition["model_parameters"]["alarm_enabled"] = json!(false);
    } else if let Some(object) = definition.as_object_mut() {
        object.remove("equipment_facts");
    }
    if rules.warehouse {
        if !crate::inventory::LOCATIONS.contains(&rules.location.as_str()) {
            errors.push(issue("location", "库位未登记。", "选择 RAW-01 或 RAW-02。"));
        }
        if !crate::scenario::identifier(&rules.item_id) {
            errors.push(issue(
                "item_id",
                "物料编号无效。",
                "填写已使用的物料编号，例如 WA-RAW。",
            ));
        }
        let finished = definition["manufacturing"]["automatic_inspection"]["item_id"].as_str();
        if finished == Some(rules.item_id.as_str()) {
            errors.push(issue(
                "item_id",
                "原料与成品不能使用同一物料。",
                "原料使用 WA-RAW，成品保持终检物料。",
            ));
        }
        if crate::inventory::parse_quantity(&rules.counted).is_none() || rules.counted.contains('.')
        {
            errors.push(issue("counted", "盘点数量无效。", "填写非负整数件数。"));
        }
        definition["warehouse_plan"] = json!({
            "legacy_raw": {
                "item_id": rules.item_id,
                "revision": 1,
                "location": rules.location,
                "unit": "each"
            },
            "cycle_counts": [{
                "count_id": "RAW-COUNT",
                "key": {
                    "item_id": rules.item_id,
                    "revision": 1,
                    "location": rules.location,
                    "unit": "each"
                },
                "minute": rules.count_minute,
                "counted": rules.counted
            }]
        });
    } else if let Some(object) = definition.as_object_mut() {
        object.remove("warehouse_plan");
    }
    if rules.planning {
        if rules.due_minute == 0 {
            errors.push(issue(
                "due_minute",
                "计划读取需要交期。",
                "填写大于 0 的交期分钟。",
            ));
        }
        let orders = definition["work_orders"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !orders.iter().any(|order| order == "WO-1") {
            errors.push(issue(
                "due_minute",
                "交期没有对应工单。",
                "把交期挂到基线工单 WO-1。",
            ));
        }
        if definition.get("order_arrival_template").is_none() {
            errors.push(issue(
                "arrival_min_minutes",
                "计划交期需要工单到达。",
                "改选包含到达模板的基线。",
            ));
        }
        let mut plan = definition
            .get("analysis_plan")
            .cloned()
            .unwrap_or_else(|| json!({}));
        plan["due"] = json!({"WO-1":[{"effective_minute":0,"due_minute":rules.due_minute}]});
        definition["analysis_plan"] = plan;
    } else if let Some(plan) = definition.get_mut("analysis_plan") {
        if let Some(object) = plan.as_object_mut() {
            object.remove("due");
        }
    }
    if errors.is_empty() {
        let source = definition.to_string();
        if let Err(error) = crate::scenario::Scenarios::validate_definition(&source) {
            errors.push(issue(
                "definition",
                &error.to_string(),
                "按提示修正对应生成规则后重新校验。",
            ));
        }
    }
    Ok((definition, errors))
}

fn read_saved(db: &Path, draft_id: &str) -> Result<Value, Error> {
    let path = draft_path(db, draft_id)?;
    let source =
        fs::read_to_string(path).map_err(|_| fail(StatusCode::NOT_FOUND, "DRAFT_NOT_FOUND"))?;
    serde_json::from_str(&source)
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))
}

async fn catalog(State(state): State<Modeling>) -> Result<Json<Value>, Error> {
    let _ = crate::scenario::Scenarios::new(state.db.clone(), None)
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))?;
    let five: Value = serde_json::from_str(FIVE_DOMAIN).unwrap();
    let incomplete: Value = serde_json::from_str(INCOMPLETE).unwrap();
    let mut drafts = Vec::new();
    if let Ok(entries) = fs::read_dir(modeling_dir(&state.db)) {
        for entry in entries.flatten() {
            if let Ok(source) = fs::read_to_string(entry.path())
                && let Ok(saved) = serde_json::from_str::<Value>(&source)
            {
                drafts.push(json!({
                    "draft_id": saved["draft_id"],
                    "scenario_id": saved["definition"]["scenario_id"],
                    "version": saved["definition"]["version"],
                }));
            }
        }
    }
    let connection = Connection::open(&state.db)
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))?;
    let mut versions = Vec::new();
    let mut statement = connection
        .prepare("SELECT id, version FROM scenario_definitions ORDER BY id, version")
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
        })
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))?;
    for row in rows.flatten() {
        versions.push(json!({"scenario_id": row.0, "version": row.1}));
    }
    Ok(Json(json!({
        "baselines": [
            {"id":"wa-five-domain","title": five["title"], "kind":"complete", "rules": rules_from_definition(&five)},
            {"id":"wa-cnc","title": incomplete["title"], "kind":"incomplete", "rules": rules_from_definition(&incomplete)},
        ],
        "drafts": drafts,
        "versions": versions,
        "publication_unchanged": true,
    })))
}

async fn validate(
    State(state): State<Modeling>,
    Json(rules): Json<Rules>,
) -> Result<Json<Value>, Error> {
    let (definition, errors) = apply_rules(&state.db, &rules)?;
    Ok(Json(json!({
        "ok": errors.is_empty(),
        "definition": definition,
        "errors": errors,
    })))
}

async fn save_draft(
    State(state): State<Modeling>,
    Json(body): Json<DraftWrite>,
) -> Result<Json<Value>, Error> {
    let (definition, errors) = apply_rules(&state.db, &body.rules)?;
    if !errors.is_empty() {
        return Err(Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"ok":false,"errors":errors}),
        ));
    }
    fs::create_dir_all(modeling_dir(&state.db))
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))?;
    let saved = json!({"draft_id": body.draft_id, "rules": body.rules, "definition": definition});
    fs::write(draft_path(&state.db, &body.draft_id)?, saved.to_string())
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))?;
    Ok(Json(saved))
}

async fn read_draft(
    State(state): State<Modeling>,
    RoutePath(draft_id): RoutePath<String>,
) -> Result<Json<Value>, Error> {
    Ok(Json(read_saved(&state.db, &draft_id)?))
}

fn diff(left: &Value, right: &Value, path: &str, out: &mut Vec<Value>) {
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => {
            let mut keys: Vec<_> = left.keys().chain(right.keys()).cloned().collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                let next = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                diff(
                    left.get(&key).unwrap_or(&Value::Null),
                    right.get(&key).unwrap_or(&Value::Null),
                    &next,
                    out,
                );
            }
        }
        _ if left != right => out.push(json!({"field": path, "left": left, "right": right})),
        _ => {}
    }
}

async fn compare(
    State(state): State<Modeling>,
    Json(body): Json<CompareRequest>,
) -> Result<Json<Value>, Error> {
    let left = read_saved(&state.db, &body.left)?;
    let right = read_saved(&state.db, &body.right)?;
    let mut changes = Vec::new();
    diff(&left["definition"], &right["definition"], "", &mut changes);
    Ok(Json(json!({"ok":true,"changes":changes})))
}

async fn publish(
    State(state): State<Modeling>,
    Json(body): Json<PublishRequest>,
) -> Result<Json<Value>, Error> {
    let saved = read_saved(&state.db, &body.draft_id)?;
    let definition = &saved["definition"];
    let source = definition.to_string();
    crate::scenario::Scenarios::validate_definition(&source)
        .map_err(|error| Error(StatusCode::UNPROCESSABLE_ENTITY, json!({"ok":false,"errors":[issue("definition", &error.to_string(), "重新校验草稿后再注册。")]})))?;
    let scenario = definition["scenario_id"].as_str().unwrap_or("");
    let version = definition["version"].as_u64().unwrap_or(0) as u32;
    if registered_definition(&state.db, scenario, version).is_ok() {
        return Err(fail(StatusCode::CONFLICT, "VERSION_EXISTS"));
    }
    let store = crate::scenario::Scenarios::new(state.db.clone(), None)
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))?;
    let path = modeling_dir(&state.db).join(format!("{}-publish.json", body.draft_id));
    fs::create_dir_all(modeling_dir(&state.db))
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))?;
    fs::write(&path, &source)
        .map_err(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "MODEL_STORAGE"))?;
    store
        .register(&path)
        .map_err(|_| fail(StatusCode::CONFLICT, "VERSION_EXISTS"))?;
    Ok(Json(json!({
        "ok": true,
        "scenario_id": scenario,
        "version": version,
        "publication_unchanged": true,
    })))
}

impl serde::Serialize for Rules {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        json!({
            "baseline": self.baseline,
            "scenario_id": self.scenario_id,
            "version": self.version,
            "title": self.title,
            "equipment": self.equipment,
            "quality": self.quality,
            "warehouse": self.warehouse,
            "planning": self.planning,
            "lean": self.lean,
            "work_order_stages": self.work_order_stages,
            "equipment_events": self.equipment_events,
            "arrival_min_minutes": self.arrival_min_minutes,
            "arrival_max_minutes": self.arrival_max_minutes,
            "due_minute": self.due_minute,
            "machining_duration_minutes": self.machining_duration_minutes,
            "reject_every": self.reject_every,
            "rework_minutes": self.rework_minutes,
            "scrap_every": self.scrap_every,
            "item_id": self.item_id,
            "location": self.location,
            "count_minute": self.count_minute,
            "counted": self.counted,
        })
        .serialize(serializer)
    }
}
