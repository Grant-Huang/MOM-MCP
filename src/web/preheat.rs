//! Loopback workbench orchestration for isolated simulation targets.
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Path as RoutePath, Request, State},
    http::{HeaderValue, Method, StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;

#[path = "lab.rs"]
mod lab;

const MOCK_MINUTE_LIMIT: u32 = 20_160 - 240;

#[derive(Clone)]
pub(crate) struct Workbench(Arc<Inner>);

struct Inner {
    _root_lock: File,
    root: PathBuf,
    worker: PathBuf,
    executable: PathBuf,
    odoo_configured: bool,
    openmes_configured: bool,
    active: Mutex<Option<String>>,
    lifecycle: Mutex<()>,
    model_version: Mutex<Option<String>>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Membership {
    experiment: String,
    group: lab::Group,
    reproduced_from: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Plan {
    id: String,
    minutes: u32,
    seed: u32,
    target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    membership: Option<Membership>,
}

#[derive(Deserialize, Default)]
struct Progress {
    phase: String,
    minute: u32,
    written_minute: Option<u32>,
    audited_minute: Option<u32>,
}

#[derive(Serialize)]
struct Job {
    plan: Plan,
    environment: &'static str,
    site: &'static str,
    created: String,
    phase: String,
    minute: u32,
    written_minute: Option<u32>,
    audited_minute: Option<u32>,
}

fn environment(target: &str) -> &'static str {
    match target {
        "mock" => "simulated",
        "odoo" | "openmes" => "isolated",
        _ => "unverified",
    }
}

type Reply<T> = Result<Json<T>, StatusCode>;

impl Workbench {
    pub(crate) fn open(root: PathBuf, worker: PathBuf) -> anyhow::Result<Self> {
        let worker = worker.canonicalize()?;
        anyhow::ensure!(worker.is_file(), "preheat worker must be a Python script");
        fs::create_dir_all(&root)?;
        let root = root.canonicalize()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join(".workbench.lock"))?;
        lock.try_lock()
            .map_err(|err| anyhow::anyhow!("preheat directory already in use: {err}"))?;
        fs::create_dir_all(root.join("experiments"))?;
        Ok(Self(Arc::new(Inner {
            _root_lock: lock,
            root,
            worker,
            executable: std::env::current_exe()?,
            odoo_configured: ["MOM_ODOO_PREHEAT_CONTAINER", "MOM_ODOO_PREHEAT_DATABASE"]
                .iter()
                .all(|variable| std::env::var(variable).is_ok_and(|value| !value.is_empty())),
            openmes_configured: ["MOM_OPENMES_PREHEAT_BACKEND", "DB_DATABASE"]
                .iter()
                .all(|variable| std::env::var(variable).is_ok_and(|value| !value.is_empty())),
            active: Mutex::new(None),
            lifecycle: Mutex::new(()),
            model_version: Mutex::new(None),
        })))
    }

    pub(super) fn router(
        self,
        ui: super::Ui,
        settings: Option<crate::settings::Settings>,
    ) -> Router {
        let experiments = lab::router(self.clone(), settings, ui);
        Router::new()
            .route(
                "/",
                get(move || async move {
                    ui.page(
                        include_str!("../../web/workbench.html"),
                        "overview",
                        "系统概览",
                        false,
                    )
                }),
            )
            .route(
                "/workbench.js",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                        include_str!("../../web/workbench.js"),
                    )
                }),
            )
            .route("/api/preheat/jobs", get(jobs).post(submit))
            .route("/api/preheat/publication", get(publication))
            .route("/api/worlds", get(worlds))
            .route("/api/preheat/targets", get(targets))
            .route("/api/preheat/jobs/{id}", get(job))
            .route("/api/preheat/snapshots/{id}", get(snapshot))
            .route_layer(middleware::from_fn(local_only))
            .with_state(self)
            .merge(experiments)
    }

    fn folder(&self, id: &str) -> Result<PathBuf, StatusCode> {
        if id.len() != 32
            || !id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(self.0.root.join(id))
    }

    fn job_at(&self, folder: &Path) -> anyhow::Result<Job> {
        let plan: Plan = serde_json::from_slice(&fs::read(folder.join("plan.json"))?)?;
        let active = self.0.active.lock().expect("preheat lock").as_deref() == Some(&plan.id);
        let progress: Progress = read_json(&folder.join("progress.json"))?.unwrap_or_default();
        let terminal: Option<String> = read_json(&folder.join("result.json"))?;
        let phase = terminal.unwrap_or_else(|| {
            if !active {
                "interrupted".into()
            } else if progress.phase.is_empty() {
                "preparing".into()
            } else {
                progress.phase
            }
        });
        let created = read_json(&folder.join("created.json"))?.unwrap_or_default();
        Ok(Job {
            environment: environment(&plan.target),
            site: "W-A",
            plan,
            created,
            phase,
            minute: progress.minute,
            written_minute: progress.written_minute,
            audited_minute: progress.audited_minute,
        })
    }
}

pub(super) async fn local_only(request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|host| host.parse::<Authority>().ok());
    let local = host
        .as_ref()
        .is_some_and(|host| matches!(host.host(), "localhost" | "127.0.0.1"));
    let same_origin = request.headers().get(header::ORIGIN).is_none_or(|origin| {
        host.is_some_and(|host| origin.as_bytes() == format!("http://{host}").as_bytes())
    });
    // A cross-origin browser cannot submit this custom header without a CORS grant.
    let rejection = if !local {
        Some("LOOPBACK_HOST_REQUIRED")
    } else if !same_origin {
        Some("ORIGIN_MISMATCH")
    } else if request.method() == Method::POST
        && request.headers().get("x-mom-workbench") != Some(&HeaderValue::from_static("1"))
    {
        Some("WORKBENCH_HEADER_REQUIRED")
    } else {
        None
    };
    if let Some(code) = rejection {
        return (StatusCode::FORBIDDEN, Json(json!({"error":code}))).into_response();
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> anyhow::Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> anyhow::Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, serde_json::to_vec(value)?)?;
    fs::rename(temporary, path)?;
    Ok(())
}

fn internal(error: anyhow::Error) -> StatusCode {
    eprintln!("Preheat storage: {error:#}");
    StatusCode::INTERNAL_SERVER_ERROR
}

impl Workbench {
    fn jobs(&self) -> anyhow::Result<Vec<Job>> {
        let mut jobs = Vec::new();
        for entry in fs::read_dir(&self.0.root)? {
            let entry = entry?;
            if let Some(id) = entry.file_name().to_str()
                && let Ok(folder) = self.folder(id)
                && folder.join("plan.json").is_file()
            {
                jobs.push(self.job_at(&folder)?);
            }
        }
        Ok(jobs)
    }
}

async fn jobs(State(service): State<Workbench>) -> Reply<Vec<Job>> {
    Ok(Json(
        service
            .jobs()
            .map_err(internal)?
            .into_iter()
            .filter(|job| job.plan.membership.is_none())
            .collect(),
    ))
}

async fn worlds() -> Json<Option<Value>> {
    use std::io::Read;
    let Some(report) = std::env::var_os("MOM_WORLD_REPORT") else {
        return Json(None);
    };
    let snapshot = File::open(report).ok().and_then(|file| {
        let age = file.metadata().ok()?.modified().ok()?.elapsed().ok()?;
        let mut report: Value = serde_json::from_reader(file.take(256 * 1024)).ok()?;
        if age >= Duration::from_secs(30) {
            for domain in report.as_object_mut()?.values_mut() {
                domain["status"] = json!("unverified");
                domain["published"] = json!(false);
            }
        }
        Some(report)
    });
    Json(snapshot.or_else(|| {
        let unavailable = json!({"status":"unverified"});
        Some(if std::env::var_os("MOM_WORLD_HAS_ERP").is_some() {
            json!({"mes":unavailable,"erp":unavailable})
        } else {
            json!({"mes":unavailable})
        })
    }))
}

async fn publication() -> Json<Option<mom_mcp::analysis_snapshot::Publication>> {
    Json(
        std::env::var("MOM_PUBLICATION")
            .ok()
            .and_then(|receipt| serde_json::from_str(&receipt).ok()),
    )
}

async fn targets(State(service): State<Workbench>) -> Json<Value> {
    Json(json!({"odoo": service.0.odoo_configured, "openmes": service.0.openmes_configured}))
}

async fn job(State(service): State<Workbench>, RoutePath(id): RoutePath<String>) -> Reply<Job> {
    let folder = service.folder(&id)?;
    if !folder.join("plan.json").is_file() {
        return Err(StatusCode::NOT_FOUND);
    }
    let job = service.job_at(&folder).map_err(internal)?;
    if job.plan.membership.is_some() {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(job))
}

async fn snapshot(
    State(service): State<Workbench>,
    RoutePath(id): RoutePath<String>,
) -> Reply<Value> {
    let folder = service.folder(&id)?;
    let plan: Option<Plan> = read_json(&folder.join("plan.json")).map_err(internal)?;
    if plan.is_none_or(|plan| plan.membership.is_some()) {
        return Err(StatusCode::NOT_FOUND);
    }
    let status: Option<String> = read_json(&folder.join("result.json")).map_err(internal)?;
    if status.as_deref() != Some("accepted") {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut evidence: Value = read_json(&folder.join("evidence.json"))
        .map_err(internal)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let plan: Plan = read_json(&folder.join("plan.json"))
        .map_err(internal)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let object = evidence
        .as_object_mut()
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    object.insert(
        "context".into(),
        json!({
            "environment":environment(&plan.target), "site":"W-A", "historical":true,
            "clock":{"kind":"virtual_minute","minute":plan.minutes},
        }),
    );
    Ok(Json(evidence))
}

async fn submit(State(service): State<Workbench>, Json(plan): Json<Plan>) -> Response {
    let Ok(folder) = service.folder(&plan.id) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"INVALID_PLAN_ID"})),
        )
            .into_response();
    };
    if plan.membership.is_some() {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    submit_plan(service, plan, folder, None).into_response()
}

fn submit_plan(
    service: Workbench,
    plan: Plan,
    folder: PathBuf,
    input: Option<Value>,
) -> Reply<Value> {
    // Mock minute-grain runs share simulation::HOST_COMMAND_LIMIT (20_160); leave setup headroom.
    // Longer Mock horizons need coarse-grain / multi-segment support (#261 / #392).
    // Odoo / OpenMES / Carbon isolation: up to 7 days.
    let limit = match plan.target.as_str() {
        "mock" => MOCK_MINUTE_LIMIT,
        "odoo" if service.0.odoo_configured => 7 * 1_440,
        "openmes" if service.0.openmes_configured => 7 * 1_440,
        _ => return Err(StatusCode::UNPROCESSABLE_ENTITY),
    };
    if !(1..=limit).contains(&plan.minutes) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let mut active = service.0.active.lock().expect("preheat lock");
    if let Some(existing) = read_json::<Plan>(&folder.join("plan.json")).map_err(internal)? {
        return if existing == plan {
            Ok(Json(json!({"id": plan.id})))
        } else {
            Err(StatusCode::CONFLICT)
        };
    }
    if active.is_some() || folder.exists() {
        return Err(StatusCode::CONFLICT);
    }
    // Only a complete plan becomes visible to readers or eligible for retry.
    let staging = folder.with_extension("preparing");
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(|err| internal(err.into()))?;
    }
    fs::create_dir(&staging).map_err(|err| internal(err.into()))?;
    write_json(
        &staging.join("created.json"),
        &std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .to_string(),
    )
    .map_err(internal)?;
    if let Some(input) = input {
        write_json(&staging.join("lab_input.json"), &input).map_err(internal)?;
        crate::settings_versions::freeze(&staging.join("settings.sqlite"), &input["settings"])
            .map_err(internal)?;
    }
    write_json(&staging.join("plan.json"), &plan).map_err(internal)?;
    fs::rename(&staging, &folder).map_err(|err| internal(err.into()))?;
    *active = Some(plan.id.clone());
    drop(active);
    let id = plan.id.clone();
    launch(service, plan, folder);
    Ok(Json(json!({"id": id})))
}

fn launch(service: Workbench, plan: Plan, folder: PathBuf) {
    tokio::spawn(async move {
        let mut command = Command::new("python3");
        command
            .arg("-B")
            .arg(&service.0.worker)
            .arg(&folder)
            .arg(&service.0.executable)
            .arg(plan.minutes.to_string())
            .arg(plan.seed.to_string())
            .arg("--watch-parent")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(
                File::create(folder.join("error.log"))
                    .map(Stdio::from)
                    .unwrap_or_else(|_| Stdio::null()),
            )
            .kill_on_drop(true);
        if plan.target != "mock" {
            command.args(["--target", &plan.target]);
        }
        let outcome = tokio::time::timeout(Duration::from_secs(1800), async {
            let mut child = command.spawn()?;
            // Keep the pipe open until exit. The worker sees EOF even on a server crash.
            let lifetime = child.stdin.take();
            let result = child.wait().await;
            drop(lifetime);
            result
        })
        .await;
        let phase = if matches!(outcome, Ok(Ok(status)) if status.success())
            && folder.join("evidence.json").is_file()
        {
            "accepted"
        } else {
            eprintln!("{} preheat {} failed: {outcome:?}", plan.target, plan.id);
            "failed"
        };
        // The worker writes evidence before exit. Only a successful exit makes that evidence visible.
        if let Err(err) = write_json(&folder.join("result.json"), &phase) {
            internal(err);
        }
        *service.0.active.lock().expect("preheat lock") = None;
    });
}
