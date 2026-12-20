//! The loopback laboratory owns experiment membership and frozen inputs.
use std::{fs, io::Read, path::Path};

use axum::{
    Json, Router,
    extract::{Path as RoutePath, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Job, Membership, Plan, Workbench, internal, read_json, write_json};
use crate::settings::Settings;

const SCENARIO: &str = include_str!("../../fixtures/wa-weekly-analysis.json");
const FIVE_DOMAIN: &str = include_str!("../../fixtures/wa-five-domain.json");
const START: &str = "2030-01-01T06:00:00Z";

#[derive(Clone)]
struct Lab {
    workbench: Workbench,
    settings: Option<Settings>,
    db: std::path::PathBuf,
}

#[derive(Debug)]
struct Error(StatusCode, &'static str);

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}

type Reply<T> = Result<Json<T>, Error>;

const NOT_FOUND: Error = Error(StatusCode::NOT_FOUND, "EXPERIMENT_NOT_FOUND");
const CONFLICT: Error = Error(StatusCode::CONFLICT, "EXPERIMENT_STATE_CONFLICT");
const INVALID_ID: Error = Error(StatusCode::BAD_REQUEST, "INVALID_ID");

fn storage(error: impl Into<anyhow::Error>) -> Error {
    Error(internal(error.into()).status, "EXPERIMENT_STORAGE")
}

fn invalid(code: &'static str) -> Error {
    Error(StatusCode::UNPROCESSABLE_ENTITY, code)
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Factory {
    Sample,
    Site { site: String, version: i64 },
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    id: String,
    name: String,
    factory: Factory,
    scenario: String,
    minutes: u32,
    seed: u32,
    initial_stock: u32,
    #[serde(default)]
    targets: Vec<String>,
    #[serde(default = "complete_coverage")]
    coverage: String,
    #[serde(default)]
    preview_fingerprint: Option<String>,
}

fn complete_coverage() -> String {
    "complete".into()
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Frozen {
    start: String,
    settings: Value,
    scenario: Value,
    model_version: String,
    #[serde(default)]
    preflight: Value,
    #[serde(default)]
    preview_fingerprint: String,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Group {
    Baseline,
    Intervention,
}

#[derive(Deserialize, Serialize)]
struct Experiment {
    definition: Definition,
    input: Frozen,
    #[serde(default)]
    created_at_ms: u64,
    archived: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunRequest {
    id: String,
    group: Group,
    reproduced_from: Option<String>,
}

pub(super) fn router(
    workbench: Workbench,
    settings: Option<Settings>,
    ui: crate::web::Ui,
    db: std::path::PathBuf,
) -> Router {
    Router::new()
        .route(
            "/lab",
            get(move || async move {
                ui.page(
                    include_str!("../../web/lab.html"),
                    "lab",
                    "模拟实验室 / 实验方案",
                    false,
                )
            }),
        )
        .route(
            "/lab.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../../web/lab.js"),
                )
            }),
        )
        .route("/api/experiments", get(list).post(create))
        .route("/api/experiments/versions", get(versions))
        .route("/api/experiments/scenarios", get(scenarios))
        .route("/api/experiments/preview", post(preview))
        .route("/api/experiments/{id}", get(detail))
        .route("/api/experiments/{id}/archive", post(archive))
        .route("/api/experiments/{id}/runs", post(run))
        .route("/api/experiments/{id}/runs/{job}/resume", post(resume))
        .route_layer(axum::middleware::from_fn(super::local_only))
        .with_state(Lab {
            workbench,
            settings,
            db,
        })
}

impl Lab {
    fn path(&self, id: &str) -> Result<std::path::PathBuf, Error> {
        self.workbench.folder(id).map_err(|_| INVALID_ID)?;
        Ok(self
            .workbench
            .0
            .root
            .join("experiments")
            .join(format!("{id}.json")))
    }

    fn open(&self, id: &str) -> Result<Experiment, Error> {
        read_json(&self.path(id)?)
            .map_err(storage)?
            .ok_or(NOT_FOUND)
    }

    fn jobs(&self, id: &str) -> Result<Vec<Job>, Error> {
        let mut jobs = self.workbench.jobs().map_err(storage)?;
        jobs.retain(|job| {
            job.plan
                .membership
                .as_ref()
                .is_some_and(|member| member.experiment == id)
        });
        jobs.sort_by(|left, right| {
            (&left.created, &left.plan.id).cmp(&(&right.created, &right.plan.id))
        });
        Ok(jobs)
    }

    fn freeze(&self, definition: &Definition) -> Result<Frozen, Error> {
        self.path(&definition.id)?;
        if definition.name.trim().is_empty() || definition.name.chars().count() > 100 {
            return Err(invalid("INVALID_EXPERIMENT_NAME"));
        }
        if !(1..=super::MOCK_MINUTE_LIMIT).contains(&definition.minutes) {
            return Err(invalid("INVALID_TIME_WINDOW"));
        }
        let scenario = resolve_scenario(&self.db, &definition.scenario)?;
        let opening = scenario["manufacturing"]["initial_stock"].as_u64().unwrap();
        if u64::from(definition.initial_stock) == opening || definition.initial_stock > 1_000_000 {
            return Err(invalid("INVALID_STOCK_INTERVENTION"));
        }
        let centers = scenario["production_flow"]["work_centers"]
            .as_array()
            .unwrap();
        let settings = match &definition.factory {
            Factory::Sample => {
                let work_centers: Vec<_> = centers
                    .iter()
                    .map(|center| json!({"work_center":center["id"],"active":true}))
                    .collect();
                let shifts: Vec<_> = centers.iter().flat_map(|center| {
                    [("A", "06:00", "14:00"), ("B", "14:00", "22:00")].map(|(shift, start, end)| {
                        let id = center["id"].as_str().unwrap();
                        json!({"shift_id":format!("{id}-{shift}"),"work_center":id,"start_local":start,"end_local":end})
                    })
                }).collect();
                json!({"site_id":"SITE-A","active_version":2,"timezone":"America/Vancouver","work_centers":work_centers,"shifts":shifts})
            }
            Factory::Site { site, version } => {
                let configured = self
                    .settings
                    .as_ref()
                    .filter(|settings| settings.site_id() == site)
                    .ok_or_else(|| invalid("SITE_NOT_AUTHORIZED"))?;
                let published = configured
                    .published_snapshot(*version)
                    .map_err(storage)?
                    .ok_or_else(|| invalid("SETTINGS_VERSION_NOT_FOUND"))?;
                let configured_centers = published["work_centers"]
                    .as_array()
                    .ok_or_else(|| invalid("SCENARIO_SETTINGS_INCOMPATIBLE"))?;
                if !centers.iter().all(|center| {
                    configured_centers.iter().any(|configured| {
                        configured["work_center"] == center["id"] && configured["active"] == true
                    })
                }) {
                    return Err(invalid("SCENARIO_SETTINGS_INCOMPATIBLE"));
                }
                published
            }
        };
        let preflight = preflight(
            &scenario,
            definition.minutes,
            &definition.targets,
            &definition.coverage,
        );
        let preview_fingerprint = fingerprint(&definition, &scenario, &preflight);
        if definition
            .preview_fingerprint
            .as_ref()
            .is_some_and(|expected| expected != &preview_fingerprint)
        {
            return Err(invalid("STALE_PREVIEW"));
        }
        Ok(Frozen {
            start: START.into(),
            settings,
            scenario,
            model_version: self.model_version()?,
            preflight,
            preview_fingerprint,
        })
    }

    fn model_version(&self) -> Result<String, Error> {
        // Cache per executable, which is immutable for the lifetime of the web process.
        let mut cached = self
            .workbench
            .0
            .model_version
            .lock()
            .expect("model version lock");
        if let Some(version) = &*cached {
            return Ok(version.clone());
        }
        let mut digest = Sha256::new();
        // Read the executable inode of the running service even if a rebuild replaced the path.
        let executable = if cfg!(target_os = "linux") {
            Path::new("/proc/self/exe")
        } else {
            self.workbench.0.executable.as_path()
        };
        let mut file = fs::File::open(executable).map_err(storage)?;
        let mut buffer = [0; 65536];
        loop {
            let count = file.read(&mut buffer).map_err(storage)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
        digest.update(include_bytes!("../../scripts/run_weekly_des.py"));
        digest.update(include_bytes!("../../scripts/run_workbench_preheat.py"));
        digest.update(include_bytes!("../../scripts/analyze_weekly_des.py"));
        digest.update(include_bytes!("../../scripts/preheat_evidence.py"));
        let version = hex(digest.finalize().as_slice());
        *cached = Some(version.clone());
        Ok(version)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn frozen_run(experiment: &Experiment, group: Group) -> anyhow::Result<Value> {
    let mut scenario = experiment.input.scenario.clone();
    if group == Group::Intervention {
        scenario["manufacturing"]["initial_stock"] = experiment.definition.initial_stock.into();
    }
    let mut input = json!({
        "factory":experiment.definition.factory, "scenario":scenario,
        "settings":experiment.input.settings, "start":experiment.input.start,
        "model_version":experiment.input.model_version, "seed":experiment.definition.seed,
        "minutes":experiment.definition.minutes,
    });
    input.sort_all_objects();
    input["fingerprint"] = hex(Sha256::digest(serde_json::to_vec(&input)?).as_slice()).into();
    Ok(input)
}

async fn versions(State(lab): State<Lab>) -> Reply<Value> {
    let Some(settings) = lab.settings else {
        return Ok(Json(Value::Null));
    };
    Ok(Json(
        json!({"site":settings.site_id(),"versions":settings.published_versions().map_err(storage)?}),
    ))
}

async fn list(State(lab): State<Lab>) -> Reply<Vec<Value>> {
    let mut experiments = Vec::new();
    let folder = lab.workbench.0.root.join("experiments");
    for entry in fs::read_dir(folder).map_err(storage)? {
        let entry = entry.map_err(storage)?;
        if entry.path().extension().is_some_and(|ext| ext == "json")
            && let Some(experiment) = read_json::<Experiment>(&entry.path()).map_err(storage)?
        {
            experiments.push(json!({
                "definition": experiment.definition,
                "archived": experiment.archived,
                "created_at_ms": experiment.created_at_ms,
            }));
        }
    }
    experiments.sort_by(|a, b| {
        b["created_at_ms"]
            .as_u64()
            .cmp(&a["created_at_ms"].as_u64())
            .then_with(|| {
                a["definition"]["name"]
                    .as_str()
                    .cmp(&b["definition"]["name"].as_str())
            })
    });
    Ok(Json(experiments))
}

async fn preview(State(lab): State<Lab>, Json(definition): Json<Definition>) -> Reply<Value> {
    let input = lab.freeze(&definition)?;
    let preflight = input.preflight.clone();
    let preview_fingerprint = input.preview_fingerprint.clone();
    let experiment = Experiment {
        definition,
        input,
        created_at_ms: 0,
        archived: false,
    };
    Ok(Json(json!({
        "baseline":frozen_run(&experiment, Group::Baseline).map_err(storage)?,
        "intervention":frozen_run(&experiment, Group::Intervention).map_err(storage)?,
        "preflight": preflight,
        "preview_fingerprint": preview_fingerprint,
    })))
}

async fn scenarios(State(lab): State<Lab>) -> Reply<Value> {
    let mut items = vec![
        json!({"id":"wa-weekly-analysis","title":"W-A 机加工","version":1}),
        json!({"id":"wa-five-domain","title":"W-A · 五域制造模板","version":1}),
    ];
    let _ = crate::scenario::Scenarios::new(lab.db.clone(), None);
    if let Ok(connection) = rusqlite::Connection::open(&lab.db)
        && let Ok(mut statement) =
            connection.prepare("SELECT id, version FROM scenario_definitions ORDER BY id, version")
        && let Ok(rows) = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
        })
    {
        for row in rows.flatten() {
            if row.0 != "wa-weekly-analysis" && row.0 != "wa-five-domain" {
                items.push(
                    json!({"id": format!("{}@{}", row.0, row.1), "title": row.0, "version": row.1}),
                );
            }
        }
    }
    Ok(Json(json!({"scenarios": items})))
}

fn resolve_scenario(db: &std::path::Path, scenario: &str) -> Result<Value, Error> {
    if scenario == "wa-weekly-analysis" {
        return serde_json::from_str(SCENARIO).map_err(storage);
    }
    if scenario == "wa-five-domain" {
        return serde_json::from_str(FIVE_DOMAIN).map_err(storage);
    }
    let _ = crate::scenario::Scenarios::new(db.to_path_buf(), None).map_err(storage)?;
    let (id, version) = scenario
        .rsplit_once('@')
        .ok_or_else(|| invalid("SCENARIO_NOT_AVAILABLE"))?;
    let version: u32 = version
        .parse()
        .map_err(|_| invalid("SCENARIO_NOT_AVAILABLE"))?;
    let connection = rusqlite::Connection::open(db).map_err(storage)?;
    let source: String = connection
        .query_row(
            "SELECT definition FROM scenario_definitions WHERE id=?1 AND version=?2",
            rusqlite::params![id, version],
            |row| row.get(0),
        )
        .map_err(|_| invalid("SCENARIO_NOT_AVAILABLE"))?;
    serde_json::from_str(&source).map_err(storage)
}

fn fingerprint(definition: &Definition, scenario: &Value, preflight: &Value) -> String {
    let mut input = json!({
        "scenario": scenario,
        "scenario_ref": definition.scenario,
        "minutes": definition.minutes,
        "seed": definition.seed,
        "initial_stock": definition.initial_stock,
        "targets": definition.targets,
        "coverage": definition.coverage,
        "preflight": preflight,
    });
    input.sort_all_objects();
    hex(Sha256::digest(serde_json::to_vec(&input).unwrap_or_default()).as_slice())
}

fn item(id: &str, domain: &str, status: &str, reason: &str, repair: &str) -> Value {
    json!({"id":id,"domain":domain,"status":status,"reason":reason,"repair":repair})
}

fn preflight(scenario: &Value, minutes: u32, targets: &[String], coverage: &str) -> Value {
    let manufacturing = &scenario["manufacturing"];
    let inspection = &manufacturing["automatic_inspection"];
    let stages = scenario["work_order_stages"] == true;
    let warehouse = scenario.get("warehouse_plan").is_some_and(Value::is_object);
    let counts = scenario["warehouse_plan"]["cycle_counts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let due = scenario["analysis_plan"]["due"]
        .as_object()
        .is_some_and(|due| !due.is_empty());
    let rework = inspection
        .get("quality_facts")
        .is_some_and(Value::is_object);
    let inspection_ready = inspection.is_object();
    let lead = manufacturing["machining_duration_minutes"]
        .as_u64()
        .unwrap_or(0)
        + manufacturing["assembly_duration_minutes"]
            .as_u64()
            .unwrap_or(0)
        + inspection["duration_minutes"].as_u64().unwrap_or(0);
    let count_outside = counts
        .iter()
        .any(|count| count["minute"].as_u64().unwrap_or(0) >= u64::from(minutes));
    let mut items = vec![
        item(
            "mes.equipment.read_overview",
            "equipment",
            "after_run",
            "设备总览具备制造与工厂结构条件，事件需运行后确认。",
            "保持工艺设备和班次。",
        ),
        item(
            "mes.equipment.read_state_intervals",
            "equipment",
            "after_run",
            "设备状态区间需运行后确认。",
            "保持设备事件。",
        ),
        item(
            "mes.quality.read_overview",
            "quality",
            if manufacturing.is_object() {
                "after_run"
            } else {
                "missing_config"
            },
            "质量总览依赖制造配置。",
            "改选带制造流程的场景。",
        ),
        item(
            "mes.quality.read_cohort",
            "quality",
            if manufacturing.is_object() {
                "after_run"
            } else {
                "missing_config"
            },
            "质量队列依赖制造配置。",
            "改选带制造流程的场景。",
        ),
        item(
            "mes.quality.read_disposition_queue",
            "quality",
            if manufacturing.is_object() {
                "after_run"
            } else {
                "missing_config"
            },
            "处置队列依赖制造配置。",
            "改选带制造流程的场景。",
        ),
        item(
            "mes.quality.read_observation",
            "quality",
            if manufacturing.is_object() {
                "after_run"
            } else {
                "missing_config"
            },
            "质量观察依赖制造配置。",
            "改选带制造流程的场景。",
        ),
        item(
            "mes.quality.read_batch_impact",
            "quality",
            if manufacturing.is_object() {
                "after_run"
            } else {
                "missing_config"
            },
            "批次影响依赖制造配置。",
            "改选带制造流程的场景。",
        ),
        item(
            "mes.warehouse.read_overview",
            "warehouse",
            if warehouse {
                "after_run"
            } else {
                "missing_config"
            },
            if warehouse {
                "仓库总览已配置，收发需运行后确认。"
            } else {
                "缺少仓库计划。"
            },
            "在建模中补仓库计划和库位。",
        ),
        item(
            "mes.warehouse.read_stock_position",
            "warehouse",
            if warehouse { "ready" } else { "missing_config" },
            if warehouse {
                "库存余额可按仓库计划读取。"
            } else {
                "缺少仓库计划。"
            },
            "在建模中补仓库计划。",
        ),
        item(
            "mes.warehouse.read_inventory_window",
            "warehouse",
            if warehouse {
                "after_run"
            } else {
                "missing_config"
            },
            if warehouse {
                "收发存需运行后确认。"
            } else {
                "缺少仓库计划。"
            },
            "在建模中补仓库计划。",
        ),
        item(
            "mes.warehouse.read_material_readiness",
            "warehouse",
            if warehouse {
                "after_run"
            } else {
                "missing_config"
            },
            if warehouse {
                "齐套需运行后确认。"
            } else {
                "缺少仓库计划。"
            },
            "在建模中补仓库计划。",
        ),
        item(
            "mes.warehouse.read_inventory_cycle_count",
            "warehouse",
            if !warehouse {
                "missing_config"
            } else if counts.is_empty() {
                "partial"
            } else if count_outside {
                "partial"
            } else {
                "after_run"
            },
            if !warehouse {
                "缺少仓库计划。"
            } else if counts.is_empty() {
                "仅有余额，没有盘点。"
            } else if count_outside {
                "盘点分钟超出模拟周期。"
            } else {
                "盘点已配置，结果需运行后确认。"
            },
            "补盘点时间和数量，或延长模拟周期。",
        ),
        item(
            "mes.planning.read_overview",
            "planning",
            if due { "ready" } else { "missing_config" },
            if due {
                "计划总览已配置交期。"
            } else {
                "缺少交期。"
            },
            "在建模中补工单交期。",
        ),
        item(
            "mes.planning.read_orders",
            "planning",
            if due { "after_run" } else { "missing_config" },
            if due {
                "在制工单需运行后确认。"
            } else {
                "缺少交期。"
            },
            "在建模中补工单到达与交期。",
        ),
        item(
            "mes.planning.read_changes",
            "planning",
            if due { "after_run" } else { "missing_config" },
            if due {
                "计划变更需运行后确认。"
            } else {
                "缺少交期。"
            },
            "在建模中补交期。",
        ),
        item(
            "mes.production.read_trend",
            "planning",
            if due && inspection_ready {
                "after_run"
            } else {
                "missing_config"
            },
            "生产趋势需要交期和自动终检。",
            "补交期和自动终检。",
        ),
        item(
            "mes.lean.read_overview",
            "lean",
            if stages {
                "after_run"
            } else {
                "missing_config"
            },
            if stages {
                "精益总览已启用工单阶段。"
            } else {
                "缺少工单阶段。"
            },
            "在建模中启用工单阶段。",
        ),
        item(
            "mes.lean.read_work_order_flow",
            "lean",
            if stages {
                "after_run"
            } else {
                "missing_config"
            },
            if stages {
                "工单流动需运行后用在制实例确认。"
            } else {
                "缺少工单阶段。"
            },
            "在建模中启用工单阶段。",
        ),
        item(
            "quality.rework.coverage",
            "quality",
            if rework { "ready" } else { "partial" },
            if rework {
                "返工覆盖已配置自动终检事实。"
            } else {
                "未配置返工事实，质量域仍可读取，返工指标未知。"
            },
            "在建模中补返工时长。",
        ),
        item(
            "quality.rework.quantity",
            "quality",
            if rework { "after_run" } else { "partial" },
            if rework {
                "返工数量需运行后确认。"
            } else {
                "缺少返工事实，数量保持未知。"
            },
            "补自动返工事实。",
        ),
        item(
            "quality.rework.attempts",
            "quality",
            if rework { "after_run" } else { "partial" },
            if rework {
                "返工次数需运行后确认。"
            } else {
                "缺少返工事实，次数保持未知。"
            },
            "补自动返工事实。",
        ),
        item(
            "quality.rework.occupation_minutes",
            "quality",
            if rework { "after_run" } else { "partial" },
            if rework {
                "返工占用需运行后确认。"
            } else {
                "缺少返工事实，占用保持未知。"
            },
            "补自动返工事实。",
        ),
        item(
            "quality.first_pass_yield",
            "quality",
            if !inspection_ready {
                "missing_config"
            } else if u64::from(minutes) < lead {
                "partial"
            } else {
                "after_run"
            },
            if !inspection_ready {
                "缺少自动终检。"
            } else if u64::from(minutes) < lead {
                "模拟周期短于首检前置时间，首检分母将为 0。"
            } else {
                "首检通过率需运行后确认。"
            },
            "延长模拟周期或补自动终检。",
        ),
    ];
    if !targets.is_empty() {
        items.retain(|entry| {
            targets.iter().any(|target| entry["id"] == *target)
                || entry["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("quality."))
        });
    }
    json!({
        "coverage": coverage,
        "minutes": minutes,
        "authorization_unknown": true,
        "items": items,
        "note": "模型具备条件不代表已经授权，也不代表窗口内一定产生事件。",
    })
}

async fn create(State(lab): State<Lab>, Json(definition): Json<Definition>) -> Reply<Value> {
    let path = lab.path(&definition.id)?;
    let _guard = lab.workbench.0.lifecycle.lock().expect("lifecycle lock");
    if let Some(existing) = read_json::<Experiment>(&path).map_err(storage)? {
        if existing.definition != definition {
            return Err(CONFLICT);
        }
    } else {
        let input = lab.freeze(&definition)?;
        if definition.coverage == "complete"
            && definition.targets.iter().any(|target| {
                input.preflight["items"].as_array().is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item["id"] == *target && item["status"] == "missing_config")
                })
            })
        {
            return Err(invalid("PREFLIGHT_BLOCKED"));
        }
        write_json(
            &path,
            &Experiment {
                definition: definition.clone(),
                input,
                created_at_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
                    .try_into()
                    .unwrap_or(u64::MAX),
                archived: false,
            },
        )
        .map_err(storage)?;
    }
    Ok(Json(json!({"id":definition.id})))
}

async fn detail(State(lab): State<Lab>, RoutePath(id): RoutePath<String>) -> Reply<Value> {
    let experiment = lab.open(&id)?;
    let mut jobs = Vec::new();
    for job in lab.jobs(&id)? {
        let evidence = if job.phase == "accepted" {
            let folder = lab.workbench.folder(&job.plan.id).map_err(|_| INVALID_ID)?;
            read_json::<Value>(&folder.join("evidence.json")).map_err(storage)?
        } else {
            None
        };
        let reconciliation = match &evidence {
            Some(evidence) => {
                let folder = lab.workbench.folder(&job.plan.id).map_err(|_| INVALID_ID)?;
                Some(reconcile_run(
                    &experiment.input.preflight,
                    &experiment.input.scenario,
                    &folder,
                    evidence,
                )?)
            }
            None => None,
        };
        jobs.push(json!({"job":job,"evidence":evidence,"reconciliation":reconciliation}));
    }
    Ok(Json(json!({"experiment":experiment,"jobs":jobs})))
}

fn load_run_facts(folder: &Path, evidence: &Value) -> Result<(u64, Vec<(u64, String)>), Error> {
    let run = evidence["restored_run"]
        .as_str()
        .or_else(|| evidence["run_id"].as_str())
        .ok_or_else(|| storage(anyhow::anyhow!("accepted run is missing")))?;
    let connection = Connection::open_with_flags(
        folder.join("run").join("runs.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(storage)?;
    let state: String = connection
        .query_row("SELECT state FROM des_runs WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .map_err(storage)?;
    let simulation: Value = serde_json::from_str(&state).map_err(storage)?;
    let clock = simulation["timeline"]["clock"].as_u64().unwrap_or(0);
    let events = simulation["timeline"]["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|event| {
            Some((
                event["minute"].as_u64()?,
                event["kind"].as_str()?.to_owned(),
            ))
        })
        .collect();
    Ok((clock, events))
}

fn reconcile_run(
    preflight: &Value,
    definition: &Value,
    folder: &Path,
    evidence: &Value,
) -> Result<Value, Error> {
    let (clock, events) = load_run_facts(folder, evidence)?;
    Ok(reconcile_preflight(preflight, definition, clock, &events))
}

fn has_event(events: &[(u64, String)], kind: &str, clock: u64) -> bool {
    events
        .iter()
        .any(|(minute, event)| event == kind && *minute <= clock)
}

fn outcome(id: &str, status: &str, reason: &str) -> Value {
    json!({"id":id,"outcome":status,"reason":reason})
}

fn reconcile_preflight(
    preflight: &Value,
    definition: &Value,
    clock: u64,
    events: &[(u64, String)],
) -> Value {
    let manufacturing = definition
        .get("manufacturing")
        .is_some_and(Value::is_object);
    let warehouse = definition
        .get("warehouse_plan")
        .is_some_and(Value::is_object);
    let counts = definition["warehouse_plan"]["cycle_counts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let due = definition["analysis_plan"]["due"]
        .as_object()
        .is_some_and(|due| !due.is_empty());
    let stages = definition["work_order_stages"] == true;
    let inspection = definition["manufacturing"]["automatic_inspection"].is_object();
    let rework = definition["manufacturing"]["automatic_inspection"]
        .get("quality_facts")
        .is_some_and(Value::is_object);
    let inspected = has_event(events, "inspection_operations_completed", clock);
    let reworked = has_event(events, "quality_rework_started", clock);
    let staged = has_event(events, "work_order_stage_changed", clock);
    let arrived = has_event(events, "work_order_arrival", clock);
    let equipped = has_event(events, "equipment_state_changes", clock)
        || has_event(events, "equipment_planned_stop_boundaries", clock);
    let moved = has_event(events, "receipt_arrival", clock)
        || has_event(events, "work_order_arrival", clock);
    let counted = counts.iter().any(|count| {
        count["minute"]
            .as_u64()
            .is_some_and(|minute| minute <= clock)
    });
    let items = preflight["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            let id = item["id"].as_str().unwrap_or("");
            match id {
                "mes.equipment.read_overview" | "mes.equipment.read_state_intervals" => {
                    if !manufacturing {
                        outcome(id, "missing_facts", "缺少制造配置，运行没有设备事实。")
                    } else if equipped {
                        outcome(id, "matched", "运行已提交设备状态事实。")
                    } else {
                        outcome(id, "no_events", "窗口内没有设备状态事件。")
                    }
                }
                "mes.quality.read_overview"
                | "mes.quality.read_cohort"
                | "mes.quality.read_disposition_queue"
                | "mes.quality.read_observation"
                | "mes.quality.read_batch_impact"
                | "mes.production.read_trend"
                | "quality.first_pass_yield" => {
                    if !manufacturing {
                        outcome(id, "missing_facts", "缺少制造配置，没有质量事实。")
                    } else if id == "mes.production.read_trend" && (!due || !inspection) {
                        outcome(id, "missing_facts", "生产趋势缺少交期或自动终检。")
                    } else if id == "quality.first_pass_yield" && !inspection {
                        outcome(id, "missing_facts", "缺少自动终检，首检分母不能确认。")
                    } else if inspected {
                        outcome(id, "matched", "窗口内已有终检事实。")
                    } else {
                        outcome(id, "no_events", "窗口内没有终检事件，首检结果保持未知。")
                    }
                }
                "mes.warehouse.read_stock_position" => {
                    if warehouse {
                        outcome(id, "matched", "仓库计划已冻结，库存余额可按运行读取。")
                    } else {
                        outcome(id, "missing_facts", "缺少仓库计划，没有库存余额事实。")
                    }
                }
                "mes.warehouse.read_overview"
                | "mes.warehouse.read_inventory_window"
                | "mes.warehouse.read_material_readiness" => {
                    if !warehouse {
                        outcome(id, "missing_facts", "缺少仓库计划，没有收发事实。")
                    } else if moved {
                        outcome(id, "matched", "窗口内已有仓库收发或工单事实。")
                    } else {
                        outcome(id, "no_events", "窗口内没有仓库收发事件。")
                    }
                }
                "mes.warehouse.read_inventory_cycle_count" => {
                    if !warehouse || counts.is_empty() {
                        outcome(id, "missing_facts", "没有盘点配置，盘点事实缺失。")
                    } else if counted {
                        outcome(id, "matched", "运行已到达盘点分钟。")
                    } else {
                        outcome(id, "no_events", "窗口内没有到达盘点分钟。")
                    }
                }
                "mes.planning.read_overview" => {
                    if due {
                        outcome(id, "matched", "交期已冻结，计划总览可按运行读取。")
                    } else {
                        outcome(id, "missing_facts", "缺少交期，没有计划事实。")
                    }
                }
                "mes.planning.read_orders" => {
                    if !due {
                        outcome(id, "missing_facts", "缺少交期，没有计划工单事实。")
                    } else if arrived {
                        outcome(id, "matched", "窗口内已有工单到达。")
                    } else {
                        outcome(id, "no_events", "窗口内没有工单到达。")
                    }
                }
                "mes.planning.read_changes" => {
                    if !due {
                        outcome(id, "missing_facts", "缺少交期，没有计划变更事实。")
                    } else if has_event(events, "work_order_due_changed", clock)
                        || has_event(events, "work_order_priority_changed", clock)
                    {
                        outcome(id, "matched", "窗口内已有计划变更。")
                    } else {
                        outcome(id, "no_events", "窗口内没有计划变更事件。")
                    }
                }
                "mes.lean.read_overview" | "mes.lean.read_work_order_flow" => {
                    if !stages {
                        outcome(id, "missing_facts", "缺少工单阶段，精益事实缺失。")
                    } else if staged {
                        outcome(id, "matched", "窗口内已有工单阶段事实。")
                    } else {
                        outcome(id, "no_events", "窗口内没有工单阶段事件。")
                    }
                }
                "quality.rework.coverage" => {
                    if rework {
                        outcome(id, "matched", "返工事实已配置。")
                    } else {
                        outcome(id, "missing_facts", "未配置返工事实，返工指标保持未知。")
                    }
                }
                "quality.rework.quantity"
                | "quality.rework.attempts"
                | "quality.rework.occupation_minutes" => {
                    if !rework {
                        outcome(id, "missing_facts", "缺少返工事实，数量保持未知。")
                    } else if reworked {
                        outcome(id, "matched", "窗口内已有返工实绩。")
                    } else if inspected {
                        outcome(id, "matched", "窗口内已有终检，返工为实测零。")
                    } else {
                        outcome(id, "no_events", "窗口内没有终检，返工次数不能记为零。")
                    }
                }
                _ => outcome(id, "no_events", "窗口内没有对应事件。"),
            }
        })
        .collect::<Vec<_>>();
    json!({
        "clock": clock,
        "items": items,
        "note": "对账只读取已接受运行，不推进时钟，也不改变发布。",
    })
}

async fn archive(State(lab): State<Lab>, RoutePath(id): RoutePath<String>) -> Reply<Value> {
    let _guard = lab.workbench.0.lifecycle.lock().expect("lifecycle lock");
    let mut experiment = lab.open(&id)?;
    let jobs = lab.jobs(&id)?;
    if lab
        .workbench
        .0
        .active
        .lock()
        .expect("preheat lock")
        .as_ref()
        .is_some_and(|active| jobs.iter().any(|job| &job.plan.id == active))
    {
        return Err(CONFLICT);
    }
    experiment.archived = true;
    write_json(&lab.path(&id)?, &experiment).map_err(storage)?;
    Ok(Json(json!({"id":id})))
}

async fn run(
    State(lab): State<Lab>,
    RoutePath(id): RoutePath<String>,
    Json(request): Json<RunRequest>,
) -> Reply<Value> {
    let _guard = lab.workbench.0.lifecycle.lock().expect("lifecycle lock");
    let experiment = lab.open(&id)?;
    let folder = lab.workbench.folder(&request.id).map_err(|_| INVALID_ID)?;
    let plan = Plan {
        id: request.id,
        minutes: experiment.definition.minutes,
        seed: experiment.definition.seed,
        target: "mock".into(),
        membership: Some(Membership {
            experiment: id.clone(),
            group: request.group,
            reproduced_from: request.reproduced_from.clone(),
        }),
    };
    if let Some(existing) = read_json::<Plan>(&folder.join("plan.json")).map_err(storage)? {
        return if existing == plan {
            Ok(Json(json!({"id":plan.id})))
        } else {
            Err(CONFLICT)
        };
    }
    if experiment.archived {
        return Err(invalid("EXPERIMENT_ARCHIVED"));
    }
    if lab.model_version()? != experiment.input.model_version {
        return Err(invalid("MODEL_VERSION_UNAVAILABLE"));
    }
    let jobs = lab.jobs(&id)?;
    match request.reproduced_from {
        Some(source)
            if jobs.iter().any(|job| {
                job.plan.id == source
                    && job.phase == "accepted"
                    && job.plan.membership.as_ref().unwrap().group == request.group
            }) => {}
        None if !jobs
            .iter()
            .any(|job| job.plan.membership.as_ref().unwrap().group == request.group) => {}
        _ => return Err(CONFLICT),
    }
    let input = frozen_run(&experiment, request.group).map_err(storage)?;
    super::submit_plan(lab.workbench.clone(), plan, folder, Some(input))
        .map_err(|error| Error(error.status, "RUN_NOT_STARTED"))
}

async fn resume(
    State(lab): State<Lab>,
    RoutePath((id, job_id)): RoutePath<(String, String)>,
) -> Reply<Value> {
    let _guard = lab.workbench.0.lifecycle.lock().expect("lifecycle lock");
    let experiment = lab.open(&id)?;
    let folder = lab.workbench.folder(&job_id).map_err(|_| INVALID_ID)?;
    let job = lab
        .jobs(&id)?
        .into_iter()
        .find(|job| job.plan.id == job_id)
        .ok_or(NOT_FOUND)?;
    if experiment.archived {
        return Err(invalid("EXPERIMENT_ARCHIVED"));
    }
    if experiment.input.model_version != lab.model_version()? {
        return Err(invalid("MODEL_VERSION_UNAVAILABLE"));
    }
    if !matches!(job.phase.as_str(), "failed" | "interrupted") {
        return Err(CONFLICT);
    }
    let mut active = lab.workbench.0.active.lock().expect("preheat lock");
    if active.is_some() {
        return Err(CONFLICT);
    }
    if folder.join("result.json").exists() {
        fs::remove_file(folder.join("result.json")).map_err(storage)?;
    }
    *active = Some(job_id.clone());
    drop(active);
    super::launch(lab.workbench.clone(), job.plan, folder, None);
    Ok(Json(json!({"id":job_id})))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn five() -> Value {
        serde_json::from_str(FIVE_DOMAIN).unwrap()
    }

    fn item<'a>(report: &'a Value, id: &str) -> &'a Value {
        report["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap()
    }

    #[test]
    fn preflight_reconciliation_separates_match_empty_window_and_missing_facts() {
        let definition = five();
        let preflight = preflight(&definition, 36, &[], "complete");
        let matched = reconcile_preflight(
            &preflight,
            &definition,
            500,
            &[
                (0, "equipment_state_changes".into()),
                (4, "receipt_arrival".into()),
                (12, "work_order_arrival".into()),
                (484, "inspection_operations_completed".into()),
                (485, "quality_rework_started".into()),
                (480, "work_order_stage_changed".into()),
            ],
        );
        assert_eq!(
            item(&matched, "mes.quality.read_overview")["outcome"],
            "matched"
        );
        assert_eq!(
            item(&matched, "quality.rework.attempts")["outcome"],
            "matched"
        );
        assert_eq!(
            item(&matched, "mes.lean.read_overview")["outcome"],
            "matched"
        );
        assert_eq!(
            item(&matched, "mes.warehouse.read_inventory_cycle_count")["outcome"],
            "matched"
        );

        let empty = reconcile_preflight(
            &preflight,
            &definition,
            2,
            &[(0, "equipment_state_changes".into())],
        );
        assert_eq!(
            item(&empty, "mes.quality.read_overview")["outcome"],
            "no_events"
        );
        assert_eq!(
            item(&empty, "quality.first_pass_yield")["outcome"],
            "no_events"
        );
        assert_eq!(
            item(&empty, "quality.rework.attempts")["outcome"],
            "no_events"
        );
        assert_eq!(
            item(&empty, "mes.warehouse.read_inventory_cycle_count")["outcome"],
            "no_events"
        );
        assert_eq!(
            item(&empty, "mes.equipment.read_overview")["outcome"],
            "matched"
        );

        let mut missing = definition.clone();
        missing["work_order_stages"] = json!(false);
        missing["manufacturing"]["automatic_inspection"]
            .as_object_mut()
            .unwrap()
            .remove("quality_facts");
        let missing_preflight = super::preflight(&missing, 36, &[], "partial");
        let missing_report = reconcile_preflight(
            &missing_preflight,
            &missing,
            500,
            &[
                (484, "inspection_operations_completed".into()),
                (480, "work_order_stage_changed".into()),
            ],
        );
        assert_eq!(
            item(&missing_report, "mes.lean.read_overview")["outcome"],
            "missing_facts"
        );
        assert_eq!(
            item(&missing_report, "quality.rework.attempts")["outcome"],
            "missing_facts"
        );
        assert_eq!(
            item(&missing_report, "mes.quality.read_overview")["outcome"],
            "matched"
        );
    }
}
