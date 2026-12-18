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
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;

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
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Plan {
    id: String,
    minutes: u32,
    seed: u32,
    target: String,
}

#[derive(Deserialize, Default)]
struct Progress {
    phase: String,
    minute: u32,
    written_minute: Option<u32>,
    audited_minute: Option<u32>,
}

/// Verifiable data environment. The workbench renders what the backend declares
/// and never infers P/S/R from URLs, names or the selected experiment (C4/C5).
#[derive(Serialize)]
struct Environment {
    code: &'static str,
    label: &'static str,
}

fn environment(target: &str) -> Environment {
    // "P" 正式生产 is only claimed for a received publication receipt below.
    let (code, label) = match target {
        "mock" => ("R", "内置模拟"),
        "odoo" | "openmes" => ("S", "隔离测试"),
        _ => ("U", "未核实来源"),
    };
    Environment { code, label }
}

fn source_label(target: &str) -> Option<&'static str> {
    match target {
        "mock" => Some("Mock MES"),
        "odoo" => Some("Odoo"),
        "openmes" => Some("OpenMES"),
        _ => None,
    }
}

/// Object identity keeps the R/S/P prefixes from the paired publication work:
/// R run, S accepted snapshot, P publication. A run in the isolated external
/// library is still an R object whose environment is S.
fn identity(prefix: char, id: &str) -> String {
    format!("{prefix}-{}", &id[..12.min(id.len())])
}

#[derive(Serialize)]
struct VirtualClock {
    minute: u32,
    planned_minutes: u32,
}

#[derive(Serialize)]
struct Job {
    plan: Plan,
    created: String,
    phase: String,
    minute: u32,
    written_minute: Option<u32>,
    audited_minute: Option<u32>,
    identity: String,
    environment: Environment,
    source: Option<&'static str>,
    virtual_clock: VirtualClock,
    observed_at: String,
}

type Reply<T> = Result<Json<T>, StatusCode>;

fn rfc3339(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Observation time of a job: the latest recorded write in its folder, so the
/// value is a stable filesystem fact rather than the time of the HTTP read.
fn job_observed_at(folder: &Path) -> String {
    let mut latest = 0;
    for file in ["progress.json", "result.json", "plan.json"] {
        if let Ok(meta) = fs::metadata(folder.join(file))
            && let Ok(modified) = meta.modified()
            && let Ok(secs) = modified.duration_since(std::time::UNIX_EPOCH)
        {
            latest = latest.max(secs.as_secs() as i64);
        }
    }
    if latest > 0 {
        return rfc3339(latest);
    }
    let created: Option<String> = read_json(&folder.join("created.json")).unwrap_or(None);
    created
        .and_then(|millis| millis.parse::<i64>().ok())
        .map(|millis| rfc3339(millis / 1000))
        .unwrap_or_else(|| rfc3339(Utc::now().timestamp()))
}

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
        })))
    }

    pub(super) fn router(self, ui: super::Ui) -> Router {
        Router::new()
            .route(
                "/",
                get(move || async move {
                    ui.page(
                        include_str!("../../web/workbench.html"),
                        "home",
                        "实验验收 / 运营概览",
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
            .route("/api/preheat/targets", get(targets))
            .route("/api/preheat/jobs/{id}", get(job))
            .route("/api/preheat/snapshots/{id}", get(snapshot))
            .route_layer(middleware::from_fn(local_only))
            .with_state(self)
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
            identity: identity('R', &plan.id),
            environment: environment(&plan.target),
            source: source_label(&plan.target),
            virtual_clock: VirtualClock {
                minute: progress.minute,
                planned_minutes: plan.minutes,
            },
            observed_at: job_observed_at(folder),
            plan,
            created,
            phase,
            minute: progress.minute,
            written_minute: progress.written_minute,
            audited_minute: progress.audited_minute,
        })
    }
}

async fn local_only(request: Request, next: Next) -> Response {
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

async fn jobs(State(service): State<Workbench>) -> Reply<Vec<Job>> {
    let mut jobs = Vec::new();
    for entry in fs::read_dir(&service.0.root).map_err(|err| internal(err.into()))? {
        let entry = entry.map_err(|err| internal(err.into()))?;
        if let Some(id) = entry.file_name().to_str()
            && let Ok(folder) = service.folder(id)
            && folder.join("plan.json").is_file()
        {
            jobs.push(service.job_at(&folder).map_err(internal)?);
        }
    }
    Ok(Json(jobs))
}

/// The paired startup receipt is the only publication evidence the workbench
/// holds. Without it there is no authorized publication to describe, so the
/// reply stays null and the page explains why instead of guessing.
async fn publication() -> Response {
    let receipt: Option<mom_mcp::analysis_snapshot::Publication> = std::env::var("MOM_PUBLICATION")
        .ok()
        .and_then(|receipt| serde_json::from_str(&receipt).ok());
    let Some(receipt) = receipt else {
        return Json(Value::Null).into_response();
    };
    let mut value = serde_json::to_value(&receipt).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut value {
        let digest: String = map
            .get("id")
            .and_then(Value::as_array)
            .map(|bytes| {
                bytes
                    .iter()
                    .map(|byte| format!("{:02x}", byte.as_u64().unwrap_or(0)))
                    .collect()
            })
            .unwrap_or_default();
        // The digest is the verifiable credential summary; no secret value or
        // snapshot path ever reaches the browser.
        map.insert("digest".into(), json!(digest));
        // Runs and snapshots show a 12-character prefix; the publication keeps
        // the full 8-byte digest the paired startup attests.
        map.insert("identity".into(), json!(format!("P-{digest}")));
        // An enum source the paired startup resolved is a production claim;
        // anything else stays unverified instead of being presented as P.
        let source = map
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("Unknown");
        let (code, label) = if source == "Unknown" {
            ("U", "未核实来源")
        } else {
            ("P", "正式生产")
        };
        map.insert("environment".into(), json!({"code": code, "label": label}));
    }
    Json(value).into_response()
}

async fn targets(State(service): State<Workbench>) -> Json<Value> {
    // Declared per-target environments: a submitted run lands in R or S, never P.
    Json(json!({
        "mock": {"configured": true, "environment": environment("mock"),
                 "source": source_label("mock")},
        "odoo": {"configured": service.0.odoo_configured, "environment": environment("odoo"),
                 "source": source_label("odoo")},
        "openmes": {"configured": service.0.openmes_configured, "environment": environment("openmes"),
                    "source": source_label("openmes")},
    }))
}

async fn job(State(service): State<Workbench>, RoutePath(id): RoutePath<String>) -> Reply<Job> {
    let folder = service.folder(&id)?;
    if !folder.join("plan.json").is_file() {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(service.job_at(&folder).map_err(internal)?))
}

/// Observation time of a snapshot: the worker records it inside the evidence;
/// otherwise the evidence file's own modification time is the verifiable
/// fallback so the field never has to be guessed by the page.
fn snapshot_observed_at(evidence: &Value, path: &Path) -> String {
    evidence
        .get("observed_at")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            fs::metadata(path)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|secs| rfc3339(secs.as_secs() as i64))
                .unwrap_or_else(|| rfc3339(Utc::now().timestamp()))
        })
}

async fn snapshot(
    State(service): State<Workbench>,
    RoutePath(id): RoutePath<String>,
) -> Reply<Value> {
    let folder = service.folder(&id)?;
    let status: Option<String> = read_json(&folder.join("result.json")).map_err(internal)?;
    if status.as_deref() != Some("accepted") {
        return Err(StatusCode::NOT_FOUND);
    }
    let evidence_path = folder.join("evidence.json");
    let mut evidence: Value = read_json(&evidence_path)
        .map_err(internal)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let observed_at = snapshot_observed_at(&evidence, &evidence_path);
    // Backend-verified identity and environment; the accepted snapshot is
    // always a historical, read-only artifact distinct from any live run.
    if let Value::Object(map) = &mut evidence {
        let target = read_json::<Plan>(&folder.join("plan.json"))
            .unwrap_or(None)
            .map(|plan| plan.target)
            .unwrap_or_default();
        map.insert("identity".into(), json!(identity('S', &id)));
        map.insert("environment".into(), json!(environment(&target)));
        map.insert("historical".into(), json!(true));
        map.insert("observed_at".into(), json!(observed_at));
    }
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
    submit_plan(service, plan, folder).await.into_response()
}

async fn submit_plan(service: Workbench, plan: Plan, folder: PathBuf) -> Reply<Value> {
    // Mock minute-grain runs share simulation::HOST_COMMAND_LIMIT (20_160); leave setup headroom.
    // Longer Mock horizons need coarse-grain / multi-segment support (#261 / #392).
    // Odoo / OpenMES / Carbon isolation: up to 7 days.
    let limit = match plan.target.as_str() {
        "mock" => 20_160 - 240,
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
    fs::create_dir(&folder).map_err(|err| internal(err.into()))?;
    write_json(
        &folder.join("created.json"),
        &std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .to_string(),
    )
    .map_err(internal)?;
    write_json(&folder.join("plan.json"), &plan).map_err(internal)?;
    *active = Some(plan.id.clone());
    drop(active);
    let id = plan.id.clone();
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
    Ok(Json(json!({"id": id})))
}
