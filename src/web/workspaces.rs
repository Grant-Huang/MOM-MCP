//! Trusted workbench navigation and read-only model metadata.
use axum::{Json, Router, http::header, middleware, routing::get};
use serde_json::{Value, json};

const SCENARIO: &str = include_str!("../../fixtures/wa-cnc.json");
const FIVE_DOMAIN: &str = include_str!("../../fixtures/wa-five-domain.json");

pub(super) fn router(ui: super::Ui) -> Router {
    Router::new()
        .route(
            "/world",
            get(move || async move {
                ui.page(
                    include_str!("../../web/workbench.html"),
                    "domains",
                    "世界接入 / 业务域与来源",
                    false,
                )
            }),
        )
        .route(
            "/modeling",
            get(move || async move {
                ui.page(
                    include_str!("../../web/workspaces.html"),
                    "factory",
                    "仿真建模 / 工厂结构",
                    false,
                )
            }),
        )
        .route(
            "/modeling/template.json",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "application/json"),
                        (
                            header::CONTENT_DISPOSITION,
                            "attachment; filename=wa-cnc.json",
                        ),
                    ],
                    SCENARIO,
                )
            }),
        )
        .route(
            "/modeling/templates/wa-five-domain.json",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "application/json"),
                        (
                            header::CONTENT_DISPOSITION,
                            "attachment; filename=wa-five-domain.json",
                        ),
                    ],
                    FIVE_DOMAIN,
                )
            }),
        )
        .route(
            "/system",
            get(move || async move {
                ui.page(
                    include_str!("../../web/workspaces.html"),
                    "system",
                    "系统管理",
                    true,
                )
            }),
        )
        .route(
            "/workspaces.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../../web/workspaces.js"),
                )
            }),
        )
        .route(
            "/api/workspaces",
            get(move || async move { capabilities(ui) }),
        )
        .route_layer(middleware::from_fn(super::preheat::local_only))
}

fn capabilities(ui: super::Ui) -> Json<Value> {
    let scenario: Value = serde_json::from_str(SCENARIO).expect("registered W-A scenario");
    let five_domain: Value =
        serde_json::from_str(FIVE_DOMAIN).expect("registered five-domain W-A scenario");
    Json(json!({
        "workspace": {"world": true, "modeling": true, "lab": true},
        "settings": ui.settings,
        "model": {
            "scenario_id": scenario["scenario_id"],
            "scenario_version": scenario["version"],
            "title": scenario["title"],
            "name": scenario["model"],
            "version": scenario["model_version"].as_u64().unwrap_or(1),
            "flow": scenario["production_flow"],
            "rules": scenario["event_rules"],
        },
        "templates": [
            {
                "scenario_id": scenario["scenario_id"],
                "version": scenario["version"],
                "title": scenario["title"],
                "download": "/modeling/template.json",
            },
            {
                "scenario_id": five_domain["scenario_id"],
                "version": five_domain["version"],
                "title": five_domain["title"],
                "download": "/modeling/templates/wa-five-domain.json",
            },
        ],
    }))
}
