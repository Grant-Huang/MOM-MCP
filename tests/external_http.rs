use axum::{
    Json, Router,
    body::Body,
    extract::Path,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect},
    routing::{get, post},
};
use mom_mcp::external_http::{HttpOrderReader, HttpSource, HttpSourceKind, ReadError};
use serde_json::{Value, json};

const ODOO_RESPONSE_LIMIT: usize = 256 * 1024;
const ODOO_ORDER_BODY: &str = r#"[{"id":42,"name":"MO-42","state":"confirmed"}]"#;

async fn odoo(headers: HeaderMap, Json(request): Json<Value>) -> impl IntoResponse {
    assert_eq!(headers["authorization"], "Bearer local-fixture");
    assert_eq!(headers["x-odoo-database"], "sample-db");
    let id = request["domain"][0][2].as_i64().unwrap();
    assert_eq!(
        request,
        json!({
            "domain": [["id", "=", id]], "fields": ["id", "name", "state", "write_date"], "limit": 2
        })
    );
    let row = json!({"id":id,"name":"MO-42","state":"confirmed"});
    match id {
        42 => Json(json!([row])).into_response(),
        44 => Json(json!([row, row])).into_response(),
        45 | 46 => {
            let mut body = serde_json::to_vec(&json!([row])).unwrap();
            let size = ODOO_RESPONSE_LIMIT + usize::from(id == 46);
            body.resize(size, b' ');
            (
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                body,
            )
                .into_response()
        }
        _ => Json(json!([])).into_response(),
    }
}

async fn openmes(headers: HeaderMap, Path(id): Path<u64>) -> impl IntoResponse {
    assert_eq!(headers["authorization"], "Bearer local-fixture");
    match id {
        42 => {
            Json(json!({"data":{"id":42,"order_no":"WO-42","status":"ACCEPTED"}})).into_response()
        }
        u64::MAX => {
            Json(json!({"data":{"id":id,"order_no":"WO-LARGE","status":"PENDING"}})).into_response()
        }
        43 => StatusCode::FORBIDDEN.into_response(),
        44 => StatusCode::NOT_FOUND.into_response(),
        45 => StatusCode::UNAUTHORIZED.into_response(),
        46 => Redirect::temporary("/api/v1/work-orders/42").into_response(),
        47 => (StatusCode::OK, Body::from(vec![b' '; 256 * 1024 + 1])).into_response(),
        48 => Json(json!({"data":{"id":42,"order_no":"WO-42"}})).into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

fn source<'a>(base_url: &'a str, kind: HttpSourceKind<'a>) -> HttpSource<'a> {
    HttpSource {
        kind,
        base_url,
        token: "local-fixture",
        tenant: "tenant",
        site: "site",
        instance: "instance",
    }
}

#[tokio::test]
async fn reads_and_classifies_odoo_and_openmes_http_responses() {
    let router = Router::new()
        .route("/json/2/mrp.production/search_read", post(odoo))
        .route("/api/v1/work-orders/{id}", get(openmes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let odoo = HttpOrderReader::new(source(
        &url,
        HttpSourceKind::Odoo {
            database: "sample-db",
        },
    ))
    .unwrap();
    let openmes = HttpOrderReader::new(source(&url, HttpSourceKind::OpenMes)).unwrap();

    assert_eq!(odoo.read_order("42").await.unwrap().display_number, "MO-42");
    assert_eq!(odoo.read_order("43").await, Err(ReadError::NotVisible));
    assert_eq!(odoo.read_order("44").await, Err(ReadError::InvalidResponse));
    assert_eq!(
        odoo.read_order("45")
            .await
            .unwrap()
            .source_status
            .as_deref(),
        Some("confirmed")
    );
    assert_eq!(odoo.read_order("46").await, Err(ReadError::InvalidResponse));
    assert_eq!(odoo.read_order("42").await.unwrap().display_number, "MO-42");
    assert_eq!(
        openmes
            .read_order("42")
            .await
            .unwrap()
            .source_status
            .as_deref(),
        Some("ACCEPTED")
    );
    let large_id = u64::MAX.to_string();
    let large = openmes.read_order(&large_id).await.unwrap();
    assert_eq!(large.identity.source_id, large_id);
    assert_eq!(large.display_number, "WO-LARGE");
    assert_eq!(
        odoo.read_order(&large_id).await,
        Err(ReadError::InvalidBinding)
    );
    for (id, expected) in [
        ("43", ReadError::NotVisible),
        ("44", ReadError::NotVisible),
        ("45", ReadError::Unauthorized),
        ("46", ReadError::SourceUnavailable),
        ("47", ReadError::InvalidResponse),
        ("48", ReadError::UnexpectedRecord),
        ("49", ReadError::SourceUnavailable),
        ("42/../43", ReadError::InvalidBinding),
        ("18446744073709551616", ReadError::InvalidBinding),
        ("+42", ReadError::InvalidBinding),
        ("042", ReadError::InvalidBinding),
        ("0", ReadError::InvalidBinding),
    ] {
        assert_eq!(openmes.read_order(id).await, Err(expected), "fixture {id}");
    }
    server.abort();
}

#[tokio::test]
async fn odoo_does_not_follow_redirects() {
    use axum::{extract::State, routing::any};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    async fn order(
        State((other_origin, calls)): State<(String, Arc<AtomicUsize>)>,
        Json(request): Json<Value>,
    ) -> Redirect {
        calls.fetch_add(1, Ordering::Relaxed);
        match request["domain"][0][2].as_i64() {
            Some(42) => Redirect::temporary("/redirect-target"),
            Some(43) => Redirect::temporary(&other_origin),
            _ => panic!("unexpected Odoo fixture request"),
        }
    }

    let redirect_calls = Arc::new(AtomicUsize::new(0));
    let redirected = {
        let calls = redirect_calls.clone();
        move || async move {
            calls.fetch_add(1, Ordering::Relaxed);
            StatusCode::OK
        }
    };
    let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other_origin = format!(
        "http://{}/redirect-target",
        target_listener.local_addr().unwrap()
    );
    let target_router = Router::new().route("/redirect-target", any(redirected.clone()));
    let target =
        tokio::spawn(async move { axum::serve(target_listener, target_router).await.unwrap() });

    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route("/json/2/mrp.production/search_read", post(order))
        .route("/redirect-target", any(redirected))
        .with_state((other_origin, calls.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let reader = HttpOrderReader::new(source(
        &origin,
        HttpSourceKind::Odoo {
            database: "sample-db",
        },
    ))
    .unwrap();
    for (id, expected_calls) in [("42", 1), ("43", 2)] {
        assert_eq!(
            reader.read_order(id).await,
            Err(ReadError::SourceUnavailable)
        );
        assert_eq!(calls.load(Ordering::Relaxed), expected_calls);
        assert_eq!(redirect_calls.load(Ordering::Relaxed), 0);
    }
    server.abort();
    target.abort();
}

async fn stalled_odoo_body(
    declared_length: usize,
) -> (
    String,
    tokio::sync::oneshot::Receiver<()>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        sync::oneshot,
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (body_sent, body_received) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (connection, _) = listener.accept().await.unwrap();
        let mut connection = BufReader::new(connection);
        let mut line = String::new();
        connection.read_line(&mut line).await.unwrap();
        assert_eq!(line, "POST /json/2/mrp.production/search_read HTTP/1.1\r\n");
        let mut request_length = None;
        loop {
            line.clear();
            assert_ne!(connection.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((_, value)) = line
                .split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            {
                request_length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let mut request_body = vec![0; request_length.unwrap()];
        connection.read_exact(&mut request_body).await.unwrap();

        // Leave the connection open after a complete-looking JSON prefix.
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {declared_length}\r\n\r\n{ODOO_ORDER_BODY}",
        );
        connection
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
        body_sent.send(()).unwrap();
        std::future::pending::<()>().await;
    });

    (origin, body_received, server)
}

#[tokio::test]
async fn odoo_deadline_covers_a_stalled_response_body() {
    use std::time::Duration;
    use tokio::time::{Instant, timeout};

    let (origin, mut body_received, server) = stalled_odoo_body(ODOO_ORDER_BODY.len() + 1).await;
    let reader = HttpOrderReader::new(source(
        &origin,
        HttpSourceKind::Odoo {
            database: "sample-db",
        },
    ))
    .unwrap();
    let start = Instant::now();
    let result = timeout(Duration::from_secs(15), reader.read_order("42")).await;
    server.abort();
    body_received
        .try_recv()
        .expect("the source must send the partial body");
    assert_eq!(
        result.expect("the adapter must time out the read"),
        Err(ReadError::SourceUnavailable)
    );
    assert!(start.elapsed() >= Duration::from_secs(8));
}

#[tokio::test]
async fn odoo_rejects_declared_oversize_without_waiting_for_the_body() {
    use std::time::Duration;

    let (origin, mut body_received, server) = stalled_odoo_body(ODOO_RESPONSE_LIMIT + 1).await;
    let reader = HttpOrderReader::new(source(
        &origin,
        HttpSourceKind::Odoo {
            database: "sample-db",
        },
    ))
    .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(4), reader.read_order("42")).await;
    server.abort();
    body_received
        .try_recv()
        .expect("the source must send the oversize header and partial body");
    assert_eq!(
        result.expect("the declared length is enough to reject the response"),
        Err(ReadError::InvalidResponse)
    );
}

#[tokio::test]
async fn rereads_the_current_openmes_status_for_the_same_order() {
    use axum::extract::State;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    async fn order(State(accepted): State<Arc<AtomicBool>>, Path(id): Path<u64>) -> Json<Value> {
        let status = if accepted.load(Ordering::Relaxed) {
            "ACCEPTED"
        } else {
            "PENDING"
        };
        Json(json!({"data":{"id":id,"order_no":"WO-42","status":status}}))
    }

    let accepted = Arc::new(AtomicBool::new(false));
    let router = Router::new()
        .route("/api/v1/work-orders/{id}", get(order))
        .with_state(accepted.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let reader = HttpOrderReader::new(source(&url, HttpSourceKind::OpenMes)).unwrap();

    let pending = reader.read_order("42").await.unwrap();
    accepted.store(true, Ordering::Relaxed);
    let approved = reader.read_order("42").await.unwrap();

    assert_eq!(pending.identity, approved.identity);
    assert_eq!(pending.display_number, approved.display_number);
    assert_eq!(pending.source_status.as_deref(), Some("PENDING"));
    assert_eq!(approved.source_status.as_deref(), Some("ACCEPTED"));
    for observation in [pending, approved] {
        assert_eq!(observation.normalized_status, None);
        assert_eq!(observation.mapping_version, "0.1");
    }
    server.abort();
}

#[test]
fn rejects_cleartext_remote_sources_and_non_origin_urls() {
    for url in [
        "http://example.test",
        "https://user:secret@example.test",
        "https://example.test/api",
    ] {
        assert!(matches!(
            HttpOrderReader::new(source(url, HttpSourceKind::OpenMes)),
            Err(ReadError::InvalidSourceField("base_url"))
        ));
    }
}

#[test]
fn reports_only_the_invalid_trusted_source_field() {
    let mut config = source("https://example.test", HttpSourceKind::OpenMes);
    config.token = "\ninvalid";
    assert!(matches!(
        HttpOrderReader::new(config),
        Err(ReadError::InvalidSourceField("token"))
    ));
    let config = source(
        "https://example.test",
        HttpSourceKind::Odoo { database: "" },
    );
    assert!(matches!(
        HttpOrderReader::new(config),
        Err(ReadError::InvalidSourceField("database"))
    ));
}

#[tokio::test]
async fn carbon_negotiates_legacy_mcp_and_projects_only_the_fixed_read() {
    use axum::extract::State;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    async fn carbon(
        State(requests): State<Arc<AtomicUsize>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        requests.fetch_add(1, Ordering::Relaxed);
        assert_eq!(headers["authorization"], "Bearer local-fixture");
        assert_eq!(headers["accept"], "application/json, text/event-stream");
        assert_eq!(body["jsonrpc"], "2.0");
        let method = body["method"].as_str().unwrap();
        if method == "initialize" {
            assert!(!headers.contains_key("mcp-protocol-version"));
            assert_eq!(body["id"], 1);
            assert_eq!(body["params"]["protocolVersion"], "2025-11-25");
            return Json(json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}}}}))
                .into_response();
        }
        assert_eq!(headers["mcp-protocol-version"], "2025-11-25");
        if method == "notifications/initialized" {
            assert!(body.get("id").is_none());
            return StatusCode::ACCEPTED.into_response();
        }
        assert_eq!(method, "tools/call");
        assert_eq!(body["id"], 2);
        let id = body["params"]["arguments"]["arguments"]["id"]
            .as_str()
            .unwrap();
        assert_eq!(
            body["params"],
            json!({
                "name":"call_tool",
                "arguments":{
                    "name":"production_getJob",
                    "arguments":{"id":id},
                    "fields":["id","jobId","status","updatedAt"]
                }
            })
        );
        let result = match id {
            "fixture-hidden" => {
                json!({"isError":true,"content":[{"type":"text","text":"upstream private detail"}]})
            }
            "fixture-wrong" => {
                json!({"content":[{"type":"text","text":"{\"id\":\"fixture-own\",\"jobId\":\"WO-42\"}"}]})
            }
            "fixture-invalid" => json!({"content":[{"type":"text","text":"not a JSON object"}]}),
            "fixture-rpc-mismatch" => {
                return Json(json!({"jsonrpc":"2.0","id":77,"result":{}})).into_response();
            }
            "fixture-own" => {
                json!({"content":[{"type":"text","text":"{\"id\":\"fixture-own\",\"jobId\":\"WO-42\",\"status\":\"Ready\"}"}]})
            }
            _ => panic!("unexpected request"),
        };
        Json(json!({"jsonrpc":"2.0","id":2,"result":result})).into_response()
    }

    let requests = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route("/api/mcp", post(carbon))
        .with_state(requests.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let reader = HttpOrderReader::new(source(&url, HttpSourceKind::Carbon)).unwrap();

    assert_eq!(reader.read_order(" ").await, Err(ReadError::InvalidBinding));
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    let observed = reader.read_order("fixture-own").await.unwrap();
    assert_eq!(observed.display_number, "WO-42");
    assert_eq!(observed.identity.source_id, "fixture-own");
    assert_eq!(observed.source_status.as_deref(), Some("Ready"));
    for (id, error) in [
        ("fixture-hidden", ReadError::UpstreamToolRefused),
        ("fixture-wrong", ReadError::UnexpectedRecord),
        ("fixture-invalid", ReadError::InvalidResponse),
        ("fixture-rpc-mismatch", ReadError::InvalidResponse),
    ] {
        assert_eq!(reader.read_order(id).await, Err(error));
    }
    assert_eq!(requests.load(Ordering::Relaxed), 15);
    server.abort();
}

#[tokio::test]
async fn carbon_entitlement_failure_stops_before_any_tool_call() {
    let router = Router::new().route(
        "/api/mcp",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["method"], "initialize");
            StatusCode::PAYMENT_REQUIRED
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let reader = HttpOrderReader::new(source(&url, HttpSourceKind::Carbon)).unwrap();
    assert_eq!(
        reader.read_order("fixture-own").await,
        Err(ReadError::EntitlementRequired)
    );
    server.abort();
}

#[tokio::test]
async fn carbon_rest_enforces_exact_id_and_company_and_classifies_failures() {
    use axum::extract::Query;
    use std::collections::HashMap;

    async fn jobs(
        headers: HeaderMap,
        Query(query): Query<HashMap<String, String>>,
    ) -> impl IntoResponse {
        assert_eq!(headers["authorization"], "Bearer local-fixture");
        assert_eq!(headers["apikey"], "project-fixture");
        assert_eq!(query.len(), 4);
        assert_eq!(query["select"], "id,jobId,status,companyId,updatedAt");
        assert_eq!(query["companyId"], "eq.company-a");
        assert_eq!(query["limit"], "2");
        let id = query["id"].strip_prefix("eq.").unwrap();
        let row = json!({"id":id,"jobId":"WO-42","status":"Ready","companyId":"company-a",
            "updatedAt":"2026-11-01T03:30:00-05:00"});
        match id {
            "visible" => Json(json!([row])).into_response(),
            "hidden" => Json(json!([])).into_response(),
            "unset-time" => Json(json!([{"id":id,"jobId":"WO-42","status":"Ready","companyId":"company-a","updatedAt":null}])).into_response(),
            "invalid-time" => Json(json!([{"id":id,"jobId":"WO-42","status":"Ready","companyId":"company-a","updatedAt":"2026-11-01 08:30:00"}])).into_response(),
            "wrong-company" => Json(json!([{"companyId":"company-b"}])).into_response(),
            "wrong-id" => Json(
                json!([{"id":"other","jobId":"WO-42","status":"Ready","companyId":"company-a"}]),
            )
            .into_response(),
            "duplicate" => Json(json!([row, row])).into_response(),
            "missing-company" => Json(json!([{"id":id,"jobId":"WO-42"}])).into_response(),
            "auth-error" => StatusCode::UNAUTHORIZED.into_response(),
            _ => panic!("Unexpected query"),
        }
    }

    let router = Router::new().route("/rest/v1/jobs", get(jobs));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let reader = HttpOrderReader::new(source(
        &url,
        HttpSourceKind::CarbonRest {
            company: "company-a",
            project_key: "project-fixture",
        },
    ))
    .unwrap();
    let visible = reader.read_order("visible").await.unwrap();
    assert_eq!(visible.display_number, "WO-42");
    assert_eq!(visible.source_status.as_deref(), Some("Ready"));
    assert!(visible.normalized_status.is_none());
    assert_eq!(visible.mapping_version, "0.2");
    assert_eq!(
        visible.source_updated_at.as_deref(),
        Some("2026-11-01T08:30:00Z")
    );
    for id in ["unset-time", "invalid-time"] {
        let order = reader.read_order(id).await.unwrap();
        assert_eq!(order.mapping_version, "0.2");
        assert_eq!(order.source_updated_at, None);
    }
    for (id, expected) in [
        ("hidden", ReadError::NotVisible),
        ("wrong-company", ReadError::UnexpectedRecord),
        ("wrong-id", ReadError::UnexpectedRecord),
        ("duplicate", ReadError::InvalidResponse),
        ("missing-company", ReadError::InvalidResponse),
        ("auth-error", ReadError::Unauthorized),
        ("bad,id", ReadError::InvalidBinding),
    ] {
        assert_eq!(reader.read_order(id).await, Err(expected), "{id}");
    }
    server.abort();
}

#[tokio::test]
async fn rereads_carbon_job_status_after_release() {
    use axum::extract::State;
    use std::sync::{Arc, RwLock};

    async fn jobs(State(status): State<Arc<RwLock<&'static str>>>) -> Json<Value> {
        Json(json!([{
            "id": "job-a", "jobId": "WO-42", "companyId": "company-a",
            "status": *status.read().unwrap()
        }]))
    }

    let status = Arc::new(RwLock::new("Draft"));
    let router = Router::new()
        .route("/rest/v1/jobs", get(jobs))
        .with_state(status.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let reader = HttpOrderReader::new(source(
        &url,
        HttpSourceKind::CarbonRest {
            company: "company-a",
            project_key: "project-fixture",
        },
    ))
    .unwrap();

    for before in ["Draft", "Planned"] {
        *status.write().unwrap() = before;
        let initial = reader.read_order("job-a").await.unwrap();
        *status.write().unwrap() = "Ready";
        let released = reader.read_order("job-a").await.unwrap();
        assert_eq!(initial.identity, released.identity);
        assert_eq!(initial.display_number, released.display_number);
        for (observation, expected) in [(initial, before), (released, "Ready")] {
            assert_eq!(observation.source_status.as_deref(), Some(expected));
            assert_eq!(observation.normalized_status, None);
            assert_eq!(observation.mapping_version, "0.2");
        }
    }
    server.abort();
}

#[tokio::test]
async fn carbon_stops_at_unsupported_mcp_initialization() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route(
        "/api/mcp",
        post({
            let calls = calls.clone();
            move |headers: HeaderMap, Json(body): Json<Value>| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(body["method"], "initialize");
                    let expects_session = headers["authorization"] == "Bearer session-fixture";
                    let capabilities = if expects_session {
                        json!({"tools": {}})
                    } else {
                        json!({})
                    };
                    let mut response = Json(json!({
                        "jsonrpc": "2.0", "id": 1,
                        "result": { "protocolVersion": "2025-11-25", "capabilities": capabilities },
                    }))
                    .into_response();
                    if expects_session {
                        response
                            .headers_mut()
                            .insert("mcp-session-id", "fixture-session".parse().unwrap());
                    }
                    response
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    for (index, token) in ["session-fixture", "missing-tools-fixture"]
        .into_iter()
        .enumerate()
    {
        let reader = HttpOrderReader::new(HttpSource {
            token,
            ..source(&url, HttpSourceKind::Carbon)
        })
        .unwrap();
        assert_eq!(
            reader.read_order("fixture-own").await,
            Err(ReadError::InvalidResponse)
        );
        assert_eq!(calls.load(Ordering::Relaxed), index + 1);
    }
    server.abort();
}
