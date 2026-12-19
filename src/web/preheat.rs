//! Loopback workbench orchestration for isolated simulation targets.
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};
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
    routing::{get, post},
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
    // Opaque digest of the target availability the operator is shown. The page
    // echoes it back on submit so a confirmation made against a changed
    // configuration is rejected instead of silently re-targeted (#430, C4).
    revision: String,
    active: Mutex<Option<String>>,
    confirmations: Mutex<HashMap<String, Confirmation>>,
    next_confirmation: AtomicU64,
    lifecycle: Mutex<()>,
    model_version: Mutex<Option<String>>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Membership {
    experiment: String,
    group: lab::Group,
    reproduced_from: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Plan {
    id: String,
    minutes: u32,
    seed: u32,
    target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    membership: Option<Membership>,
}

struct Confirmation {
    plan: Plan,
    number: u64,
    issued: Instant,
    identity: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    plan: Plan,
    confirmation: u64,
    // Echoed from GET /api/preheat/targets: the availability the operator confirmed.
    // Local command-line callers may omit it; the page always sends it (#430).
    revision: Option<String>,
}

const CONFIRMATION_LIFETIME: Duration = Duration::from_secs(120);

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

type Reply<T> = Result<Json<T>, ApiError>;

/// Every preheat refusal names what happened and what to do next, so the page
/// can quote the server instead of guessing (#430).
struct ApiError {
    status: StatusCode,
    code: &'static str,
    reason: String,
    remedy: String,
}

impl ApiError {
    fn new(
        status: StatusCode,
        code: &'static str,
        reason: impl Into<String>,
        remedy: impl Into<String>,
    ) -> Self {
        Self {
            status,
            code,
            reason: reason.into(),
            remedy: remedy.into(),
        }
    }

    fn not_found() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "SNAPSHOT_NOT_FOUND",
            "该任务还没有可读的已验收快照。",
            "请等待对账通过后再读取；失败任务不会产生快照。",
        )
    }

    fn invalid_plan_id() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "INVALID_PLAN_ID",
            "任务编号必须是 32 位小写十六进制字符。",
            "请生成新的 32 位编号重新提交；不要改动已有任务编号的参数。",
        )
    }

    fn target_unsupported() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "TARGET_UNSUPPORTED",
            "写入目标不在允许范围内。",
            "生产或未核实来源一律拒绝写入。请选择内置模拟 MES 或已配置的 Odoo / OpenMES 隔离目标。",
        )
    }

    fn target_unconfigured(name: &str) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "TARGET_UNCONFIGURED",
            format!("{name} 的隔离库未在本机配置或已下线。"),
            "请重新选择写入目标（例如内置模拟 MES）；配置隔离库后需重启 Web 再选。",
        )
    }

    fn minutes_out_of_range(name: &str, limit: u32) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "MINUTES_OUT_OF_RANGE",
            format!("{name} 预热时长必须在 1 至 {limit} 模拟分钟之间。"),
            "请调整总时长后重新提交。",
        )
    }

    fn revision_changed() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "TARGET_CONFIG_CHANGED",
            "写入目标配置在页面核对后发生了变化。",
            "请刷新目标列表并重新核对写入目标后提交；系统不会自动切换目标。",
        )
    }

    fn job_conflict() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "JOB_CONFLICT",
            "该编号已用于参数不同的任务，或已有预热任务在运行。",
            "请更换新编号，或到验证中心查看运行中的任务；相同编号与参数可安全重试。",
        )
    }

    fn idempotency_conflict() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "IDEMPOTENCY_CONFLICT",
            "该编号已用于参数不同的任务。",
            "请更换新编号重新提交；相同编号与参数可安全重试。",
        )
    }

    fn isolation_unverified() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "ISOLATION_UNVERIFIED",
            "无法核实当前隔离目标，",
            "请检查授权和连接后重新核对。",
        )
    }

    fn confirmation_limit() -> Self {
        Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "CONFIRMATION_LIMIT",
            "核对请求数已达上限。",
            "请稍后重试；若持续出现，请重启 Web 服务后继续。",
        )
    }

    fn confirmation_stale() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "CONFIRMATION_STALE",
            "核对已过期，",
            "请重新核对写入计划后再提交。",
        )
    }

    fn target_changed() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "TARGET_CHANGED",
            "写入目标已改变，",
            "请重新选择并核对。",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({"error": self.code, "reason": self.reason, "remedy": self.remedy})),
        )
            .into_response()
    }
}

fn target_name(target: &str) -> &'static str {
    match target {
        "odoo" => "Odoo",
        "openmes" => "OpenMES",
        _ => "内置模拟 MES",
    }
}

// FNV-1a over the availability the page displays. Database names and other
// configuration values stay in the trusted process and never cross to the page.
fn revision_of(odoo: bool, openmes: bool) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in format!("mock=1;odoo={odoo};openmes={openmes}").bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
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
        fs::create_dir_all(root.join("experiments"))?;
        let odoo_configured = ["MOM_ODOO_PREHEAT_CONTAINER", "MOM_ODOO_PREHEAT_DATABASE"]
            .iter()
            .all(|variable| std::env::var(variable).is_ok_and(|value| !value.is_empty()));
        let openmes_configured = ["MOM_OPENMES_PREHEAT_BACKEND", "DB_DATABASE"]
            .iter()
            .all(|variable| std::env::var(variable).is_ok_and(|value| !value.is_empty()));
        Ok(Self(Arc::new(Inner {
            _root_lock: lock,
            root,
            worker,
            executable: std::env::current_exe()?,
            odoo_configured,
            openmes_configured,
            revision: revision_of(odoo_configured, openmes_configured),
            active: Mutex::new(None),
            confirmations: Mutex::new(HashMap::new()),
            next_confirmation: AtomicU64::new(1),
            lifecycle: Mutex::new(()),
            model_version: Mutex::new(None),
        })))
    }

    // Only the mock target and configured isolation targets pass. Production or
    // unverified sources have no entry here, so they can never receive a write.
    fn configured_limit(&self, target: &str) -> Option<u32> {
        // Mock minute-grain runs share simulation::HOST_COMMAND_LIMIT (20_160); leave setup headroom.
        // Longer Mock horizons need coarse-grain / multi-segment support (#261 / #392).
        // Odoo / OpenMES / Carbon isolation: up to 7 days.
        match target {
            "mock" => Some(MOCK_MINUTE_LIMIT),
            "odoo" if self.0.odoo_configured => Some(7 * 1_440),
            "openmes" if self.0.openmes_configured => Some(7 * 1_440),
            _ => None,
        }
    }

    pub(super) fn router(
        self,
        ui: super::Ui,
        settings: Option<crate::settings::Settings>,
        db: PathBuf,
    ) -> Router {
        let experiments = lab::router(self.clone(), settings, ui, db);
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
            .route("/api/preheat/preview", post(preview))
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

    fn folder(&self, id: &str) -> Result<PathBuf, ApiError> {
        if id.len() != 32
            || !id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err(ApiError::invalid_plan_id());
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

// Authorization is revalidated for every request including POST: loopback host,
// same-origin and the workbench marker are all required before a submit runs.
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

fn internal(error: anyhow::Error) -> ApiError {
    eprintln!("Preheat storage: {error:#}");
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "STORAGE_FAILED",
        "读取或写入预热记录失败。",
        "稍后重试；若持续失败，请查看服务日志与预热目录权限。",
    )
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
    Json(json!({
        "mock": true,
        "odoo": service.0.odoo_configured,
        "openmes": service.0.openmes_configured,
        "revision": service.0.revision,
    }))
}

async fn job(State(service): State<Workbench>, RoutePath(id): RoutePath<String>) -> Reply<Job> {
    let folder = service.folder(&id)?;
    if !folder.join("plan.json").is_file() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "JOB_NOT_FOUND",
            "找不到此任务编号。",
            "请从验证中心选择已有任务，或用新编号重新提交。",
        ));
    }
    let job = service.job_at(&folder).map_err(internal)?;
    if job.plan.membership.is_some() {
        // Experiment jobs stay internal to the laboratory routes.
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "JOB_NOT_FOUND",
            "找不到此任务编号。",
            "请从验证中心选择已有任务，或用新编号重新提交。",
        ));
    }
    Ok(Json(job))
}

async fn snapshot(
    State(service): State<Workbench>,
    RoutePath(id): RoutePath<String>,
) -> Reply<Value> {
    let folder = service.folder(&id)?;
    let plan: Plan = read_json(&folder.join("plan.json"))
        .map_err(internal)?
        .ok_or_else(ApiError::not_found)?;
    if plan.membership.is_some() {
        return Err(ApiError::not_found());
    }
    let status: Option<String> = read_json(&folder.join("result.json")).map_err(internal)?;
    if status.as_deref() != Some("accepted") {
        return Err(ApiError::not_found());
    }
    let mut evidence: Value = read_json(&folder.join("evidence.json"))
        .map_err(internal)?
        .ok_or_else(ApiError::not_found)?;
    let object = evidence.as_object_mut().ok_or_else(|| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "STORAGE_FAILED",
            "读取或写入预热记录失败。",
            "稍后重试；若持续失败，请查看服务日志与预热目录权限。",
        )
    })?;
    // Accepted plans supply the public context, including for pre-context artifacts.
    let source = match plan.target.as_str() {
        "mock" => Some("Mock MES"),
        "odoo" | "openmes" => Some(target_name(&plan.target)),
        _ => None,
    };
    object.insert(
        "context".into(),
        json!({
            "environment":environment(&plan.target), "source":source, "site":"W-A", "historical":true,
            "clock":{"kind":"virtual_minute","minute":plan.minutes},
        }),
    );
    Ok(Json(evidence))
}

// The shared plan guard for preview and submit: experiment plans and every
// target outside the configured whitelist are refused, and the duration must
// fit the target's own limit. Refusals carry the granular reason codes (#430).
fn validate_plan(service: &Workbench, plan: &Plan) -> Result<(), ApiError> {
    if plan.membership.is_some() {
        return Err(ApiError::target_unsupported());
    }
    let name = target_name(&plan.target);
    let Some(limit) = service.configured_limit(&plan.target) else {
        return Err(
            if matches!(plan.target.as_str(), "mock" | "odoo" | "openmes") {
                ApiError::target_unconfigured(name)
            } else {
                ApiError::target_unsupported()
            },
        );
    };
    if !(1..=limit).contains(&plan.minutes) {
        return Err(ApiError::minutes_out_of_range(name, limit));
    }
    Ok(())
}

async fn verified_target(service: &Workbench, target: &str) -> Option<String> {
    if target == "mock" {
        return Some(String::from("mock"));
    }
    let output = tokio::time::timeout(
        Duration::from_secs(30),
        Command::new("python3")
            .arg("-B")
            .arg(&service.0.worker)
            .args(["--check-target", target])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let identity = std::str::from_utf8(&output.stdout).ok()?.trim();
    (output.status.success()
        && identity.len() == 64
        && identity.bytes().all(|b| b.is_ascii_hexdigit()))
    .then(|| identity.to_owned())
}

async fn preview(State(service): State<Workbench>, Json(plan): Json<Plan>) -> Response {
    if service.folder(&plan.id).is_err() {
        return ApiError::invalid_plan_id().into_response();
    }
    if let Err(error) = validate_plan(&service, &plan) {
        return error.into_response();
    }
    let Some(identity) = verified_target(&service, &plan.target).await else {
        return ApiError::isolation_unverified().into_response();
    };
    let destination = if plan.target == "mock" {
        String::from("本机任务专用运行库")
    } else {
        format!("核验隔离库 {}", &identity[..12])
    };
    let mut confirmations = service
        .0
        .confirmations
        .lock()
        .expect("preheat confirmations");
    confirmations.retain(|_, entry| entry.issued.elapsed() < CONFIRMATION_LIFETIME);
    if confirmations.len() >= 128 && !confirmations.contains_key(&plan.id) {
        return ApiError::confirmation_limit().into_response();
    }
    let number = service.0.next_confirmation.fetch_add(1, Ordering::Relaxed);
    confirmations.insert(
        plan.id.clone(),
        Confirmation {
            plan: plan.clone(),
            number,
            issued: Instant::now(),
            identity,
        },
    );
    Json(json!({
        "confirmation":number, "target":plan.target, "minutes":plan.minutes, "site":"W-A",
        "environment":environment(&plan.target), "destination":destination, "expires_in":CONFIRMATION_LIFETIME.as_secs(),
        "impact": if plan.target == "mock" { "在任务专用运行库创建模拟记录与验收快照" }
                 else { "在已核验隔离库写入任务专属业务记录，在本机保留验收快照" },
    }))
    .into_response()
}

fn existing_job(folder: &Path, plan: &Plan) -> Option<Response> {
    match read_json::<Plan>(&folder.join("plan.json")) {
        Ok(Some(existing)) if existing == *plan => {
            Some(Json(json!({"id":plan.id})).into_response())
        }
        Ok(Some(_)) => Some(ApiError::idempotency_conflict().into_response()),
        Ok(None) => None,
        Err(error) => Some(internal(error).into_response()),
    }
}

async fn submit(State(service): State<Workbench>, Json(request): Json<Submission>) -> Response {
    let plan = request.plan;
    let Ok(folder) = service.folder(&plan.id) else {
        return ApiError::invalid_plan_id().into_response();
    };
    // Revalidate the isolated target on every submit. Only the mock target and
    // configured isolation targets pass; a known-but-unconfigured target is
    // refused separately from an unknown one (#430).
    if let Err(error) = validate_plan(&service, &plan) {
        return error.into_response();
    }
    // A new job must match the target availability the operator confirmed. A
    // stale revision means the configuration moved after the page was loaded.
    if let Some(revision) = request.revision.as_deref()
        && revision != service.0.revision
    {
        return ApiError::revision_changed().into_response();
    }
    if let Some(response) = existing_job(&folder, &plan) {
        return response;
    }
    let Some(identity) = verified_target(&service, &plan.target).await else {
        return ApiError::isolation_unverified().into_response();
    };
    let mut confirmations = service
        .0
        .confirmations
        .lock()
        .expect("preheat confirmations");
    if let Some(response) = existing_job(&folder, &plan) {
        return response;
    }
    let Some(confirmation) = confirmations.get(&plan.id).filter(|item| {
        item.plan == plan
            && item.number == request.confirmation
            && item.issued.elapsed() < CONFIRMATION_LIFETIME
    }) else {
        return ApiError::confirmation_stale().into_response();
    };
    if confirmation.identity != identity {
        confirmations.remove(&plan.id);
        return ApiError::target_changed().into_response();
    }
    let result = start_plan(service.clone(), plan.clone(), folder, None, Some(identity));
    if result.is_ok() {
        confirmations.remove(&plan.id);
    }
    result.into_response()
}

fn submit_plan(
    service: Workbench,
    plan: Plan,
    folder: PathBuf,
    input: Option<Value>,
) -> Reply<Value> {
    if plan.target != "mock"
        || plan.membership.is_none()
        || !(1..=MOCK_MINUTE_LIMIT).contains(&plan.minutes)
    {
        return Err(ApiError::target_unsupported());
    }
    start_plan(service, plan, folder, input, None)
}

fn start_plan(
    service: Workbench,
    plan: Plan,
    folder: PathBuf,
    input: Option<Value>,
    identity: Option<String>,
) -> Reply<Value> {
    if plan.target != "mock" && identity.is_none() {
        return Err(ApiError::isolation_unverified());
    }
    let mut active = service.0.active.lock().expect("preheat lock");
    if let Some(existing) = read_json::<Plan>(&folder.join("plan.json")).map_err(internal)? {
        // Replaying the exact confirmed plan never writes again; it returns the id.
        return if existing == plan {
            Ok(Json(json!({"id":plan.id})))
        } else {
            Err(ApiError::job_conflict())
        };
    }
    if active.is_some() || folder.exists() {
        return Err(ApiError::job_conflict());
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
    launch(service, plan, folder, identity);
    Ok(Json(json!({"id": id})))
}

fn launch(service: Workbench, plan: Plan, folder: PathBuf, identity: Option<String>) {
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
            let identity = identity.expect("verified external target required");
            command.args(["--target", &plan.target, "--approved-target", &identity]);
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
