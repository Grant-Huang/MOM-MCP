use std::{path::PathBuf, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{
        HeaderMap, StatusCode,
        header::{CONTENT_TYPE, HOST},
        uri::Authority,
    },
    response::{Html, IntoResponse},
    routing::{get, post},
};
use rmcp::{RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{net::TcpListener, process::Command};

#[path = "web/diagnosis.rs"]
mod diagnosis;
#[path = "web/modeling.rs"]
mod modeling;
#[path = "web/preheat.rs"]
pub(crate) mod preheat;
#[path = "web/workspaces.rs"]
mod workspaces;

#[derive(Clone)]
struct Bridge {
    db: PathBuf,
    executable: PathBuf,
    control_tools: bool,
    settings: Option<crate::settings::Settings>,
    production: Option<crate::production_settings::Source>,
    ui: Ui,
}

#[derive(Clone, Copy)]
struct Ui {
    workbench: bool,
    settings: bool,
}

impl Ui {
    // Only local, compile-time page content is inserted into the shared shell.
    fn page(self, body: &str, page: &str, title: &str, admin: bool) -> Html<String> {
        let mode = if !self.workbench || admin && page != "settings" {
            "system"
        } else {
            match page {
                "world" | "domains" | "capabilities" | "mcp" | "diagnostics" => "world",
                "modeling" | "factory" | "rules" | "templates" | "versions" | "des"
                | "settings" => "modeling",
                "lab" | "home" | "verify" | "evidence" => "lab",
                "system" => "system",
                _ => "overview",
            }
        };
        let hidden = |visible| if visible { "" } else { "hidden" };
        let shell = include_str!("../web/shell.html")
            .replace("{{page}}", page)
            .replace("{{mode}}", mode)
            .replace("{{crumb}}", title)
            .replace(
                "{{context}}",
                if self.workbench {
                    "本地模拟"
                } else {
                    "本地验收"
                },
            )
            .replace("{{world-hidden}}", hidden(mode == "world"))
            .replace("{{modeling-hidden}}", hidden(mode == "modeling"))
            .replace("{{lab-hidden}}", hidden(mode == "lab"))
            .replace("{{system-hidden}}", hidden(mode == "system"))
            .replace("{{workbench-hidden}}", hidden(self.workbench))
            .replace(
                "{{settings-hidden}}",
                hidden(self.workbench && self.settings),
            )
            .replace(
                "{{legacy-settings-hidden}}",
                hidden(!self.workbench && self.settings),
            );
        Html(
            body.replace("<!-- ui-shell -->", &shell)
                .replace("<!-- /ui-shell -->", "</div></div>"),
        )
    }
}

async fn ui_font(Path(file): Path<String>) -> impl IntoResponse {
    let (mime, content): (_, &'static [u8]) = match file.as_str() {
        "dm-sans-latin-wght-normal.woff2" => (
            "font/woff2",
            include_bytes!("../web/fonts/dm-sans-latin-wght-normal.woff2"),
        ),
        "plus-jakarta-sans-latin-wght-normal.woff2" => (
            "font/woff2",
            include_bytes!("../web/fonts/plus-jakarta-sans-latin-wght-normal.woff2"),
        ),
        "jetbrains-mono-latin-wght-normal.woff2" => (
            "font/woff2",
            include_bytes!("../web/fonts/jetbrains-mono-latin-wght-normal.woff2"),
        ),
        "dm-sans.OFL.txt" => (
            "text/plain; charset=utf-8",
            include_bytes!("../web/fonts/dm-sans.OFL.txt"),
        ),
        "plus-jakarta-sans.OFL.txt" => (
            "text/plain; charset=utf-8",
            include_bytes!("../web/fonts/plus-jakarta-sans.OFL.txt"),
        ),
        "jetbrains-mono.OFL.txt" => (
            "text/plain; charset=utf-8",
            include_bytes!("../web/fonts/jetbrains-mono.OFL.txt"),
        ),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(CONTENT_TYPE, mime)], content).into_response()
}

type Reply = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn unavailable() -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({"ok":false,"code":"MCP_UNAVAILABLE"})),
    )
}

impl Bridge {
    async fn connect(&self, scenarios: bool) -> anyhow::Result<RunningService<RoleClient, ()>> {
        let mut command = Command::new(&self.executable);
        command.arg("stdio").arg("--db").arg(&self.db);
        if scenarios {
            command.arg("--scenario-tools");
            if let Some(source) = &self.production {
                command
                    .args([
                        "--production-site",
                        source.site.id(),
                        "--production-settings-db",
                    ])
                    .arg(&source.db)
                    .arg("--production-start")
                    .arg(source.start.to_rfc3339());
            }
        }
        if scenarios && self.control_tools {
            command.arg("--control-tools");
        }
        let transport = rmcp::transport::TokioChildProcess::new(command)?;
        Ok(().serve(transport).await?)
    }
}

async fn list(State(bridge): State<Bridge>) -> Reply {
    tokio::time::timeout(Duration::from_secs(5), async {
        let client = bridge.connect(false).await?;
        let output = client.peer().list_tools(None).await?;
        client.cancel().await?;
        Ok::<_, anyhow::Error>(Json(serde_json::to_value(output)?))
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())
}

#[derive(Deserialize)]
struct Call {
    name: String,
    arguments: Map<String, Value>,
}

async fn call(State(bridge): State<Bridge>, Json(request): Json<Call>) -> Reply {
    if !matches!(request.name.as_str(), "get_probe" | "set_probe") {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"ok":false,"code":"UNKNOWN_TOOL"})),
        ));
    }
    forward(bridge, request, false).await
}

async fn scenarios(State(bridge): State<Bridge>, Json(request): Json<Call>) -> Reply {
    let access = crate::catalog::ScenarioAccess::Test {
        control: bridge.control_tools,
    };
    // The browser test bridge has no host-authorized production read binding.
    if !crate::catalog::gateway(&request.name).is_some_and(|tool| tool.available(access, false)) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"ok":false,"code":"UNKNOWN_TOOL"})),
        ));
    }
    forward(bridge, request, true).await
}

async fn forward(bridge: Bridge, request: Call, scenarios: bool) -> Reply {
    tokio::time::timeout(Duration::from_secs(5), async {
        let client = bridge.connect(scenarios).await?;
        let response = client
            .peer()
            .call_tool(CallToolRequestParams::new(request.name).with_arguments(request.arguments))
            .await?;
        client.cancel().await?;
        let value = response
            .structured_content
            .ok_or_else(|| anyhow::anyhow!("missing structured result"))?;
        Ok::<_, anyhow::Error>(Json(value))
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())
}

async fn document(Path(path): Path<String>) -> impl IntoResponse {
    let text = match path.as_str() {
        "MES_SCOPE.md" => include_str!("../docs/MES_SCOPE.md"),
        "MCP_CATALOG_COMPLETENESS.md" => include_str!("../docs/MCP_CATALOG_COMPLETENESS.md"),
        "COMMON_MES_DESIGN.md" => include_str!("../docs/COMMON_MES_DESIGN.md"),
        "acceptance/COMMON_MES_GATE.md" => include_str!("../docs/acceptance/COMMON_MES_GATE.md"),
        "MES_EXPANSION_PLAN.md" => include_str!("../docs/MES_EXPANSION_PLAN.md"),
        "RELEASE.md" => include_str!("../docs/RELEASE.md"),
        "DESIGN.md" => include_str!("../docs/DESIGN.md"),
        "DESIGN_CHARTER.md" => include_str!("../docs/DESIGN_CHARTER.md"),
        "EXTERNAL_ADAPTER_DESIGN.md" => include_str!("../docs/EXTERNAL_ADAPTER_DESIGN.md"),
        "ANALYSIS_WORKBENCH_DESIGN.md" => include_str!("../docs/ANALYSIS_WORKBENCH_DESIGN.md"),
        "acceptance/MOCK_PREHEAT_WORKBENCH.md" => {
            include_str!("../docs/acceptance/MOCK_PREHEAT_WORKBENCH.md")
        }
        "FEATURES.md" => include_str!("../docs/FEATURES.md"),
        "IMPLEMENTATION_PLAN.md" => include_str!("../docs/IMPLEMENTATION_PLAN.md"),
        "TEST_AND_MOCK_PLAN.md" => include_str!("../docs/TEST_AND_MOCK_PLAN.md"),
        "feature-map.toml" => include_str!("../docs/feature-map.toml"),
        "acceptance/README.md" => include_str!("../docs/acceptance/README.md"),
        "acceptance/P0.md" => include_str!("../docs/acceptance/P0.md"),
        "acceptance/P1.md" => include_str!("../docs/acceptance/P1.md"),
        "acceptance/P2.md" => include_str!("../docs/acceptance/P2.md"),
        "acceptance/P3.md" => include_str!("../docs/acceptance/P3.md"),
        "acceptance/P4.md" => include_str!("../docs/acceptance/P4.md"),
        "acceptance/P5.md" => include_str!("../docs/acceptance/P5.md"),
        "acceptance/P6.md" => include_str!("../docs/acceptance/P6.md"),
        "acceptance/P8.md" => include_str!("../docs/acceptance/P8.md"),
        "acceptance/P7.md" => include_str!("../docs/acceptance/P7.md"),
        "acceptance/P8C.md" => include_str!("../docs/acceptance/P8C.md"),
        "acceptance/P8D.md" => include_str!("../docs/acceptance/P8D.md"),
        "acceptance/P9A.md" => include_str!("../docs/acceptance/P9A.md"),
        "acceptance/P9B.md" => include_str!("../docs/acceptance/P9B.md"),
        "acceptance/P9C.md" => include_str!("../docs/acceptance/P9C.md"),
        "acceptance/P16.md" => include_str!("../docs/acceptance/P16.md"),
        "acceptance/P17.md" => include_str!("../docs/acceptance/P17.md"),
        "acceptance/P18.md" => include_str!("../docs/acceptance/P18.md"),
        "acceptance/ADAPTER_READ.md" => include_str!("../docs/acceptance/ADAPTER_READ.md"),
        "WORK_ORDER_ONTOLOGY.md" => include_str!("../docs/WORK_ORDER_ONTOLOGY.md"),
        "WORLD_PROTOCOL.md" => include_str!("../docs/WORLD_PROTOCOL.md"),
        "EXTERNAL_ANALYSIS_DESKTOP_MCP_GUIDE.md" => {
            include_str!("../docs/EXTERNAL_ANALYSIS_DESKTOP_MCP_GUIDE.md")
        }
        "acceptance/ADAPTER_CAPABILITIES.md" => {
            include_str!("../docs/acceptance/ADAPTER_CAPABILITIES.md")
        }
        "acceptance/LEGACY_HOST_GATE.md" => include_str!("../docs/acceptance/LEGACY_HOST_GATE.md"),
        "acceptance/DEPLOYMENT_TEST_CHECKLIST.md" => {
            include_str!("../docs/acceptance/DEPLOYMENT_TEST_CHECKLIST.md")
        }
        "acceptance/NATIVE_ANALYSIS_READS.md" => {
            include_str!("../docs/acceptance/NATIVE_ANALYSIS_READS.md")
        }
        "acceptance/P10.md" => include_str!("../docs/acceptance/P10.md"),
        "acceptance/P11.md" => include_str!("../docs/acceptance/P11.md"),
        "acceptance/P12.md" => include_str!("../docs/acceptance/P12.md"),
        "acceptance/P13.md" => include_str!("../docs/acceptance/P13.md"),
        "acceptance/P14.md" => include_str!("../docs/acceptance/P14.md"),
        "acceptance/P15.md" => include_str!("../docs/acceptance/P15.md"),
        "acceptance/P19.md" => include_str!("../docs/acceptance/P19.md"),
        "acceptance/P20.md" => include_str!("../docs/acceptance/P20.md"),
        "acceptance/P21.md" => include_str!("../docs/acceptance/P21.md"),
        "acceptance/P22.md" => include_str!("../docs/acceptance/P22.md"),
        "acceptance/P23.md" => include_str!("../docs/acceptance/P23.md"),
        "acceptance/P24.md" => include_str!("../docs/acceptance/P24.md"),
        "acceptance/P25.md" => include_str!("../docs/acceptance/P25.md"),
        "acceptance/P8B.md" => include_str!("../docs/acceptance/P8B.md"),
        "acceptance/P9D.md" => include_str!("../docs/acceptance/P9D.md"),
        "acceptance/REMOTE_MCP.md" => include_str!("../docs/acceptance/REMOTE_MCP.md"),
        "acceptance/WEEKLY_DES_ANALYSIS.md" => {
            include_str!("../docs/acceptance/WEEKLY_DES_ANALYSIS.md")
        }
        "acceptance/WORK_ORDER_DELAY.md" => include_str!("../docs/acceptance/WORK_ORDER_DELAY.md"),
        "acceptance/ODOO_SALES_ORDER_RELATION.md" => {
            include_str!("../docs/acceptance/ODOO_SALES_ORDER_RELATION.md")
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([("content-type", "text/plain; charset=utf-8")], text).into_response()
}

async fn settings(
    State(bridge): State<Bridge>,
    headers: HeaderMap,
    Json(request): Json<Call>,
) -> Reply {
    let Some(settings) = bridge
        .settings
        .filter(|settings| settings.supports(&request.name))
    else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"ok":false,"code":"UNKNOWN_TOOL"})),
        ));
    };
    let local_host = headers
        .get(HOST)
        .and_then(|host| host.to_str().ok())
        .and_then(|host| host.parse::<Authority>().ok())
        .is_some_and(|host| {
            host.host() == "127.0.0.1" || host.host().eq_ignore_ascii_case("localhost")
        });
    if !local_host {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"code":"SETTINGS_ACCESS_DENIED"})),
        ));
    }
    Ok(Json(
        settings.invoke(&request.name, request.arguments).await,
    ))
}

pub async fn serve(
    db: PathBuf,
    port: u16,
    control_tools: bool,
    settings_service: Option<crate::settings::Settings>,
    production: Option<crate::production_settings::Source>,
    workbench: Option<preheat::Workbench>,
) -> anyhow::Result<()> {
    let ui = Ui {
        workbench: workbench.is_some(),
        settings: settings_service.is_some(),
    };
    let modeling_db = db.clone();
    let state = Bridge {
        db,
        control_tools,
        settings: settings_service.clone(),
        production,
        executable: std::env::current_exe()?,
        ui,
    };
    let app = Router::new()
        .route(
            "/about",
            get(move || async move {
                ui.page(
                    include_str!("../index.html"),
                    "about",
                    "关于 MOM-MCP",
                    false,
                )
            }),
        )
        .route(
            "/acceptance",
            get(move || async move {
                ui.page(
                    include_str!("../web/acceptance.html"),
                    "acceptance",
                    "系统管理 / 接入验收",
                    true,
                )
            }),
        )
        .route(
            "/acceptance.js",
            get(|| async {
                (
                    [("content-type", "text/javascript; charset=utf-8")],
                    include_str!("../web/acceptance.js"),
                )
                    .into_response()
            }),
        )
        .route(
            "/ui.css",
            get(|| async {
                (
                    [(CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../web/ui.css"),
                )
            }),
        )
        .route(
            "/ui.js",
            get(|| async {
                (
                    [(CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../web/ui.js"),
                )
            }),
        )
        .route("/ui/fonts/{file}", get(ui_font))
        .route("/docs/{*path}", get(document))
        .route(
            "/README.md",
            get(|| async {
                (
                    [("content-type", "text/plain; charset=utf-8")],
                    include_str!("../README.md"),
                )
            }),
        )
        .route(
            "/config/agentnexus.p0.toml",
            get(|| async {
                (
                    [("content-type", "text/plain; charset=utf-8")],
                    include_str!("../config/agentnexus.p0.toml"),
                )
            }),
        )
        .route(
            "/scenarios",
            get(move || async move {
                ui.page(
                    include_str!("../web/scenarios.html"),
                    "scenarios",
                    "系统管理 / 场景验收",
                    true,
                )
            }),
        )
        .route(
            "/scenarios.js",
            get(|| async {
                (
                    [("content-type", "text/javascript; charset=utf-8")],
                    include_str!("../web/scenarios.js"),
                )
            }),
        )
        .route("/api/scenarios", post(scenarios))
        .route("/api/settings", post(settings))
        .route(
            "/settings",
            get(|State(bridge): State<Bridge>| async move {
                if let Some(settings) = bridge.settings {
                    let mut page = include_str!("../web/settings.html").to_owned();
                    for (marker, tool) in [
                        ("data-drafts-disabled", crate::settings_drafts::CREATE),
                        (
                            "data-activation-disabled",
                            crate::settings_versions::ACTIVATE,
                        ),
                        ("data-audit-disabled", crate::settings_versions::AUDIT),
                    ] {
                        page = page.replace(
                            marker,
                            if settings.supports(tool) {
                                ""
                            } else {
                                "hidden"
                            },
                        );
                    }
                    bridge
                        .ui
                        .page(
                            &page,
                            if bridge.ui.workbench {
                                "settings"
                            } else {
                                "acceptance-settings"
                            },
                            if bridge.ui.workbench {
                                "仿真建模 / 站点设置"
                            } else {
                                "系统管理 / 站点设置"
                            },
                            true,
                        )
                        .into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            }),
        )
        .route(
            "/settings.js",
            get(|| async {
                (
                    [("content-type", "text/javascript; charset=utf-8")],
                    include_str!("../web/settings.js"),
                )
            }),
        )
        .route(
            "/api/control-enabled",
            get(|State(bridge): State<Bridge>| async move { Json(bridge.control_tools) }),
        )
        .route(
            "/config/agentnexus.p1.toml",
            get(|| async {
                (
                    [("content-type", "text/plain; charset=utf-8")],
                    include_str!("../config/agentnexus.p1.toml"),
                )
            }),
        )
        .route("/api/tools", get(list))
        .route("/api/call", post(call))
        .with_state(state);
    let app = if let Some(workbench) = workbench {
        app.merge(workbench.router(ui, settings_service, modeling_db.clone()))
    } else {
        app.route(
            "/",
            get(move || async move {
                ui.page(
                    include_str!("../index.html"),
                    "about",
                    "关于 MOM-MCP",
                    false,
                )
            }),
        )
    };
    let app = if ui.workbench {
        app.merge(workspaces::router(ui))
            .merge(modeling::router(modeling_db))
            .merge(diagnosis::router())
    } else {
        app
    };
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    println!(
        "Serving acceptance environment at http://{}",
        listener.local_addr()?
    );
    axum::serve(listener, app).await?;
    Ok(())
}
