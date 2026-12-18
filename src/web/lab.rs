//! The loopback laboratory owns experiment membership and frozen inputs.
use std::{fs, io::Read, path::Path};

use axum::{
    Json, Router,
    extract::{Path as RoutePath, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Job, Membership, Plan, Workbench, internal, read_json, write_json};
use crate::settings::Settings;

const SCENARIO: &str = include_str!("../../fixtures/wa-weekly-analysis.json");
const START: &str = "2030-01-01T06:00:00Z";

#[derive(Clone)]
struct Lab {
    workbench: Workbench,
    settings: Option<Settings>,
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
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Frozen {
    start: String,
    settings: Value,
    scenario: Value,
    model_version: String,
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
        .route("/api/experiments/preview", post(preview))
        .route("/api/experiments/{id}", get(detail))
        .route("/api/experiments/{id}/archive", post(archive))
        .route("/api/experiments/{id}/runs", post(run))
        .route("/api/experiments/{id}/runs/{job}/resume", post(resume))
        .route_layer(axum::middleware::from_fn(super::local_only))
        .with_state(Lab {
            workbench,
            settings,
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
        let scenario: Value = serde_json::from_str(SCENARIO).map_err(storage)?;
        if scenario["scenario_id"] != definition.scenario {
            return Err(invalid("SCENARIO_NOT_AVAILABLE"));
        }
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
        Ok(Frozen {
            start: START.into(),
            settings,
            scenario,
            model_version: self.model_version()?,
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
    let experiment = Experiment {
        definition,
        input,
        created_at_ms: 0,
        archived: false,
    };
    Ok(Json(json!({
        "baseline":frozen_run(&experiment, Group::Baseline).map_err(storage)?,
        "intervention":frozen_run(&experiment, Group::Intervention).map_err(storage)?,
    })))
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
        jobs.push(json!({"job":job,"evidence":evidence}));
    }
    Ok(Json(json!({"experiment":experiment,"jobs":jobs})))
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
