use std::{path::Path, process::Stdio, time::Duration};

use rmcp::{RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService};
use serde_json::{Value, json};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(5);

fn acceptance_binary() -> std::ffi::OsString {
    std::env::var_os("MOM_ACCEPTANCE_BINARY")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_mom-mcp").into())
}

async fn connect(db: &Path, delay: &str) -> (RunningService<RoleClient, ()>, Child) {
    connect_mode(db, delay, false).await
}

async fn connect_mode(
    db: &Path,
    delay: &str,
    scenarios: bool,
) -> (RunningService<RoleClient, ()>, Child) {
    connect_options(db, delay, scenarios, false).await
}

async fn connect_options(
    db: &Path,
    delay: &str,
    scenarios: bool,
    control: bool,
) -> (RunningService<RoleClient, ()>, Child) {
    let mut flags = Vec::new();
    if scenarios {
        flags.push("--scenario-tools");
    }
    if control {
        flags.push("--control-tools");
    }
    connect_with_flags(db, delay, &flags).await
}

async fn connect_with_flags(
    db: &Path,
    delay: &str,
    flags: &[&str],
) -> (RunningService<RoleClient, ()>, Child) {
    let mut command = Command::new(acceptance_binary());
    command
        .args(["stdio", "--db"])
        .arg(db)
        .args(["--response-delay-ms", delay])
        .args(flags);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let transport = rmcp::transport::async_rw::AsyncRwTransport::new(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
    );
    (
        timeout(WAIT, ().serve(transport)).await.unwrap().unwrap(),
        child,
    )
}

async fn connect_mes_world(
    db: &Path,
    run: &Value,
    flags: &[&str],
) -> RunningService<RoleClient, ()> {
    let mut command = Command::new(acceptance_binary());
    command
        .args(["mes-world", "--db"])
        .arg(db)
        .args(["--world-run", run.as_str().unwrap()])
        .args(flags);
    ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
        .await
        .unwrap()
}

tokio::task_local! {
    static ACCEPTANCE_CALLS: std::cell::RefCell<Vec<Value>>;
}

async fn capture_p9d_evidence(name: &str, flow: impl std::future::Future<Output = ()>) {
    let calls = ACCEPTANCE_CALLS
        .scope(std::cell::RefCell::new(Vec::new()), async {
            flow.await;
            ACCEPTANCE_CALLS.with(|calls| calls.take())
        })
        .await;
    let opened = calls
        .iter()
        .find(|call| call["tool"] == "open_scenario")
        .unwrap();
    let run = &opened["response"]["run_id"];
    assert!(run.is_string());
    assert!(
        calls
            .iter()
            .filter(|call| call["tool"] == "call_tool")
            .all(|call| call["arguments"]["run_id"] == *run)
    );
    write_acceptance_evidence(name, json!({"run_id":run,"calls":calls}));
}

async fn call(client: &RunningService<RoleClient, ()>, name: &str, args: Value) -> Value {
    let result = call_raw(client, name, args).await;
    // Trusted-execute manager reads wrap world.query-shaped envelopes; unwrap for legacy asserts.
    // Do not unwrap world.query itself (operation like mes.*), only execute read_* tools.
    let manager_read = result
        .get("operation")
        .and_then(Value::as_str)
        .is_some_and(|operation| operation.starts_with("read_"));
    if manager_read && result.get("protocol_version") == Some(&json!(1)) && result["ok"] == true {
        if let Some(data) = result.get("data").cloned() {
            return data;
        }
    }
    result
}

async fn call_raw(client: &RunningService<RoleClient, ()>, name: &str, args: Value) -> Value {
    let action = args.get("name").and_then(Value::as_str);
    let request = CallToolRequestParams::new(name.to_owned())
        .with_arguments(args.as_object().unwrap().clone());
    let response = timeout(WAIT, client.peer().call_tool(request))
        .await
        .unwrap_or_else(|_| panic!("MCP request timed out after {WAIT:?}: {name} {action:?}"))
        .unwrap();
    assert_ne!(response.is_error, Some(true));
    let result = response.structured_content.unwrap();
    let _ = ACCEPTANCE_CALLS.try_with(|calls| {
        calls
            .borrow_mut()
            .push(json!({"tool":name,"arguments":args,"response":result}));
    });
    result
}

#[tokio::test]
async fn p0_01_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let (client, mut child) = connect(&dir.path().join("probe.sqlite3"), "0").await;
    let result = timeout(WAIT, client.peer().list_tools(None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        result
            .tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>(),
        ["get_probe", "set_probe"]
    );
    assert!(result.tools.iter().all(|tool| tool.output_schema.is_some()));
    assert_eq!(
        timeout(WAIT, call(&client, "get_probe", json!({})))
            .await
            .unwrap(),
        json!({"ok":true,"code":"OK","revision":0,"value":0})
    );
    timeout(WAIT, client.cancel()).await.unwrap().unwrap();
    assert!(
        timeout(WAIT, child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn p0_02_write_and_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect(&dir.path().join("probe.sqlite3"), "0").await;
    timeout(WAIT, async {
        let write = json!({"value":42,"idempotency_key":"first"});
        let expected = json!({"ok":true,"code":"OK","revision":1,"value":42});
        assert_eq!(call(&client, "set_probe", write.clone()).await, expected);
        assert_eq!(call(&client, "set_probe", write).await, expected);
        for (args, code) in [
            (json!({}), "INVALID_ARGUMENT"),
            (
                json!({"value":101,"idempotency_key":"second"}),
                "VALUE_OUT_OF_RANGE",
            ),
            (
                json!({"value":43,"idempotency_key":"first"}),
                "IDEMPOTENCY_CONFLICT",
            ),
        ] {
            assert_eq!(
                call(&client, "set_probe", args).await,
                json!({"ok":false,"code":code,"revision":1,"value":42})
            );
        }
        assert_eq!(call(&client, "get_probe", json!({})).await, expected);
        client.cancel().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p0_03_timeout_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("probe.sqlite3");
    let (client, mut child) = connect(&db, "60000").await;
    let args = json!({"value":21,"idempotency_key":"lost"});
    let mut pending = Box::pin(timeout(WAIT, call(&client, "set_probe", args.clone())));
    // Observe the durable commit independently before dropping the delayed response.
    let observer = async {
        loop {
            let connection = rusqlite::Connection::open(&db).unwrap();
            let count: i64 = connection
                .query_row("SELECT count(*) FROM writes", [], |r| r.get(0))
                .unwrap();
            if count == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        observed = timeout(WAIT, observer) => observed.expect("write did not commit"),
        _ = &mut pending => panic!("response arrived before the commit was observed"),
    }
    assert!(timeout(Duration::from_millis(30), pending).await.is_err());
    child.kill().await.unwrap();
    drop(client);
    let (client, _child) = connect(&db, "0").await;
    timeout(WAIT, async {
        let expected = json!({"ok":true,"code":"OK","revision":1,"value":21});
        assert_eq!(call(&client, "get_probe", json!({})).await, expected);
        assert_eq!(call(&client, "set_probe", args).await, expected);
        assert_eq!(
            call(
                &client,
                "set_probe",
                json!({"value":22,"idempotency_key":"next"})
            )
            .await["revision"],
            2
        );
        client.cancel().await.unwrap();
    })
    .await
    .unwrap();
}

async fn open(client: &RunningService<RoleClient, ()>, scenario: &str) -> Value {
    let result = call(
        client,
        "open_scenario",
        json!({"scenario_id":scenario,"version":1}),
    )
    .await;
    assert_eq!(result["ok"], true, "{result}");
    result["run_id"].clone()
}

#[tokio::test]
async fn p1_01_search_synonyms_filters_and_sorting() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("scenarios.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let run = open(&client, "cnc").await;
        let find = |query: &str, effect: &str| {
            call(
                &client,
                "search_tools",
                json!({
                    "run_id":run,"query":query,"domain":"quality","effect":effect
                }),
            )
        };
        let chinese = find("质量冻结", "write").await;
        assert_eq!(chinese, find("Quality Hold", "write").await);
        assert_eq!(chinese["tools"].as_array().unwrap().len(), 1);
        assert_eq!(chinese["tools"][0]["name"], "hold_material");
        assert_eq!(find("质量冻结", "read").await["tools"], json!([]));
        let by_field = call(
            &client,
            "search_tools",
            json!({"run_id":run,"query":"idempotency_key"}),
        )
        .await;
        assert_eq!(by_field["tools"][0]["name"], "hold_material");
        let all = call(&client, "search_tools", json!({"run_id":run})).await;
        assert_eq!(
            all["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["get_material", "get_work_order", "hold_material"]
        );
        assert_eq!(
            all,
            call(&client, "search_tools", json!({"run_id":run})).await
        );
    })
    .await
    .unwrap();
}

async fn business(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    name: &str,
    arguments: Value,
) -> Value {
    call(
        client,
        "call_tool",
        json!({"run_id":run,"name":name,"arguments":arguments}),
    )
    .await
}

#[tokio::test]
async fn p1_02_schema_and_business_errors() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("scenarios.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let cn = open(&client, "cnc").await;
        let sm = open(&client, "smt").await;
        let name = "hold_material";
        let contract = call(&client, "describe_tool", json!({"run_id":cn,"name":name})).await;
        assert_eq!(
            contract["tool"]["input"]["required"],
            json!(["batch", "reason", "idempotency_key"])
        );
        assert_eq!(contract["tool"]["effect"], "write");
        assert!(contract["tool"]["output"]["oneOf"].is_array());
        assert_eq!(
            business(&client, &cn, "invented_tool", json!({})).await["code"],
            "UNKNOWN_TOOL"
        );
        assert_eq!(
            business(&client, &sm, name, json!({})).await["code"],
            "TOOL_UNAVAILABLE"
        );
        assert_eq!(
            business(&client, &cn, name, json!({"batch":"LOT-1"})).await,
            json!({"ok":false,"code":"INVALID_ARGUMENT","field":"reason"})
        );
        assert_eq!(
            business(&client, &cn, "get_material", json!({"batch":"LOT-1"})).await["held"],
            false
        );
        let args = json!({"batch":"LOT-1","reason":"inspection","idempotency_key":"first"});
        let hold = business(&client, &cn, name, args.clone()).await;
        assert_eq!(hold["held"], true);
        assert_eq!(hold, business(&client, &cn, name, args).await);
        assert_eq!(
            business(
                &client,
                &cn,
                name,
                json!({"batch":"LOT-1","reason":"other","idempotency_key":"first"})
            )
            .await["code"],
            "IDEMPOTENCY_CONFLICT"
        );
        assert_eq!(
            business(&client, &cn, "get_material", json!({"batch":"LOT-1"})).await["cursor"],
            1
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p1_03_run_isolation_close_and_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("scenarios.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        let first = open(&client, "cnc").await;
        let second = open(&client, "smt").await;
        assert_ne!(first, second);
        let args = json!({"batch":"LOT-1","reason":"quarantine","idempotency_key":"test"});
        assert_eq!(
            business(&client, &first, "hold_material", args).await["cursor"],
            1
        );
        let (other, _other_child) = connect_mode(&db, "0", true).await;
        let batch = json!({"batch":"LOT-1"});
        assert_eq!(
            business(&other, &second, "get_material", batch.clone()).await["held"],
            false
        );
        assert_eq!(
            business(&other, &first, "get_material", batch.clone()).await["held"],
            true
        );
        let closed = call(&client, "close_run", json!({"run_id":first})).await;
        assert_eq!(closed["closed"], true);
        assert_eq!(closed["clock"], 0);
        assert_eq!(
            business(&other, &first, "get_material", batch).await["code"],
            "RUN_CLOSED"
        );
        let remaining = call(&other, "get_run", json!({"run_id":second})).await;
        assert_eq!(remaining["cursor"], 0);
        assert_eq!(remaining["clock"], 0);
        assert_eq!(remaining["closed"], false);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p1_04_register_and_reject_malformed_definitions() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("scenarios.sqlite3");
    let file = dir.path().join("definition.json");
    let mut definition: Value = serde_json::from_str(include_str!("../fixtures/cnc.json")).unwrap();
    definition["scenario_id"] = "external".into();
    definition["event_rules"] = json!([{"event":"supplier_arrival",
        "delay":{"distribution":"exponential","mean_minutes":12.5}}]);
    let register = |value: &Value| {
        std::fs::write(&file, value.to_string()).unwrap();
        std::process::Command::new(acceptance_binary())
            .arg("register-scenario")
            .arg("--db")
            .arg(&db)
            .arg("--file")
            .arg(&file)
            .output()
            .unwrap()
    };
    for (field, bad) in [
        ("materials", json!({"LOT-1":"NO-SUCH-ORDER"})),
        ("work_orders", json!("WO-1")),
        ("model_parameters", json!({"rule":{"occurred_at":17}})),
    ] {
        let mut malformed = definition.clone();
        malformed[field] = bad;
        let output = register(&malformed);
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("work order")
                || stderr.contains("sequence")
                || stderr.contains("timestamps"),
            "{stderr}"
        );
    }
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        let before = call(
            &client,
            "open_scenario",
            json!({"scenario_id":"external","version":1}),
        )
        .await;
        assert_eq!(before["code"], "SCENARIO_NOT_FOUND");
        assert!(register(&definition).status.success());
        assert!(
            !register(&definition).status.success(),
            "duplicate publication changed a version"
        );
        let run = open(&client, "external").await;
        assert_eq!(
            business(
                &client,
                &run,
                "get_work_order",
                json!({"work_order":"WO-1"})
            )
            .await["status"],
            "planned"
        );
    })
    .await
    .unwrap();
}

async fn advance(client: &RunningService<RoleClient, ()>, run: &Value, budget: u64) -> Value {
    call(
        client,
        "advance_run",
        json!({"run_id":run,"max_events":budget}),
    )
    .await
}

async fn delivered(client: &RunningService<RoleClient, ()>, run: &Value) -> Value {
    call(client, "read_events", json!({"run_id":run,"limit":100})).await
}

#[tokio::test]
async fn p2_01_shared_clock() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (controller, _a) = connect_options(&db, "0", true, true).await;
    let (agent, _b) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        let a = open(&agent, "cnc").await;
        let b = open(&agent, "cnc").await;
        let args = json!({"run_id":a});
        let before = call(&agent, "get_run", args.clone()).await;
        assert_eq!(before, call(&agent, "get_run", args.clone()).await);
        assert_eq!(before["clock"], 0);
        let advanced = advance(&controller, &a, 1).await;
        assert!(advanced["clock"].as_u64().unwrap() > 0);
        assert_eq!(advanced["event_cursor"], 1);
        assert_eq!(
            call(&agent, "get_run", args.clone()).await["clock"],
            advanced["clock"]
        );
        assert_eq!(call(&controller, "get_run", args).await["event_cursor"], 1);
        assert_eq!(delivered(&agent, &b).await["clock"], 0);
    })
    .await
    .unwrap();
}

fn register_definition(db: &Path, definition: Value) -> std::process::Output {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("definition.json");
    std::fs::write(&file, definition.to_string()).unwrap();
    std::process::Command::new(acceptance_binary())
        .arg("register-scenario")
        .arg("--db")
        .arg(db)
        .arg("--file")
        .arg(file)
        .output()
        .unwrap()
}

#[tokio::test]
async fn p2_02_seeded_event_replay() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let fixture = json!({"scenario_id":"replay","version":1,"title":"Replay","model":"smt",
        "work_orders":["WO"],"materials":{},"capabilities":["get_work_order"],
        "event_rules":[{"event":"arrival","delay":{"distribution":"exponential","mean_minutes":21}},
            {"event":"processing","delay":{"distribution":"uniform","min_minutes":1,"max_minutes":10}}]});
    assert!(register_definition(&db, fixture).status.success());
    let (controller, _child) = connect_options(&db, "0", true, true).await;
    timeout(WAIT, async {
        let a = open(&controller, "replay").await;
        let b = open(&controller, "replay").await;
        let c = call(
            &controller,
            "open_scenario",
            json!({"scenario_id":"replay","version":1,"seed":17}),
        )
        .await["run_id"]
            .clone();
        for run in [&a, &b, &c] {
            assert_eq!(advance(&controller, run, 12).await["event_cursor"], 12);
        }
        let a = delivered(&controller, &a).await;
        assert_eq!(a, delivered(&controller, &b).await);
        assert_ne!(a, delivered(&controller, &c).await);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p2_03_budgets_and_cursor_paging() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let rules: Vec<_> = (0..17)
        .map(|index| {
            json!({"event":format!("event_{index}"),"delay":{
                "distribution":"uniform","min_minutes":1.1,"max_minutes":1.2
            }})
        })
        .collect();
    assert!(
        register_definition(
            &db,
            json!({"scenario_id":"crowded","version":1,"title":"Crowded",
        "model":"smt","work_orders":["WO"],"materials":{},"capabilities":[],"event_rules":rules})
        )
        .status
        .success()
    );
    let (controller, _child) = connect_options(&db, "0", true, true).await;
    timeout(WAIT, async {
        let run = open(&controller, "crowded").await;
        let first = advance(&controller, &run, 1).await;
        assert_eq!(first["stop"], "event_budget");
        let timed = call(
            &controller,
            "advance_run",
            json!({"run_id":run,"max_events":10,"max_minutes":1}),
        )
        .await;
        assert_eq!(timed["stop"], "time_budget");
        assert_eq!(timed["clock"], 1);
        let capped = advance(&controller, &run, 100).await;
        assert_eq!(capped["stop"], "same_tick_limit");
        assert_eq!(capped["event_cursor"], 18);
        let page_args = json!({"run_id":run,"after":2,"limit":2});
        let page = call(&controller, "read_events", page_args.clone()).await;
        assert_eq!(page, call(&controller, "read_events", page_args).await);
        assert_eq!(page["events"][0]["kind"], "event_0");
        assert_eq!(page["events"][1]["kind"], "event_1");
        assert_eq!(page["event_cursor"], 4);
        let rest = call(
            &controller,
            "read_events",
            json!({"run_id":run,"after":4,"limit":100}),
        )
        .await;
        assert_eq!(rest["events"][0]["cursor"], 5);
        assert_eq!(rest["has_more"], false);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p2_04_intervention_changes_future() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (controller, _child) = connect_options(&db, "0", true, true).await;
    timeout(WAIT, async {
        let reference = open(&controller, "cnc").await;
        let intervention = open(&controller, "cnc").await;
        let baseline = advance(&controller, &reference, 1).await;
        let prior = delivered(&controller, &intervention).await;
        let control = call(
            &controller,
            "intervene_run",
            json!({"run_id":intervention,"action":"maintenance"}),
        )
        .await;
        assert_eq!(control["clock"], prior["clock"]);
        assert_eq!(delivered(&controller, &intervention).await, prior);
        advance(&controller, &intervention, 4).await;
        let changed = delivered(&controller, &intervention).await;
        assert_eq!(changed["events"][0]["kind"], "cnc_repair_started");
        assert_eq!(changed["events"][0]["minute"], prior["clock"]);
        assert_eq!(changed["events"][1]["kind"], "cnc_repair_completed");
        assert!(
            changed["events"][1]["minute"].as_u64().unwrap() > prior["clock"].as_u64().unwrap()
        );
        assert!(changed["events"][2]["payload"]["vibration_mm_s"].is_number());
        assert!(changed["events"][3]["payload"]["cpk"].is_number());
        let replay = call(&controller, "inspect_run", json!({"run_id":intervention})).await;
        assert_eq!(replay["replay_verified"], true);
        assert_eq!(changed["events"][2]["kind"], "cnc_vibration");
        assert_ne!(changed["events"][2]["minute"], baseline["clock"]);
        assert_eq!(
            delivered(&controller, &reference).await["events"][0]["kind"],
            "cnc_vibration"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p2_05_model_registry_validation() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let mut spec: Value = serde_json::from_str(include_str!("../fixtures/cnc.json")).unwrap();
    spec["scenario_id"] = "model_test".into();
    spec["model_version"] = 7.into();
    let bad_version = register_definition(&db, spec.clone());
    assert!(!bad_version.status.success());
    assert!(String::from_utf8_lossy(&bad_version.stderr).contains("model_version"));
    spec["model_version"] = 1.into();
    spec["model_parameters"] = json!({"alarm_mean_minutes":0});
    let bad_parameter = register_definition(&db, spec);
    assert!(!bad_parameter.status.success());
    assert!(String::from_utf8_lossy(&bad_parameter.stderr).contains("alarm_mean_minutes"));
    let legacy = json!({"scenario_id":"legacy","version":1,"title":"Legacy","model":"unregistered",
        "work_orders":["WO"],"materials":{},"capabilities":[]});
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "INSERT INTO scenario_definitions VALUES ('legacy',1,?1)",
            [legacy.to_string()],
        )
        .unwrap();
    let (controller, _child) = connect_options(&db, "0", true, true).await;
    timeout(WAIT, async {
        let rejected = call(
            &controller,
            "open_scenario",
            json!({"scenario_id":"legacy","version":1}),
        )
        .await;
        assert_eq!(rejected["code"], "SCENARIO_CONFIGURATION_INVALID");
        for (id, kind) in [("smt", "fixture_ready"), ("cnc", "cnc_vibration")] {
            let run = open(&controller, id).await;
            advance(&controller, &run, 1).await;
            assert_eq!(
                delivered(&controller, &run).await["events"][0]["kind"],
                kind
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p2_06_control_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (controller, _a) = connect_options(&db, "0", true, true).await;
    let (agent, _b) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        let run = open(&agent, "cnc").await;
        let args = json!({"run_id":run});
        let tools = agent.peer().list_tools(None).await.unwrap().tools;
        assert!(!tools.iter().any(|tool| matches!(
            tool.name.as_ref(),
            "advance_run" | "intervene_run" | "inspect_run"
        )));
        for hidden in ["inspect_run", "advance_run", "intervene_run"] {
            assert_eq!(
                call(&agent, hidden, args.clone()).await["code"],
                "UNKNOWN_TOOL"
            );
        }
        let evaluation = call(&controller, "inspect_run", args.clone()).await;
        assert_eq!(evaluation["diagnosis"]["root_cause"], "spindle_wear");
        assert!(evaluation["replay"]["timeline"]["pending"].is_array());
        let public = delivered(&agent, &run).await;
        assert_eq!(public["events"], json!([]));
        for secret in ["diagnosis", "root_cause", "pending", "spindle_wear"] {
            assert!(!public.to_string().contains(secret));
            assert!(
                !call(&agent, "get_run", args.clone())
                    .await
                    .to_string()
                    .contains(secret)
            );
        }
    })
    .await
    .unwrap();
}

async fn cnc(client: &RunningService<RoleClient, ()>) -> Value {
    let state = call(
        client,
        "open_scenario",
        json!({"scenario_id":"cnc","version":2}),
    )
    .await;
    assert_eq!(state["ok"], true);
    state["run_id"].clone()
}

async fn mes(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    tool: &str,
    order: &str,
    key: &str,
    extra: Value,
) -> Value {
    let mut args = extra.as_object().unwrap().clone();
    args.insert("work_order".into(), order.into());
    args.insert("idempotency_key".into(), key.into());
    business(client, run, tool, Value::Object(args)).await
}

async fn mes_status(client: &RunningService<RoleClient, ()>, run: &Value) -> Value {
    business(client, run, "mes_status", json!({"work_order":"WO-1"})).await
}

async fn ready_for_report(client: &RunningService<RoleClient, ()>, run: &Value, order: &str) {
    for (name, key, args) in [
        ("release_order", "release", json!({})),
        (
            "dispatch_operation",
            "dispatch",
            json!({"operation":"machining"}),
        ),
        ("issue_material", "issue", json!({"batch":"LOT-1"})),
        ("start_operation", "start", json!({"operation":"machining"})),
    ] {
        let response = mes(client, run, name, order, &format!("{order}-{key}"), args).await;
        assert_eq!(response["ok"], true, "{name}: {response}");
    }
}

async fn machining(client: &RunningService<RoleClient, ()>, run: &Value) -> Value {
    ready_for_report(client, run, "WO-1").await;
    let response = mes(
        client,
        run,
        "report_operation",
        "WO-1",
        "machining-report",
        json!({"operation":"machining"}),
    )
    .await;
    assert_eq!(response["ok"], true, "{response}");
    response
}

async fn inspect_cnc(client: &RunningService<RoleClient, ()>, run: &Value, result: &str) {
    machining(client, run).await;
    for (name, key, parameters) in [
        (
            "dispatch_operation",
            "dispatch-assembly",
            json!({"operation":"assembly"}),
        ),
        (
            "start_operation",
            "start-assembly",
            json!({"operation":"assembly"}),
        ),
        (
            "report_operation",
            "report-assembly",
            json!({"operation":"assembly"}),
        ),
        (
            "dispatch_operation",
            "dispatch-inspection",
            json!({"operation":"inspection"}),
        ),
        ("inspect_units", "inspect", json!({"result":result})),
    ] {
        let response = mes(client, run, name, "WO-1", key, parameters).await;
        assert_eq!(response["ok"], true, "{name}: {response}");
    }
}

#[tokio::test]
async fn p3_01_shortage_receipt_and_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT,async {
        let run=open(&client,"cnc-shortage").await;
        let release=|key| mes(&client,&run,"release_order","WO-1",key,json!({}));
        let refusal=release("release").await;
        assert_eq!(refusal,json!({"ok":false,"code":"MATERIAL_SHORTAGE","batch":"LOT-1","missing":10,"location":"RAW-01"}));
        advance(&client,&run,1).await;
        assert_eq!(mes_status(&client,&run).await["on_hand"],10);
        assert_eq!(mes_status(&client,&run).await["cursor"],1);
        assert_eq!(mes_status(&client,&run).await["available_actions"],json!(["release_order"]));
        assert_eq!(release("release").await["state"]["route_version"],"route-1");
        assert_eq!(business(&client,&run,"revise_route",json!({"route_version":"route-2","idempotency_key":"revised"})).await["ok"],true);
        let status=mes_status(&client,&run).await;
        assert_eq!(status["route_master"],"route-2");
        assert_eq!(status["state"]["route_version"],"route-1");
    }).await.unwrap();
}

#[tokio::test]
async fn p3_02_sequence_and_normal_production() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let run = cnc(&client).await;
        assert_eq!(
            mes(
                &client,
                &run,
                "start_operation",
                "WO-1",
                "skip",
                json!({"operation":"assembly"})
            )
            .await["code"],
            "OPERATION_OUT_OF_SEQUENCE"
        );
        assert_eq!(
            mes(
                &client,
                &run,
                "release_order",
                "WO-1",
                "stale",
                json!({"expected_cursor":99})
            )
            .await["code"],
            "VERSION_CONFLICT"
        );
        let equipment = |state, key| {
            business(
                &client,
                &run,
                "set_equipment",
                json!({"equipment_state":state,"idempotency_key":key}),
            )
        };
        assert_eq!(equipment("down", "down").await["equipment_down"], true);
        assert_eq!(
            mes(
                &client,
                &run,
                "release_order",
                "WO-2",
                "prepare-other",
                json!({})
            )
            .await["ok"],
            true
        );
        assert_eq!(
            mes(
                &client,
                &run,
                "dispatch_operation",
                "WO-2",
                "dispatch-other",
                json!({"operation":"machining"})
            )
            .await["ok"],
            true
        );
        assert_eq!(
            mes(
                &client,
                &run,
                "start_operation",
                "WO-2",
                "start-other",
                json!({"operation":"machining"})
            )
            .await["code"],
            "EQUIPMENT_UNAVAILABLE"
        );
        assert_eq!(
            equipment("available", "available").await["equipment_down"],
            false
        );
        inspect_cnc(&client, &run, "pass").await;
        assert_eq!(
            mes(&client, &run, "close_order", "WO-1", "finish", json!({})).await["state"]["phase"],
            "closed"
        );
        let status = mes_status(&client, &run).await;
        assert_eq!(status["on_hand"], 0);
        assert_eq!(status["state"]["units"].as_array().unwrap().len(), 10);
        assert_eq!(status["state"]["inspection"], "pass");
        assert_eq!(
            status["ledger"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["kind"] == "consumption")
                .unwrap()["delta"],
            -10
        );
        assert_eq!(
            business(
                &client,
                &run,
                "get_work_order",
                json!({"work_order":"WO-1"})
            )
            .await["status"],
            "closed"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p3_03_idempotent_retry_and_parallel_stock() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    let (other, _other_child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        let run = cnc(&client).await;
        for order in ["WO-1", "WO-2"] {
            ready_for_report(&client, &run, order).await;
        }
        let args = json!({"operation":"machining"});
        let (a, b) = tokio::join!(
            mes(
                &client,
                &run,
                "report_operation",
                "WO-1",
                "report-a",
                args.clone()
            ),
            mes(
                &other,
                &run,
                "report_operation",
                "WO-2",
                "report-b",
                args.clone()
            ),
        );
        let (winner, key, first, second) = if a["ok"] == true {
            ("WO-1", "report-a", a, b)
        } else {
            ("WO-2", "report-b", b, a)
        };
        assert_eq!(first["ok"], true);
        assert_eq!(second["code"], "MATERIAL_SHORTAGE");
        assert_eq!(
            mes(&other, &run, "report_operation", winner, key, args).await,
            first
        );
        assert_eq!(
            mes(
                &other,
                &run,
                "report_operation",
                winner,
                key,
                json!({"operation":"assembly"})
            )
            .await["code"],
            "IDEMPOTENCY_CONFLICT"
        );
        let status = mes_status(&client, &run).await;
        assert_eq!(status["on_hand"], 0);
        assert_eq!(status["ledger"].as_array().unwrap().len(), 1);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p3_04_rollback_and_receipt_deduplication() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (client, _child) = connect_options(&db, "0", true, true).await;
    timeout(WAIT,async {
        let run=open(&client,"cnc-shortage").await;
        advance(&client,&run,3).await;
        advance(&client,&run,3).await;
        assert_eq!(mes_status(&client,&run).await["on_hand"],10);
        assert_eq!(mes_status(&client,&run).await["ledger"].as_array().unwrap().len(),1);
        ready_for_report(&client,&run,"WO-1").await;
        let sql=rusqlite::Connection::open(&db).unwrap();
        sql.execute_batch("CREATE TRIGGER fail_report BEFORE INSERT ON scenario_requests
            WHEN NEW.key='report-fault' BEGIN SELECT RAISE(ABORT,'test injection'); END;").unwrap();
        let arguments=json!({"run_id":run,"name":"report_operation","arguments":{"work_order":"WO-1","idempotency_key":"report-fault","operation":"machining"}});
        let result=client.peer().call_tool(CallToolRequestParams::new("call_tool").with_arguments(arguments.as_object().unwrap().clone())).await;
        assert!(result.is_err());
        let status=mes_status(&client,&run).await;
        assert_eq!(status["on_hand"],10);
        assert_eq!(status["reports"],json!([]));
        assert_eq!(business(&client,&run,"trace",json!({"subject":"LOT-1"})).await["links"],json!([]));
        sql.execute_batch("DROP TRIGGER fail_report").unwrap();
        let posted=mes(&client,&run,"report_operation","WO-1","report-fault",json!({"operation":"machining"})).await;
        assert_eq!(posted["ok"],true);
        assert_eq!(mes_status(&client,&run).await["on_hand"],0);
    }).await.unwrap();
}

#[tokio::test]
async fn p3_05_quality_disposition_and_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT,async {
        for (run,cause,event,disposition) in [
            (cnc(&client).await,"spindle_wear","cnc_vibration","pass"),
            (open(&client,"cnc-lot").await,"incoming_material","incoming_lot_drift","scrap")
        ] {
            inspect_cnc(&client,&run,"fail").await;
            advance(&client,&run,1).await;
            let evidence=delivered(&client,&run).await;
            assert_eq!(evidence["events"][0]["kind"],event);
            assert_eq!(call(&client,"inspect_run",json!({"run_id":run})).await["diagnosis"]["root_cause"],cause);
            if cause == "spindle_wear" {
                assert_eq!(call(&client,"intervene_run",json!({"run_id":run,"action":"maintenance"})).await["ok"],true);
                advance(&client,&run,5).await;
            }
            assert_eq!(business(&client,&run,"hold_material",json!({"batch":"LOT-1","reason":"investigation","idempotency_key":"hold"})).await["held"],true);
            assert_eq!(mes(&client,&run,"close_order","WO-1","close",json!({})).await["code"],"QUALITY_HOLD");
            assert_eq!(mes(&client,&run,"disposition","WO-1","resolve",json!({"result":disposition,"reason":"reviewed evidence"})).await["state"]["inspection"],disposition);
            assert_eq!(mes(&client,&run,"close_order","WO-1","close",json!({})).await["ok"],true);
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p3_06_genealogy_and_report_reversal() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let run = cnc(&client).await;
        let report = machining(&client, &run).await;
        let from_batch = business(&client, &run, "trace", json!({"subject":"LOT-1"})).await;
        assert_eq!(
            from_batch["links"][0]["serial_numbers"],
            report["serial_numbers"]
        );
        let from_unit = business(&client, &run, "trace", json!({"subject":"WO-1-01"})).await;
        assert_eq!(from_unit["links"][0]["batch"], "LOT-1");
        let reversed = mes(
            &client,
            &run,
            "reverse_report",
            "WO-1",
            "reverse",
            json!({"report_id":report["report"]["id"],"reason":"duplicate recording"}),
        )
        .await;
        assert_eq!(reversed["ok"], true);
        let status = mes_status(&client, &run).await;
        assert_eq!(status["on_hand"], 10);
        assert_eq!(status["reports"][0]["reversed"], true);
        assert_eq!(status["ledger"][1]["report_id"], report["report"]["id"]);
        assert_eq!(
            business(&client, &run, "trace", json!({"subject":"WO-1-01"})).await["links"],
            json!([])
        );
    })
    .await
    .unwrap();
}

async fn smt(client: &RunningService<RoleClient, ()>) -> Value {
    let opened = call(
        client,
        "open_scenario",
        json!({"scenario_id":"smt","version":2}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    opened["run_id"].clone()
}

async fn smt_action(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    name: &str,
    key: &str,
    args: Value,
) -> Value {
    let mut args = args.as_object().unwrap().clone();
    args.insert("idempotency_key".into(), key.into());
    business(client, run, name, Value::Object(args)).await
}

async fn smt_panel(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    panel: &str,
    reel: &str,
) -> Value {
    let mut result = Value::Null;
    for (name, suffix, args) in [
        ("smt_load", "load", json!({"slot":"F1","reel":reel})),
        ("smt_place", "place", json!({"panel":panel,"slot":"F1"})),
        ("smt_aoi", "aoi", json!({"panel":panel,"result":"pass"})),
        ("smt_split", "split", json!({"panel":panel})),
    ] {
        result = smt_action(client, run, name, &format!("{panel}-{suffix}"), args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
    }
    result
}

async fn smt_population(client: &RunningService<RoleClient, ()>, run: &Value) {
    for order in ["WO-A", "WO-B"] {
        assert_eq!(
            smt_action(
                client,
                run,
                "smt_release",
                order,
                json!({"work_order":order})
            )
            .await["ok"],
            true
        );
    }
    for (panel, reel) in [("P-A", "REEL-R"), ("P-B", "REEL-R"), ("P-C", "REEL-C")] {
        smt_panel(client, run, panel, reel).await;
    }
}

async fn smt_recall(client: &RunningService<RoleClient, ()>, run: &Value) -> Value {
    advance(client, run, 10).await;
    let observed = delivered(client, run).await;
    observed["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "supplier_recall")
        .unwrap()
        .clone()
}

#[tokio::test]
async fn p4_01_smt_normal_route_and_genealogy() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT,async {
        let run=smt(&client).await;
        assert_eq!(smt_action(&client,&run,"smt_place","early",json!({"panel":"P-A","slot":"F1"})).await["code"],"INVALID_STATE");
        assert_eq!(smt_action(&client,&run,"smt_release","release",json!({"work_order":"WO-A"})).await["ok"],true);
        assert_eq!(smt_action(&client,&run,"smt_load","load",json!({"slot":"F2","reel":"REEL-R"})).await["ok"],true);
        assert_eq!(smt_action(&client,&run,"smt_place","place",json!({"panel":"P-A","slot":"F2"})).await["ok"],true);
        assert_eq!(smt_action(&client,&run,"smt_split","split",json!({"panel":"P-A"})).await["code"],"AOI_REQUIRED");
        assert_eq!(smt_action(&client,&run,"smt_aoi","aoi",json!({"panel":"P-A","result":"pass"})).await["ok"],true);
        assert_eq!(smt_action(&client,&run,"smt_split","split",json!({"panel":"P-A"})).await["serial_numbers"],json!(["A-01","A-02"]));
        for serial in ["A-01","A-02"] {
            assert_eq!(smt_action(&client,&run,"smt_finish",serial,json!({"serial":serial})).await["finished"],true);
        }
        let board=business(&client,&run,"smt_trace",json!({"subject":"A-01"})).await;
        assert_eq!(board["links"][0]["panel"],"P-A");
        assert_eq!(board["links"][0]["reel"],"REEL-R");
        assert_eq!(board["links"][0]["machine"],"SMT-1");
        assert_eq!(board["links"][0]["slot"],"F2");
        assert_eq!(board["links"][0]["load_id"],1);
        assert_eq!(business(&client,&run,"smt_trace",json!({"subject":"P-A"})).await["links"].as_array().unwrap().len(),2);
        assert_eq!(business(&client,&run,"get_work_order",json!({"work_order":"WO-A"})).await["status"],"complete");
    }).await.unwrap();
}

#[tokio::test]
async fn p4_02_smt_recall_across_work_orders() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT, async {
        let run = smt(&client).await;
        smt_population(&client, &run).await;
        assert_eq!(
            smt_action(
                &client,
                &run,
                "smt_isolate",
                "pending",
                json!({"event_cursor":1})
            )
            .await["code"],
            "RECALL_NOT_DELIVERED"
        );
        let status = business(&client, &run, "smt_status", json!({"work_order":"WO-B"})).await;
        assert_eq!(status["load_history"][2]["reel"], "REEL-C");
        assert_eq!(status["remaining"]["REEL-R"], 8);
        let event = smt_recall(&client, &run).await;
        assert!(event["minute"].as_u64().unwrap() > 0);
        let args = json!({"event_cursor":event["cursor"]});
        let isolated = smt_action(&client, &run, "smt_isolate", "recall", args.clone()).await;
        assert_eq!(
            isolated["affected"],
            json!(["A-01", "A-02", "B-01", "B-02"])
        );
        assert_eq!(isolated["affected_panels"], json!(["P-A", "P-B"]));
        assert_eq!(
            smt_action(&client, &run, "smt_isolate", "recall", args).await,
            isolated
        );
        let by_reel = business(&client, &run, "smt_trace", json!({"subject":"REEL-R"})).await;
        assert_eq!(by_reel["links"][0]["work_order"], "WO-A");
        assert_eq!(by_reel["links"][3]["work_order"], "WO-B");
        for (serial, expected) in [
            ("A-01", "QUALITY_HOLD"),
            ("B-02", "QUALITY_HOLD"),
            ("C-01", "OK"),
        ] {
            let result = smt_action(
                &client,
                &run,
                "smt_finish",
                serial,
                json!({"serial":serial}),
            )
            .await;
            if expected == "OK" {
                assert_eq!(result["finished"], true);
            } else {
                assert_eq!(result["code"], expected);
            }
        }
        assert_eq!(
            smt_action(
                &client,
                &run,
                "smt_load",
                "reload",
                json!({"slot":"F2","reel":"REEL-R"})
            )
            .await["code"],
            "REEL_RECALLED"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p4_03_smt_rework_retest_scrap_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    // This workflow drives two runs with sequential RPCs. Each request still has a five-second deadline.
    timeout(Duration::from_secs(30), async {
        let run = smt(&client).await;
        smt_population(&client, &run).await;
        let event = smt_recall(&client, &run).await;
        let comparison = smt(&client).await;
        for (tool, args) in [
            ("smt_release", json!({"work_order":"WO-B"})),
            ("smt_load", json!({"slot":"F1","reel":"REEL-C"})),
            ("smt_place", json!({"panel":"P-B","slot":"F1"})),
        ] {
            assert_eq!(
                smt_action(&client, &comparison, tool, tool, args).await["ok"],
                true
            );
        }
        assert_eq!(smt_recall(&client, &comparison).await, event);
        assert_eq!(
            delivered(&client, &run).await,
            delivered(&client, &comparison).await
        );
        assert_eq!(
            smt_action(
                &client,
                &run,
                "smt_isolate",
                "isolate",
                json!({"event_cursor":event["cursor"]})
            )
            .await["ok"],
            true
        );
        assert_eq!(
            smt_action(
                &client,
                &comparison,
                "smt_aoi",
                "drift",
                json!({"panel":"P-B","result":"pass"})
            )
            .await["code"],
            "AOI_DRIFT_DETECTED"
        );
        assert_eq!(
            smt_action(
                &client,
                &comparison,
                "smt_aoi",
                "drift",
                json!({"panel":"P-B","result":"fail"})
            )
            .await["ok"],
            true
        );
        let rework = |key| {
            smt_action(
                &client,
                &run,
                "smt_rework",
                key,
                json!({"serial":"A-01","replacement_reel":"REEL-C","reason":"supplier recall"}),
            )
        };
        assert_eq!(rework("rework").await["quality"], "awaiting_retest");
        assert_eq!(
            smt_action(
                &client,
                &run,
                "smt_finish",
                "early",
                json!({"serial":"A-01"})
            )
            .await["code"],
            "RETEST_REQUIRED"
        );
        assert_eq!(
            smt_action(
                &client,
                &run,
                "smt_retest",
                "fail",
                json!({"serial":"A-01","result":"fail"})
            )
            .await["quality"],
            "held"
        );
        assert_eq!(rework("second-rework").await["quality"], "awaiting_retest");
        assert_eq!(
            smt_action(
                &client,
                &run,
                "smt_retest",
                "pass",
                json!({"serial":"A-01","result":"pass"})
            )
            .await["quality"],
            "clear"
        );
        assert_eq!(
            smt_action(
                &client,
                &run,
                "smt_finish",
                "finish",
                json!({"serial":"A-01"})
            )
            .await["finished"],
            true
        );
        assert_eq!(
            smt_action(
                &client,
                &run,
                "smt_scrap",
                "scrap",
                json!({"serial":"A-02","reason":"damaged board"})
            )
            .await["quality"],
            "scrapped"
        );
        assert_eq!(
            smt_action(
                &client,
                &run,
                "smt_finish",
                "reject-scrap",
                json!({"serial":"A-02"})
            )
            .await["code"],
            "BOARD_SCRAPPED"
        );
        let trace = business(&client, &run, "smt_trace", json!({"subject":"A-01"})).await;
        assert_eq!(trace["links"][0]["reel"], "REEL-R");
        assert_eq!(
            trace["links"][0]["replacements"],
            json!(["REEL-C", "REEL-C"])
        );
        assert!(
            trace["links"][0]["history"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["action"] == "retest" && item["result"] == "pass")
        );
    })
    .await
    .expect("SMT rework and replay workflow exceeded its 30-second budget");
}

async fn open_assembly(client: &RunningService<RoleClient, ()>, normal: bool) -> Value {
    let (id, version) = if normal {
        ("assembly", 2)
    } else {
        ("assembly-shortage", 1)
    };
    let value = call(
        client,
        "open_scenario",
        json!({"scenario_id":id,"version":version}),
    )
    .await;
    assert_eq!(value["ok"], true, "{value}");
    value["run_id"].clone()
}

async fn assembly_action(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    action: &str,
    order: &str,
    key: &str,
    args: Value,
) -> Value {
    let mut payload = args.as_object().unwrap().clone();
    payload.insert("work_order".into(), order.into());
    payload.insert("idempotency_key".into(), key.into());
    business(client, run, action, Value::Object(payload)).await
}

async fn build_assembly(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    cell: &str,
) {
    for (tool, args) in [
        ("assembly_dispatch", json!({"cell":cell})),
        ("assembly_build", json!({})),
    ] {
        let result =
            assembly_action(client, run, tool, order, &format!("{order}-{tool}"), args).await;
        assert_eq!(result["ok"], true, "{tool}: {result}");
    }
}

async fn assembly_kit(client: &RunningService<RoleClient, ()>, run: &Value, order: &str) -> Value {
    business(client, run, "assembly_kit", json!({"work_order":order})).await
}

#[tokio::test]
async fn p5_01_assembly_kit_build_test_and_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT, async {
        let run = open_assembly(&client, true).await;
        let kit = assembly_kit(&client, &run, "WO-E").await;
        assert_eq!(kit["ready"], true);
        assert_eq!(kit["bom"], json!({"DRIVE-STD":1,"FRAME":1}));
        assert_eq!(kit["due_in_minutes"], 35);
        assert_eq!(
            assembly_action(
                &client,
                &run,
                "assembly_dispatch",
                "WO-E",
                "wrong-cell",
                json!({"cell":"CELL-B"})
            )
            .await["code"],
            "CELL_NOT_CAPABLE"
        );
        build_assembly(&client, &run, "WO-E", "CELL-A").await;
        assert_eq!(
            assembly_kit(&client, &run, "WO-E").await["stock"]["FRAME"],
            1
        );
        let started = assembly_action(
            &client,
            &run,
            "assembly_start_test",
            "WO-E",
            "start",
            json!({}),
        )
        .await;
        assert_eq!(started["occupied_by"], "WO-E");
        assert_eq!(
            assembly_action(
                &client,
                &run,
                "assembly_finish_test",
                "WO-E",
                "finish",
                json!({})
            )
            .await["code"],
            "TEST_NOT_READY"
        );
        advance(&client, &run, 10).await;
        let passed = assembly_action(
            &client,
            &run,
            "assembly_finish_test",
            "WO-E",
            "finish",
            json!({}),
        )
        .await;
        assert_eq!(passed["state"]["tests"][0]["result"], "pass");
        assert_eq!(passed["occupied_by"], Value::Null);
        let delivery = assembly_action(
            &client,
            &run,
            "assembly_deliver",
            "WO-E",
            "deliver",
            json!({}),
        )
        .await;
        assert_eq!(delivery["state"]["delivery"]["serial"], "UNIT-E-01");
        let trace = business(
            &client,
            &run,
            "assembly_trace",
            json!({"subject":"UNIT-E-01"}),
        )
        .await;
        assert_eq!(trace["links"][0]["installed"], kit["bom"]);
        assert_eq!(trace["links"][0]["work_cell"], "CELL-A");
        assert_eq!(trace["links"][0]["delivery"]["status"], "delivered");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p5_02_shortage_qualified_substitution_and_priority() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT, async {
        let run = open_assembly(&client, false).await;
        let initial = assembly_kit(&client, &run, "WO-E").await;
        assert_eq!(initial["ready"], false);
        assert_eq!(initial["missing"], json!({"DRIVE-STD":1}));
        assert_eq!(
            assembly_action(
                &client,
                &run,
                "assembly_substitute",
                "WO-E",
                "unqualified",
                json!({"part":"DRIVE-BAD"})
            )
            .await["code"],
            "SUBSTITUTE_NOT_QUALIFIED"
        );
        assert_eq!(initial, assembly_kit(&client, &run, "WO-E").await);
        assert_eq!(
            assembly_action(
                &client,
                &run,
                "assembly_dispatch",
                "WO-E",
                "missing-stock",
                json!({"cell":"CELL-A"})
            )
            .await["code"],
            "MATERIAL_SHORTAGE"
        );
        assert_eq!(
            assembly_action(
                &client,
                &run,
                "assembly_substitute",
                "WO-E",
                "qualified",
                json!({"part":"DRIVE-ALT"})
            )
            .await["qualification"],
            "QA-DRIVE-017"
        );
        build_assembly(&client, &run, "WO-E", "CELL-A").await;
        advance(&client, &run, 10).await;
        advance(&client, &run, 10).await;
        assert_eq!(
            assembly_kit(&client, &run, "WO-L").await["stock"]["DRIVE-STD"],
            1
        );
        build_assembly(&client, &run, "WO-L", "CELL-B").await;
        let trace = business(
            &client,
            &run,
            "assembly_trace",
            json!({"subject":"DRIVE-ALT"}),
        )
        .await;
        assert_eq!(trace["links"][0]["installed"]["DRIVE-ALT"], 1);
        assert_eq!(
            trace["links"][0]["substitution_qualification"],
            "QA-DRIVE-017"
        );
        assert_eq!(trace["queue"], json!(["WO-E", "WO-L"]));
        let priority = assembly_action(
            &client,
            &run,
            "assembly_priority",
            "WO-L",
            "urgent",
            json!({"priority":5}),
        )
        .await;
        assert_eq!(priority["queue"], json!(["WO-L", "WO-E"]));
        assert_eq!(
            assembly_action(
                &client,
                &run,
                "assembly_start_test",
                "WO-E",
                "queue",
                json!({})
            )
            .await["code"],
            "TEST_PRIORITY_BLOCKED"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p5_03_shared_bench_failure_repair_and_retest() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (client, _a) = connect_options(&db, "0", true, true).await;
    let (other, _b) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        let run = open_assembly(&client, false).await;
        assert_eq!(
            assembly_action(
                &client,
                &run,
                "assembly_substitute",
                "WO-E",
                "sub",
                json!({"part":"DRIVE-ALT"})
            )
            .await["ok"],
            true
        );
        build_assembly(&client, &run, "WO-E", "CELL-A").await;
        advance(&client, &run, 10).await;
        build_assembly(&client, &run, "WO-L", "CELL-B").await;
        let first = assembly_action(
            &client,
            &run,
            "assembly_start_test",
            "WO-E",
            "start-e",
            json!({}),
        )
        .await;
        assert_eq!(first["occupied_by"], "WO-E");
        assert_eq!(
            assembly_action(
                &other,
                &run,
                "assembly_start_test",
                "WO-E",
                "start-e",
                json!({})
            )
            .await,
            first
        );
        assert_eq!(
            assembly_action(
                &other,
                &run,
                "assembly_start_test",
                "WO-L",
                "start-l",
                json!({})
            )
            .await["code"],
            "TEST_BENCH_BUSY"
        );
        advance(&client, &run, 10).await;
        let failed = assembly_action(
            &other,
            &run,
            "assembly_finish_test",
            "WO-E",
            "finish-e",
            json!({}),
        )
        .await;
        assert_eq!(failed["state"]["phase"], "failed");
        assert_eq!(
            assembly_action(
                &client,
                &run,
                "assembly_deliver",
                "WO-E",
                "deliver",
                json!({})
            )
            .await["code"],
            "TEST_PASS_REQUIRED"
        );
        assert_eq!(
            assembly_action(
                &client,
                &run,
                "assembly_repair",
                "WO-E",
                "repair",
                json!({"reason":"re-seat drive connector"})
            )
            .await["state"]["phase"],
            "queued"
        );
        assert_eq!(
            assembly_action(
                &other,
                &run,
                "assembly_start_test",
                "WO-E",
                "retry",
                json!({})
            )
            .await["ok"],
            true
        );
        advance(&client, &run, 10).await;
        let passed = assembly_action(
            &other,
            &run,
            "assembly_finish_test",
            "WO-E",
            "retest",
            json!({}),
        )
        .await;
        let tests = &passed["state"]["tests"];
        assert_eq!(tests[1]["result"], "pass");
        assert!(
            tests[1]["start_minute"].as_u64().unwrap() >= tests[0]["end_minute"].as_u64().unwrap()
        );
        assert_eq!(
            assembly_action(
                &other,
                &run,
                "assembly_deliver",
                "WO-E",
                "deliver",
                json!({})
            )
            .await["state"]["phase"],
            "delivered"
        );
        assert_eq!(
            assembly_action(
                &other,
                &run,
                "assembly_start_test",
                "WO-L",
                "start-l",
                json!({})
            )
            .await["occupied_by"],
            "WO-L"
        );
        let replay = call(&client, "inspect_run", json!({"run_id":run})).await;
        assert_eq!(replay["replay_verified"], true);
        assert_eq!(
            replay["replay"]["timeline"]["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["kind"] == "assembly_test_complete")
                .count(),
            2
        );
    })
    .await
    .unwrap();
}

fn write_acceptance_evidence(name: &str, evidence: Value) {
    if let Some(directory) = std::env::var_os("MOM_ACCEPTANCE_RESULTS") {
        let path = std::path::PathBuf::from(directory).join(name);
        std::fs::write(path, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }
}

#[tokio::test]
async fn p6_01_cross_industry_catalog_and_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let cnc = cnc(&client).await;
        let smt = smt(&client).await;
        let assembly = open_assembly(&client, true).await;
        for (run, own, foreign) in [
            (&cnc, "mes_status", "smt_status"),
            (&smt, "smt_status", "assembly_kit"),
            (&assembly, "assembly_kit", "mes_status"),
        ] {
            let found = call(&client, "search_tools", json!({"run_id":run})).await;
            let tools = found["tools"].as_array().unwrap();
            assert!(tools.iter().any(|tool| tool["name"] == own));
            assert!(!tools.iter().any(|tool| tool["name"] == foreign));
            assert_eq!(
                business(&client, run, foreign, json!({})).await["code"],
                "TOOL_UNAVAILABLE"
            );
        }
        assert_eq!(
            business(
                &client,
                &cnc,
                "hold_material",
                json!({"batch":"LOT-1","reason":"test","idempotency_key":"cross"})
            )
            .await["held"],
            true
        );
        assert_eq!(
            smt_action(
                &client,
                &smt,
                "smt_release",
                "cross",
                json!({"work_order":"WO-A"})
            )
            .await["ok"],
            true
        );
        assert_eq!(
            assembly_action(
                &client,
                &assembly,
                "assembly_priority",
                "WO-E",
                "cross",
                json!({"priority":4})
            )
            .await["ok"],
            true
        );
        for run in [&cnc, &smt, &assembly] {
            let view = call(&client, "get_run", json!({"run_id":run})).await;
            assert_eq!(view["cursor"], 1);
            assert_eq!(view["clock"], 0);
            assert_eq!(
                call(&client, "close_run", json!({"run_id":run})).await["closed"],
                true
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p6_02_multi_seed_business_invariants() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT,async {
        let mut report=Vec::new();
        for (scenario,version) in [("cnc",2),("smt",2),("assembly-shortage",1)] {
            let mut traces=Vec::new();
            for seed in [42,42,17] {
                let opened=call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version,"seed":seed})).await;
                assert_eq!(opened["ok"],true);
                let run=&opened["run_id"];
                let evidence=match scenario {
                    "cnc" => {
                        inspect_cnc(&client,run,"fail").await;
                        advance(&client,run,10).await;
                        assert_eq!(mes(&client,run,"close_order","WO-1","blocked",json!({})).await["code"],"QUALITY_HOLD");
                        assert_eq!(mes(&client,run,"disposition","WO-1","retest",json!({"result":"pass","reason":"reviewed"})).await["ok"],true);
                        assert_eq!(mes(&client,run,"close_order","WO-1","close",json!({})).await["ok"],true);
                        let status=mes_status(&client,run).await;
                        assert_eq!(status["on_hand"],0);
                        status["state"].clone()
                    }
                    "smt" => {
                        smt_population(&client,run).await;
                        let event=smt_recall(&client,run).await;
                        let isolation=smt_action(&client,run,"smt_isolate","isolate",json!({"event_cursor":event["cursor"]})).await;
                        assert_eq!(isolation["affected"],json!(["A-01","A-02","B-01","B-02"]));
                        assert_eq!(smt_action(&client,run,"smt_scrap","scrap",json!({"serial":"A-01","reason":"hold"})).await["ok"],true);
                        assert_eq!(smt_action(&client,run,"smt_finish","clean",json!({"serial":"C-01"})).await["finished"],true);
                        isolation["affected"].clone()
                    }
                    _ => {
                        assert_eq!(assembly_action(&client,run,"assembly_substitute","WO-E","sub",json!({"part":"DRIVE-ALT"})).await["ok"],true);
                        build_assembly(&client,run,"WO-E","CELL-A").await;
                        for (prefix,expected) in [("first","fail"),("retry","pass")] {
                            assert_eq!(assembly_action(&client,run,"assembly_start_test","WO-E",&format!("{prefix}-start"),json!({})).await["ok"],true);
                            advance(&client,run,10).await;
                            let finish=assembly_action(&client,run,"assembly_finish_test","WO-E",&format!("{prefix}-finish"),json!({})).await;
                            let attempts=finish["state"]["tests"].as_array().unwrap();
                            assert_eq!(attempts.last().unwrap()["result"],expected);
                            if expected=="fail" {
                                assert_eq!(assembly_action(&client,run,"assembly_repair","WO-E","repair",json!({"reason":"re-seat connector"})).await["ok"],true);
                            }
                        }
                        let delivered=assembly_action(&client,run,"assembly_deliver","WO-E","deliver",json!({})).await;
                        assert_eq!(delivered["state"]["phase"],"delivered");
                        delivered["state"]["installed"].clone()
                    }
                };
                let events=delivered(&client,run).await;
                let inspection=call(&client,"inspect_run",json!({"run_id":run})).await;
                assert_eq!(inspection["replay_verified"],true);
                assert!(events["events"].as_array().unwrap().iter().all(|e| e["payload"].get("root_cause").is_none()));
                assert_eq!(call(&client,"close_run",json!({"run_id":run})).await["closed"],true);
                traces.push(json!({"seed":seed,"events":events,"business":evidence}));
            }
            assert_eq!(traces[0],traces[1]);
            assert_ne!(traces[0]["events"],traces[2]["events"],"{scenario}");
            assert_eq!(traces[0]["business"],traces[2]["business"]);
            report.push(json!({"scenario":scenario,"version":version,"variants":traces}));
        }
        write_acceptance_evidence("industry-replay.json",json!(report));
    }).await.unwrap();
}

#[tokio::test]
async fn p6_03_restart_budget_and_run_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (controller, mut child) = connect_options(&db, "0", true, true).await;
    timeout(WAIT, async {
        let run = open_assembly(&controller, true).await;
        let independent = cnc(&controller).await;
        build_assembly(&controller, &run, "WO-E", "CELL-A").await;
        let test = assembly_action(
            &controller,
            &run,
            "assembly_start_test",
            "WO-E",
            "durable",
            json!({}),
        )
        .await;
        assert_eq!(test["state"]["phase"], "testing");
        assert_eq!(
            call(
                &controller,
                "advance_run",
                json!({"run_id":run,"max_events":101})
            )
            .await,
            json!({"ok":false,"code":"INVALID_ARGUMENT","field":"max_events"})
        );
        child.kill().await.unwrap();
        drop(controller);

        let (agent, _a) = connect_mode(&db, "0", true).await;
        let (restored, _b) = connect_options(&db, "0", true, true).await;
        assert_eq!(
            call(&agent, "advance_run", json!({"run_id":run})).await["code"],
            "UNKNOWN_TOOL"
        );
        assert_eq!(
            assembly_action(
                &agent,
                &run,
                "assembly_start_test",
                "WO-E",
                "durable",
                json!({})
            )
            .await,
            test
        );
        let (step, read) = tokio::join!(
            advance(&restored, &run, 1),
            call(&agent, "get_run", json!({"run_id":run}))
        );
        assert_eq!(read["ok"], true);
        assert_eq!(step["event_cursor"], 1);
        let events = delivered(&agent, &run).await;
        assert_eq!(events["events"].as_array().unwrap().len(), 1);
        assert_eq!(
            assembly_action(
                &agent,
                &run,
                "assembly_finish_test",
                "WO-E",
                "finish",
                json!({})
            )
            .await["state"]["tests"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            call(&agent, "close_run", json!({"run_id":run})).await["closed"],
            true
        );
        let still_open = call(&agent, "get_run", json!({"run_id":independent})).await;
        assert_eq!(still_open["closed"], false);
        assert_eq!(still_open["event_cursor"], 0);
        assert_eq!(
            call(&agent, "close_run", json!({"run_id":independent})).await["closed"],
            true
        );
        write_acceptance_evidence(
            "restart-recovery.json",
            json!({"before_restart":test,"after_restart":events,"independent":still_open}),
        );
    })
    .await
    .unwrap();
}

async fn shop_action(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    name: &str,
    key: &str,
    arguments: Value,
) -> Value {
    let mut arguments = arguments.as_object().unwrap().clone();
    arguments.insert("idempotency_key".into(), key.into());
    business(client, run, name, Value::Object(arguments)).await
}

async fn finish_sheet(client: &RunningService<RoleClient, ()>, run: &Value) {
    for (name, args) in [
        ("sheet_form", json!({})),
        ("sheet_inspect", json!({"result":"pass"})),
        ("sheet_return", json!({})),
    ] {
        let result = shop_action(client, run, name, name, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
    }
}

#[tokio::test]
async fn p7_01_sheet_area_conservation_and_remnant_lineage() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT, async {
        let run = open(&client, "sheet-metal").await;
        advance(&client, &run, 10).await;
        assert_eq!(
            shop_action(
                &client,
                &run,
                "sheet_issue",
                "issue",
                json!({"stock":"SHEET-FULL"})
            )
            .await["code"],
            "STOCK_UNAVAILABLE"
        );
        assert_eq!(
            shop_action(
                &client,
                &run,
                "sheet_issue",
                "issue",
                json!({"stock":"REM-OK"})
            )
            .await["ok"],
            true
        );
        assert_eq!(
            shop_action(&client, &run, "sheet_nest", "nest", json!({})).await["ok"],
            true
        );
        assert_eq!(
            shop_action(
                &client,
                &run,
                "sheet_cut",
                "cut",
                json!({"machine":"LASER-B"})
            )
            .await["ok"],
            true
        );
        finish_sheet(&client, &run).await;
        let history = business(&client, &run, "sheet_trace", json!({"subject":"LOT-AL-2"})).await;
        let cut = &history["ledger"][0];
        let number = |field: &str| cut[field].as_u64().unwrap();
        assert_eq!(
            number("input_mm2"),
            number("product_mm2") + number("scrap_mm2") + number("remnant_mm2")
        );
        assert_eq!(history["area_unit"], "mm2");
        assert_eq!(history["phase"], "complete");
        let returned = &history["stock"]["REM-RETURN"];
        assert_eq!(returned["area_mm2"], 300);
        assert_eq!(returned["parent"], "REM-OK");
        assert_eq!(history["stock"]["REM-OK"]["parent"], "SHEET-AL-2");
        assert_eq!(returned["lot"], "LOT-AL-2");
        let normal = open(&client, "sheet-metal").await;
        for (name, args) in [
            ("sheet_issue", json!({"stock":"SHEET-FULL"})),
            ("sheet_nest", json!({})),
            ("sheet_cut", json!({"machine":"LASER-A"})),
        ] {
            assert_eq!(
                shop_action(&client, &normal, name, name, args).await["ok"],
                true
            );
        }
        finish_sheet(&client, &normal).await;
        let original = business(
            &client,
            &normal,
            "sheet_trace",
            json!({"subject":"LOT-AL-1"}),
        )
        .await;
        assert_eq!(original["stock"]["REM-RETURN"]["area_mm2"], 1100);
        for completed in [&run, &normal] {
            assert_eq!(
                call(&client, "close_run", json!({"run_id":completed})).await["closed"],
                true
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p7_02_invalid_stock_and_sheet_machine_reroute() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT, async {
        let run = open(&client, "sheet-metal").await;
        let before = business(&client, &run, "sheet_trace", json!({"subject":"WO-SHEET"})).await;
        for (stock, code) in [
            ("REM-BAD", "STOCK_INELIGIBLE"),
            ("REM-SMALL", "INSUFFICIENT_AREA"),
        ] {
            assert_eq!(
                shop_action(
                    &client,
                    &run,
                    "sheet_issue",
                    "issue",
                    json!({"stock":stock})
                )
                .await["code"],
                code
            );
        }
        assert_eq!(
            business(&client, &run, "sheet_trace", json!({"subject":"WO-SHEET"})).await,
            before
        );
        advance(&client, &run, 10).await;
        assert_eq!(
            shop_action(
                &client,
                &run,
                "sheet_issue",
                "issue",
                json!({"stock":"REM-OK"})
            )
            .await["ok"],
            true
        );
        assert_eq!(
            shop_action(&client, &run, "sheet_nest", "nest", json!({})).await["ok"],
            true
        );
        let before_cut =
            business(&client, &run, "sheet_trace", json!({"subject":"WO-SHEET"})).await;
        for (machine, code) in [
            ("PRESS-1", "MACHINE_NOT_CAPABLE"),
            ("LASER-A", "MACHINE_UNAVAILABLE"),
        ] {
            assert_eq!(
                shop_action(
                    &client,
                    &run,
                    "sheet_cut",
                    "cut",
                    json!({"machine":machine})
                )
                .await["code"],
                code
            );
        }
        assert_eq!(
            business(&client, &run, "sheet_trace", json!({"subject":"WO-SHEET"})).await,
            before_cut
        );
        let cut = shop_action(
            &client,
            &run,
            "sheet_cut",
            "cut",
            json!({"machine":"LASER-B"}),
        )
        .await;
        assert_eq!(cut["phase"], "cut");
        assert_eq!(
            shop_action(
                &client,
                &run,
                "sheet_cut",
                "cut",
                json!({"machine":"LASER-B"})
            )
            .await,
            cut
        );
        finish_sheet(&client, &run).await;
        assert_eq!(
            business(&client, &run, "sheet_trace", json!({"subject":"LOT-AL-2"})).await["ledger"]
                [0]["machine"],
            "LASER-B"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p7_03_harness_sample_rework_and_terminal_genealogy() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT,async {
        let run=open(&client,"wire-harness").await;
        for (serial,terminal) in [("WIRE-01","TERM-ALT"),("WIRE-02","TERM-STD")] {
            assert_eq!(shop_action(&client,&run,"harness_cut",&format!("{serial}-cut"),json!({"serial":serial})).await["phase"],"cut");
            assert_eq!(shop_action(&client,&run,"harness_crimp",&format!("{serial}-crimp"),json!({"serial":serial,"terminal_batch":terminal})).await["phase"],"crimped");
        }
        assert_eq!(shop_action(&client,&run,"harness_test","baseline",json!({"serial":"WIRE-01","result":"pass"})).await["phase"],"passed");
        advance(&client,&run,10).await;
        let event=delivered(&client,&run).await["events"][0].clone();
        assert_eq!(event["kind"],"harness_sample_failed");
        assert_eq!(shop_action(&client,&run,"harness_sample","sample",json!({"event_cursor":event["cursor"]})).await["affected"],json!(["WIRE-01"]));
        assert_eq!(shop_action(&client,&run,"harness_release","early",json!({"serial":"WIRE-01"})).await["code"],"TEST_PASS_REQUIRED");
        assert_eq!(shop_action(&client,&run,"harness_test","clean-test",json!({"serial":"WIRE-02","result":"pass"})).await["phase"],"passed");
        assert_eq!(shop_action(&client,&run,"harness_release","clean-release",json!({"serial":"WIRE-02"})).await["phase"],"released");
        assert_eq!(shop_action(&client,&run,"harness_rework","reject",json!({"serial":"WIRE-01","terminal_batch":"TERM-ALT","reason":"hold"})).await["code"],"TERMINAL_QUALITY_HOLD");
        assert_eq!(shop_action(&client,&run,"harness_rework","rework",json!({"serial":"WIRE-01","terminal_batch":"TERM-STD","reason":"replace suspect terminal"})).await["phase"],"reworked");
        assert_eq!(shop_action(&client,&run,"harness_release","early",json!({"serial":"WIRE-01"})).await["code"],"TEST_PASS_REQUIRED");
        assert_eq!(shop_action(&client,&run,"harness_test","retest",json!({"serial":"WIRE-01","result":"pass"})).await["phase"],"passed");
        assert_eq!(shop_action(&client,&run,"harness_release","finish",json!({"serial":"WIRE-01"})).await["phase"],"released");
        let history=business(&client,&run,"harness_trace",json!({"subject":"WIRE-01"})).await;
        let records=history["units"]["WIRE-01"]["history"].as_array().unwrap();
        assert!(records.iter().any(|record|record["operation"]=="crimp" && record["terminal_batch"]=="TERM-ALT" &&
            record["qualification"]=="QA-TERMINAL-12"));
        assert!(records.iter().any(|record|record["operation"]=="rework" && record["previous_terminal"]=="TERM-ALT" &&
            record["terminal_batch"]=="TERM-STD" && record["process_revision"]=="HARNESS-2"));
        for terminal in ["TERM-ALT","TERM-STD"] {
            assert!(business(&client,&run,"harness_trace",json!({"subject":terminal})).await["units"].get("WIRE-01").is_some());
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p7_04_five_industry_catalog_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT, async {
        let mut counts = Vec::new();
        let mut business_tools = std::collections::BTreeSet::new();
        for (scenario, version, count, tool) in [
            ("cnc", 2, 16, "mes_status"),
            ("smt", 2, 13, "smt_trace"),
            ("assembly", 2, 11, "assembly_kit"),
            ("sheet-metal", 1, 7, "sheet_trace"),
            ("wire-harness", 1, 7, "harness_trace"),
        ] {
            let mut traces = Vec::new();
            for _ in 0..2 {
                let opened = call(
                    &client,
                    "open_scenario",
                    json!({"scenario_id":scenario,"version":version,"seed":42}),
                )
                .await;
                assert_eq!(opened["ok"], true);
                let run = &opened["run_id"];
                let found = call(&client, "search_tools", json!({"run_id":run})).await;
                let tools = found["tools"].as_array().unwrap();
                assert_eq!(tools.len(), count);
                assert!(tools.iter().any(|entry| entry["name"] == tool));
                for entry in tools {
                    business_tools.insert(entry["name"].as_str().unwrap().to_owned());
                }
                advance(&client, run, 10).await;
                traces.push(delivered(&client, run).await);
                assert_eq!(
                    call(&client, "inspect_run", json!({"run_id":run})).await["replay_verified"],
                    true
                );
                assert_eq!(
                    call(&client, "close_run", json!({"run_id":run})).await["closed"],
                    true
                );
            }
            assert_eq!(traces[0], traces[1], "{scenario}");
            counts.push(json!({"scenario":scenario,"version":version,"tools":count}));
        }
        assert_eq!(business_tools.len(), 52);
        let (agent,_child)=connect_mode(&dir.path().join("runs.sqlite3"),"0",true).await;
        let methods: Vec<_> = agent.peer().list_tools(None).await.unwrap().tools.into_iter()
            .filter(|tool| !matches!(tool.name.as_ref(),"get_probe"|"set_probe"))
            .map(|tool|tool.name).collect();
        assert_eq!(methods.len(),8);
        assert!(methods.iter().any(|name|name=="read_events"));
        assert!(!methods.iter().any(|name|name=="inspect_run"));
        write_acceptance_evidence(
            "five-industry-catalog.json",
            json!({"scenarios":counts,"unique_business_tools":business_tools.len(),"agent_mcp_methods":methods}),
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p8_01_partial_reporting_reversal_and_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT,async {
        let run=cnc(&client).await;
        ready_for_report(&client,&run,"WO-1").await;
        let request=json!({"operation":"machining","quantity":4});
        let first=mes(&client,&run,"report_operation","WO-1","first",request.clone()).await;
        assert_eq!(first["remaining"],6);
        assert_eq!(first["report"]["serial_numbers"],json!(["WO-1-01","WO-1-02","WO-1-03","WO-1-04"]));
        assert_eq!(mes_status(&client,&run).await["state"]["phase"],"running");
        assert_eq!(mes(&client,&run,"report_operation","WO-1","first",request).await,first);
        let before=mes_status(&client,&run).await;
        assert_eq!(before["on_hand"],6);
        let out_of_sequence=mes(&client,&run,"dispatch_operation","WO-1","skip",json!({"operation":"assembly"})).await;
        assert_eq!(out_of_sequence["code"],"OPERATION_OUT_OF_SEQUENCE");
        let too_many=mes(&client,&run,"report_operation","WO-1","too-many",json!({"operation":"machining","quantity":7})).await;
        assert_eq!(too_many,json!({"ok":false,"code":"REPORT_EXCEEDS_REMAINING","remaining":6}));
        assert_eq!(mes_status(&client,&run).await,before);

        let second=mes(&client,&run,"report_operation","WO-1","second",json!({"operation":"machining","quantity":2})).await;
        assert_eq!(second["reported_quantity"],6);
        let blocked=mes(&client,&run,"reverse_report","WO-1","old",json!({"report_id":first["report"]["id"],"reason":"correction"})).await;
        assert_eq!(blocked["code"],"REPORT_HAS_DEPENDENCIES");
        let reverse_args=json!({"report_id":second["report"]["id"],"reason":"entry error"});
        let reversed=mes(&client,&run,"reverse_report","WO-1","reverse-second",reverse_args.clone()).await;
        assert_eq!(reversed["state"]["units"].as_array().unwrap().len(),4);
        assert_eq!(mes(&client,&run,"reverse_report","WO-1","reverse-second",reverse_args).await,reversed);
        assert_eq!(mes_status(&client,&run).await["on_hand"],6);
        assert_eq!(business(&client,&run,"trace",json!({"subject":"WO-1-05"})).await["links"],json!([]));

        let completed=mes(&client,&run,"report_operation","WO-1","remaining",json!({"operation":"machining"})).await;
        assert_eq!(completed["remaining"],0);
        assert_eq!(completed["report"]["serial_numbers"][0],"WO-1-07");
        let state=mes_status(&client,&run).await;
        assert_eq!(state["state"]["phase"],"ready");
        assert_eq!(state["on_hand"],0);
        assert_eq!(state["ledger"].as_array().unwrap().iter().map(|entry|entry["delta"].as_i64().unwrap()).sum::<i64>(),-10);
        assert_eq!(state["reports"][1]["reversed"],true);
        assert_eq!(business(&client,&run,"trace",json!({"subject":"LOT-1"})).await["links"][0]["serial_numbers"].as_array().unwrap().len(),10);
        assert_eq!(mes(&client,&run,"dispatch_operation","WO-1","assembly-dispatch",json!({"operation":"assembly"})).await["ok"],true);
        assert_eq!(call(&client,"close_run",json!({"run_id":run})).await["closed"],true);
    }).await.unwrap();
}

#[tokio::test]
async fn p8_02_public_mcp_contract_excludes_evaluation_internals() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (agent, _a) = connect_mode(&db, "0", true).await;
    let (evaluation, _b) = connect_options(&db, "0", true, true).await;
    timeout(WAIT, async {
        let tools = agent.peer().list_tools(None).await.unwrap();
        assert_eq!(tools.tools.len(), 8);
        let opening = tools
            .tools
            .iter()
            .find(|tool| tool.name == "open_scenario")
            .unwrap();
        assert!(
            !opening.input_schema["properties"]
                .as_object()
                .unwrap()
                .contains_key("seed")
        );
        let scenarios = call(&agent, "list_scenarios", json!({})).await;
        let opened = call(
            &agent,
            "open_scenario",
            json!({"scenario_id":"cnc","version":2}),
        )
        .await;
        assert_eq!(opened["ok"], true);
        let run = &opened["run_id"];
        let view = call(&agent, "get_run", json!({"run_id":run})).await;
        for public in [
            serde_json::to_value(tools).unwrap(),
            scenarios,
            opened.clone(),
            view,
        ] {
            let serialized = public.to_string();
            for forbidden in [
                "mock",
                "fixture",
                "model_version",
                "run_parameters",
                "diagnosis",
                "inspect_run",
                "get_probe",
                "set_probe",
                "seed",
            ] {
                assert!(
                    !serialized.contains(forbidden),
                    "{forbidden} in {serialized}"
                );
            }
        }
        assert_eq!(
            call(&agent, "inspect_run", json!({"run_id":run})).await["code"],
            "UNKNOWN_TOOL"
        );
        assert_eq!(
            call(&agent, "get_probe", json!({})).await["code"],
            "UNKNOWN_TOOL"
        );
        assert_eq!(
            call(
                &agent,
                "open_scenario",
                json!({"scenario_id":"cnc","version":2,"seed":42})
            )
            .await["code"],
            "INVALID_ARGUMENT"
        );
        let legacy = open(&agent, "smt").await;
        assert_eq!(advance(&evaluation, &legacy, 1).await["event_cursor"], 1);
        assert_eq!(
            delivered(&evaluation, &legacy).await["events"][0]["kind"],
            "fixture_ready"
        );
        let public_events = delivered(&agent, &legacy).await;
        assert_eq!(public_events["events"][0]["kind"], "station_ready");
        assert_eq!(public_events["event_cursor"], 1);
        let controlled = call(
            &evaluation,
            "open_scenario",
            json!({"scenario_id":"cnc","version":2,"seed":42}),
        )
        .await;
        let evidence = call(
            &evaluation,
            "inspect_run",
            json!({"run_id":controlled["run_id"]}),
        )
        .await;
        assert_eq!(evidence["seed"], "42");
        assert_eq!(evidence["diagnosis"]["root_cause"], "spindle_wear");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn adapter_and_mock_read_the_same_work_order_intent() {
    use axum::{
        Json, Router,
        extract::{Path, Query},
        http::StatusCode,
        response::IntoResponse,
        routing::{get, post},
    };
    use mom_mcp::{
        external_http::{HttpSource, HttpSourceKind},
        external_observe::{
            AuthorizedWorkOrder, ExternalObserve, ObserveError, SourceScope, WorkOrderSelection,
        },
    };

    async fn upstream(Path(id): Path<u64>) -> impl IntoResponse {
        match id {
            1 => {
                Json(json!({"data":{"id":1,"order_no":"WO-1","status":"ACCEPTED"}})).into_response()
            }
            2 => StatusCode::FORBIDDEN.into_response(),
            3 => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            _ => panic!("unexpected source record"),
        }
    }

    async fn odoo(Json(query): Json<Value>) -> impl IntoResponse {
        match query["domain"][0][2].as_u64().unwrap() {
            1 => Json(json!([{"id":1,"name":"WO-1","state":"confirmed"}])).into_response(),
            2 => Json(json!([])).into_response(),
            3 => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            _ => panic!("unexpected Odoo record"),
        }
    }

    async fn carbon(
        Query(query): Query<std::collections::HashMap<String, String>>,
    ) -> impl IntoResponse {
        assert_eq!(query["companyId"], "eq.company-a");
        match query["id"].as_str() {
            "eq.1" => {
                Json(json!([{"id":"1","jobId":"WO-1","status":"Ready","companyId":"company-a"}]))
                    .into_response()
            }
            "eq.2" => Json(json!([])).into_response(),
            "eq.3" => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            _ => panic!("unexpected Carbon record"),
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/api/v1/work-orders/{id}", get(upstream))
        .route("/json/2/mrp.production/search_read", post(odoo))
        .route("/rest/v1/jobs", get(carbon));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let sources = [
        ("openmes", HttpSourceKind::OpenMes),
        ("odoo", HttpSourceKind::Odoo { database: "sample" }),
        (
            "carbon-rest",
            HttpSourceKind::CarbonRest {
                company: "company-a",
                project_key: "sample",
            },
        ),
    ];
    let observe = ExternalObserve::new(sources.map(|(instance, kind)| HttpSource {
        kind,
        base_url: &origin,
        token: "local-fixture",
        tenant: "tenant-a",
        site: "site-a",
        instance,
    }))
    .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let opened = call(
            &client,
            "open_scenario",
            json!({"scenario_id":"cnc","version":3}),
        )
        .await;
        assert_eq!(opened["ok"], true, "{opened}");
        let run = &opened["run_id"];
        let tools = call(&client, "search_tools", json!({"run_id":run})).await;
        assert!(
            tools["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "get_work_order")
        );

        let read_mock = |order| {
            call(
                &client,
                "call_tool",
                json!({
                    "run_id":run, "name":"get_work_order", "arguments":{"work_order":order}
                }),
            )
        };
        let mock = read_mock("WO-1").await;
        assert_eq!(mock["work_order"], "WO-1");
        assert_eq!(mock["status"], "planned");
        assert_eq!(
            read_mock("missing-order").await["code"],
            "WORK_ORDER_NOT_FOUND"
        );

        for (instance, expected_state) in [
            ("openmes", "ACCEPTED"),
            ("odoo", "confirmed"),
            ("carbon-rest", "Ready"),
        ] {
            let scope = SourceScope {
                tenant: "tenant-a",
                site: "site-a",
                instance,
            };
            let read_external = |object_ref, source_id| {
                observe.observe(
                    WorkOrderSelection {
                        world_id: instance,
                        object_ref,
                    },
                    move |_| async move { Some(AuthorizedWorkOrder { scope, source_id }) },
                )
            };
            let external = read_external("opaque-order", "1").await.unwrap();
            assert_eq!(external.object_ref, "opaque-order");
            assert_eq!(external.source_instance, instance);
            assert_eq!(external.display_number, mock["work_order"]);
            assert_eq!(external.source_status.as_deref(), Some(expected_state));
            assert_eq!(external.normalized_status, None);
            assert_eq!(
                read_external("blocked-order", "2").await.unwrap_err(),
                ObserveError::NotVisible
            );
            assert_eq!(
                read_external("unavailable-order", "3").await.unwrap_err(),
                ObserveError::SourceUnavailable
            );
        }
    })
    .await
    .unwrap();
    server.abort();
}

#[tokio::test]
async fn p8b_01_public_order_reads() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let mut contracts = Vec::new();
        for (scenario, first, second) in [("cnc", "WO-1", "WO-2"), ("assembly", "WO-E", "WO-L")] {
            let opened = call(&client, "open_scenario", json!({"scenario_id":scenario,"version":3})).await;
            assert_eq!(opened["ok"], true, "{opened}");
            let run = &opened["run_id"];
            let invoke = |name: &str, arguments| call(&client, "call_tool",
                json!({"run_id":run,"name":name,"arguments":arguments}));
            let search = call(&client, "search_tools", json!({"run_id":run})).await;
            assert!(search["tools"].as_array().unwrap().iter().any(|entry| entry["name"] == "list_work_orders"));
            contracts.push(call(&client, "describe_tool", json!({"run_id":run,"name":"list_work_orders"})).await);
            let page = invoke("list_work_orders", json!({"limit":1})).await;
            assert_eq!(page["orders"][0]["work_order"], first);
            assert_eq!(page["next_after_work_order"], first);
            let next = invoke("list_work_orders", json!({"after_work_order":first})).await;
            assert_eq!(next["orders"][0]["work_order"], second);
            assert!(next["next_after_work_order"].is_null());
            let detail = invoke("get_work_order", json!({"work_order":first})).await;
            assert_eq!(detail["status"], page["orders"][0]["status"]);
            assert_eq!(invoke("list_work_orders", json!({"status":"not-a-status"})).await["orders"], json!([]));
            if scenario == "cnc" {
                let before = invoke("get_release_readiness", json!({"work_order":first})).await;
                assert_eq!(before["ready"], true);
                let repeated = invoke("get_release_readiness", json!({"work_order":first})).await;
                assert_eq!(before, repeated);
                let release = invoke("release_order", json!({"work_order":first,"idempotency_key":"release","expected_cursor":before["cursor"]})).await;
                assert_eq!(release["ok"], true, "{release}");
                let blocked = invoke("get_release_readiness", json!({"work_order":first})).await;
                assert_eq!(blocked["blocking"], "INVALID_STATE");
                assert_eq!(blocked["cursor"], release["cursor"]);
                let held = invoke("hold_material", json!({"batch":"LOT-1","reason":"incoming inspection","idempotency_key":"hold"})).await;
                assert_eq!(held["ok"], true, "{held}");
                let blocked = invoke("get_release_readiness", json!({"work_order":second})).await;
                assert_eq!(blocked["blocking"], "MATERIAL_HELD");
                assert_eq!(blocked["cursor"], held["cursor"]);
                let rejected = invoke("release_order", json!({"work_order":second,"idempotency_key":"blocked-release"})).await;
                assert_eq!(rejected["code"], blocked["blocking"]);
                assert_eq!(invoke("get_release_readiness", json!({"work_order":second})).await, blocked);
            }
        }
        assert_eq!(contracts[0]["ok"], true);
        assert_eq!(contracts[0], contracts[1]);
    }).await.unwrap();
}

#[tokio::test]
async fn p8b_02_assembly_release_readiness() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let mut contracts = Vec::new();
        for (scenario, version) in [("cnc", 3), ("assembly", 4), ("assembly-shortage", 2)] {
            let opened = call(
                &client,
                "open_scenario",
                json!({"scenario_id":scenario,"version":version}),
            )
            .await;
            assert_eq!(opened["ok"], true, "{opened}");
            let run = &opened["run_id"];
            contracts.push(
                call(
                    &client,
                    "describe_tool",
                    json!({"run_id":run,"name":"get_release_readiness"}),
                )
                .await,
            );
            if scenario == "cnc" {
                continue;
            }
            let invoke = |name: &str, arguments| {
                call(
                    &client,
                    "call_tool",
                    json!({"run_id":run,"name":name,"arguments":arguments}),
                )
            };
            let readiness = || invoke("get_release_readiness", json!({"work_order":"WO-E"}));
            let before = readiness().await;
            assert_eq!(before["eligible_cells"], json!(["CELL-A"]));
            assert_eq!(readiness().await, before);
            if scenario == "assembly-shortage" {
                let rejected = invoke(
                    "assembly_dispatch",
                    json!({"work_order":"WO-E","cell":"CELL-A","idempotency_key":"shortage"}),
                )
                .await;
                assert_eq!(before["ready"], false);
                assert_eq!(before["blocking"], "MATERIAL_SHORTAGE");
                assert_eq!(before["blocking"], rejected["code"]);
                assert_eq!(before["missing"], rejected["missing"]);
                assert_eq!(readiness().await, before);
                let replaced = invoke(
                    "assembly_substitute",
                    json!({"work_order":"WO-E","part":"DRIVE-ALT","idempotency_key":"substitute"}),
                )
                .await;
                assert_eq!(replaced["ok"], true, "{replaced}");
            }
            let ready = readiness().await;
            assert_eq!(ready["ready"], true);
            let rejected = invoke(
                "assembly_dispatch",
                json!({"work_order":"WO-E","cell":"CELL-B","idempotency_key":"wrong-cell"}),
            )
            .await;
            assert_eq!(rejected["code"], "CELL_NOT_CAPABLE");
            assert_eq!(readiness().await, ready);
            let dispatched = invoke(
                "assembly_dispatch",
                json!({"work_order":"WO-E","cell":"CELL-A","idempotency_key":"dispatch"}),
            )
            .await;
            assert_eq!(dispatched["ok"], true, "{dispatched}");
            let after = readiness().await;
            assert_eq!(after["blocking"], "INVALID_STATE");
            assert_eq!(after["cursor"], dispatched["cursor"]);
            assert_eq!(after["cursor"], ready["cursor"].as_i64().unwrap() + 1);
        }
        assert_eq!(contracts[0]["ok"], true);
        assert_eq!(contracts[0], contracts[1]);
        assert_eq!(contracts[0], contracts[2]);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p8b_03_shared_release_command() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let mut contracts = Vec::new();
        for (scenario, version, order) in [("cnc", 4, "WO-1"), ("assembly-shortage", 3, "WO-E")] {
            let opened = call(&client, "open_scenario", json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"], true, "{opened}");
            let run = &opened["run_id"];
            let invoke = |name: &str, arguments| call(&client, "call_tool",
                json!({"run_id":run,"name":name,"arguments":arguments}));
            contracts.push(call(&client, "describe_tool", json!({"run_id":run,"name":"release_work_order"})).await);
            let readiness = || invoke("get_release_readiness", json!({"work_order":order}));
            let submit = |cursor: Value| json!({"work_order":order,"idempotency_key":"release","expected_cursor":cursor});
            let before = readiness().await;
            if scenario == "assembly-shortage" {
                let rejected = invoke("release_work_order", submit(before["cursor"].clone())).await;
                assert_eq!(rejected["code"], "MATERIAL_SHORTAGE");
                assert_eq!(readiness().await, before);
                let early = invoke("assembly_dispatch", json!({"work_order":order,"cell":"CELL-A","idempotency_key":"dispatch"})).await;
                assert_eq!(early["code"], "INVALID_STATE");
                assert_eq!(invoke("assembly_substitute", json!({"work_order":order,"part":"DRIVE-ALT","idempotency_key":"substitute"})).await["ok"], true);
            }
            let ready = readiness().await;
            assert_eq!(ready["ready"], true);
            let cursor = ready["cursor"].as_i64().unwrap();
            let stale = invoke("release_work_order", submit(json!(cursor + 1))).await;
            assert_eq!(stale["code"], "VERSION_CONFLICT");
            assert_eq!(readiness().await, ready);
            let request = submit(json!(cursor));
            let released = invoke("release_work_order", request.clone()).await;
            assert_eq!(released["status"], "released", "{released}");
            assert_eq!(released["cursor"], cursor + 1);
            assert_eq!(invoke("release_work_order", request).await, released);
            assert_eq!(invoke("release_work_order", submit(json!(cursor + 1))).await["code"], "IDEMPOTENCY_CONFLICT");
            assert_eq!(readiness().await["blocking"], "INVALID_STATE");
            if scenario == "cnc" {
                assert_eq!(released["snapshot"]["route_version"], ready["route_version"]);
            } else {
                assert_eq!(released["snapshot"]["parts"]["DRIVE-ALT"], 1);
                assert_eq!(invoke("assembly_dispatch", json!({"work_order":order,"cell":"CELL-A","idempotency_key":"dispatch"})).await["ok"], true);
                assert_eq!(invoke("assembly_substitute", json!({"work_order":order,"part":"DRIVE-ALT","idempotency_key":"late"})).await["code"], "INVALID_STATE");
                let built = invoke("assembly_build", json!({"work_order":order,"idempotency_key":"build"})).await;
                assert_eq!(built["state"]["installed"], released["snapshot"]["parts"]);
            }
        }
        assert_eq!(contracts[0]["ok"], true);
        assert_eq!(contracts[0], contracts[1]);
    }).await.unwrap();
}

#[tokio::test]
async fn p8b_04_create_and_update_draft() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        for (scenario, version, template, serial) in [
            ("cnc", 5, "WO-1", None),
            ("assembly", 6, "WO-E", Some("UNIT-NEW")),
        ] {
            let opened = call(&client, "open_scenario", json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"], true, "{opened}");
            let run = &opened["run_id"];
            let invoke = |name: &str, arguments| call(&client, "call_tool",
                json!({"run_id":run,"name":name,"arguments":arguments}));
            let tools = call(&client, "search_tools", json!({"run_id":run})).await;
            assert!(tools["tools"].as_array().unwrap().iter().any(|entry| entry["name"] == "create_work_order"));
            let initial = invoke("release_work_order", json!({"work_order":template,"idempotency_key":"initial","expected_cursor":0})).await;
            assert_eq!(initial["status"], "released", "{initial}");
            let mut args = json!({"work_order":"WO-NEW","template_work_order":template,
                "source_demand":"Demand-1","expected_cursor":1,"idempotency_key":"create"});
            if let Some(serial) = serial {
                let mut duplicate = args.clone();
                duplicate["serial"] = json!("UNIT-E-01");
                assert_eq!(invoke("create_work_order",duplicate).await["code"],"SERIAL_IN_USE");
                args["serial"] = json!(serial);
            }
            let created = invoke("create_work_order",args.clone()).await;
            assert_eq!(created["cursor"],2, "{created}");
            assert_eq!(invoke("create_work_order",args.clone()).await,created);
            args["idempotency_key"] = json!("duplicate");
            args["expected_cursor"] = json!(2);
            assert_eq!(invoke("create_work_order",args).await["code"],"WORK_ORDER_EXISTS");
            let detail = invoke("get_work_order",json!({"work_order":"WO-NEW"})).await;
            assert_eq!(detail["source_demand"],"Demand-1");
            let listed = invoke("list_work_orders",json!({"status":"planned"})).await;
            assert!(listed["orders"].as_array().unwrap().iter().any(|order| order["work_order"]=="WO-NEW"));
            let mut update = json!({"work_order":"WO-NEW","source_demand":"Demand-2","expected_cursor":1,"idempotency_key":"update"});
            assert_eq!(invoke("update_draft_order",update.clone()).await["code"],"VERSION_CONFLICT");
            update["expected_cursor"] = json!(2);
            let updated = invoke("update_draft_order",update.clone()).await;
            assert_eq!(updated["cursor"],3,"{updated}");
            let release = invoke("release_work_order",json!({"work_order":"WO-NEW","expected_cursor":3,"idempotency_key":"release"})).await;
            assert_eq!(release["status"],"released","{release}");
            assert_eq!(invoke("update_draft_order",update.clone()).await,updated);
            update["expected_cursor"] = json!(4);
            update["idempotency_key"] = json!("late-update");
            assert_eq!(invoke("update_draft_order",update).await["code"],"INVALID_STATE");
            let (second, _other) = connect_mode(&db, "0", true).await;
            let persisted = call(&second,"call_tool",json!({"run_id":run,"name":"get_work_order","arguments":{"work_order":"WO-NEW"}})).await;
            assert_eq!(persisted["source_demand"],"Demand-2");
            assert_ne!(persisted["status"],"planned");
            let isolated = call(&second,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            let absent = call(&second,"call_tool",json!({"run_id":isolated["run_id"],"name":"get_work_order","arguments":{"work_order":"WO-NEW"}})).await;
            assert_eq!(absent["code"],"WORK_ORDER_NOT_FOUND");
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p8b_05_batch_release_partial_success() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        for (scenario, version, first, second, second_result) in [
            ("cnc", 6, "WO-1", "WO-2", "released"),
            ("assembly", 7, "WO-E", "WO-L", "released"),
            ("assembly-shortage", 4, "WO-E", "WO-L", "MATERIAL_SHORTAGE"),
        ] {
            let opened = call(&client, "open_scenario", json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"], true, "{opened}");
            let run = &opened["run_id"];
            let invoke = |name: &str, arguments| call(&client, "call_tool",
                json!({"run_id":run,"name":name,"arguments":arguments}));
            let tools = call(&client, "search_tools", json!({"run_id":run})).await;
            assert!(tools["tools"].as_array().unwrap().iter().any(|entry| entry["name"] == "release_work_orders"));
            let initial = if scenario == "assembly-shortage" {
                let replaced = invoke("assembly_substitute", json!({"work_order":first,"part":"DRIVE-ALT","idempotency_key":"sub"})).await;
                assert_eq!(replaced["ok"], true, "{replaced}");
                1
            } else {0};
            let empty = invoke("release_work_orders", json!({"work_orders":[],"expected_cursor":initial,"idempotency_key":"bad"})).await;
            assert_eq!(empty["code"],"INVALID_ARGUMENT");
            let invalid = invoke("release_work_orders", json!({"work_orders":[first,42],"expected_cursor":initial,"idempotency_key":"bad"})).await;
            assert_eq!(invalid["code"],"INVALID_ARGUMENT");
            let request = json!({"work_orders":[first,"UNKNOWN",first,second],"expected_cursor":initial,"idempotency_key":"batch"});
            let mut stale = request.clone();
            stale["expected_cursor"] = json!(initial + 1);
            assert_eq!(invoke("release_work_orders",stale.clone()).await["code"],"VERSION_CONFLICT");
            let receipt = invoke("release_work_orders",request.clone()).await;
            assert_eq!(receipt["ok"],true, "{receipt}");
            let items = receipt["results"].as_array().unwrap();
            assert_eq!(items.len(),4);
            assert_eq!(items[0]["status"],"released");
            assert_eq!(items[0]["cursor"],initial + 1);
            assert_eq!(items[1]["code"],"WORK_ORDER_NOT_FOUND");
            assert_eq!(items[1]["work_order"],"UNKNOWN");
            assert_eq!(items[2]["code"],"DUPLICATE_WORK_ORDER");
            let last_cursor = if second_result == "released" {
                assert_eq!(items[3]["status"],second_result);
                initial + 2
            } else {
                assert_eq!(items[3]["code"],second_result);
                assert_eq!(invoke("get_work_order",json!({"work_order":second})).await["status"],"planned");
                initial + 1
            };
            assert_eq!(receipt["cursor"],last_cursor);
            assert_eq!(invoke("release_work_orders",request).await,receipt);
            assert_eq!(invoke("release_work_orders",stale).await["code"],"IDEMPOTENCY_CONFLICT");
            let all_rejected = invoke("release_work_orders",json!({"work_orders":[first],"expected_cursor":last_cursor,"idempotency_key":"again"})).await;
            assert_eq!(all_rejected["results"][0]["code"],"INVALID_STATE");
            assert_eq!(all_rejected["cursor"],last_cursor);
            assert_eq!(call(&client,"get_run",json!({"run_id":run})).await["cursor"],last_cursor);
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p8b_06_hold_and_resume_orders() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        for (scenario, version, order) in [("cnc", 7, "WO-1"), ("assembly", 8, "WO-E")] {
            let opened = call(&client, "open_scenario", json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"], true, "{opened}");
            let run = &opened["run_id"];
            let invoke = |name: &str, arguments| call(&client, "call_tool",
                json!({"run_id":run,"name":name,"arguments":arguments}));
            let result = invoke("release_work_order",json!({"work_order":order,"expected_cursor":0,"idempotency_key":"release"})).await;
            assert_eq!(result["status"],"released");
            let (move_tool, move_args) = if scenario=="cnc" {
                ("dispatch_operation",json!({"work_order":order,"operation":"machining","idempotency_key":"dispatch"}))
            } else {
                ("assembly_dispatch",json!({"work_order":order,"cell":"CELL-A","idempotency_key":"dispatch"}))
            };
            let moved = invoke(move_tool,move_args).await;
            assert_eq!(moved["cursor"],2,"{moved}");
            let hold_args=json!({"work_order":order,"reason":"work review","expected_cursor":2,"idempotency_key":"hold"});
            let held=invoke("hold_work_order",hold_args.clone()).await;
            assert_eq!(held["status"],"held");
            assert_eq!(held["cursor"],3);
            let list = invoke("list_work_orders",json!({"status":"held"})).await;
            assert_eq!(list["orders"],json!([{"work_order":order,"status":"held"}]));
            let detail=invoke("get_work_order",json!({"work_order":order})).await;
            assert_eq!(detail["hold_reason"],"work review");
            let (blocked_tool, blocked_args) = if scenario=="cnc" {
                ("issue_material",json!({"work_order":order,"batch":"LOT-1","idempotency_key":"work"}))
            } else {
                ("assembly_build",json!({"work_order":order,"idempotency_key":"work"}))
            };
            assert_eq!(invoke(blocked_tool,blocked_args.clone()).await["code"],"WORK_ORDER_HELD");
            assert_eq!(invoke("hold_work_order",hold_args).await,held);
            let resume=|cursor|json!({"work_order":order,"expected_cursor":cursor,"idempotency_key":"resume"});
            assert_eq!(invoke("resume_work_order",resume(2)).await["code"],"VERSION_CONFLICT");
            let cursor=if scenario=="cnc" {
                assert_eq!(invoke("set_equipment",json!({"equipment_state":"down","idempotency_key":"down"})).await["cursor"],4);
                assert_eq!(invoke("resume_work_order",resume(4)).await["code"],"EQUIPMENT_UNAVAILABLE");
                assert_eq!(invoke("set_equipment",json!({"equipment_state":"available","idempotency_key":"up"})).await["cursor"],5);
                5
            } else {3};
            let resumed=invoke("resume_work_order",resume(cursor)).await;
            assert_eq!(resumed["status"],"dispatched","{resumed}");
            assert_eq!(resumed["cursor"],cursor+1);
            assert_eq!(invoke("resume_work_order",resume(cursor)).await,resumed);
            assert_eq!(invoke(blocked_tool,blocked_args).await["ok"],true);
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p8b_07_order_cancel_complete_close() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(&dir.path().join("runs.sqlite3"), "0", true, true).await;
    timeout(WAIT, async {
        for (scenario, version, order, unused) in [("cnc",8,"WO-1","WO-2"), ("assembly",9,"WO-E","WO-L")] {
            let opened=call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str, args| business(&client,run,name,args).await;
            let status=|| call(&client,"get_run",json!({"run_id":run}));
            let cancelled=invoke("cancel_work_order",json!({"work_order":unused,"expected_cursor":0,"idempotency_key":"cancel","reason":"demand withdrawn"})).await;
            assert_eq!(cancelled["status"],"cancelled","{cancelled}");
            let detail=invoke("get_work_order",json!({"work_order":unused})).await;
            assert_eq!(detail["cancel_reason"],"demand withdrawn");
            let released=invoke("release_work_order",json!({"work_order":order,"expected_cursor":1,"idempotency_key":"release"})).await;
            assert_eq!(released["status"],"released");
            let action=async |name:&str,key:&str, extra: Value| mes(&client,run,name,order,key,extra).await;
            if scenario=="cnc" {
                assert_eq!(action("dispatch_operation","dispatch1",json!({"operation":"machining"})).await["ok"],true);
                assert_eq!(action("issue_material","issue",json!({"batch":"LOT-1"})).await["ok"],true);
            } else {
                assert_eq!(action("assembly_dispatch","dispatch",json!({"cell":"CELL-A"})).await["ok"],true);
                assert_eq!(action("assembly_build","build",json!({})).await["ok"],true);
            }
            let cursor=status().await["cursor"].clone();
            let rejected=action("cancel_work_order","committed-cancel",json!({"expected_cursor":cursor,"reason":"late cancellation"})).await;
            assert_eq!(rejected["code"],"ORDER_HAS_EXECUTION");
            assert_eq!(status().await["cursor"],cursor);
            if scenario=="cnc" {
                for (operation,n) in [("machining",1),("assembly",2)] {
                    if n==2 {
                        assert_eq!(action("dispatch_operation","dispatch2",json!({"operation":operation})).await["ok"],true);
                    }
                    assert_eq!(action("start_operation",&format!("start{n}"),json!({"operation":operation})).await["ok"],true);
                    assert_eq!(action("report_operation",&format!("report{n}"),json!({"operation":operation})).await["ok"],true);
                }
                assert_eq!(action("dispatch_operation","dispatch3",json!({"operation":"inspection"})).await["ok"],true);
                assert_eq!(action("inspect_units","inspect",json!({"result":"fail"})).await["ok"],true);
                let cursor=status().await["cursor"].clone();
                assert_eq!(action("complete_work_order","complete",json!({"expected_cursor":cursor})).await["code"],"QUALITY_HOLD");
                assert_eq!(action("disposition","review",json!({"result":"pass","reason":"accepted after reinspection"})).await["ok"],true);
            } else {
                assert_eq!(action("assembly_start_test","start-test",json!({})).await["ok"],true);
                advance(&client,run,10).await;
                assert_eq!(action("assembly_finish_test","finish-test",json!({})).await["state"]["phase"],"passed");
            }
            let cursor=status().await["cursor"].as_i64().unwrap();
            assert_eq!(action("close_work_order","early-close",json!({"expected_cursor":cursor})).await["code"],"COMPLETION_REQUIRED");
            let completed=action("complete_work_order","complete",json!({"expected_cursor":cursor})).await;
            assert_eq!(completed["status"],"completed","{completed}");
            let mut cursor=cursor+1;
            if scenario=="assembly" {
                assert_eq!(action("close_work_order","early-close",json!({"expected_cursor":cursor})).await["code"],"DELIVERY_REQUIRED");
                assert_eq!(action("assembly_deliver","deliver",json!({})).await["ok"],true);
                cursor+=1;
            }
            let closed=action("close_work_order","close",json!({"expected_cursor":cursor})).await;
            assert_eq!(closed["status"],"closed","{closed}");
            assert_eq!(action("close_work_order","close",json!({"expected_cursor":cursor})).await,closed);
            let detail=invoke("get_work_order",json!({"work_order":order})).await;
            assert_eq!(detail["status"],"closed");
            assert_eq!(detail["completion_confirmed"],true);
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p8b_08_cross_shop_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let opened=call(&client,"open_scenario",json!({"scenario_id":"cnc","version":9})).await;
        assert_eq!(opened["ok"],true,"{opened}");
        let run=&opened["run_id"];
        let action=async |name:&str,key:&str, extra: Value| mes(&client,run,name,"WO-1",key,extra).await;
        let released=action("release_work_order","release",json!({"expected_cursor":0})).await;
        let snapshot=&released["snapshot"];
        assert_eq!(snapshot["work_centers"],json!(["MACH-01","ASM-01","QA-01"]));
        let revised=business(&client,run,"revise_route",json!({"route_version":"route-2","work_centers":["MACH-01","ASM-02","QA-01"],"idempotency_key":"revision","expected_cursor":1})).await;
        assert_eq!(revised["cursor"],2,"{revised}");
        let same_version=business(&client,run,"revise_route",json!({"route_version":"route-1","idempotency_key":"old-route","expected_cursor":2})).await;
        assert_eq!(same_version["code"],"ROUTE_VERSION_EXISTS");
        let second=mes(&client,run,"release_work_order","WO-2","release2",json!({"expected_cursor":2})).await;
        assert_eq!(second["snapshot"]["route_version"],"route-2");
        assert_eq!(second["snapshot"]["work_centers"][1],"ASM-02");
        assert_eq!(action("dispatch_operation","skip",json!({"operation":"assembly","work_center":"ASM-01"})).await["code"],"OPERATION_OUT_OF_SEQUENCE");
        for (operation,center) in [("machining","MACH-01"),("assembly","ASM-01")] {
            if operation=="assembly" {
                let rejected=action("dispatch_operation","wrong-center",json!({"operation":operation,"work_center":"ASM-02"})).await;
                assert_eq!(rejected["code"],"WORK_CENTER_MISMATCH");
                assert_eq!(rejected["required_work_center"],center);
            }
            let dispatched=action("dispatch_operation",&format!("dispatch-{operation}"),json!({"operation":operation,"work_center":center})).await;
            assert_eq!(dispatched["ok"],true,"{dispatched}");
            if operation=="machining" {
                assert_eq!(action("issue_material","issue",json!({"batch":"LOT-1"})).await["ok"],true);
            }
            assert_eq!(action("start_operation",&format!("start-{operation}"),json!({"operation":operation})).await["ok"],true);
            assert_eq!(action("report_operation",&format!("report-{operation}"),json!({"operation":operation})).await["remaining"],0);
        }
        let detail=business(&client,run,"get_work_order",json!({"work_order":"WO-1"})).await;
        assert_eq!(detail["snapshot"],*snapshot);
        let status=mes_status(&client,run).await;
        let ledger:Vec<_>=status["ledger"].as_array().unwrap().iter().filter(|entry|entry["kind"]=="operation_dispatch").collect();
        assert_eq!(ledger.len(),2);
        assert_eq!(ledger[1]["work_center"],"ASM-01");
        assert_eq!(ledger[1]["route_version"],"route-1");
    }).await.unwrap();
}

#[tokio::test]
async fn p8c_01_operation_queries_and_queue() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let mut contracts = Vec::new();
        for (scenario, order, first, second) in [
            ("cnc", "WO-1", "machining", "assembly"),
            ("assembly", "WO-E", "build", "final_test"),
        ] {
            let opened=call(&client,"open_scenario",json!({"scenario_id":scenario,"version":10})).await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            contracts.push(call(&client,"describe_tool",json!({"run_id":run,"name":"get_operation"})).await);
            assert_eq!(invoke("list_dispatch_queue",json!({})).await["operations"],json!([]));
            let read=|operation|json!({"work_order":order,"operation":operation});
            assert_eq!(invoke("get_operation",read(first)).await["operation"]["blocking"],"ORDER_NOT_RELEASED");
            assert_eq!(invoke("get_operation",read(second)).await["operation"]["blocking"],"PREDECESSOR_INCOMPLETE");
            assert_eq!(invoke("get_operation",read("unknown")).await["code"],"OPERATION_NOT_FOUND");
            let release=invoke("release_work_order",json!({"work_order":order,"expected_cursor":0,"idempotency_key":"release"})).await;
            assert_eq!(release["ok"],true,"{release}");
            let queue=invoke("list_dispatch_queue",json!({})).await;
            let detail=invoke("get_operation",read(first)).await;
            assert_eq!(queue["operations"],json!([detail["operation"]]));
            let order_ops=invoke("list_operations",json!({"work_order":order})).await;
            assert_eq!(order_ops["operations"][0],detail["operation"]);
            assert_eq!(detail["operation"]["status"],"ready");
            assert_eq!(call(&client,"get_run",json!({"run_id":run})).await["cursor"],1);
            if scenario=="cnc" {
                assert_eq!(detail["operation"]["work_center"],"MACH-01");
                let result=invoke("dispatch_operation",json!({"work_order":order,"operation":first,"work_center":"MACH-01","idempotency_key":"dispatch"})).await;
                assert_eq!(result["ok"],true);
                assert_eq!(invoke("list_dispatch_queue",json!({"work_center":"MACH-01"})).await["operations"],json!([]));
            } else {
                for (id, cell) in [(order,"CELL-A"),("WO-L","CELL-B")] {
                    if id != order {
                        assert_eq!(invoke("release_work_order",json!({"work_order":id,"expected_cursor":3,"idempotency_key":"release-other"})).await["ok"],true);
                    }
                    assert_eq!(invoke("assembly_dispatch",json!({"work_order":id,"cell":cell,"idempotency_key":format!("dispatch-{id}")})).await["ok"],true);
                    assert_eq!(invoke("assembly_build",json!({"work_order":id,"idempotency_key":format!("build-{id}")})).await["ok"],true);
                }
                let queue=invoke("list_dispatch_queue",json!({"work_center":"TEST-1"})).await;
                assert_eq!(queue["operations"][0]["work_order"],order);
                assert_eq!(queue["operations"][1]["blocking"],"TEST_PRIORITY_BLOCKED");
                assert_eq!(invoke("assembly_priority",json!({"work_order":"WO-L","priority":5,"idempotency_key":"priority"})).await["ok"],true);
                let queue=invoke("list_dispatch_queue",json!({"work_center":"TEST-1"})).await;
                assert_eq!(queue["operations"][0]["work_order"],"WO-L");
            }
        }
        assert_eq!(contracts[0]["ok"],true);
        assert_eq!(contracts[0],contracts[1]);
    }).await.unwrap();
}

#[tokio::test]
async fn p8c_02_resource_priority_and_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let mut specs = Vec::new();
        for (scenario, first, second, operation, center, wrong) in [
            ("cnc","WO-1","WO-2","machining","MACH-01","ASM-01"),
            ("assembly","WO-E","WO-L","build","CELL-B","CELL-A"),
        ] {
            let opened=call(&client,"open_scenario",json!({"scenario_id":scenario,"version":11})).await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            specs.push(call(&client,"describe_tool",json!({"run_id":run,"name":"dispatch_operation"})).await);
            let capability=invoke("get_resource_capability",json!({"work_center":center})).await;
            assert_eq!(capability["resource"]["operations"],json!([operation]));
            assert_eq!(capability["resource"]["available"],true);
            assert_eq!(invoke("get_resource_capability",json!({"work_center":"UNKNOWN"})).await["code"],"RESOURCE_NOT_FOUND");
            let batch=invoke("release_work_orders",json!({"work_orders":[first,second],"expected_cursor":0,"idempotency_key":"release"})).await;
            assert_eq!(batch["cursor"],2);
            let priority=json!({"work_order":second,"priority":8,"expected_cursor":2,"idempotency_key":"priority"});
            let prioritized=invoke("set_dispatch_priority",priority.clone()).await;
            assert_eq!(prioritized["priority"],8,"{prioritized}");
            assert_eq!(invoke("set_dispatch_priority",priority).await,prioritized);
            let queue=invoke("list_dispatch_queue",json!({})).await;
            assert_eq!(queue["operations"][0]["work_order"],second);
            let dispatch=|resource, cursor|json!({"work_order":second,"operation":operation,"work_center":resource,"expected_cursor":cursor,"idempotency_key":"dispatch"});
            let rejected=invoke("dispatch_operation",dispatch(wrong,3)).await;
            assert_eq!(rejected["code"],if scenario=="cnc" {"WORK_CENTER_MISMATCH"} else {"CELL_NOT_CAPABLE"});
            let stale=invoke("dispatch_operation",dispatch(center,2)).await;
            assert_eq!(stale["code"],"VERSION_CONFLICT");
            let mut cursor=3;
            if scenario=="cnc" {
                assert_eq!(invoke("set_equipment",json!({"equipment_state":"down","idempotency_key":"down"})).await["cursor"],4);
                assert_eq!(invoke("get_resource_capability",json!({"work_center":center})).await["resource"]["available"],false);
                assert_eq!(invoke("dispatch_operation",dispatch(center,4)).await["code"],"EQUIPMENT_UNAVAILABLE");
                assert_eq!(invoke("set_equipment",json!({"equipment_state":"available","idempotency_key":"up"})).await["cursor"],5);
                cursor=5;
            }
            let dispatched=invoke("dispatch_operation",dispatch(center,cursor)).await;
            assert_eq!(dispatched["cursor"],cursor+1,"{dispatched}");
            assert_eq!(invoke("dispatch_operation",dispatch(center,cursor)).await,dispatched);
            let detail=invoke("get_operation",json!({"work_order":second,"operation":operation})).await;
            assert_eq!(detail["operation"]["status"],"dispatched");
            assert_eq!(detail["operation"]["work_center"],center);
        }
        assert_eq!(specs[0],specs[1]);
    }).await.unwrap();
}

#[tokio::test]
async fn p8c_03_exclusive_resource_and_reassignment() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    let (other, _other_child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        for (scenario, first, second, operation, center, alternate, wrong) in [
            ("cnc","WO-1","WO-2","machining","MACH-01","MACH-02","ASM-01"),
            ("assembly","WO-E","WO-L","build","CELL-A","CELL-C","TEST-1"),
        ] {
            let opened=call(&client,"open_scenario",json!({"scenario_id":scenario,"version":12})).await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            let dispatch=|id, resource, cursor, key|json!({"work_order":id,"operation":operation,"work_center":resource,"expected_cursor":cursor,"idempotency_key":key});
            let batch=invoke("release_work_orders",json!({"work_orders":[first,second],"expected_cursor":0,"idempotency_key":"release"})).await;
            assert_eq!(batch["cursor"],2);
            let (a,b)=tokio::join!(
                invoke("dispatch_operation",dispatch(first,center,2,"first")),
                business(&other,run,"dispatch_operation",dispatch(second,center,2,"second"))
            );
            let (owner,waiting,rejected)=if a["ok"]==true {(first,second,b)} else {(second,first,a)};
            assert_eq!(rejected["code"],"VERSION_CONFLICT");
            let busy=invoke("dispatch_operation",dispatch(waiting,center,3,"busy")).await;
            assert_eq!(busy["code"],"RESOURCE_BUSY");
            assert_eq!(busy["occupied_by"],owner);
            let blocked=invoke("reassign_operation",dispatch(owner,wrong,3,"wrong")).await;
            assert_eq!(blocked["ok"],false);
            let resource=invoke("get_resource_capability",json!({"work_center":center})).await;
            assert_eq!(resource["resource"]["occupied_by"],owner);
            let reassigned=invoke("reassign_operation",dispatch(owner,alternate,3,"move")).await;
            assert_eq!(reassigned["cursor"],4,"{reassigned}");
            assert_eq!(invoke("reassign_operation",dispatch(owner,alternate,3,"move")).await,reassigned);
            assert_eq!(invoke("get_resource_capability",json!({"work_center":center})).await["resource"]["available"],true);
            assert_eq!(invoke("get_resource_capability",json!({"work_center":alternate})).await["resource"]["occupied_by"],owner);
            assert_eq!(invoke("dispatch_operation",dispatch(waiting,center,4,"busy")).await["cursor"],5);
            let rejected=invoke("reassign_operation",dispatch(waiting,alternate,5,"occupied-target")).await;
            assert_eq!(rejected["code"],"RESOURCE_BUSY");
            assert_eq!(invoke("get_resource_capability",json!({"work_center":center})).await["resource"]["occupied_by"],waiting);
            let cancelled=invoke("cancel_work_order",json!({"work_order":owner,"expected_cursor":5,"idempotency_key":"cancel","reason":"cancel before execution"})).await;
            assert_eq!(cancelled["status"],"cancelled");
            assert_eq!(invoke("get_resource_capability",json!({"work_center":alternate})).await["resource"]["available"],true);
            if scenario == "cnc" {
                assert_eq!(mes(&client,run,"issue_material",waiting,"issue",json!({"batch":"LOT-1"})).await["ok"],true);
                assert_eq!(mes(&client,run,"start_operation",waiting,"start",json!({"operation":operation})).await["ok"],true);
                assert_eq!(mes(&client,run,"report_operation",waiting,"partial",json!({"operation":operation,"quantity":4})).await["ok"],true);
                assert_eq!(invoke("get_resource_capability",json!({"work_center":center})).await["resource"]["occupied_by"],waiting);
                assert_eq!(mes(&client,run,"report_operation",waiting,"finish",json!({"operation":operation,"quantity":6})).await["remaining"],0);
            } else {
                assert_eq!(mes(&client,run,"assembly_build",waiting,"build",json!({})).await["ok"],true);
            }
            assert_eq!(invoke("get_resource_capability",json!({"work_center":center})).await["resource"]["available"],true);
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p8c_04_operation_start_pause_resume() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        for (scenario,id,operation,center) in [("cnc","WO-1","machining","MACH-01"),("assembly","WO-E","build","CELL-A")] {
            let opened=call(&client,"open_scenario",json!({"scenario_id":scenario,"version":13})).await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            assert_eq!(invoke("release_work_order",json!({"work_order":id,"expected_cursor":0,"idempotency_key":"release"})).await["ok"],true);
            assert_eq!(invoke("dispatch_operation",json!({"work_order":id,"operation":operation,"work_center":center,"expected_cursor":1,"idempotency_key":"dispatch"})).await["ok"],true);
            let cursor=if scenario=="cnc" {
                assert_eq!(mes(&client,run,"issue_material",id,"issue",json!({"batch":"LOT-1"})).await["ok"],true);3
            } else {2};
            let write=|cursor,key|json!({"work_order":id,"operation":operation,"expected_cursor":cursor,"idempotency_key":key});
            assert_eq!(invoke("start_operation",write(cursor,"start")).await["ok"],true);
            let mut pause=write(cursor+1,"pause");
            pause["reason"]=json!("work review");
            let paused=invoke("pause_operation",pause.clone()).await;
            assert_eq!(paused["ok"],true,"{paused}");
            assert_eq!(invoke("pause_operation",pause).await,paused);
            let row=invoke("get_operation",json!({"work_order":id,"operation":operation})).await;
            assert_eq!(row["operation"]["status"],"paused");
            assert_eq!(invoke("get_resource_capability",json!({"work_center":center})).await["resource"]["occupied_by"],id);
            let finish=if scenario=="cnc" {"report_operation"} else {"assembly_build"};
            let mut actual=json!({"work_order":id,"idempotency_key":"finish"});
            if scenario=="cnc" { actual["operation"]=json!(operation); }
            assert_eq!(invoke(finish,actual.clone()).await["code"],"INVALID_STATE");
            assert_eq!(invoke("resume_operation",write(cursor+1,"resume")).await["code"],"VERSION_CONFLICT");
            assert_eq!(invoke("resume_operation",write(cursor+2,"resume")).await["ok"],true);
            assert_eq!(invoke(finish,actual).await["ok"],true);
            assert_eq!(invoke("get_resource_capability",json!({"work_center":center})).await["resource"]["available"],true);
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p8c_05_explicit_completion_and_report_reversal() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let opened=call(&client,"open_scenario",json!({"scenario_id":"cnc","version":14})).await;
        assert_eq!(opened["ok"],true,"{opened}");
        let run=&opened["run_id"];
        let invoke=async |name:&str,args| business(&client,run,name,args).await;
        let op=async |name:&str,key:&str,args| mes(&client,run,name,"WO-1",key,args).await;
        assert_eq!(op("release_work_order","release",json!({"expected_cursor":0})).await["ok"],true);
        assert_eq!(op("dispatch_operation","dispatch",json!({"operation":"machining","work_center":"MACH-01","expected_cursor":1})).await["ok"],true);
        assert_eq!(op("issue_material","issue",json!({"batch":"LOT-1"})).await["ok"],true);
        assert_eq!(op("start_operation","start",json!({"operation":"machining","expected_cursor":3})).await["ok"],true);
        let complete=|cursor|json!({"operation":"machining","expected_cursor":cursor});
        assert_eq!(op("complete_operation","complete",complete(4)).await["code"],"OPERATION_QUANTITY_INCOMPLETE");
        let first=op("post_operation_report","first",json!({"operation":"machining","quantity":4,"expected_cursor":4})).await;
        assert_eq!(first["remaining"],6,"{first}");
        let second=op("post_operation_report","second",json!({"operation":"machining","quantity":6,"expected_cursor":5})).await;
        assert_eq!(second["remaining"],0,"{second}");
        let status=mes_status(&client,run).await;
        assert_eq!(status["available_actions"],json!(["complete_operation"]));
        assert_eq!(invoke("get_resource_capability",json!({"work_center":"MACH-01"})).await["resource"]["occupied_by"],"WO-1");
        assert_eq!(op("dispatch_operation","downstream",json!({"operation":"assembly","work_center":"ASM-01","expected_cursor":6})).await["code"],"OPERATION_OUT_OF_SEQUENCE");
        let reverse=|id: &Value,cursor|json!({"report_id":id,"reason":"correction","expected_cursor":cursor});
        assert_eq!(op("reverse_operation_report","old",reverse(&first["report"]["id"],6)).await["code"],"REPORT_HAS_DEPENDENCIES");
        let reversed=op("reverse_operation_report","reverse",reverse(&second["report"]["id"],6)).await;
        assert_eq!(reversed["reversed"],true,"{reversed}");
        assert_eq!(mes_status(&client,run).await["on_hand"],6);
        let reports=invoke("list_operation_reports",json!({"work_order":"WO-1","operation":"machining"})).await;
        assert_eq!(reports["reports"][1]["reversed"],true);
        assert_eq!(invoke("get_command_result",json!({"idempotency_key":"reverse"})).await["receipt"],reversed);
        assert_eq!(invoke("get_command_result",json!({"idempotency_key":"old"})).await["code"],"COMMAND_RESULT_NOT_FOUND");
        let replacement=op("post_operation_report","replacement",json!({"operation":"machining","quantity":6,"expected_cursor":7})).await;
        assert_eq!(replacement["report"]["serial_numbers"][0],"WO-1-11");
        let completed=op("complete_operation","complete",complete(8)).await;
        assert_eq!(completed["status"],"completed","{completed}");
        assert_eq!(op("complete_operation","complete",complete(8)).await,completed);
        assert_eq!(invoke("get_resource_capability",json!({"work_center":"MACH-01"})).await["resource"]["available"],true);
        assert_eq!(op("dispatch_operation","downstream",json!({"operation":"assembly","work_center":"ASM-01","expected_cursor":9})).await["ok"],true);
        assert_eq!(op("reverse_operation_report","late",reverse(&replacement["report"]["id"],10)).await["code"],"REPORT_HAS_DEPENDENCIES");
    }).await.unwrap();
}

#[tokio::test]
async fn p8c_06_assembly_actuals_and_test_dependency() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("runs.sqlite3"), "0", true).await;
    timeout(WAIT, async {
        let opened=call(&client,"open_scenario",json!({"scenario_id":"assembly","version":14})).await;
        assert_eq!(opened["ok"],true,"{opened}");
        let run=&opened["run_id"];
        let op=async |name:&str,key:&str,args| mes(&client,run,name,"WO-E",key,args).await;
        let invoke=async |name:&str,args| business(&client,run,name,args).await;
        let cnc=call(&client,"open_scenario",json!({"scenario_id":"cnc","version":14})).await;
        for name in ["post_operation_report","list_operation_reports","reverse_operation_report","complete_operation","get_command_result"] {
            let spec=call(&client,"describe_tool",json!({"run_id":run,"name":name})).await;
            assert_eq!(spec["ok"],true);
            assert_eq!(spec,call(&client,"describe_tool",json!({"run_id":cnc["run_id"],"name":name})).await);
        }
        assert_eq!(op("release_work_order","release",json!({"expected_cursor":0})).await["ok"],true);
        assert_eq!(op("dispatch_operation","dispatch",json!({"operation":"build","work_center":"CELL-A","expected_cursor":1})).await["ok"],true);
        assert_eq!(op("start_operation","start",json!({"operation":"build","expected_cursor":2})).await["ok"],true);
        assert_eq!(op("assembly_build","legacy",json!({})).await["code"],"TOOL_UNAVAILABLE");
        let post=|cursor,quantity|json!({"operation":"build","expected_cursor":cursor,"quantity":quantity});
        let complete=|cursor|json!({"operation":"build","expected_cursor":cursor});
        assert_eq!(op("complete_operation","complete",complete(3)).await["code"],"OPERATION_QUANTITY_INCOMPLETE");
        assert_eq!(op("post_operation_report","post",post(3,2)).await["code"],"REPORT_EXCEEDS_REMAINING");
        let initial = invoke("assembly_kit",json!({"work_order":"WO-E"})).await;
        let actual=op("post_operation_report","post",post(3,1)).await;
        assert_eq!(actual["remaining"],0,"{actual}");
        assert_eq!(actual["report"]["components"]["DRIVE-STD"],1);
        assert_eq!(op("post_operation_report","post",post(3,1)).await,actual);
        assert_eq!(op("assembly_start_test","test",json!({})).await["ok"],false);
        assert_eq!(invoke("get_resource_capability",json!({"work_center":"CELL-A"})).await["resource"]["occupied_by"],"WO-E");
        assert_eq!(op("complete_operation","complete",complete(4)).await["status"],"completed");
        assert_eq!(invoke("get_resource_capability",json!({"work_center":"CELL-A"})).await["resource"]["available"],true);
        let reverse=|id: &Value,cursor|json!({"report_id":id,"reason":"actual correction","expected_cursor":cursor});
        let reversed=op("reverse_operation_report","reverse",reverse(&actual["report"]["id"],5)).await;
        assert_eq!(reversed["reversed"],true,"{reversed}");
        assert_eq!(invoke("assembly_kit",json!({"work_order":"WO-E"})).await["stock"],initial["stock"]);
        let reports=invoke("list_operation_reports",json!({"work_order":"WO-E","operation":"build"})).await;
        assert_eq!(reports["reports"][0]["reversed"],true);
        assert_eq!(reports["reports"][0]["components"],actual["report"]["components"]);
        assert_eq!(invoke("get_resource_capability",json!({"work_center":"CELL-A"})).await["resource"]["occupied_by"],"WO-E");
        let corrected=op("post_operation_report","corrected",post(6,1)).await;
        assert_ne!(corrected["report"]["id"],actual["report"]["id"]);
        assert_eq!(invoke("get_command_result",json!({"idempotency_key":"corrected"})).await["receipt"],corrected);
        assert_eq!(op("complete_operation","complete-again",complete(7)).await["status"],"completed");
        assert_eq!(op("assembly_start_test","test",json!({})).await["ok"],true);
        assert_eq!(op("reverse_operation_report","late",reverse(&corrected["report"]["id"],9)).await["code"],"REPORT_HAS_DEPENDENCIES");
    }).await.unwrap();
}

#[tokio::test]
async fn p8c_07_des_stop_repair_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (public, _public_child) = connect_mode(&db, "0", true).await;
    let (control, _control_child) = connect_options(&db, "0", true, true).await;
    timeout(WAIT, async {
        let opened = call(
            &public,
            "open_scenario",
            json!({"scenario_id":"cnc","version":15}),
        )
        .await;
        assert_eq!(opened["ok"], true, "{opened}");
        let run = &opened["run_id"];
        let op =
            async |name: &str, key: &str, args| mes(&public, run, name, "WO-1", key, args).await;
        assert_eq!(
            op(
                "release_work_order",
                "release",
                json!({"expected_cursor":0})
            )
            .await["ok"],
            true
        );
        assert_eq!(
            op(
                "dispatch_operation",
                "dispatch",
                json!({"operation":"machining","work_center":"MACH-01","expected_cursor":1})
            )
            .await["ok"],
            true
        );
        assert_eq!(
            op("issue_material", "issue", json!({"batch":"LOT-1"})).await["ok"],
            true
        );
        assert_eq!(
            op(
                "start_operation",
                "start",
                json!({"operation":"machining","expected_cursor":3})
            )
            .await["ok"],
            true
        );
        advance(&control, run, 3).await;
        let events = call(&public, "read_events", json!({"run_id":run})).await;
        assert!(
            events["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["kind"] == "cnc_equipment_stopped")
        );
        let before = mes_status(&public, run).await;
        assert_eq!(before["blocking"], "EQUIPMENT_UNAVAILABLE");
        assert_eq!(before["cursor"], 5);
        assert_eq!(
            op(
                "post_operation_report",
                "report",
                json!({"operation":"machining","quantity":1,"expected_cursor":5})
            )
            .await["code"],
            "EQUIPMENT_UNAVAILABLE"
        );
        assert_eq!(
            op(
                "pause_operation",
                "pause",
                json!({"operation":"machining","reason":"equipment stopped","expected_cursor":5})
            )
            .await["ok"],
            true
        );
        let maintenance =
            |cursor, key| json!({"asset":"CNC-1","expected_cursor":cursor,"idempotency_key":key});
        let receipt = business(
            &public,
            run,
            "request_maintenance",
            maintenance(6, "repair"),
        )
        .await;
        assert_eq!(receipt["status"], "maintenance_requested", "{receipt}");
        assert_eq!(
            business(
                &public,
                run,
                "request_maintenance",
                maintenance(6, "repair")
            )
            .await,
            receipt
        );
        assert_eq!(
            business(
                &public,
                run,
                "request_maintenance",
                maintenance(7, "duplicate")
            )
            .await["code"],
            "MAINTENANCE_PENDING"
        );
        let resume = |cursor| json!({"operation":"machining","expected_cursor":cursor});
        assert_eq!(
            op("resume_operation", "resume", resume(7)).await["code"],
            "EQUIPMENT_UNAVAILABLE"
        );
        advance(&control, run, 2).await;
        let recovered = mes_status(&public, run).await;
        assert_eq!(recovered["equipment_down"], false);
        assert_eq!(recovered["cursor"], 8);
        assert_eq!(
            op("resume_operation", "resume", resume(8)).await["ok"],
            true
        );
        assert_eq!(
            op(
                "post_operation_report",
                "report",
                json!({"operation":"machining","quantity":1,"expected_cursor":9})
            )
            .await["remaining"],
            9
        );
        let replay = call(&control, "inspect_run", json!({"run_id":run})).await;
        assert_eq!(replay["replay_verified"], true, "{replay}");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p8d_01_public_inspection_registry() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("quality.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        for (scenario, version, order) in [("cnc", 16, "WO-1"), ("assembly", 15, "WO-E")] {
            let open_run = async |version| {
                let response = call(
                    &client,
                    "open_scenario",
                    json!({"scenario_id":scenario,"version":version}),
                )
                .await;
                assert_eq!(response["ok"], true, "{response}");
                response["run_id"].clone()
            };
            let run = open_run(version).await;
            let discovered = call(
                &client,
                "search_tools",
                json!({"run_id":run,"query":"inspection"}),
            )
            .await;
            for name in ["create_inspection", "list_inspections", "get_inspection"] {
                assert!(
                    discovered["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|tool| tool["name"] == name),
                    "{discovered}"
                );
                let described =
                    call(&client, "describe_tool", json!({"run_id":run,"name":name})).await;
                assert_eq!(described["tool"]["domain"], "quality", "{described}");
            }
            let create = async |id: &str, key: &str, expected, work_order: &str| {
                business(
                    &client,
                    &run,
                    "create_inspection",
                    json!({"inspection_id":id,
                    "work_order":work_order,"specification_version":"QA-DIM@2",
                    "idempotency_key":key,"expected_cursor":expected}),
                )
                .await
            };
            assert_eq!(
                create("QC-1", "create", 0, "missing").await["code"],
                "WORK_ORDER_NOT_FOUND"
            );
            let (peer, _peer_child) = connect_mode(&db, "0", true).await;
            let (first, concurrent) = tokio::join!(
                create("QC-1", "create", 0, order),
                business(
                    &peer,
                    &run,
                    "create_inspection",
                    json!({"inspection_id":"QC-1",
                    "work_order":order,"specification_version":"QA-DIM@2",
                    "idempotency_key":"create","expected_cursor":0})
                ),
            );
            assert_eq!(first["cursor"], 1, "{first}");
            assert_eq!(first, concurrent);
            assert_eq!(
                first["inspection"],
                json!({"inspection_id":"QC-1","work_order":order,
                "specification_version":"QA-DIM@2","status":"pending"})
            );
            assert_eq!(create("QC-1", "create", 0, order).await, first);
            assert_eq!(
                create("QC-2", "create", 1, order).await["code"],
                "IDEMPOTENCY_CONFLICT"
            );
            assert_eq!(
                create("QC-2", "create-2", 0, order).await["code"],
                "VERSION_CONFLICT"
            );
            assert_eq!(
                create("QC-1", "duplicate", 1, order).await["code"],
                "INSPECTION_ALREADY_EXISTS"
            );
            assert_eq!(create("QC-2", "create-2", 1, order).await["cursor"], 2);
            let page = business(
                &client,
                &run,
                "list_inspections",
                json!({"work_order":order,"limit":1}),
            )
            .await;
            assert_eq!(page["inspections"], json!([first["inspection"]]));
            assert_eq!(page["next_after_inspection_id"], "QC-1");
            let next = business(
                &client,
                &run,
                "list_inspections",
                json!({"limit":1,"after_inspection_id":page["next_after_inspection_id"]}),
            )
            .await;
            assert_eq!(next["inspections"][0]["inspection_id"], "QC-2");
            assert!(next["next_after_inspection_id"].is_null());

            let (reconnected, _child) = connect_mode(&db, "0", true).await;
            let get = json!({"inspection_id":"QC-1"});
            let saved = business(&reconnected, &run, "get_inspection", get.clone()).await;
            assert_eq!(saved["inspection"], first["inspection"]);
            assert_eq!(
                business(
                    &reconnected,
                    &run,
                    "get_command_result",
                    json!({"idempotency_key":"create"})
                )
                .await["receipt"],
                first
            );
            assert_eq!(
                call(&client, "get_run", json!({"run_id":run})).await["cursor"],
                2
            );
            let isolated = open_run(version).await;
            assert_eq!(
                business(&client, &isolated, "get_inspection", get.clone()).await["code"],
                "INSPECTION_NOT_FOUND"
            );
            assert_eq!(
                business(&client, &isolated, "list_inspections", json!({})).await["inspections"],
                json!([])
            );
            let previous = open_run(version - 1).await;
            assert_eq!(
                business(&client, &previous, "get_inspection", get).await["code"],
                "TOOL_UNAVAILABLE"
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p8d_02_measurement_and_inspection_result() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("quality.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        for (scenario, version, order) in [("cnc", 17, "WO-1"), ("assembly", 16, "WO-E")] {
            let opened = call(&client, "open_scenario", json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"], true, "{opened}");
            let run = &opened["run_id"];
            let discovered = call(&client, "search_tools", json!({"run_id":run,"domain":"quality","effect":"write"})).await;
            for name in ["record_measurement", "complete_inspection"] {
                assert!(discovered["tools"].as_array().unwrap().iter().any(|tool| tool["name"] == name));
            }
            let invoke = async |name: &str, args| business(&client, run, name, args).await;
            let create = |id: &str, cursor| json!({"inspection_id":id,"work_order":order,
                "specification_version":"QA-DIM@2","idempotency_key":format!("create-{id}"),"expected_cursor":cursor});
            let measure = |id: &str, characteristic: &str, key: &str, value: f64, lower: f64, upper: f64, cursor| {
                json!({"inspection_id":id,"characteristic":characteristic,"unit":"mm","value":value,
                    "lower_limit":lower,"upper_limit":upper,"idempotency_key":key,"expected_cursor":cursor})
            };
            let complete = |id: &str, key: &str, cursor| json!({"inspection_id":id,"idempotency_key":key,"expected_cursor":cursor});
            assert_eq!(invoke("create_inspection", create("QC-1", 0)).await["cursor"], 1);
            assert_eq!(invoke("complete_inspection", complete("QC-1", "complete", 1)).await["code"], "MEASUREMENT_REQUIRED");
            assert_eq!(invoke("record_measurement", measure("QC-1", "width", "width", 4.5, 6.0, 4.0, 1)).await["field"], "upper_limit");
            let boundary_args = measure("QC-1", "width", "width", 4.5, 4.0, 4.5, 1);
            let boundary = invoke("record_measurement", boundary_args.clone()).await;
            assert_eq!(boundary["measurement"]["passed"], true, "{boundary}");
            assert_eq!(invoke("record_measurement", boundary_args.clone()).await, boundary);
            assert_eq!(invoke("record_measurement", measure("QC-1", "width", "retest", 4.3, 4.0, 4.5, 2)).await["code"], "MEASUREMENT_ALREADY_EXISTS");
            assert_eq!(invoke("record_measurement", measure("QC-1", "length", "length", 6.2, 5.0, 6.0, 1)).await["code"], "VERSION_CONFLICT");
            let over = invoke("record_measurement", measure("QC-1", "length", "length", 6.2, 5.0, 6.0, 2)).await;
            assert_eq!(over["measurement"]["passed"], false, "{over}");
            let failed = invoke("complete_inspection", complete("QC-1", "complete", 3)).await;
            assert_eq!(failed["inspection"]["status"], "failed", "{failed}");
            assert_eq!(invoke("complete_inspection", complete("QC-1", "complete", 3)).await, failed);
            assert_eq!(invoke("record_measurement", boundary_args).await, boundary);
            assert_eq!(invoke("record_measurement", measure("QC-1", "height", "late", 4.2, 4.0, 4.5, 4)).await["code"], "INSPECTION_COMPLETED");
            assert_eq!(invoke("complete_inspection", complete("QC-1", "new-complete", 4)).await["code"], "INSPECTION_COMPLETED");
            assert_eq!(invoke("create_inspection", create("QC-2", 4)).await["cursor"], 5);
            assert_eq!(invoke("record_measurement", measure("QC-2", "width", "pass-width", 4.0, 4.0, 4.5, 5)).await["measurement"]["passed"], true);
            assert_eq!(invoke("complete_inspection", complete("QC-2", "pass-complete", 6)).await["inspection"]["status"], "passed");
            let (reconnected, _child) = connect_mode(&db, "0", true).await;
            let detail = business(&reconnected, run, "get_inspection", json!({"inspection_id":"QC-1"})).await;
            assert_eq!(detail["inspection"],failed["inspection"]);
            assert_eq!(detail["measurements"],json!([over["measurement"], boundary["measurement"]]));
            let summary = business(&reconnected, run, "list_inspections", json!({"work_order":order})).await;
            assert_eq!(summary["inspections"][0]["status"], "failed");
            assert_eq!(summary["inspections"][1]["status"], "passed");
            assert_eq!(call(&client, "get_run", json!({"run_id":run})).await["cursor"], 7);
            let other = call(&client, "open_scenario", json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(business(&client, &other["run_id"], "complete_inspection", complete("QC-1","complete",0)).await["code"], "INSPECTION_NOT_FOUND");
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p8d_03_nonconformance_hold_and_release() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("quality.sqlite3");
    let (client, _child) = connect_options(&db, "0", true, true).await;
    timeout(WAIT, async {
        for (scenario, version, order, other) in [("cnc", 18, "WO-1", "WO-2"), ("assembly", 17, "WO-E", "WO-L")] {
            let opened = call(&client, "open_scenario", json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run = &opened["run_id"];
            let invoke = async |name: &str, args| business(&client, run, name, args).await;
            let cursor = async || call(&client,"get_run",json!({"run_id":run})).await["cursor"].as_i64().unwrap();
            let op = async |name: &str, key: &str, mut args: Value| {
                args["expected_cursor"] = json!(cursor().await);
                mes(&client,run,name,order,key,args).await
            };
            let check = async |id: &str, value: f64, upper: f64| {
                let created = invoke("create_inspection",json!({"inspection_id":id,"work_order":order,
                    "specification_version":"QA-DIM@2","expected_cursor":cursor().await,"idempotency_key":format!("create-{id}")})).await;
                assert_eq!(created["ok"],true,"{created}");
                let measured = invoke("record_measurement",json!({"inspection_id":id,"characteristic":"width","value":value,
                    "unit":"mm","lower_limit":4.0,"upper_limit":upper,"expected_cursor":created["cursor"],"idempotency_key":format!("measure-{id}")})).await;
                assert_eq!(measured["ok"],true,"{measured}");
                invoke("complete_inspection",json!({"inspection_id":id,"expected_cursor":measured["cursor"],"idempotency_key":format!("finish-{id}")})).await
            };
            let transition = async |name: &str, id: &str, key: &str, extra: Value| {
                let mut args = extra;
                for (field,value) in [("inspection_id",json!(id)),("idempotency_key",json!(key)),
                    ("expected_cursor",json!(cursor().await)),("responsible",json!("QA-01")),
                    ("reason",json!("quality review")),("evidence",json!("QA-LOG-42"))] {
                    args[field]=value;
                }
                invoke(name,args).await
            };

            assert_eq!(op("release_work_order","release",json!({})).await["ok"],true);
            let operations = if scenario == "cnc" {
                vec![("machining","MACH-01",10),("assembly","ASM-01",10)]
            } else {
                vec![("build","CELL-A",1)]
            };
            for (operation,center,quantity) in operations {
                assert_eq!(op("dispatch_operation",&format!("dispatch-{operation}"),json!({"operation":operation,"work_center":center})).await["ok"],true);
                if operation=="machining" {
                    assert_eq!(mes(&client,run,"issue_material",order,"issue",json!({"batch":"LOT-1"})).await["ok"],true);
                }
                assert_eq!(op("start_operation",&format!("start-{operation}"),json!({"operation":operation})).await["ok"],true);
                let reported = op("post_operation_report",&format!("report-{operation}"),json!({"operation":operation,"quantity":quantity})).await;
                assert_eq!(reported["remaining"],0,"{reported}");
                assert_eq!(op("complete_operation",&format!("complete-{operation}"),json!({"operation":operation})).await["status"],"completed");
            }
            if scenario == "cnc" {
                let dispatched = op("dispatch_operation","dispatch-inspection",json!({"operation":"inspection","work_center":"QA-01"})).await;
                assert_eq!(dispatched["ok"],true,"{dispatched}");
            } else {
                assert_eq!(mes(&client,run,"assembly_start_test",order,"start-test",json!({})).await["ok"],true);
                advance(&client,run,10).await;
                assert_eq!(mes(&client,run,"assembly_finish_test",order,"finish-test",json!({})).await["state"]["phase"],"passed");
            }
            assert_eq!(check("old-pass",4.2,4.5).await["inspection"]["status"],"passed");
            assert_eq!(check("failure",4.7,4.5).await["inspection"]["status"],"failed");
            let gated = if scenario=="cnc" { "inspect_units" } else { "assembly_deliver" };
            let input = if scenario=="cnc" {json!({"result":"pass"})} else {json!({})};
            let blocked_at=cursor().await;
            assert_eq!(mes(&client,run,gated,order,"accept",input.clone()).await["code"],"QUALITY_HOLD");
            assert_eq!(op("complete_work_order","complete",json!({})).await["code"],"QUALITY_HOLD");
            assert_eq!(op("close_work_order","close",json!({})).await["code"],"QUALITY_HOLD");
            assert_eq!(cursor().await,blocked_at);
            let unaffected=invoke("close_work_order",json!({"work_order":other,"idempotency_key":"other-close","expected_cursor":cursor().await})).await;
            assert_eq!(unaffected["code"],"INVALID_STATE","{unaffected}");
            assert_eq!(transition("open_nonconformance","old-pass","reject-pass",json!({})).await["code"],"FAILED_INSPECTION_REQUIRED");
            assert_eq!(transition("open_nonconformance","failure","open",json!({})).await["nonconformance"]["status"],"open");
            assert_eq!(transition("place_quality_hold","failure","hold",json!({})).await["nonconformance"]["status"],"held");
            assert_eq!(transition("release_quality_hold","failure","release-hold",json!({})).await["code"],"NONCONFORMANCE_STATE_INVALID");
            let retest=|id:&str| json!({"decision":"reinspection","reinspection_id":id});
            assert_eq!(transition("disposition_nonconformance","failure","disposition",retest("old-pass")).await["code"],"REINSPECTION_NOT_ACCEPTABLE");
            assert_eq!(check("relaxed-pass",4.8,5.0).await["inspection"]["status"],"passed");
            assert_eq!(transition("disposition_nonconformance","failure","disposition",retest("relaxed-pass")).await["code"],"REINSPECTION_NOT_ACCEPTABLE");
            assert_eq!(check("new-pass",4.3,4.5).await["inspection"]["status"],"passed");
            assert_eq!(transition("disposition_nonconformance","failure","disposition",retest("new-pass")).await["nonconformance"]["status"],"disposed");
            assert_eq!(op("close_work_order","close",json!({})).await["code"],"QUALITY_HOLD");
            let release_args=json!({"inspection_id":"failure","idempotency_key":"release-hold",
                "expected_cursor":cursor().await,"responsible":"QA-01","reason":"quality review","evidence":"QA-LOG-42"});
            let released=invoke("release_quality_hold",release_args.clone()).await;
            assert_eq!(released["nonconformance"]["status"],"released","{released}");
            let (peer,_child)=connect_mode(&db,"0",true).await;
            assert_eq!(business(&peer,run,"release_quality_hold",release_args).await,released);
            let detail=business(&peer,run,"get_inspection",json!({"inspection_id":"failure"})).await;
            assert_eq!(detail["inspection"]["status"],"failed");
            assert_eq!(detail["nonconformance"],released["nonconformance"]);
            assert_eq!(detail["nonconformance"]["history"][2]["reinspection_id"],"new-pass");
            assert_eq!(detail["nonconformance"]["history"][2]["responsible"],"QA-01");
            assert_eq!(check("concession",4.8,4.5).await["inspection"]["status"],"failed");
            for (action, key, state, extra) in [
                ("open_nonconformance","open-c","open",json!({})),
                ("place_quality_hold","hold-c","held",json!({})),
                ("disposition_nonconformance","dispose-c","disposed",json!({"decision":"concession"})),
            ] {
                assert_eq!(transition(action,"concession",key,extra).await["nonconformance"]["status"],state);
            }
            assert_eq!(op("complete_work_order","complete",json!({})).await["code"],"QUALITY_HOLD");
            assert_eq!(transition("release_quality_hold","concession","release-c",json!({})).await["nonconformance"]["status"],"released");
            let accepted=mes(&client,run,gated,order,"accept",input).await;
            assert_eq!(accepted["ok"],true,"{accepted}");
            assert_eq!(op("complete_work_order","complete",json!({})).await["status"],"completed");
            assert_eq!(op("close_work_order","close",json!({})).await["status"],"closed");
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p9a_01_inspection_plan_revision_binding() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("quality.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        for (scenario, version, order) in [("cnc", 19, "WO-1"), ("assembly", 18, "WO-E")] {
            let open = async || call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            let opened=open().await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            let create_plan = |revision, lower, upper, cursor| json!({"plan_id":"DIM","revision":revision,
                "characteristics":{"width":{"unit":"mm","lower_limit":lower,"upper_limit":upper},
                    "height":{"unit":"mm","lower_limit":1,"upper_limit":2}},
                "expected_cursor":cursor,"idempotency_key":format!("plan-{revision}")});
            let activate = |revision,cursor| json!({"plan_id":"DIM","revision":revision,"expected_cursor":cursor,
                "idempotency_key":format!("activate-{revision}")});
            let create = |id:&str,reference:&str,cursor| json!({"inspection_id":id,"work_order":order,
                "specification_version":reference,"expected_cursor":cursor,"idempotency_key":format!("inspection-{id}")});
            let measure = |id:&str,item:&str,value,unit:&str,lower,upper,cursor| json!({
                "inspection_id":id,"characteristic":item,"value":value,"unit":unit,
                "lower_limit":lower,"upper_limit":upper,"expected_cursor":cursor,"idempotency_key":format!("{id}-{item}")});
            let finish = |id:&str,cursor| json!({"inspection_id":id,"expected_cursor":cursor,"idempotency_key":format!("finish-{id}")});
            assert_eq!(invoke("create_inspection_plan_revision",create_plan(1,6,5,0)).await["code"],"INVALID_ARGUMENT");
            assert_eq!(invoke("create_inspection_plan_revision",create_plan(1,4,5,0)).await["plan"]["status"],"draft");
            assert_eq!(invoke("create_inspection",create("old","DIM@1",1)).await["code"],"PLAN_REVISION_NOT_ACTIVE");
            let active=invoke("activate_inspection_plan_revision",activate(1,1)).await;
            assert_eq!(active["plan"]["status"],"active","{active}");
            assert_eq!(invoke("activate_inspection_plan_revision",activate(1,1)).await,active);
            assert_eq!(invoke("create_inspection",create("old","DIM@1",2)).await["cursor"],3);
            assert_eq!(invoke("create_inspection_plan_revision",create_plan(2,6,7,3)).await["cursor"],4);
            assert_eq!(invoke("activate_inspection_plan_revision",activate(2,4)).await["cursor"],5);
            let mut obsolete=activate(1,5);
            obsolete["idempotency_key"]=json!("reactivate-old");
            assert_eq!(invoke("activate_inspection_plan_revision",obsolete).await["code"],"PLAN_REVISION_NOT_ACTIVATABLE");
            assert_eq!(invoke("create_inspection",create("new","DIM@1",5)).await["code"],"PLAN_REVISION_NOT_ACTIVE");
            assert_eq!(invoke("create_inspection",create("new","DIM@2",5)).await["cursor"],6);

            assert_eq!(invoke("record_measurement",measure("old","width",6,"mm",6,7,6)).await["code"],"MEASUREMENT_SPECIFICATION_MISMATCH");
            assert_eq!(invoke("record_measurement",measure("old","width",6,"cm",4,5,6)).await["field"],"unit");
            assert_eq!(invoke("record_measurement",measure("old","length",6,"mm",4,5,6)).await["code"],"CHARACTERISTIC_NOT_IN_PLAN");
            assert_eq!(invoke("record_measurement",measure("old","width",6,"mm",4,5,6)).await["measurement"]["passed"],false);
            assert_eq!(invoke("complete_inspection",finish("old",7)).await["code"],"PLAN_MEASUREMENTS_INCOMPLETE");
            assert_eq!(invoke("record_measurement",measure("old","height",1,"mm",1,2,7)).await["measurement"]["passed"],true);
            assert_eq!(invoke("complete_inspection",finish("old",8)).await["inspection"]["status"],"failed");
            let (peer,_child)=connect_mode(&db,"0",true).await;
            let old=business(&peer,run,"get_inspection",json!({"inspection_id":"old"})).await;
            assert_eq!(old["inspection_plan"]["status"],"superseded");
            assert_eq!(old["inspection_plan"]["characteristics"]["width"]["upper_limit"].as_f64(),Some(5.0));
            let new=invoke("get_inspection",json!({"inspection_id":"new"})).await;
            assert_eq!(new["inspection_plan"]["characteristics"]["width"]["upper_limit"].as_f64(),Some(7.0));
            let mut retry=create("retest","DIM@1",9);
            retry["reinspection_of"]=json!("new");
            assert_eq!(invoke("create_inspection",retry.clone()).await["code"],"REINSPECTION_NOT_ACCEPTABLE");
            retry["reinspection_of"]=json!("old");
            assert_eq!(invoke("create_inspection",retry).await["cursor"],10);
            let other=open().await;
            assert_eq!(business(&client,&other["run_id"],"create_inspection",create("foreign","DIM@2",0)).await["code"],"PLAN_REVISION_NOT_FOUND");
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p9a_02_item_revision_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("master.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        for (scenario, version) in [("cnc", 20), ("assembly", 19)] {
            let open = async || call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            let opened = open().await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            let create=|item:&str,unit:&str,cursor| json!({"item_id":item,"base_unit":unit,
                "expected_cursor":cursor,"idempotency_key":format!("item-{item}")});
            let draft=|number,name:&str,cursor| json!({"item_id":"FRAME","revision":number,"name":name,
                "expected_cursor":cursor,"idempotency_key":format!("draft-{number}")});
            let activate=|number,cursor| json!({"revision_type":"item","item_id":"FRAME","revision":number,
                "expected_cursor":cursor,"idempotency_key":format!("activate-{number}")});
            let query=|number| json!({"item_id":"FRAME","revision":number});
            let search=call(&client,"search_tools",json!({"run_id":run,"query":"item","domain":"inventory"})).await;
            for name in ["list_items","get_item","create_item","create_item_revision","get_item_revision","activate_revision"] {
                assert!(search["tools"].as_array().unwrap().iter().any(|tool|tool["name"]==name),"{search}");
            }
            assert_eq!(invoke("create_item",create("FRAME","invalid",0)).await["field"],"base_unit");
            assert_eq!(invoke("create_item_revision",draft(1,"Frame A",0)).await["code"],"ITEM_NOT_FOUND");
            assert_eq!(invoke("create_item",create("FRAME","each",0)).await["cursor"],1);
            assert_eq!(invoke("create_item",create("WIRE","m",1)).await["cursor"],2);
            let listed=invoke("list_items",json!({"limit":1})).await;
            assert_eq!(listed["items"][0]["item_id"],"FRAME");
            assert_eq!(listed["next_after_item_id"],"FRAME");
            let next=invoke("list_items",json!({"limit":1,"after_item_id":listed["next_after_item_id"]})).await;
            assert_eq!(next["items"][0]["base_unit"],"m");
            assert!(next["next_after_item_id"].is_null());
            assert_eq!(invoke("create_item_revision",draft(0,"invalid",2)).await["field"],"revision");
            assert_eq!(invoke("create_item_revision",draft(1,"Frame A",2)).await["item_revision"]["status"],"draft");
            let first_args=activate(1,3);
            let first=invoke("activate_revision",first_args.clone()).await;
            assert_eq!(first["item_revision"]["status"],"active","{first}");
            assert_eq!(invoke("create_item_revision",draft(2,"Frame B",3)).await["code"],"VERSION_CONFLICT");
            assert_eq!(invoke("create_item_revision",draft(2,"Frame B",4)).await["cursor"],5);
            assert_eq!(invoke("activate_revision",activate(2,5)).await["item_revision"]["status"],"active");
            assert_eq!(invoke("activate_revision",first_args).await,first);
            let mut stale=activate(1,6);
            stale["idempotency_key"]=json!("superseded");
            assert_eq!(invoke("activate_revision",stale).await["code"],"ITEM_REVISION_NOT_ACTIVATABLE");
            let (peer,_child)=connect_mode(&db,"0",true).await;
            let old=business(&peer,run,"get_item_revision",query(1)).await;
            assert_eq!(old["item_revision"],json!({"item_id":"FRAME","revision":1,"name":"Frame A","status":"superseded"}));
            let current=business(&peer,run,"get_item",json!({"item_id":"FRAME"})).await;
            assert_eq!(current["item"],json!({"item_id":"FRAME","base_unit":"each","active_revision":2}));
            let isolated=open().await;
            assert_eq!(business(&peer,&isolated["run_id"],"get_item_revision",query(2)).await["code"],"ITEM_REVISION_NOT_FOUND");
            assert_eq!(call(&client,"get_run",json!({"run_id":run})).await["cursor"],6);
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p9a_04_bom_revision_graph() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("master.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        for (scenario,version) in [("cnc",21),("assembly",20)] {
            let open=async || call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            let opened=open().await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            let write=async |name:&str,key:&str,mut args:Value| {
                args["expected_cursor"]=call(&client,"get_run",json!({"run_id":run})).await["cursor"].clone();
                args["idempotency_key"]=json!(key);
                invoke(name,args).await
            };
            let reference=|item:&str,revision| json!({"item_id":item,"revision":revision});
            let activate=|kind:&str,item:&str,revision| json!({"revision_type":kind,"item_id":item,"revision":revision});
            let set=|item:&str,revision,components| json!({"item_id":item,"revision":revision,"components":components});
            let component=|revision,unit:&str,expand_bom| json!({"revision":revision,"quantity":2,"unit":unit,"expand_bom":expand_bom});
            let search=call(&client,"search_tools",json!({"run_id":run,"query":"bom"})).await;
            assert!(search["tools"].as_array().unwrap().iter().any(|tool| tool["name"]=="create_bom_revision"));
            for (id,unit) in [("ROOT","each"),("SUB","each"),("WIRE","m")] {
                assert_eq!(write("create_item",&format!("item-{id}"),json!({"item_id":id,"base_unit":unit})).await["ok"],true);
                assert_eq!(write("create_item_revision",&format!("revision-{id}"),json!({"item_id":id,"revision":1,"name":id})).await["ok"],true);
            }
            for id in ["ROOT","SUB"] {
                assert_eq!(write("create_bom_revision",&format!("bom-{id}"),reference(id,1)).await["bom_revision"]["status"],"draft");
            }
            assert_eq!(write("set_bom_components","self-cycle",set("ROOT",1,json!({"ROOT":component(1,"each",false)}))).await["code"],"BOM_CYCLE");
            assert_eq!(write("set_bom_components","wrong-unit",set("ROOT",1,json!({"WIRE":component(1,"kg",false)}))).await["code"],"COMPONENT_UNIT_MISMATCH");
            assert_eq!(write("set_bom_components","missing",set("ROOT",1,json!({"WIRE":component(2,"m",false)}))).await["code"],"COMPONENT_REVISION_NOT_FOUND");
            assert_eq!(write("set_bom_components","root-sub",set("ROOT",1,json!({"SUB":component(1,"each",true)}))).await["ok"],true);
            assert_eq!(write("set_bom_components","cycle",set("SUB",1,json!({"ROOT":component(1,"each",true)}))).await["code"],"BOM_CYCLE");
            assert_eq!(invoke("get_bom_revision",reference("SUB",1)).await["bom_revision"]["components"],json!({}));
            assert_eq!(write("set_bom_components","sub-wire",set("SUB",1,json!({"WIRE":component(1,"m",false)}))).await["ok"],true);
            assert_eq!(invoke("validate_revision",activate("bom","ROOT",1)).await["code"],"BOM_DEPENDENCY_NOT_PUBLISHED");
            for id in ["ROOT","SUB","WIRE"] {
                assert_eq!(write("activate_revision",&format!("publish-item-{id}"),activate("item",id,1)).await["ok"],true);
            }
            assert_eq!(write("activate_revision","early-root",activate("bom","ROOT",1)).await["code"],"BOM_DEPENDENCY_NOT_PUBLISHED");
            assert_eq!(write("activate_revision","publish-sub",activate("bom","SUB",1)).await["bom_revision"]["status"],"active");
            assert_eq!(invoke("validate_revision",activate("bom","ROOT",1)).await["valid"],true);
            let mut publish=activate("bom","ROOT",1);
            publish["expected_cursor"]=call(&client,"get_run",json!({"run_id":run})).await["cursor"].clone();
            publish["idempotency_key"]=json!("publish-root");
            let first=invoke("activate_revision",publish.clone()).await;
            assert_eq!(first["bom_revision"]["status"],"active","{first}");
            assert_eq!(write("set_bom_components","immutable",set("ROOT",1,json!({}))).await["code"],"BOM_REVISION_IMMUTABLE");
            assert_eq!(write("create_item_revision","item-root2",json!({"item_id":"ROOT","revision":2,"name":"Root B"})).await["ok"],true);
            assert_eq!(write("activate_revision","publish-item-root2",activate("item","ROOT",2)).await["ok"],true);
            assert_eq!(write("create_bom_revision","bom-root2",reference("ROOT",2)).await["ok"],true);
            assert_eq!(write("set_bom_components","root2-wire",set("ROOT",2,json!({"WIRE":component(1,"m",false)}))).await["ok"],true);
            assert_eq!(write("activate_revision","publish-root2",activate("bom","ROOT",2)).await["bom_revision"]["status"],"active");
            assert_eq!(invoke("activate_revision",publish).await,first);
            let (peer,_child)=connect_mode(&db,"0",true).await;
            let old=business(&peer,run,"get_bom_revision",reference("ROOT",1)).await;
            assert_eq!(old["bom_revision"]["status"],"superseded");
            assert_eq!(old["bom_revision"]["components"]["SUB"]["revision"],1);
            assert_eq!(old["bom_revision"]["components"]["SUB"]["expand_bom"],true);
            let isolated=open().await;
            assert_eq!(business(&peer,&isolated["run_id"],"get_bom_revision",reference("ROOT",1)).await["code"],"BOM_REVISION_NOT_FOUND");
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p9a_06_route_revision_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("master.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        for (scenario,version) in [("cnc",22),("assembly",21)] {
            let open=async || call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            let opened=open().await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            let cursor=async || call(&client,"get_run",json!({"run_id":run})).await["cursor"].clone();
            let write=async |name:&str,key:&str,mut args:Value| {
                args["expected_cursor"]=cursor().await;
                args["idempotency_key"]=json!(key);
                invoke(name,args).await
            };
            let reference=|revision| json!({"item_id":"FRAME","revision":revision});
            let activate=|kind:&str,revision| json!({"revision_type":kind,"item_id":"FRAME","revision":revision});
            let definition=|revision,operations| json!({"item_id":"FRAME","revision":revision,"operations":operations});
            let op=|center:&str,predecessors:&[&str]| json!({"work_center":center,"predecessors":predecessors});
            let search=call(&client,"search_tools",json!({"run_id":run,"query":"route"})).await;
            for name in ["create_route_revision","get_route_revision","set_route_operations"] {
                assert!(search["tools"].as_array().unwrap().iter().any(|tool|tool["name"]==name),"{search}");
            }
            let spec=call(&client,"describe_tool",json!({"run_id":run,"name":"activate_revision"})).await;
            assert_eq!(spec["tool"]["input"]["properties"]["revision_type"]["enum"],json!(["item","bom","route"]));
            assert_eq!(write("create_route_revision","route1",reference(1)).await["code"],"ITEM_REVISION_NOT_FOUND");
            assert_eq!(write("create_item","item",json!({"item_id":"FRAME","base_unit":"each"})).await["ok"],true);
            assert_eq!(write("create_item_revision","item1",json!({"item_id":"FRAME","revision":1,"name":"Frame A"})).await["ok"],true);
            assert_eq!(write("create_route_revision","route1",reference(1)).await["route_revision"]["status"],"draft");
            assert_eq!(invoke("validate_revision",activate("route",1)).await["code"],"ROUTE_OPERATIONS_REQUIRED");
            let before=cursor().await;
            assert_eq!(write("set_route_operations","missing",definition(1,json!({"test":op("QA-01",&["missing"])}))).await["code"],"ROUTE_PREDECESSOR_NOT_FOUND");
            assert_eq!(write("set_route_operations","cycle",definition(1,json!({"build":op("CELL-A",&["test"]),"test":op("QA-01",&["build"])}))).await["code"],"ROUTE_CYCLE");
            assert_eq!(cursor().await,before);
            assert_eq!(invoke("get_route_revision",reference(1)).await["route_revision"]["operations"],json!({}));
            let configured=write("set_route_operations","configure1",definition(1,json!({
                "test":op("QA-01",&["build","label"]),"label":op("CELL-B",&[]),"build":op("CELL-A",&[])
            }))).await;
            assert_eq!(configured["route_revision"]["execution_order"],json!(["build","label","test"]),"{configured}");
            assert_eq!(invoke("validate_revision",activate("route",1)).await["code"],"ROUTE_ITEM_REVISION_NOT_PUBLISHED");
            assert_eq!(write("activate_revision","publish-item1",activate("item",1)).await["ok"],true);
            assert_eq!(invoke("validate_revision",activate("route",1)).await["valid"],true);
            let mut publish=activate("route",1);
            publish["expected_cursor"]=cursor().await;
            publish["idempotency_key"]=json!("publish-route1");
            let first=invoke("activate_revision",publish.clone()).await;
            assert_eq!(first["route_revision"]["status"],"active","{first}");
            assert_eq!(write("set_route_operations","immutable",definition(1,json!({}))).await["code"],"ROUTE_REVISION_IMMUTABLE");
            assert_eq!(write("create_item_revision","item2",json!({"item_id":"FRAME","revision":2,"name":"Frame B"})).await["ok"],true);
            assert_eq!(write("activate_revision","publish-item2",activate("item",2)).await["ok"],true);
            assert_eq!(write("create_route_revision","route2",reference(2)).await["ok"],true);
            assert_eq!(write("set_route_operations","configure2",definition(2,json!({"assemble":op("CELL-C",&[])}))).await["ok"],true);
            assert_eq!(write("activate_revision","publish-route2",activate("route",2)).await["route_revision"]["status"],"active");
            assert_eq!(invoke("activate_revision",publish).await,first);
            let (peer,_child)=connect_mode(&db,"0",true).await;
            let old=business(&peer,run,"get_route_revision",reference(1)).await;
            assert_eq!(old["route_revision"]["status"],"superseded");
            assert_eq!(old["route_revision"]["operations"],first["route_revision"]["operations"]);
            let isolated=open().await;
            assert_eq!(business(&peer,&isolated["run_id"],"get_route_revision",reference(1)).await["code"],"ROUTE_REVISION_NOT_FOUND");
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p9a_08_release_snapshot_and_change_impact() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("master.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        for (scenario,version,order,other) in [("cnc",23,"WO-1","WO-2"),("assembly",22,"WO-E","WO-L")] {
            let opened=call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            let cursor=async || call(&client,"get_run",json!({"run_id":run})).await["cursor"].clone();
            let write=async |name:&str,key:&str,mut args:Value| {
                args["expected_cursor"]=cursor().await;
                args["idempotency_key"]=json!(key);
                let result=invoke(name,args).await;
                assert_eq!(result["ok"],true,"{name}: {result}");
                result
            };
            let input=|id:&str| json!({"work_order":id,"definition_selection":{"item_id":"FRAME","inspection_plan_id":"QA"}});
            let ready=|id:&str| invoke("get_release_readiness",input(id));
            assert_eq!(ready(order).await["code"],"MASTER_DEFINITION_NOT_ACTIVE");
            for item in ["FRAME","WIRE"] {
                write("create_item",&format!("item-{item}"),json!({"item_id":item,"base_unit":"each"})).await;
            }
            write("create_item_revision","wire-v1",json!({"item_id":"WIRE","revision":1,"name":"Wire"})).await;
            write("activate_revision","wire-active",json!({"revision_type":"item","item_id":"WIRE","revision":1})).await;
            let configure=async |n| {
                for (name,args) in [
                    ("create_item_revision",json!({"item_id":"FRAME","revision":n,"name":format!("Frame {n}")})),
                    ("activate_revision",json!({"revision_type":"item","item_id":"FRAME","revision":n})),
                    ("create_bom_revision",json!({"item_id":"FRAME","revision":n})),
                    ("set_bom_components",json!({"item_id":"FRAME","revision":n,"components":{"WIRE":{"revision":1,"quantity":n,"unit":"each"}}})),
                    ("activate_revision",json!({"revision_type":"bom","item_id":"FRAME","revision":n})),
                    ("create_route_revision",json!({"item_id":"FRAME","revision":n})),
                    ("set_route_operations",json!({"item_id":"FRAME","revision":n,"operations":{"build":{"work_center":format!("CELL-{n}"),"predecessors":[]}}})),
                    ("activate_revision",json!({"revision_type":"route","item_id":"FRAME","revision":n})),
                    ("create_inspection_plan_revision",json!({"plan_id":"QA","revision":n,"characteristics":{"width":{"unit":"mm","lower_limit":1,"upper_limit":n+1}}})),
                    ("activate_inspection_plan_revision",json!({"plan_id":"QA","revision":n})),
                ].into_iter().enumerate().map(|(i,(name,args))| (format!("{n}-{i}"),(name,args))) {
                    let (tool,body)=args;
                    write(tool,&name,body).await;
                }
            };
            configure(1).await;
            let before=ready(order).await;
            assert_eq!(before["ready"],true,"{before}");
            let stale=ready(other).await;
            let mut release=input(order);
            release["snapshot_fingerprint"]=before["definition_snapshot"]["fingerprint"].clone();
            release["expected_cursor"]=before["cursor"].clone();
            release["idempotency_key"]=json!("release-first");
            let first=invoke("release_work_order",release.clone()).await;
            assert_eq!(first["status"],"released","{first}");
            assert_eq!(first["definition_snapshot"],before["definition_snapshot"]);
            configure(2).await;
            let mut obsolete=input(other);
            obsolete["snapshot_fingerprint"]=stale["definition_snapshot"]["fingerprint"].clone();
            obsolete["expected_cursor"]=cursor().await;
            obsolete["idempotency_key"]=json!("release-other");
            let unchanged=cursor().await;
            assert_eq!(invoke("release_work_order",obsolete.clone()).await["code"],"SNAPSHOT_CHANGED");
            assert_eq!(cursor().await,unchanged);
            assert_eq!(invoke("get_order_snapshot",json!({"work_order":other})).await["code"],"ORDER_SNAPSHOT_NOT_FOUND");
            let fresh=ready(other).await;
            assert_eq!(fresh["ready"],true,"{fresh}");
            obsolete["snapshot_fingerprint"]=fresh["definition_snapshot"]["fingerprint"].clone();
            assert_eq!(invoke("release_work_order",obsolete).await["definition_snapshot"]["item"]["revision"],2);
            assert_eq!(invoke("release_work_order",release).await,first);
            let (peer,_child)=connect_mode(&db,"0",true).await;
            let frozen=business(&peer,run,"get_order_snapshot",json!({"work_order":order})).await;
            assert_eq!(frozen["snapshot"],first["definition_snapshot"]);
            let impact=business(&peer,run,"assess_engineering_change",json!({"work_order":order})).await;
            assert_eq!(impact["changed"],json!(["item","bom","route","inspection_plan"]),"{impact}");
            let mut inspection=json!({"inspection_id":"QC-OLD","work_order":order,"specification_version":"QA@2",
                "expected_cursor":cursor().await,"idempotency_key":"inspection"});
            assert_eq!(invoke("create_inspection",inspection.clone()).await["code"],"INSPECTION_PLAN_SNAPSHOT_MISMATCH");
            inspection["specification_version"]=json!("QA@1");
            assert_eq!(invoke("create_inspection",inspection).await["inspection"]["specification_version"],"QA@1");
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p9b_01_receipt_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("inventory.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(WAIT, async {
        for (scenario,version) in [("cnc",24),("assembly",23)] {
            let open=async || call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            let opened=open().await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            let write=async |name:&str,key:&str,mut args:Value| {
                args["expected_cursor"]=call(&client,"get_run",json!({"run_id":run})).await["cursor"].clone();
                args["idempotency_key"]=json!(key);
                invoke(name,args).await
            };
            let draft=|id:&str,amount:&str,pending| json!({"receipt_id":id,"item_id":"WIRE",
                "revision":1,"quantity":amount,"requires_inspection":pending});
            let track=|id:&str,lot:&str,location:&str|json!({"receipt_id":id,"lot_id":lot,
                "supplier_lot":"SUP-1","location":location});
            assert_eq!(invoke("list_stock_locations",json!({})).await["locations"],json!(["RAW-01","RAW-02"]));
            assert_eq!(write("create_item","item",json!({"item_id":"WIRE","base_unit":"m"})).await["ok"],true);
            assert_eq!(write("create_item_revision","revision",json!({"item_id":"WIRE","revision":1,"name":"Wire"})).await["ok"],true);
            assert_eq!(write("create_receipt","receipt-a",draft("RC-A","1.25",true)).await["code"],"ITEM_REVISION_NOT_PUBLISHED");
            assert_eq!(write("activate_revision","active",json!({"revision_type":"item","item_id":"WIRE","revision":1})).await["ok"],true);
            assert_eq!(write("create_receipt","precision",draft("RC-A","1.0001",true)).await["field"],"quantity");
            assert_eq!(write("create_receipt","receipt-a",draft("RC-A","1.250",true)).await["receipt"]["quantity"],"1.25");
            assert_eq!(write("create_receipt","receipt-b",draft("RC-B","2.005",false)).await["receipt"]["status"],"draft");
            assert_eq!(write("post_receipt","post-a",json!({"receipt_id":"RC-A"})).await["code"],"RECEIPT_TRACKING_REQUIRED");
            assert_eq!(write("assign_receipt_tracking","track-a",track("RC-A","LOT-A","RAW-03")).await["code"],"LOCATION_NOT_FOUND");
            assert_eq!(write("assign_receipt_tracking","track-a",track("RC-A","LOT-A","RAW-01")).await["receipt"]["status"],"tracked");
            assert_eq!(write("assign_receipt_tracking","duplicate",track("RC-B","LOT-A","RAW-02")).await["code"],"LOT_ALREADY_ASSIGNED");
            assert_eq!(write("assign_receipt_tracking","track-b",track("RC-B","LOT-B","RAW-02")).await["ok"],true);
            assert_eq!(invoke("get_lot",json!({"lot_id":"LOT-A"})).await["code"],"LOT_NOT_FOUND");
            assert_eq!(invoke("get_stock_balance",json!({"item_id":"WIRE"})).await["balance"]["on_hand"],"0");
            let args=json!({"receipt_id":"RC-A","expected_cursor":7,"idempotency_key":"post-a"});
            let (peer,_child)=connect_mode(&db,"0",true).await;
            let (first,replay)=tokio::join!(invoke("post_receipt",args.clone()),business(&peer,run,"post_receipt",args));
            assert_eq!(first,replay);
            assert_eq!(first["receipt"]["availability"],"pending_inspection","{first}");
            assert_eq!(write("post_receipt","post-a-again",json!({"receipt_id":"RC-A"})).await["code"],"RECEIPT_ALREADY_POSTED");
            assert_eq!(write("post_receipt","post-b",json!({"receipt_id":"RC-B"})).await["receipt"]["availability"],"available");
            let stock=business(&peer,run,"get_stock_balance",json!({"item_id":"WIRE","revision":1})).await;
            assert_eq!(stock["balance"]["on_hand"],"3.255");
            assert_eq!(stock["balance"]["available"],"2.005");
            assert_eq!(stock["balance"]["pending_inspection"],"1.25");
            let location=invoke("get_stock_balance",json!({"item_id":"WIRE","location":"RAW-01"})).await;
            assert_eq!(location["balance"]["available"],"0");
            let page=invoke("list_lots",json!({"limit":1})).await;
            assert_eq!(page["lots"][0]["lot_id"],"LOT-A");
            let next=invoke("list_lots",json!({"limit":1,"after_receipt_id":page["next_after_receipt_id"]})).await;
            assert_eq!(next["lots"][0]["lot_id"],"LOT-B");
            assert!(next["next_after_receipt_id"].is_null());
            let movements=invoke("list_inventory_movements",json!({"item_id":"WIRE"})).await;
            assert_eq!(movements["movements"].as_array().unwrap().len(),2);
            assert_eq!(movements["movements"][0],first["receipt"]);
            let isolated=open().await;
            assert_eq!(business(&peer,&isolated["run_id"],"get_lot",json!({"lot_id":"LOT-A"})).await["code"],"LOT_NOT_FOUND");
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p9b_02_receipt_quality_and_requirements() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("inventory.sqlite3"), "0", true).await;
    timeout(Duration::from_secs(30), async {
        for (scenario,version,order,needed) in [("cnc",25,"WO-1","25"),("assembly",24,"WO-E","2.5")] {
            let opened=call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            let cursor=async || call(&client,"get_run",json!({"run_id":run})).await["cursor"].clone();
            let write=async |name:&str,key:&str,mut args:Value| {
                args["expected_cursor"]=cursor().await;
                args["idempotency_key"]=json!(key);
                invoke(name,args).await
            };
            let apply=async |name:&str,key:&str,args| {
                let result=write(name,key,args).await;
                assert_eq!(result["ok"],true,"{name}: {result}");
                result
            };
            let item=|id:&str,revision| json!({"item_id":id,"revision":revision});
            let demand=|| invoke("get_material_requirements",json!({"work_order":order}));
            assert_eq!(demand().await["code"],"ORDER_SNAPSHOT_NOT_FOUND");
            for (id,unit) in [("FRAME","each"),("SUB","each"),("WIRE","m")] {
                apply("create_item",id,json!({"item_id":id,"base_unit":unit})).await;
                apply("create_item_revision",&format!("draft-{id}"),json!({"item_id":id,"revision":1,"name":id})).await;
                apply("activate_revision",&format!("active-{id}"),json!({"revision_type":"item","item_id":id,"revision":1})).await;
            }
            for (parent,components) in [
                ("SUB",json!({"WIRE":{"revision":1,"quantity":1.25,"unit":"m"}})),
                ("FRAME",json!({"SUB":{"revision":1,"quantity":2,"unit":"each","expand_bom":true}})),
            ] {
                apply("create_bom_revision",&format!("bom-{parent}"),item(parent,1)).await;
                apply("set_bom_components",&format!("components-{parent}"),json!({"item_id":parent,"revision":1,"components":components})).await;
                apply("activate_revision",&format!("active-bom-{parent}"),json!({"revision_type":"bom","item_id":parent,"revision":1})).await;
            }
            apply("create_route_revision","route",item("FRAME",1)).await;
            apply("set_route_operations","operations",json!({"item_id":"FRAME","revision":1,"operations":{"build":{"work_center":"CELL-A","predecessors":[]}}})).await;
            apply("activate_revision","active-route",json!({"revision_type":"route","item_id":"FRAME","revision":1})).await;
            apply("create_inspection_plan_revision","plan",json!({"plan_id":"QA","revision":1,"characteristics":{"width":{"unit":"mm","lower_limit":1,"upper_limit":2}}})).await;
            apply("activate_inspection_plan_revision","active-plan",json!({"plan_id":"QA","revision":1})).await;
            let mut release=json!({"work_order":order,"definition_selection":{"item_id":"FRAME","inspection_plan_id":"QA"}});
            let readiness=invoke("get_release_readiness",release.clone()).await;
            assert_eq!(readiness["ready"],true,"{readiness}");
            release["snapshot_fingerprint"]=readiness["definition_snapshot"]["fingerprint"].clone();
            apply("release_work_order","release",release).await;
            apply("create_item_revision","wire2",json!({"item_id":"WIRE","revision":2,"name":"Wire next"})).await;
            apply("activate_revision","active-wire2",json!({"revision_type":"item","item_id":"WIRE","revision":2})).await;
            for (id,lot,revision,quantity,inspect) in [("RC-1","LOT-1",1,"2",true),("RC-2","LOT-2",2,"9",false)] {
                apply("create_receipt",id,json!({"receipt_id":id,"item_id":"WIRE","revision":revision,
                    "quantity":quantity,"requires_inspection":inspect})).await;
                apply("assign_receipt_tracking",lot,json!({"receipt_id":id,"lot_id":lot,"supplier_lot":"SUP-1","location":"RAW-01"})).await;
                apply("post_receipt",&format!("post-{id}"),json!({"receipt_id":id})).await;
            }
            let available=||invoke("get_material_availability",item("WIRE",1));
            assert_eq!(available().await["balance"]["available"],"0");
            assert_eq!(demand().await["requirements"][0]["required"],needed);
            assert_eq!(demand().await["requirements"][0]["shortage"],needed);
            let inspect=async |id:&str,value| {
                apply("create_inspection",id,json!({"work_order":order,"inspection_id":id,"specification_version":"QA@1","receipt_id":"RC-1"})).await;
                apply("record_measurement",&format!("measure-{id}"),json!({"inspection_id":id,"characteristic":"width",
                    "value":value,"unit":"mm","lower_limit":1,"upper_limit":2})).await;
                apply("complete_inspection",&format!("finish-{id}"),json!({"inspection_id":id})).await
            };
            let disposition=|id:&str|json!({"receipt_id":"RC-1","inspection_id":id});
            assert_eq!(inspect("bad",3).await["inspection"]["status"],"failed");
            assert_eq!(write("release_receipt_inspection","release-stock",disposition("bad")).await["code"],"RECEIPT_INSPECTION_NOT_PASSED");
            assert_eq!(inspect("good",2).await["inspection"]["status"],"passed");
            apply("create_receipt","rc3",json!({"receipt_id":"RC-3","item_id":"WIRE","revision":2,
                "quantity":"1","requires_inspection":true})).await;
            apply("assign_receipt_tracking","track-rc3",json!({"receipt_id":"RC-3","lot_id":"LOT-3",
                "supplier_lot":"SUP-2","location":"RAW-02"})).await;
            apply("post_receipt","post-rc3",json!({"receipt_id":"RC-3"})).await;
            assert_eq!(write("release_receipt_inspection","foreign-evidence",json!({"receipt_id":"RC-3","inspection_id":"good"})).await["code"],"RECEIPT_INSPECTION_NOT_PASSED");
            let mut approved=disposition("good");
            approved["expected_cursor"]=cursor().await;
            approved["idempotency_key"]=json!("release-stock");
            let first=invoke("release_receipt_inspection",approved.clone()).await;
            assert_eq!(first["receipt"]["availability"],"available","{first}");
            assert_eq!(first["receipt"]["released_inspection_id"],"good");
            assert_eq!(invoke("release_receipt_inspection",approved).await,first);
            assert_eq!(available().await["balance"]["on_hand"],"2");
            let requirements=demand().await;
            assert_eq!(requirements["requirements"][0],json!({"item_id":"WIRE","revision":1,"unit":"m",
                "required":needed,"available":"2","shortage":if scenario=="cnc" {"23"} else {"0.5"}}),"{requirements}");
            assert_eq!(invoke("get_lot",json!({"lot_id":"LOT-1"})).await["lot"]["released_cursor"],first["cursor"]);
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p9c_01_reservation_contention_and_picking() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("inventory.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    timeout(Duration::from_secs(30), async {
        for (scenario,version,orders) in [("cnc",26,["WO-1","WO-2"]),("assembly",25,["WO-E","WO-L"])] {
            let opened=call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            let cursor=async || call(&client,"get_run",json!({"run_id":run})).await["cursor"].clone();
            let write=async |name:&str,key:&str,mut args:Value| {
                args["expected_cursor"]=cursor().await;
                args["idempotency_key"]=json!(key);
                invoke(name,args).await
            };
            let apply=async |name:&str,key:&str,args| {
                let result=write(name,key,args).await;
                assert_eq!(result["ok"],true,"{name}: {result}");
                result
            };
            for (name,args) in [
                ("create_item",json!({"item_id":"FRAME","base_unit":"each"})),
                ("create_item",json!({"item_id":"WIRE","base_unit":"m"})),
                ("create_item_revision",json!({"item_id":"FRAME","revision":1,"name":"Frame"})),
                ("create_item_revision",json!({"item_id":"WIRE","revision":1,"name":"Wire"})),
                ("activate_revision",json!({"revision_type":"item","item_id":"FRAME","revision":1})),
                ("activate_revision",json!({"revision_type":"item","item_id":"WIRE","revision":1})),
                ("create_bom_revision",json!({"item_id":"FRAME","revision":1})),
                ("set_bom_components",json!({"item_id":"FRAME","revision":1,"components":{"WIRE":{"revision":1,"quantity":2,"unit":"m"}}})),
                ("activate_revision",json!({"revision_type":"bom","item_id":"FRAME","revision":1})),
                ("create_route_revision",json!({"item_id":"FRAME","revision":1})),
                ("set_route_operations",json!({"item_id":"FRAME","revision":1,"operations":{"build":{"work_center":"CELL-A","predecessors":[]}}})),
                ("activate_revision",json!({"revision_type":"route","item_id":"FRAME","revision":1})),
                ("create_inspection_plan_revision",json!({"plan_id":"QA","revision":1,"characteristics":{"width":{"unit":"mm","lower_limit":1,"upper_limit":2}}})),
                ("activate_inspection_plan_revision",json!({"plan_id":"QA","revision":1})),
            ].into_iter().enumerate().map(|(i,(name,args))| (format!("setup-{i}"),(name,args))) {
                apply(args.0,&name,args.1).await;
            }
            for order in orders {
                let mut args=json!({"work_order":order,"definition_selection":{"item_id":"FRAME","inspection_plan_id":"QA"}});
                let readiness=invoke("get_release_readiness",args.clone()).await;
                assert_eq!(readiness["ready"],true,"{readiness}");
                args["snapshot_fingerprint"]=readiness["definition_snapshot"]["fingerprint"].clone();
                apply("release_work_order",order,args).await;
            }
            apply("create_item_revision","wire2",json!({"item_id":"WIRE","revision":2,"name":"Wire next"})).await;
            apply("activate_revision","wire2-active",json!({"revision_type":"item","item_id":"WIRE","revision":2})).await;
            for (receipt,lot,revision,pending) in [("RC-A","LOT-A",1,false),("RC-B","LOT-B",1,true),("RC-C","LOT-C",2,false)] {
                apply("create_receipt",receipt,json!({"receipt_id":receipt,"item_id":"WIRE","revision":revision,"quantity":"2","requires_inspection":pending})).await;
                apply("assign_receipt_tracking",lot,json!({"receipt_id":receipt,"lot_id":lot,"location":"RAW-02","supplier_lot":"SUP-1"})).await;
                apply("post_receipt",&format!("post-{receipt}"),json!({"receipt_id":receipt})).await;
            }
            let reserve=|id:&str,order:&str,lot:&str,quantity:&str| json!({"reservation_id":id,"work_order":order,"lot_id":lot,"quantity":quantity});
            assert_eq!(write("reserve_material","pending",reserve("R-P",orders[0],"LOT-B","1")).await["code"],"LOT_PENDING_INSPECTION");
            assert_eq!(write("reserve_material","wrong-version",reserve("R-W",orders[0],"LOT-C","1")).await["code"],"MATERIAL_NOT_REQUIRED");
            let current=cursor().await;
            let mut a=reserve("R-A",orders[0],"LOT-A","1.5");
            let mut b=reserve("R-B",orders[1],"LOT-A","1.5");
            for (args,key) in [(&mut a,"a"),(&mut b,"b")] {
                args["expected_cursor"]=current.clone();
                args["idempotency_key"]=json!(key);
            }
            let (peer,_child)=connect_mode(&db,"0",true).await;
            let (first,second)=tokio::join!(invoke("reserve_material",a.clone()),business(&peer,run,"reserve_material",b.clone()));
            let (winner,winner_args,mut loser_args,loser)=if first["ok"]==true {
                (first,a,b,second)
            } else {(second,b,a,first)};
            assert_eq!(winner["reservation"]["status"],"reserved","{winner}");
            assert_eq!(loser["code"],"VERSION_CONFLICT","{loser}");
            loser_args["expected_cursor"]=cursor().await;
            assert_eq!(invoke("reserve_material",loser_args).await["code"],"LOT_AVAILABLE_QUANTITY_EXCEEDED");
            let id=&winner["reservation"]["reservation_id"];
            let stock=||invoke("get_stock_balance",json!({"item_id":"WIRE","revision":1,"location":"RAW-02"}));
            assert_eq!(stock().await["balance"]["reserved"],"1.5");
            assert_eq!(stock().await["balance"]["available"],"0.5");
            let requirement=invoke("get_material_requirements",json!({"work_order":winner["reservation"]["work_order"]})).await;
            assert_eq!(requirement["requirements"][0]["reserved"],"1.5");
            if scenario=="assembly" {
                let order=winner["reservation"]["work_order"].as_str().unwrap();
                assert_eq!(write("reserve_material","excess-demand",reserve("R-X",order,"LOT-A","0.6")).await["code"],"ORDER_REQUIREMENT_EXCEEDED");
            }
            assert_eq!(apply("pick_material","pick",json!({"reservation_id":id})).await["reservation"]["status"],"picked");
            assert_eq!(write("release_reservation","early-release",json!({"reservation_id":id})).await["code"],"RESERVATION_STATE_INVALID");
            assert_eq!(stock().await["balance"]["on_hand"],"4");
            apply("unpick_material","unpick",json!({"reservation_id":id})).await;
            apply("release_reservation","release",json!({"reservation_id":id})).await;
            assert_eq!(stock().await["balance"]["available"],"2");
            assert_eq!(invoke("reserve_material",winner_args).await,winner);
            let list=business(&peer,run,"list_reservations",json!({"lot_id":"LOT-A"})).await;
            assert_eq!(list["reservations"][0]["status"],"released");
        }
    }).await.unwrap();
}

#[tokio::test]
async fn p9c_02_issue_to_operation() {
    operation_issue_scenarios(&[
        ("cnc", 27, "WO-1", "machining", "MACH-01"),
        ("assembly", 26, "WO-E", "build", "CELL-A"),
    ])
    .await;
}

#[tokio::test]
async fn p9c_04_record_issued_report_inputs() {
    operation_issue_scenarios(&[("cnc", 28, "WO-1", "machining", "MACH-01")]).await;
}

#[tokio::test]
async fn p9c_06_return_unused_material() {
    operation_issue_scenarios(&[("cnc", 29, "WO-1", "machining", "MACH-01")]).await;
}

#[tokio::test]
async fn p9c_08_stock_transfer() {
    operation_issue_scenarios(&[("cnc", 30, "WO-1", "machining", "MACH-01")]).await;
}

#[tokio::test]
async fn p9c_10_stock_transfer_reversal() {
    operation_issue_scenarios(&[("cnc", 31, "WO-1", "machining", "MACH-01")]).await;
}

#[tokio::test]
async fn p9c_12_receipt_reversal() {
    operation_issue_scenarios(&[("cnc", 32, "WO-1", "machining", "MACH-01")]).await;
}

#[tokio::test]
async fn p9c_14_operation_material_reversals() {
    operation_issue_scenarios(&[("cnc", 33, "WO-1", "machining", "MACH-01")]).await;
}

#[test]
fn p9c_16_assembly_material_reconciliation() {
    run_assembly_material_scenario(27);
}

#[test]
fn p9d_30_assembly_shared_closed_loop() {
    run_assembly_material_scenario(29);
}

fn run_assembly_material_scenario(version: u64) {
    // The inventory and quality flows compose large futures in debug builds.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let scenarios = [("assembly", version, "WO-E", "build", "CELL-A")];
                    let flow = operation_issue_scenarios(&scenarios);
                    if version == 29 {
                        capture_p9d_evidence("p9d-assembly-closure.json", flow).await;
                    } else {
                        flow.await;
                    }
                });
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn p9c_18_partial_lot_transfers() {
    // The shared inventory and quality flow composes large futures in debug builds.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(operation_issue_scenarios(&[
                    ("cnc", 34, "WO-1", "machining", "MACH-01"),
                    ("assembly", 28, "WO-E", "build", "CELL-A"),
                ]));
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn partial_lot_transfer(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    operation: &str,
    center: &str,
) {
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["idempotency_key"] = json!(key);
        args["expected_cursor"] = cursor().await;
        invoke(name, args).await
    };
    let apply = async |name: &str, key: &str, args| {
        let result = write(name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    let stock = async |location: &str| {
        invoke(
            "get_stock_balance",
            json!({"item_id":"WIRE","location":location}),
        )
        .await["balance"]
            .clone()
    };
    let draft = json!({"transfer_id":"TR-1","lot_id":"LOT-1","child_lot_id":"LOT-2","quantity":"0.75",
        "source_location":"RAW-02","destination_location":"RAW-01","reason":"split stock"});
    let post = json!({"transfer_id":"TR-1"});
    let reversal = json!({"movement_type":"transfer","movement_id":"TR-1","reversal_id":"TR-2","reason":"correct location"});
    apply("create_stock_transfer", "draft-split", draft.clone()).await;
    assert_eq!(stock("RAW-02").await["on_hand"], "2");
    assert_eq!(
        invoke("get_lot", json!({"lot_id":"LOT-2"})).await["code"],
        "LOT_NOT_FOUND"
    );
    apply(
        "reserve_material",
        "reserve-parent",
        json!({"reservation_id":"RS-1","work_order":order,"lot_id":"LOT-1","quantity":"1.5"}),
    )
    .await;
    let before = cursor().await;
    assert_eq!(
        write("post_stock_transfer", "occupied", post.clone()).await["code"],
        "LOT_AVAILABLE_QUANTITY_EXCEEDED"
    );
    assert_eq!(cursor().await, before);
    apply(
        "release_reservation",
        "release-parent",
        json!({"reservation_id":"RS-1"}),
    )
    .await;
    apply(
        "reserve_material",
        "reserve-remainder",
        json!({"reservation_id":"RS-2","work_order":order,"lot_id":"LOT-1","quantity":"1"}),
    )
    .await;
    let moved = apply("post_stock_transfer", "posted-split", post).await;
    assert_eq!(moved["transfer"]["child_lot_id"], "LOT-2");
    assert_eq!(stock("RAW-02").await["on_hand"], "1.25");
    assert_eq!(stock("RAW-01").await["on_hand"], "0.75");
    assert_eq!(stock("RAW-02").await["reserved"], "1");
    let child = invoke("get_lot", json!({"lot_id":"LOT-2"})).await;
    assert_eq!(child["lot"]["parent_lot_id"], "LOT-1");
    assert_eq!(child["lot"]["receipt_id"], "RC-1");
    let page = invoke("list_lots", json!({"include_split_lots":true,"limit":1})).await;
    assert_eq!(page["next_after_lot_id"], "LOT-1");
    assert_eq!(
        invoke(
            "list_lots",
            json!({"include_split_lots":true,"after_lot_id":"LOT-1"})
        )
        .await["lots"],
        json!([child["lot"]])
    );
    assert_eq!(
        invoke(
            "list_inventory_movements",
            json!({"movement_type":"receipt"})
        )
        .await["movements"][0]["quantity"],
        "2"
    );
    apply(
        "reserve_material",
        "reserve-child",
        json!({"reservation_id":"RS-3","work_order":order,"lot_id":"LOT-2","quantity":"0.5"}),
    )
    .await;
    assert_eq!(
        write(
            "reverse_inventory_movement",
            "child-committed",
            reversal.clone()
        )
        .await["code"],
        "LOT_COMMITTED"
    );
    apply(
        "release_reservation",
        "release-child",
        json!({"reservation_id":"RS-3"}),
    )
    .await;
    let reversed = apply("reverse_inventory_movement", "reverse-split", reversal).await;
    assert_eq!(reversed["transfer"]["reverses_transfer_id"], "TR-1");
    assert_eq!(stock("RAW-02").await["on_hand"], "2");
    assert_eq!(stock("RAW-01").await["on_hand"], "0");
    assert_eq!(
        invoke("get_lot", json!({"lot_id":"LOT-2"})).await["code"],
        "LOT_NOT_FOUND"
    );
    let mut draft = draft;
    draft["transfer_id"] = json!("TR-3");
    draft["child_lot_id"] = json!("LOT-3");
    apply("create_stock_transfer", "draft-second", draft).await;
    apply(
        "post_stock_transfer",
        "post-second",
        json!({"transfer_id":"TR-3"}),
    )
    .await;
    apply(
        "reserve_material",
        "reserve-issued-child",
        json!({"reservation_id":"RS-4","work_order":order,"lot_id":"LOT-3","quantity":"0.5"}),
    )
    .await;
    apply(
        "pick_material",
        "pick-child",
        json!({"reservation_id":"RS-4"}),
    )
    .await;
    apply(
        "dispatch_operation",
        "dispatch-child",
        json!({"work_order":order,"operation":operation,"work_center":center}),
    )
    .await;
    let issue = apply(
        "issue_material_to_operation",
        "issue-child",
        json!({"reservation_id":"RS-4","operation":operation}),
    )
    .await;
    assert_eq!(issue["reservation"]["location"], "RAW-01");
    assert_eq!(stock("RAW-01").await["on_hand"], "0.25");
    assert_eq!(write("reverse_inventory_movement","dependent-child",json!({"movement_type":"transfer","movement_id":"TR-3","reversal_id":"TR-4","reason":"correct location"})).await["code"],"TRANSFER_HAS_DEPENDENCIES");
}

async fn assembly_material_reconciliation(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    operation: &str,
    center: &str,
    closed_loop: bool,
) {
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] = cursor().await;
        args["idempotency_key"] = json!(key);
        invoke(name, args).await
    };
    let apply = async |name: &str, key: &str, args| {
        let result = write(name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    let build = json!({"work_order":order,"operation":operation});
    let reservation = json!({"reservation_id":"RS-1"});
    apply(
        "dispatch_operation",
        "dispatch-assembly",
        json!({"work_order":order,"operation":operation,"work_center":center}),
    )
    .await;
    assert_eq!(
        write("start_operation", "start-unissued", build.clone()).await["code"],
        "MATERIAL_NOT_ISSUED"
    );
    apply(
        "reserve_material",
        "reserve-assembly",
        json!({"reservation_id":"RS-1","work_order":order,"lot_id":"LOT-1","quantity":"2"}),
    )
    .await;
    apply("pick_material", "pick-assembly", reservation.clone()).await;
    apply(
        "issue_material_to_operation",
        "issue-assembly",
        json!({"reservation_id":"RS-1","operation":operation}),
    )
    .await;
    apply("start_operation", "start-assembly", build.clone()).await;
    let mut report = json!({"work_order":order,"operation":operation,"quantity":1,"material_inputs":{"RS-1":"1"}});
    let before = cursor().await;
    assert_eq!(
        write("post_operation_report", "insufficient", report.clone()).await["code"],
        "MATERIAL_INPUTS_INCOMPLETE"
    );
    assert_eq!(cursor().await, before);
    report["material_inputs"]["RS-1"] = json!("2");
    let actual = apply("post_operation_report", "report-assembly", report.clone()).await;
    let stock = |location| {
        invoke(
            "get_stock_balance",
            json!({"item_id":"WIRE","location":location}),
        )
    };
    assert_eq!(stock("RAW-02").await["balance"]["on_hand"], "0");
    let undo_issue = json!({"movement_type":"issue","movement_id":"RS-1","reversal_id":"REV-I","reason":"incorrect issue"});
    assert_eq!(
        write(
            "reverse_inventory_movement",
            "blocked-issue",
            undo_issue.clone()
        )
        .await["code"],
        "MOVEMENT_HAS_DEPENDENCIES"
    );
    assert_eq!(
        write(
            "return_unused_material",
            "blocked-return",
            json!({"reservation_id":"RS-1","movement_id":"RET-1","quantity":"1","reason":"unused"})
        )
        .await["code"],
        "RETURN_EXCEEDS_UNUSED_QUANTITY"
    );
    let trace = invoke("assembly_trace", json!({"subject":"LOT-1"})).await;
    assert_eq!(
        trace["links"][0]["material_inputs"],
        actual["report"]["material_inputs"]
    );
    apply(
        "reverse_operation_report",
        "reverse-assembly-report",
        json!({"work_order":order,"report_id":actual["report"]["id"],"reason":"correct input"}),
    )
    .await;
    assert_eq!(
        invoke("assembly_trace", json!({"subject":"LOT-1"})).await["links"],
        json!([])
    );
    apply(
        "return_unused_material",
        "return-assembly",
        json!({"reservation_id":"RS-1","movement_id":"RET-1","quantity":"1","reason":"unused"}),
    )
    .await;
    assert_eq!(stock("RAW-02").await["balance"]["on_hand"], "1");
    apply("reverse_inventory_movement","reverse-assembly-return",json!({"movement_type":"return","movement_id":"RET-1","reversal_id":"REV-R","reason":"incorrect return"})).await;
    apply(
        "reverse_inventory_movement",
        "reverse-assembly-issue",
        undo_issue,
    )
    .await;
    assert_eq!(stock("RAW-02").await["balance"]["on_hand"], "2");
    apply(
        "create_stock_transfer",
        "draft-assembly",
        json!({"transfer_id":"TR-1","lot_id":"LOT-1",
        "source_location":"RAW-02","destination_location":"RAW-01","reason":"reposition"}),
    )
    .await;
    apply(
        "post_stock_transfer",
        "move-assembly",
        json!({"transfer_id":"TR-1"}),
    )
    .await;
    assert_eq!(stock("RAW-01").await["balance"]["on_hand"], "2");
    apply("reverse_inventory_movement","reverse-assembly-transfer",json!({"movement_type":"transfer","movement_id":"TR-1","reversal_id":"TR-2","reason":"incorrect move"})).await;
    assert_eq!(stock("RAW-02").await["balance"]["on_hand"], "2");
    let journals = invoke(
        "list_inventory_movements",
        json!({"movement_type":"operation_reversal"}),
    )
    .await;
    assert_eq!(journals["movements"].as_array().unwrap().len(), 2);
    apply(
        "reserve_material",
        "reserve-assembly-again",
        json!({"reservation_id":"RS-2","work_order":order,"lot_id":"LOT-1","quantity":"2"}),
    )
    .await;
    apply(
        "pick_material",
        "pick-assembly-again",
        json!({"reservation_id":"RS-2"}),
    )
    .await;
    apply(
        "issue_material_to_operation",
        "issue-assembly-again",
        json!({"reservation_id":"RS-2","operation":operation}),
    )
    .await;
    report["material_inputs"] = json!({"RS-2":"2"});
    apply("post_operation_report", "report-assembly-again", report).await;
    apply("complete_operation", "complete-assembly", build).await;
    if closed_loop {
        let forward = invoke(
            "trace_lot_forward",
            json!({"lot_id":"LOT-1","work_order":order}),
        )
        .await;
        let edges = forward["edges"].as_array().unwrap();
        assert_eq!(
            edges
                .iter()
                .filter(|edge| edge["kind"] == "material_input"
                    && edge["status"] == "active"
                    && edge["reservation_id"] == "RS-2")
                .count(),
            1
        );
        assert_eq!(
            edges
                .iter()
                .filter(|edge| edge["kind"] == "material_input"
                    && edge["status"] == "reversed"
                    && edge["reservation_id"] == "RS-1")
                .count(),
            1
        );
        let backward = invoke(
            "trace_serial_backward",
            json!({"serial_number":"UNIT-E-01"}),
        )
        .await;
        assert!(
            backward["edges"]
                .as_array()
                .unwrap()
                .iter()
                .any(|edge| edge["kind"] == "serial_output" && edge["status"] == "active")
        );
        assert_eq!(
            invoke(
                "trace_lot_forward",
                json!({"lot_id":"LOT-1","work_order":"WO-L"})
            )
            .await["edges"],
            json!([])
        );
        Box::pin(assembly_quality_close(client, run, order)).await;
    }
    assert_eq!(stock("RAW-02").await["balance"]["on_hand"], "0");
    apply("create_receipt","spare-receipt",json!({"receipt_id":"RC-2","item_id":"WIRE","revision":1,"quantity":"1","requires_inspection":false})).await;
    apply(
        "assign_receipt_tracking",
        "spare-track",
        json!({"receipt_id":"RC-2","lot_id":"LOT-2","supplier_lot":"SUP","location":"RAW-02"}),
    )
    .await;
    apply("post_receipt", "spare-post", json!({"receipt_id":"RC-2"})).await;
    apply("reverse_inventory_movement","reverse-assembly-receipt",json!({"movement_type":"receipt","movement_id":"RC-2","reversal_id":"REV-C","reason":"incorrect receipt"})).await;
    assert_eq!(stock("RAW-02").await["balance"]["on_hand"], "0");
    assert_eq!(
        invoke(
            "list_inventory_movements",
            json!({"movement_type":"receipt_reversal"})
        )
        .await["movements"][0]["receipt_id"],
        "RC-2"
    );
}

async fn assembly_quality_close(client: &RunningService<RoleClient, ()>, run: &Value, order: &str) {
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] = cursor().await;
        args["idempotency_key"] = json!(key);
        business(client, run, name, args).await
    };
    let header = json!({"work_order":order});
    assert_eq!(
        mes(
            client,
            run,
            "assembly_start_test",
            order,
            "start-final",
            json!({})
        )
        .await["ok"],
        true
    );
    let tick = advance(client, run, 10).await;
    assert_eq!(tick["ok"], true, "{tick}");
    let result = mes(
        client,
        run,
        "assembly_finish_test",
        order,
        "finish-final",
        json!({}),
    )
    .await;
    assert_eq!(result["state"]["phase"], "passed", "{result}");
    let inspect = async |id: &str, value: f64, prior: Option<&str>| {
        let mut args =
            json!({"work_order":order,"inspection_id":id,"specification_version":"QA@1"});
        if let Some(prior) = prior {
            args["reinspection_of"] = json!(prior);
        }
        assert_eq!(
            write("create_inspection", &format!("create-{id}"), args).await["ok"],
            true
        );
        assert_eq!(write("record_measurement", &format!("measure-{id}"),json!({"inspection_id":id,"characteristic":"width","unit":"mm","value":value,"lower_limit":1,"upper_limit":2})).await["ok"],true);
        write(
            "complete_inspection",
            &format!("finish-{id}"),
            json!({"inspection_id":id}),
        )
        .await
    };
    assert_eq!(
        inspect("FAIL", 3.0, None).await["inspection"]["status"],
        "failed"
    );
    let review = json!({"inspection_id":"FAIL","responsible":"QA-01","reason":"dimensional review","evidence":"LOG-1"});
    for (action, key) in [
        ("open_nonconformance", "open"),
        ("place_quality_hold", "hold"),
    ] {
        assert_eq!(write(action, key, review.clone()).await["ok"], true);
    }
    let before = cursor().await;
    for action in ["complete_work_order", "close_work_order"] {
        assert_eq!(
            write(action, action, header.clone()).await["code"],
            "QUALITY_HOLD"
        );
    }
    assert_eq!(
        mes(
            client,
            run,
            "assembly_deliver",
            order,
            "deliver-final",
            json!({})
        )
        .await["code"],
        "QUALITY_HOLD"
    );
    assert_eq!(cursor().await, before);
    assert_eq!(
        inspect("PASS", 1.5, Some("FAIL")).await["inspection"]["status"],
        "passed"
    );
    let mut disposition = review.clone();
    disposition["decision"] = json!("reinspection");
    disposition["reinspection_id"] = json!("PASS");
    assert_eq!(
        write("disposition_nonconformance", "dispose", disposition).await["ok"],
        true
    );
    assert_eq!(
        write("release_quality_hold", "release-hold", review).await["ok"],
        true
    );
    assert_eq!(
        write("complete_work_order", "complete", header.clone()).await["status"],
        "completed"
    );
    assert_eq!(
        mes(
            client,
            run,
            "assembly_deliver",
            order,
            "deliver-final",
            json!({})
        )
        .await["ok"],
        true
    );
    assert_eq!(
        write("close_work_order", "close", header).await["status"],
        "closed"
    );
}

#[tokio::test]
async fn p9d_01_reported_wip_output() {
    operation_issue_scenarios(&[("cnc", 35, "WO-1", "machining", "MACH-01")]).await;
}

async fn reported_wip_output(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    operation: &str,
) {
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["idempotency_key"] = json!(key);
        args["expected_cursor"] = cursor().await;
        let result = invoke(name, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    let read = |order| invoke("get_wip", json!({"work_order":order}));
    assert_eq!(read(order).await["lots"], json!([]));
    write(
        "start_operation",
        "start-wip",
        json!({"work_order":order,"operation":operation}),
    )
    .await;
    let mut report = json!({"work_order":order,"operation":operation,"quantity":1,
        "material_inputs":{"RS-1":"0.625"},"idempotency_key":"wip-report-1","expected_cursor":cursor().await});
    let posted = invoke("post_operation_report", report.clone()).await;
    assert_eq!(posted["ok"], true, "{posted}");
    assert_eq!(
        invoke("post_operation_report", report.clone()).await,
        posted
    );
    report["material_inputs"]["RS-1"] = json!("0.375");
    let second = write("post_operation_report", "wip-report-2", report).await;
    let first_id = posted["report"]["id"].as_str().unwrap();
    let second_id = second["report"]["id"].as_str().unwrap();
    let at = cursor().await;
    let page = invoke("get_wip", json!({"work_order":order,"limit":1})).await;
    assert_eq!(page["next_after_wip_id"], first_id);
    assert_eq!(
        page["lots"][0],
        json!({"wip_id":first_id,"report_id":first_id,"work_order":order,"source_operation":operation,
        "unit":"each","quantity":1,"status":"available","material_inputs":posted["report"]["material_inputs"],
        "serial_numbers":posted["report"]["serial_numbers"]})
    );
    let following = invoke(
        "get_wip",
        json!({"work_order":order,"after_wip_id":first_id}),
    )
    .await;
    assert_eq!(following["lots"][0]["wip_id"], second_id);
    assert!(following["next_after_wip_id"].is_null());
    assert_eq!(
        invoke("get_wip", json!({"work_order":"WO-2","wip_id":first_id})).await["code"],
        "WIP_NOT_FOUND"
    );
    assert_eq!(cursor().await, at);
    write(
        "reverse_operation_report",
        "reverse-wip",
        json!({"work_order":order,"report_id":second_id,"reason":"correct report"}),
    )
    .await;
    let reversed = invoke("get_wip", json!({"work_order":order,"wip_id":second_id})).await;
    assert_eq!(reversed["lots"][0]["status"], "reversed");
    assert_eq!(
        reversed["lots"][0]["material_inputs"],
        second["report"]["material_inputs"]
    );
    write(
        "create_inspection",
        "wip-qc",
        json!({"inspection_id":"WIP-QC","work_order":order,"specification_version":"QA@1"}),
    )
    .await;
    write(
        "record_measurement",
        "wip-measure",
        json!({"inspection_id":"WIP-QC","characteristic":"width","unit":"mm",
        "value":3,"lower_limit":1,"upper_limit":2}),
    )
    .await;
    write(
        "complete_inspection",
        "wip-failed",
        json!({"inspection_id":"WIP-QC"}),
    )
    .await;
    let current = read(order).await;
    assert_eq!(current["lots"][0]["blocking"], "QUALITY_HOLD");
    assert_eq!(current["lots"][0]["status"], "held");
    assert_eq!(current["lots"][1]["status"], "reversed");
    assert_eq!(
        invoke(
            "get_stock_balance",
            json!({"item_id":"WIRE","location":"RAW-02"})
        )
        .await["balance"]["on_hand"],
        "0.5"
    );
}

#[test]
fn p9d_02_move_and_consume_wip() {
    run_wip_scenario(36);
}

#[test]
fn p9d_06_reverse_wip_movement() {
    run_wip_scenario(38);
}

#[test]
fn p9d_10_reconcile_work_order() {
    run_wip_scenario(40);
}

#[test]
fn p9d_14_reconcile_finished_work_order() {
    run_wip_scenario(42);
}

#[test]
fn p9d_12_receive_finished_output() {
    run_wip_scenario(41);
}

#[test]
fn p9d_08_split_merge_wip() {
    run_wip_scenario(39);
}

#[test]
fn p9d_04_batch_serial_genealogy() {
    run_wip_scenario(37);
}

fn run_wip_scenario(version: u64) {
    run_wip_scenario_with_quality(version, None);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QualityCheckpoint {
    Output,
    Replenishment,
    CrossShop,
}

#[test]
fn p9d_18_replenish_after_reinspection() {
    run_wip_scenario_with_quality(42, Some(QualityCheckpoint::Replenishment));
}

#[test]
fn p9d_20_cross_shop_quality_scope() {
    run_wip_scenario_with_quality(42, Some(QualityCheckpoint::CrossShop));
}

#[test]
fn p9d_24_actual_input_lot_hold_scope() {
    run_wip_scenario(43);
}

#[test]
fn p9d_26_cross_source_wip() {
    run_wip_scenario(44);
}

#[test]
fn p9d_28_coating_handoff_and_quality_recovery() {
    run_wip_scenario_with_quality(45, Some(QualityCheckpoint::CrossShop));
}

#[test]
fn p9d_34_cnc_single_run_exit_evidence() {
    run_wip_scenario_with_quality(45, Some(QualityCheckpoint::Replenishment));
}

#[test]
fn p10_01_cnc_tool_setup_and_reassignment() {
    run_wip_scenario(46);
}

#[test]
fn p10_02_cnc_first_article_and_process_inspections() {
    run_wip_scenario(47);
}

#[test]
fn p10_04_cnc_recover_on_alternate_center() {
    run_wip_scenario(48);
}

#[test]
fn p10_06_cnc_operation_genealogy_closeout() {
    run_wip_scenario(49);
}

fn run_wip_scenario_with_quality(version: u64, quality_recovery: Option<QualityCheckpoint>) {
    // The full inventory, WIP and genealogy flow composes large debug-mode futures.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let scenarios = [("cnc", version, "WO-1", "machining", "MACH-01")];
                    let flow =
                        operation_issue_scenarios_with_quality(&scenarios, quality_recovery, false);
                    if version == 45 && quality_recovery == Some(QualityCheckpoint::Replenishment) {
                        capture_p9d_evidence("p9d-cnc-closure.json", flow).await;
                    } else {
                        flow.await;
                    }
                });
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn move_and_consume_wip(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    operation: &str,
    genealogy: bool,
    reversal: bool,
    version: u64,
    quality_recovery: Option<QualityCheckpoint>,
) {
    let legacy_reconciliation = version == 40;
    let partition = matches!(version, 39 | 40);
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["idempotency_key"] = json!(key);
        args["expected_cursor"] = cursor().await;
        invoke(name, args).await
    };
    let apply = async |name: &str, key: &str, args| {
        let result = write(name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    let prep = json!({"work_order":order,"operation":operation});
    let assembly = json!({"work_order":order,"operation":"assembly"});
    if genealogy || version >= 42 {
        let location = if version >= 42 { "RAW-01" } else { "RAW-02" };
        Box::pin(setup_genealogy_second_lot(
            client,
            run,
            order,
            operation,
            location,
            quality_recovery != Some(QualityCheckpoint::Replenishment),
        ))
        .await;
    }
    apply("start_operation", "start-source", prep.clone()).await;
    let machining_report = |quantity, amount| json!({"work_order":order,"operation":operation,"quantity":quantity,"material_inputs":{"RS-1":amount}});
    let reconcile = || invoke("reconcile_work_order", json!({"work_order":order}));
    if legacy_reconciliation {
        assert_eq!(reconcile().await["wip"]["machined"], 0);
    }
    let first = apply(
        "post_operation_report",
        "source1",
        machining_report(4, "0.5"),
    )
    .await;
    if version == 46 {
        assert_eq!(first["report"]["tool_setup"]["tool_id"], "CUT-B");
        assert_eq!(first["report"]["tool_setup"]["work_center"], "MACH-02");
        let replacement = json!({"work_order":order,"operation":operation,"tool_id":"CUT-B-SPARE","reason":"scheduled replacement"});
        let before = cursor().await;
        assert_eq!(
            write("set_operation_tool", "running-change", replacement.clone()).await["code"],
            "INVALID_STATE"
        );
        assert_eq!(cursor().await, before);
        let mut pause = prep.clone();
        pause["reason"] = json!("scheduled replacement");
        apply("pause_operation", "pause-for-tool", pause).await;
        apply("set_operation_tool", "mount-spare", replacement).await;
        apply("resume_operation", "resume-after-tool", prep.clone()).await;
    }
    let first_id = &first["report"]["id"];
    let mut movement = json!({"work_order":order,"wip_id":first_id,"destination_operation":"assembly","reason":"handoff"});
    assert_eq!(
        write("move_wip", "early", movement.clone()).await["code"],
        "WIP_DESTINATION_NOT_ELIGIBLE"
    );
    if legacy_reconciliation {
        apply(
            "return_unused_material",
            "return-before-assembly",
            json!({
                "reservation_id":"RS-1","movement_id":"RET-1","quantity":"0.25","reason":"surplus"
            }),
        )
        .await;
    }
    if quality_recovery == Some(QualityCheckpoint::Replenishment) {
        let issue = json!({"reservation_id":"RS-2","operation":operation});
        Box::pin(recover_quality(
            client,
            run,
            order,
            "issue_material_to_operation",
            &issue,
            QualityCheckpoint::Replenishment,
        ))
        .await;
        apply("issue_material_to_operation", "quality-recovered", issue).await;
    }
    let mut second_args = machining_report(6, if legacy_reconciliation { "0.75" } else { "1" });
    if genealogy || version >= 42 {
        second_args["material_inputs"] = json!({"RS-2":"1"});
    }
    let second = apply("post_operation_report", "source2", second_args).await;
    if version == 46 {
        assert_eq!(second["report"]["tool_setup"]["tool_id"], "CUT-B-SPARE");
        let reports = invoke("list_operation_reports", prep.clone()).await;
        assert_eq!(
            reports["reports"][0]["tool_setup"],
            first["report"]["tool_setup"]
        );
        assert_eq!(
            reports["reports"][1]["tool_setup"],
            second["report"]["tool_setup"]
        );
    }
    let second_id = &second["report"]["id"];
    if quality_recovery == Some(QualityCheckpoint::Replenishment) {
        let pedigree = invoke(
            "trace_serial_backward",
            json!({"serial_number":second["report"]["serial_numbers"][0]}),
        )
        .await;
        assert!(
            pedigree["edges"]
                .as_array()
                .unwrap()
                .iter()
                .any(|edge| edge["kind"] == "material_input"
                    && edge["source"]["id"] == "LOT-2"
                    && edge["reservation_id"] == "RS-2")
        );
        assert!(
            !pedigree["edges"]
                .as_array()
                .unwrap()
                .iter()
                .any(|edge| edge["kind"] == "material_input" && edge["source"]["id"] == "LOT-1")
        );
    }
    apply("complete_operation", "complete-source", prep).await;
    apply(
        "dispatch_operation",
        "dispatch-destination",
        json!({"work_order":order,"operation":"assembly","work_center":"ASM-01"}),
    )
    .await;
    let before = cursor().await;
    assert_eq!(
        write("start_operation", "no-wip", assembly.clone()).await["code"],
        "WIP_NOT_AT_OPERATION"
    );
    assert_eq!(cursor().await, before);
    let split_ids = if matches!(version, 44..=46) {
        let mut request = json!({"work_order":order,"source_wip_ids":[first_id,second_id],
            "reason":"stage machining outputs together"});
        request["expected_cursor"] = cursor().await;
        request["idempotency_key"] = json!("consolidate");
        let combined = invoke("consolidate_wip", request.clone()).await;
        assert_eq!(combined["ok"], true, "{combined}");
        assert_eq!(combined["serial_numbers"].as_array().unwrap().len(), 10);
        assert_eq!(invoke("consolidate_wip", request.clone()).await, combined);
        let before = cursor().await;
        assert_eq!(
            write("consolidate_wip", "reuse-source", request).await["code"],
            "WIP_NOT_AVAILABLE"
        );
        assert_eq!(cursor().await, before);
        let read = async |id: &Value| {
            invoke("get_wip", json!({"work_order":order,"wip_id":id})).await["lots"][0].clone()
        };
        assert_eq!(
            read(first_id).await["consolidated_into"],
            combined["wip_id"]
        );
        assert_eq!(read(second_id).await["status"], "consolidated");
        if version >= 45 {
            let before = cursor().await;
            let id = &combined["wip_id"];
            let split = json!({"work_order":order,"wip_id":id,
                    "selected_serial_numbers":first["report"]["serial_numbers"],"reason":"stage by origin"});
            assert_eq!(
                write("split_wip", "uncoated-split", split).await["code"],
                "COATING_REQUIRED"
            );
            let move_args = json!({"work_order":order,"wip_id":id,
                    "destination_operation":"assembly","reason":"handoff"});
            assert_eq!(
                write("move_wip", "uncoated-move", move_args).await["code"],
                "COATING_REQUIRED"
            );
            let mut coat = json!({"work_order":order,"wip_id":id,"work_center":"ASM-01","process_record":"COAT-1"});
            assert_eq!(
                write("complete_coating", "wrong-shop", coat.clone()).await["code"],
                "COATING_ROUTE_MISMATCH"
            );
            assert_eq!(cursor().await, before);
            coat["work_center"] = json!("COAT-01");
            coat["expected_cursor"] = before;
            coat["idempotency_key"] = json!("coat");
            let recorded = invoke("complete_coating", coat.clone()).await;
            assert_eq!(recorded["ok"], true, "{recorded}");
            assert_eq!(invoke("complete_coating", coat).await, recorded);
            assert_eq!(read(id).await["coating"], recorded["coating"]);
        }
        let split = apply(
            "split_wip",
            "separate-input-lots",
            json!({"work_order":order,
            "wip_id":combined["wip_id"],"selected_serial_numbers":first["report"]["serial_numbers"],
            "reason":"stage by origin"}),
        )
        .await;
        let selected = &split["partition"]["children"][0];
        let remaining = &split["partition"]["children"][1];
        assert_eq!(
            selected["serial_numbers"],
            first["report"]["serial_numbers"]
        );
        assert_eq!(
            remaining["serial_numbers"],
            second["report"]["serial_numbers"]
        );
        let selected_id = &selected["id"];
        let remaining_id = &remaining["id"];
        if version >= 45 {
            assert_eq!(
                read(selected_id).await["coating"]["process_record"],
                "COAT-1"
            );
            assert_eq!(
                read(remaining_id).await["coating"],
                read(selected_id).await["coating"]
            );
        }
        assert_eq!(read(selected_id).await["source_wip_ids"], json!([first_id]));
        assert_eq!(
            read(remaining_id).await["source_wip_ids"],
            json!([second_id])
        );
        let _ = apply(
            "hold_stock_lot",
            "hold-source",
            json!({"hold_id":"HQ-1","lot_id":"LOT-1","reason":"supplier review"}),
        )
        .await;
        assert_eq!(read(selected_id).await["blocking"], "MATERIAL_HELD");
        assert_eq!(read(remaining_id).await["status"], "available");
        let before = cursor().await;
        assert_eq!(
            write(
                "move_wip",
                "blocked-subset",
                json!({"work_order":order,"wip_id":selected_id,
            "destination_operation":"assembly","reason":"handoff"})
            )
            .await["code"],
            "MATERIAL_HELD"
        );
        assert_eq!(cursor().await, before);
        let _ = apply(
            "release_stock_lot_hold",
            "release-source",
            json!({"hold_id":"HQ-1","reason":"review cleared"}),
        )
        .await;
        let forward = invoke("trace_lot_forward", json!({"lot_id":"LOT-1","limit":100})).await;
        let edges = forward["edges"].as_array().unwrap();
        assert!(
            edges
                .iter()
                .any(|edge| edge["kind"] == "wip_merge"
                    && edge["target"]["id"] == combined["wip_id"])
        );
        assert!(
            edges
                .iter()
                .any(|edge| edge["kind"] == "wip_split" && edge["target"]["id"] == *selected_id)
        );
        assert!(
            !edges
                .iter()
                .any(|edge| edge["target"]["id"] == *remaining_id)
        );
        let backward = invoke(
            "trace_serial_backward",
            json!({"serial_number":remaining["serial_numbers"][0],"limit":100}),
        )
        .await;
        let edges = backward["edges"].as_array().unwrap();
        assert!(
            edges
                .iter()
                .any(|edge| edge["kind"] == "material_input" && edge["source"]["id"] == "LOT-2")
        );
        assert!(!edges.iter().any(|edge| edge["source"]["id"] == "LOT-1"));
        Some((selected_id.clone(), remaining_id.clone()))
    } else {
        None
    };
    let (first_id, second_id) = split_ids
        .as_ref()
        .map_or((first_id, second_id), |(first, second)| (first, second));
    movement["wip_id"] = first_id.clone();
    if partition {
        let mut split = json!({"work_order":order,"wip_id":second_id,"reason":"stage separate bins",
            "selected_serial_numbers":["UNKNOWN"]});
        let before = cursor().await;
        assert_eq!(
            write("split_wip", "unknown-serial", split.clone()).await["code"],
            "WIP_SERIAL_MISMATCH"
        );
        assert_eq!(cursor().await, before);
        split["selected_serial_numbers"] = json!([second["report"]["serial_numbers"][0]]);
        split["expected_cursor"] = before;
        split["idempotency_key"] = json!("split-second");
        let result = invoke("split_wip", split.clone()).await;
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(invoke("split_wip", split).await, result);
        assert_eq!(
            write(
                "move_wip",
                "move-split-parent",
                json!({"work_order":order,"wip_id":second_id,
            "destination_operation":"assembly","reason":"handoff"})
            )
            .await["code"],
            "WIP_NOT_AVAILABLE"
        );
        let child = &result["partition"]["children"][0]["id"];
        let sibling = &result["partition"]["children"][1]["id"];
        let read = async |id| {
            invoke("get_wip", json!({"work_order":order,"wip_id":id})).await["lots"][0].clone()
        };
        assert_eq!(read(second_id).await["status"], "split");
        assert_eq!(read(child).await["quantity"], 1);
        assert_eq!(read(sibling).await["quantity"], 5);
        let transfer = apply(
            "move_wip",
            "move-child",
            json!({"work_order":order,"wip_id":child,
            "destination_operation":"assembly","reason":"handoff"}),
        )
        .await;
        let mut merge = json!({"work_order":order,"wip_id":second_id,"reason":"recombine",
            "split_cursor":result["partition"]["split_cursor"]});
        assert_eq!(
            write("merge_wip", "merge-moved", merge.clone()).await["code"],
            "WIP_NOT_AVAILABLE"
        );
        apply("start_operation", "start-child-assembly", assembly.clone()).await;
        let child_report = apply(
            "post_operation_report",
            "consume-child",
            json!({"work_order":order,
            "operation":"assembly","quantity":1,"wip_inputs":[child]}),
        )
        .await;
        assert_eq!(
            child_report["report"]["serial_numbers"],
            read(child).await["serial_numbers"]
        );
        let withdraw = json!({"work_order":order,"wip_id":child,
            "movement_cursor":transfer["movement"]["cursor"],"reason":"return for consolidation"});
        assert_eq!(
            write(
                "reverse_wip_movement",
                "withdraw-consumed",
                withdraw.clone()
            )
            .await["code"],
            "WIP_ALREADY_CONSUMED"
        );
        apply(
            "reverse_operation_report",
            "reverse-child-report",
            json!({"work_order":order,
            "report_id":child_report["report"]["id"],"reason":"undo child assembly"}),
        )
        .await;
        apply("reverse_wip_movement", "withdraw-child", withdraw).await;
        merge["expected_cursor"] = cursor().await;
        merge["idempotency_key"] = json!("merge-siblings");
        let merged = invoke("merge_wip", merge.clone()).await;
        assert_eq!(merged["ok"], true, "{merged}");
        assert_eq!(invoke("merge_wip", merge.clone()).await, merged);
        assert_eq!(
            write("merge_wip", "merge-old", merge).await["code"],
            "WIP_SPLIT_NOT_ACTIVE"
        );
        assert_eq!(read(child).await["status"], "merged");
        assert_eq!(read(sibling).await["status"], "merged");
        assert_eq!(read(second_id).await["quantity"], 6);
        if legacy_reconciliation {
            let check = reconcile().await;
            assert_eq!(check["balanced"], true, "{check}");
            assert_eq!(
                check["wip"],
                json!({"machined":10,"at_source":10,"at_destination":0,"consumed":0,"assembly_reported":0})
            );
        }

        let edges = invoke(
            "list_genealogy_edges",
            json!({"work_order":order,"limit":100}),
        )
        .await;
        let edges = edges["edges"].as_array().unwrap();
        assert!(
            edges
                .iter()
                .any(|edge| edge["kind"] == "wip_split" && edge["target"]["id"] == *child)
        );
        assert!(
            edges
                .iter()
                .any(|edge| edge["kind"] == "wip_merge" && edge["source"]["id"] == *child)
        );
        assert!(edges.iter().any(|edge| edge["kind"] == "wip_consumption"
            && edge["source"]["id"] == *child
            && edge["status"] == "reversed"));
    }
    let mut wrong = movement.clone();
    wrong["destination_operation"] = json!("inspection");
    assert_eq!(
        write("move_wip", "skip", wrong).await["code"],
        "WIP_DESTINATION_NOT_ELIGIBLE"
    );
    apply(
        "hold_work_order",
        "hold",
        json!({"work_order":order,"reason":"supervisor hold"}),
    )
    .await;
    assert_eq!(
        write("move_wip", "held", movement.clone()).await["code"],
        "WORK_ORDER_HELD"
    );
    apply("resume_work_order", "resume", json!({"work_order":order})).await;
    movement["expected_cursor"] = cursor().await;
    movement["idempotency_key"] = json!("move-first");
    let moved = invoke("move_wip", movement.clone()).await;
    assert_eq!(moved["ok"], true, "{moved}");
    assert_eq!(invoke("move_wip", movement.clone()).await, moved);
    assert_eq!(
        write("move_wip", "duplicate", movement.clone()).await["code"],
        "WIP_NOT_AVAILABLE"
    );
    assert_eq!(
        write(
            "reverse_operation_report",
            "reverse-source",
            json!({"work_order":order,"report_id":first["report"]["id"],"reason":"incorrect source"})
        )
        .await["code"],
        "REPORT_HAS_DEPENDENCIES"
    );
    if !partition {
        apply("start_operation", "start-destination", assembly.clone()).await;
    }
    let mut report = json!({"work_order":order,"operation":"assembly","quantity":4});
    assert_eq!(
        write("post_operation_report", "missing", report.clone()).await["code"],
        "WIP_INPUTS_REQUIRED"
    );
    report["wip_inputs"] = json!([first_id, first_id]);
    assert_eq!(
        write("post_operation_report", "duplicates", report.clone()).await["code"],
        "INVALID_ARGUMENT"
    );
    report["wip_inputs"] = json!([second_id]);
    assert_eq!(
        write("post_operation_report", "not-moved", report.clone()).await["code"],
        "WIP_NOT_AT_OPERATION"
    );
    report["wip_inputs"] = json!([first_id]);
    report["quantity"] = json!(3);
    assert_eq!(
        write("post_operation_report", "wrong-quantity", report.clone()).await["code"],
        "WIP_QUANTITY_MISMATCH"
    );
    report["quantity"] = json!(4);
    let isolation = if version == 43 {
        let initial_stock = invoke(
            "get_stock_balance",
            json!({"item_id":"WIRE","location":"RAW-02"}),
        )
        .await;
        let mut hold = json!({"hold_id":"HQ-2","lot_id":"LOT-2","reason":"supplier review","idempotency_key":"hold-second","expected_cursor":cursor().await});
        let held = invoke("hold_stock_lot", hold.clone()).await;
        assert_eq!(held["held"], true, "{held}");
        assert_eq!(invoke("hold_stock_lot", hold.clone()).await, held);
        let results = invoke("get_wip", json!({"work_order":order})).await;
        let lots = results["lots"].as_array().unwrap();
        assert_eq!(
            lots.iter().find(|lot| lot["wip_id"] == *first_id).unwrap()["status"],
            "moved"
        );
        assert_eq!(
            lots.iter().find(|lot| lot["wip_id"] == *second_id).unwrap()["blocking"],
            "MATERIAL_HELD"
        );
        let mut blocked = movement.clone();
        blocked["wip_id"] = second_id.clone();
        let before = cursor().await;
        let blocked_move = write("move_wip", "hold-blocks-handoff", blocked).await;
        assert_eq!(blocked_move["code"], "MATERIAL_HELD");
        assert_eq!(cursor().await, before);
        hold["hold_id"] = json!("HQ-1");
        hold["lot_id"] = json!("LOT-1");
        let temporary = apply("hold_stock_lot", "hold-first", hold).await;
        assert_eq!(temporary["held"], true);
        assert_eq!(
            invoke("get_lot", json!({"lot_id":"LOT-1"})).await["lot"]["availability"],
            "held"
        );
        let blocked_reserve = write(
            "reserve_material",
            "frozen-reserve",
            json!({
                "reservation_id":"FROZEN-RS","work_order":order,"lot_id":"LOT-1","quantity":"0.25"
            }),
        )
        .await;
        assert_eq!(blocked_reserve["code"], "MATERIAL_HELD");

        let stock = invoke(
            "get_stock_balance",
            json!({"item_id":"WIRE","location":"RAW-02"}),
        )
        .await;
        assert_eq!(stock["balance"]["on_hand"], "0.5");
        assert_eq!(
            stock["balance"]["on_hand"],
            initial_stock["balance"]["on_hand"]
        );
        assert_eq!(stock["balance"]["held_unallocated"], "0.5");
        assert_eq!(stock["balance"]["available"], "0");
        assert_eq!(
            write("post_operation_report", "held-actual", report.clone()).await["code"],
            "MATERIAL_HELD"
        );
        let released = apply(
            "release_stock_lot_hold",
            "release-first",
            json!({"hold_id":"HQ-1","reason":"review cleared"}),
        )
        .await;
        assert_eq!(released["held"], false);
        Some(json!({
            "blocked_action":"move_wip","blocking":blocked_move["code"],
            "raw_on_hand_before":initial_stock["balance"]["on_hand"],
            "raw_on_hand_during_both_holds":stock["balance"]["on_hand"],
            "raw_held_during_both_holds":stock["balance"]["held_unallocated"],
            "raw_available_during_both_holds":stock["balance"]["available"]
        }))
    } else {
        None
    };
    let consume_key = if quality_recovery == Some(QualityCheckpoint::CrossShop) {
        Box::pin(recover_quality(
            client,
            run,
            order,
            "post_operation_report",
            &report,
            QualityCheckpoint::CrossShop,
        ))
        .await;
        "quality-recovered"
    } else {
        "consume"
    };
    let consumed = apply("post_operation_report", consume_key, report.clone()).await;
    assert_eq!(
        consumed["report"]["serial_numbers"],
        first["report"]["serial_numbers"]
    );
    assert_eq!(
        write("post_operation_report", "consumed-again", report.clone()).await["code"],
        "WIP_ALREADY_CONSUMED"
    );
    let read = || invoke("get_wip", json!({"work_order":order,"wip_id":first_id}));
    assert_eq!(
        read().await["lots"][0]["consumed_by"],
        consumed["report"]["id"]
    );
    let mut withdraw = json!({"work_order":order,"wip_id":first_id,
        "movement_cursor":moved["movement"]["cursor"],"reason":"incorrect handoff"});
    if reversal {
        let before = cursor().await;
        assert_eq!(
            write("reverse_wip_movement", "consumed-move", withdraw.clone()).await["code"],
            "WIP_ALREADY_CONSUMED"
        );
        assert_eq!(cursor().await, before);
    }
    apply("reverse_operation_report","reverse-assembly",json!({"work_order":order,"report_id":consumed["report"]["id"],"reason":"incorrect report"})).await;
    assert_eq!(read().await["lots"][0]["status"], "moved");
    if legacy_reconciliation {
        let check = reconcile().await;
        assert_eq!(
            check["wip"],
            json!({"machined":10,"at_source":6,"at_destination":4,"consumed":0,"assembly_reported":0})
        );
        assert_eq!(check["balanced"], true, "{check}");
    }

    if reversal {
        withdraw["expected_cursor"] = cursor().await;
        withdraw["idempotency_key"] = json!("withdraw");
        let reversed = invoke("reverse_wip_movement", withdraw.clone()).await;
        assert_eq!(
            reversed["reversal"]["original_movement"], moved["movement"],
            "{reversed}"
        );
        assert_eq!(
            invoke("reverse_wip_movement", withdraw.clone()).await,
            reversed
        );
        let current = read().await;
        assert_eq!(current["lots"][0]["status"], "available");
        assert!(current["lots"][0].get("movement").is_none());
        assert_eq!(
            current["lots"][0]["movement_reversals"],
            json!([reversed["reversal"]])
        );
        assert_eq!(
            write("post_operation_report", "withdrawn", report.clone()).await["code"],
            "WIP_NOT_AT_OPERATION"
        );
        apply("move_wip", "move-again", movement.clone()).await;
        assert_eq!(
            write("reverse_wip_movement", "old-move", withdraw).await["code"],
            "WIP_MOVEMENT_NOT_ACTIVE"
        );
    }
    if version >= 42 {
        let check =
            invoke("reconcile_work_order", json!({"work_order":order})).await["settlement"].clone();
        assert_eq!(check["production"]["wip_open"], 10);
        assert_eq!(check["production"]["assembled"], 0);
        assert_eq!(
            check["production"]["reversed_report_ids"],
            json!([consumed["report"]["id"]])
        );
        assert_eq!(check["differences"], json!([]));
    }
    let reconsumed = apply("post_operation_report", "consume-again", report.clone()).await;
    assert_eq!(
        reconsumed["report"]["serial_numbers"],
        consumed["report"]["serial_numbers"]
    );
    if version == 43 {
        let released = apply(
            "release_stock_lot_hold",
            "release-second",
            json!({"hold_id":"HQ-2","reason":"review cleared"}),
        )
        .await;
        assert_eq!(released["held"], false);
    }
    movement["wip_id"] = second_id.clone();
    apply("move_wip", "move-second", movement).await;
    report["quantity"] = json!(6);
    report["wip_inputs"] = json!([second_id]);
    let consumed_second = apply("post_operation_report", "consume-second", report).await;
    apply("complete_operation", "complete-assembly", assembly).await;
    if version >= 42 {
        apply(
            "return_unused_material",
            "return-surplus",
            json!({"reservation_id":"RS-1","movement_id":"RET-RECON",
            "quantity":"1","reason":"unused balance"}),
        )
        .await;
        apply("reverse_inventory_movement","reverse-surplus-return",json!({"movement_type":"return",
            "movement_id":"RET-RECON","reversal_id":"REV-RET-RECON","reason":"incorrect return posting"})).await;
        let check =
            invoke("reconcile_work_order", json!({"work_order":order})).await["settlement"].clone();
        assert_eq!(check["material_issues"][0]["returned"], "0");
        assert_eq!(check["material_issues"][0]["unused"], "1");
        apply(
            "return_unused_material",
            "return-surplus-again",
            json!({"reservation_id":"RS-1","movement_id":"RET-RECON-2",
            "quantity":"1","reason":"corrected return"}),
        )
        .await;
    }
    if version >= 41 {
        Box::pin(receive_finished_output(
            client,
            run,
            order,
            &first["report"]["serial_numbers"][0],
            version >= 42,
            quality_recovery == Some(QualityCheckpoint::Output),
        ))
        .await;
    }
    if legacy_reconciliation {
        let before = cursor().await;
        let check = reconcile().await;
        assert_eq!(check["balanced"], true, "{check}");
        assert_eq!(
            check["wip"],
            json!({"machined":10,"at_source":0,"at_destination":0,"consumed":10,"assembly_reported":10})
        );
        assert_eq!(check["issues"][0]["issued"], "1.5");
        assert_eq!(check["issues"][0]["returned"], "0.25");
        assert_eq!(check["issues"][0]["consumed"], "1.25");
        assert_eq!(check["issues"][0]["unconsumed"], "0");
        assert_eq!(cursor().await, before);
        assert_eq!(
            invoke("reconcile_work_order", json!({"work_order":"unknown"})).await["code"],
            "WORK_ORDER_NOT_FOUND"
        );
    }

    if genealogy {
        Box::pin(assert_genealogy(
            client,
            run,
            order,
            &second["report"]["serial_numbers"][0],
            &consumed["report"]["id"],
            &reconsumed["report"]["id"],
        ))
        .await;
    }
    let final_stock = invoke(
        "get_stock_balance",
        json!({"item_id":"WIRE","location":"RAW-02"}),
    )
    .await;
    assert_eq!(
        final_stock["balance"]["on_hand"],
        match version {
            42..=46 => "1.5",
            40 => "0.75",
            _ => "0.5",
        }
    );
    if let Some(isolation) = isolation {
        write_acceptance_evidence(
            "p9d-24-batch-isolation.json",
            json!({
                "case":"selective_batch_isolation","origin":"mom-mcp-mock",
                "work_order":order,"isolated_source_lot":"LOT-2","isolated_wip":second_id,
                "unaffected_source_lot":"LOT-1","unaffected_wip":first_id,
                "isolation":isolation,"raw_on_hand_after":final_stock["balance"]["on_hand"],
                "unaffected_reported_serials":reconsumed["report"]["serial_numbers"],
                "released":true,"resumed_reported_serials":consumed_second["report"]["serial_numbers"]
            }),
        );
    }
}

#[test]
fn p9d_16_quality_recovery_before_output() {
    run_wip_scenario_with_quality(42, Some(QualityCheckpoint::Output));
}

async fn recover_quality(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    blocked_action: &str,
    arguments: &Value,
    checkpoint: QualityCheckpoint,
) {
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] = cursor().await;
        args["idempotency_key"] = json!(key);
        invoke(name, args).await
    };
    let check = async |id: &str, value: f64, prior: Option<&str>| {
        let mut args =
            json!({"work_order":order,"inspection_id":id,"specification_version":"QA@1"});
        if let Some(prior) = prior {
            args["reinspection_of"] = json!(prior);
        }
        let created = write("create_inspection", &format!("create-{id}"), args).await;
        assert_eq!(created["ok"], true, "{created}");
        let measured=write("record_measurement",&format!("measure-{id}"),json!({
            "inspection_id":id,"characteristic":"width","unit":"mm","value":value,"lower_limit":1,"upper_limit":2
        })).await;
        assert_eq!(measured["ok"], true, "{measured}");
        write(
            "complete_inspection",
            &format!("complete-{id}"),
            json!({"inspection_id":id}),
        )
        .await
    };
    let move_quality = async |name: &str, key: &str, mut args: Value| {
        args["inspection_id"] = json!("FINAL-FAIL");
        args["responsible"] = json!("QA-01");
        args["reason"] = json!("final dimensional check");
        args["evidence"] = json!("QA-LOG");
        write(name, key, args).await
    };
    assert_eq!(
        check("FINAL-OLD", 1.5, None).await["inspection"]["status"],
        "passed"
    );
    assert_eq!(
        check("FINAL-FAIL", 3.0, None).await["inspection"]["status"],
        "failed"
    );
    assert_eq!(
        move_quality("open_nonconformance", "final-open", json!({})).await["nonconformance"]["status"],
        "open"
    );
    assert_eq!(
        move_quality("place_quality_hold", "final-hold", json!({})).await["nonconformance"]["status"],
        "held"
    );
    let before = cursor().await;
    let gated = write(blocked_action, "quality-recovered", arguments.clone()).await;
    assert_eq!(gated["code"], "QUALITY_HOLD", "{gated}");
    assert_eq!(
        write(
            "close_work_order",
            "close-frozen",
            json!({"work_order":order})
        )
        .await["code"],
        "QUALITY_HOLD"
    );
    assert_eq!(cursor().await, before);
    let account = invoke("reconcile_work_order", json!({"work_order":order})).await;
    assert_eq!(account["settlement"]["quality"], "QUALITY_HOLD");
    assert_eq!(account["balanced"], true);
    assert_eq!(account["settlement"]["output_receipts"], json!([]));
    if checkpoint == QualityCheckpoint::CrossShop {
        let result = invoke("get_wip", json!({"work_order":order})).await;
        let lots: Vec<_> = result["lots"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|lot| lot["status"] == "held")
            .collect();
        assert_eq!(lots.len(), 2);
        assert!(
            lots.iter()
                .all(|lot| lot["status"] == "held" && lot["blocking"] == "QUALITY_HOLD")
        );
        let staged = lots
            .iter()
            .find(|lot| lot["movement"]["destination_operation"] == "assembly")
            .unwrap();
        assert_eq!(staged["wip_id"], arguments["wip_inputs"][0]);
        let source = lots
            .iter()
            .find(|lot| lot.get("movement").is_none())
            .unwrap();
        let forbidden = write(
            "move_wip",
            "held-source",
            json!({"work_order":order,"wip_id":source["wip_id"],
            "destination_operation":"assembly","reason":"next batch"}),
        )
        .await;
        assert_eq!(forbidden["code"], "QUALITY_HOLD", "{forbidden}");
        assert_eq!(cursor().await, before);
        let other = invoke("reconcile_work_order", json!({"work_order":"WO-2"})).await;
        assert_ne!(other["settlement"]["quality"], "QUALITY_HOLD");
        let selection = json!({"item_id":"FRAME","inspection_plan_id":"QA"});
        let readiness = invoke(
            "get_release_readiness",
            json!({"work_order":"WO-2","definition_selection":selection}),
        )
        .await;
        assert_eq!(readiness["ready"], true, "{readiness}");
        let released = write(
            "release_work_order",
            "unaffected-release",
            json!({"work_order":"WO-2","definition_selection":selection,
            "snapshot_fingerprint":readiness["definition_snapshot"]["fingerprint"]}),
        )
        .await;
        assert_eq!(released["ok"], true, "{released}");
        if staged["coating"].is_object() {
            let dispatched = write(
                "dispatch_operation",
                "unaffected-dispatch",
                json!({"work_order":"WO-2","operation":"machining","work_center":"MACH-01"}),
            )
            .await;
            assert_eq!(dispatched["ok"], true, "{dispatched}");
        }
    }

    assert_eq!(
        invoke(
            "get_stock_balance",
            json!({"item_id":"FRAME","location":"RAW-02"})
        )
        .await["balance"]["on_hand"],
        "0"
    );
    assert_eq!(
        move_quality(
            "disposition_nonconformance",
            "stale-evidence",
            json!({
                "decision":"reinspection","reinspection_id":"FINAL-OLD"
            })
        )
        .await["code"],
        "REINSPECTION_NOT_ACCEPTABLE"
    );
    assert_eq!(
        check("FINAL-PASS", 1.5, Some("FINAL-FAIL")).await["inspection"]["status"],
        "passed"
    );
    assert_eq!(
        move_quality(
            "disposition_nonconformance",
            "corrected-evidence",
            json!({
                "decision":"reinspection","reinspection_id":"FINAL-PASS"
            })
        )
        .await["nonconformance"]["status"],
        "disposed"
    );
    assert_eq!(
        write(blocked_action, "quality-recovered", arguments.clone()).await["code"],
        "QUALITY_HOLD"
    );
    assert_eq!(
        move_quality("release_quality_hold", "final-release", json!({})).await["nonconformance"]["status"],
        "released"
    );
    let history = invoke("get_inspection", json!({"inspection_id":"FINAL-FAIL"})).await;
    assert_eq!(history["inspection"]["status"], "failed");
    assert_eq!(
        history["nonconformance"]["history"][2]["reinspection_id"],
        "FINAL-PASS"
    );
    let available = invoke("reconcile_work_order", json!({"work_order":order})).await;
    assert!(
        !available["settlement"]["blocking"]
            .as_array()
            .unwrap()
            .contains(&json!("QUALITY_HOLD"))
    );
    assert_eq!(available["wip"], account["wip"]);
    assert_eq!(available["issues"], account["issues"]);
    if checkpoint == QualityCheckpoint::CrossShop {
        let lots = invoke("get_wip", json!({"work_order":order})).await;
        let lots = lots["lots"].as_array().unwrap();
        assert_eq!(
            lots.iter().filter(|lot| lot["status"] == "moved").count(),
            1
        );
        assert_eq!(
            lots.iter()
                .filter(|lot| lot["status"] == "available")
                .count(),
            1
        );
    }

    if checkpoint == QualityCheckpoint::Replenishment {
        let stock = invoke(
            "get_stock_balance",
            json!({"item_id":"WIRE","location":"RAW-01"}),
        )
        .await;
        assert_eq!(stock["balance"]["on_hand"], "1");
        assert_eq!(stock["balance"]["reserved"], "1");
    }
}

async fn receive_finished_output(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    serial: &Value,
    reconciliation: bool,
    quality_recovery: bool,
) {
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["idempotency_key"] = json!(key);
        args["expected_cursor"] = cursor().await;
        invoke(name, args).await
    };
    let apply = async |name: &str, key: &str, args| {
        let result = write(name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    let mut receipt =
        json!({"work_order":order,"receipt_id":"FG-1","lot_id":"FG-LOT-1","location":"RAW-02"});
    let reversal = |id, key| json!({"movement_type":"receipt","movement_id":id,"reversal_id":key,"reason":"correct posting"});
    let balance = async || {
        invoke(
            "get_stock_balance",
            json!({"item_id":"FRAME","revision":1,"location":"RAW-02"}),
        )
        .await["balance"]["on_hand"]
            .clone()
    };
    let order_args = json!({"work_order":order});
    let before = cursor().await;
    assert_eq!(
        write("receive_work_order_output", "too-early", receipt.clone()).await["code"],
        "COMPLETION_REQUIRED"
    );
    assert_eq!(cursor().await, before);
    apply(
        "dispatch_operation",
        "dispatch-output-inspection",
        json!({"work_order":order,"operation":"inspection","work_center":"QA-01"}),
    )
    .await;
    apply(
        "inspect_units",
        "reject-output",
        json!({"work_order":order,"result":"fail"}),
    )
    .await;
    assert_eq!(
        write(
            "complete_work_order",
            "complete-rejected",
            order_args.clone()
        )
        .await["code"],
        "QUALITY_HOLD"
    );
    if reconciliation {
        assert_eq!(
            invoke("reconcile_work_order", json!({"work_order":"bad id"})).await["code"],
            "INVALID_ARGUMENT"
        );
        let check = invoke("reconcile_work_order", order_args.clone()).await["settlement"].clone();
        assert_eq!(check["quality"], "QUALITY_HOLD");
        assert_eq!(
            check["blocking"],
            json!(["QUALITY_HOLD", "COMPLETION_REQUIRED"])
        );
        assert_eq!(check["differences"], json!([]));
    }
    apply(
        "disposition",
        "release-output",
        json!({"work_order":order,"result":"pass","reason":"verified repeat inspection"}),
    )
    .await;
    apply(
        "complete_work_order",
        "confirm-finished",
        order_args.clone(),
    )
    .await;
    assert_eq!(
        write("close_work_order", "close-early", order_args.clone()).await["code"],
        "OUTPUT_RECEIPT_REQUIRED"
    );
    assert_eq!(balance().await, "0");
    apply(
        "create_item_revision",
        "draft-frame-v2",
        json!({"item_id":"FRAME","revision":2,"name":"Frame V2"}),
    )
    .await;
    apply(
        "activate_revision",
        "activate-frame-v2",
        json!({"item_id":"FRAME","revision":2,"revision_type":"item"}),
    )
    .await;
    if quality_recovery {
        Box::pin(recover_quality(
            client,
            run,
            order,
            "receive_work_order_output",
            &receipt,
            QualityCheckpoint::Output,
        ))
        .await;
    }
    receipt["idempotency_key"] = json!(if quality_recovery {
        "quality-recovered"
    } else {
        "post-fg"
    });
    receipt["expected_cursor"] = cursor().await;
    let posted = invoke("receive_work_order_output", receipt.clone()).await;
    assert_eq!(posted["ok"], true, "{posted}");
    assert_eq!(posted["receipt"]["revision"], 1);
    assert_eq!(posted["receipt"]["quantity"], "10");
    assert_eq!(
        posted["receipt"]["serial_numbers"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
    assert_eq!(
        invoke("receive_work_order_output", receipt.clone()).await,
        posted
    );
    assert_eq!(
        write("receive_work_order_output", "duplicate-fg", receipt.clone()).await["code"],
        "OUTPUT_RECEIPT_EXISTS"
    );
    assert_eq!(balance().await, "10");
    assert_eq!(
        invoke("get_lot", json!({"lot_id":"FG-LOT-1"})).await["lot"],
        posted["receipt"]
    );
    assert_eq!(write("create_stock_transfer","split-serialized",json!({"transfer_id":"TR-FG","lot_id":"FG-LOT-1",
        "source_location":"RAW-02","destination_location":"RAW-01","child_lot_id":"FG-CHILD","quantity":"1","reason":"partial transfer"})).await["code"],"LOT_SPLIT_NOT_ALLOWED");
    apply(
        "reverse_inventory_movement",
        "correct-fg",
        reversal("FG-1", "REV-FG-1"),
    )
    .await;
    assert_eq!(balance().await, "0");
    assert_eq!(
        write(
            "close_work_order",
            "close-after-reversal",
            order_args.clone()
        )
        .await["code"],
        "OUTPUT_RECEIPT_REQUIRED"
    );
    if reconciliation {
        let check = invoke("reconcile_work_order", order_args.clone()).await["settlement"].clone();
        assert_eq!(check["production"]["received"], 0);
        assert_eq!(check["blocking"], json!(["OUTPUT_RECEIPT_REQUIRED"]));
        assert_eq!(check["output_receipts"][0]["reversed"], true);
        assert_eq!(check["output_receipts"][0]["lot_on_hand"], "0");
    }
    receipt["receipt_id"] = json!("FG-2");
    receipt["lot_id"] = json!("FG-LOT-2");
    let reposted = apply("receive_work_order_output", "post-fg-again", receipt).await;
    assert_eq!(
        reposted["receipt"]["serial_numbers"],
        posted["receipt"]["serial_numbers"]
    );
    let trace = async |name: &str, args| {
        let result = invoke(name, args).await;
        let edges = result["edges"].as_array().unwrap();
        assert!(edges.iter().any(|edge| edge["source"]["id"] == *serial
            && edge["kind"] == "finished_output_receipt"
            && edge["target"]["id"] == "FG-LOT-1"
            && edge["status"] == "reversed"));
        assert!(edges.iter().any(|edge| edge["source"]["id"] == *serial
            && edge["kind"] == "finished_output_receipt"
            && edge["target"]["id"] == "FG-LOT-2"
            && edge["status"] == "active"));
    };
    trace("trace_serial_backward", json!({"serial_number":serial})).await;
    trace("trace_lot_forward", json!({"lot_id":"LOT-1"})).await;
    apply("close_work_order", "close-finished", order_args.clone()).await;
    assert_eq!(
        write(
            "reverse_inventory_movement",
            "reverse-settled",
            reversal("FG-2", "REV-FG-2")
        )
        .await["code"],
        "RECEIPT_HAS_DEPENDENCIES"
    );
    if reconciliation {
        let before = cursor().await;
        let check = invoke("reconcile_work_order", order_args.clone()).await["settlement"].clone();
        assert_eq!(check["closed"], true, "{check}");
        assert_eq!(check["quality"], "released");
        assert_eq!(
            check["snapshot_fingerprint"],
            invoke("get_order_snapshot", order_args.clone()).await["snapshot"]["fingerprint"]
        );
        assert_eq!(check["cursor"], before);
        assert_eq!(cursor().await, before);
        assert_eq!(
            invoke("reconcile_work_order", order_args).await["settlement"],
            check
        );
        assert_eq!(check["differences"], json!([]));
        assert_eq!(check["blocking"], json!([]));
        assert_eq!(check["production"]["machined"], 10);
        assert_eq!(check["production"]["assembled"], 10);
        assert_eq!(check["production"]["wip_open"], 0);
        assert_eq!(check["production"]["wip_consumed"], 10);
        assert_eq!(check["production"]["received"], 10);
        let rows = check["material_issues"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["issue_location"], "RAW-02");
        assert_eq!(rows[0]["issued"], "1.5");
        assert_eq!(rows[0]["returned"], "1");
        assert_eq!(rows[0]["net_issued"], "0.5");
        assert_eq!(rows[0]["consumed"], "0.5");
        assert_eq!(rows[0]["unused"], "0");
        assert_eq!(rows[0]["lot_on_hand"], "1.5");
        assert_eq!(rows[1]["issue_location"], "RAW-01");
        assert_eq!(rows[1]["consumed"], "1");
        assert_eq!(check["output_receipts"][1]["lot_on_hand"], "10");
        let other = invoke("reconcile_work_order", json!({"work_order":"WO-2"})).await;
        assert_eq!(other["settlement"]["material_issues"], json!([]));
        assert_eq!(other["settlement"]["output_receipts"], json!([]));
    }
    assert_eq!(balance().await, "10");
}

async fn setup_genealogy_second_lot(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    operation: &str,
    location: &str,
    issue_now: bool,
) {
    let apply = async |name: &str, key: &str, mut args: Value| {
        args["idempotency_key"] = json!(key);
        args["expected_cursor"] =
            call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
        let result = business(client, run, name, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
    };
    apply("create_receipt","second-receipt",json!({"receipt_id":"RC-2","item_id":"WIRE","revision":1,"quantity":"1","requires_inspection":false})).await;
    apply(
        "assign_receipt_tracking",
        "second-tracking",
        json!({"receipt_id":"RC-2","lot_id":"LOT-2","supplier_lot":"SUP-2","location":location}),
    )
    .await;
    apply("post_receipt", "second-post", json!({"receipt_id":"RC-2"})).await;
    apply(
        "reserve_material",
        "second-reserve",
        json!({"reservation_id":"RS-2","work_order":order,"lot_id":"LOT-2","quantity":"1"}),
    )
    .await;
    apply(
        "pick_material",
        "second-pick",
        json!({"reservation_id":"RS-2"}),
    )
    .await;
    if issue_now {
        apply(
            "issue_material_to_operation",
            "second-issue",
            json!({"reservation_id":"RS-2","operation":operation}),
        )
        .await;
    }
}
async fn cnc_machining_inspections(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    recovery: bool,
    quality_facts: bool,
    dashboard: Option<(
        &RunningService<RoleClient, ()>,
        &RunningService<RoleClient, ()>,
    )>,
) {
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] = cursor().await;
        args["idempotency_key"] = json!(key);
        invoke(name, args).await
    };
    let apply = async |name: &str, key: &str, args| {
        let result = write(name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    let op = json!({"work_order":order,"operation":"machining"});
    apply("start_operation", "start-inspection", op.clone()).await;
    let report = |quantity, amount| json!({"work_order":order,"operation":"machining","quantity":quantity,"material_inputs":{"RS-1":amount}});
    let before = cursor().await;
    assert_eq!(
        write(
            "post_operation_report",
            "skip-first-piece",
            report(2, "0.5")
        )
        .await["code"],
        "FIRST_ARTICLE_QUANTITY_REQUIRED"
    );
    assert_eq!(cursor().await, before);
    let first = apply("post_operation_report", "first-piece", report(1, "0.5")).await;
    let first_id = &first["report"]["id"];
    let before = cursor().await;
    assert_eq!(
        write("post_operation_report", "uninspected-first", report(9, "1")).await["code"],
        "MACHINING_INSPECTION_REQUIRED"
    );
    assert_eq!(cursor().await, before);
    let inspect = async |id: &str, report_id: &Value, value, prior: Option<&str>| {
        let mut args = json!({"work_order":order,"inspection_id":id,"report_id":report_id,"specification_version":"QA@1"});
        if let Some(prior) = prior {
            args["reinspection_of"] = json!(prior);
        }
        let created = apply("create_inspection", &format!("create-{id}"), args).await;
        apply(
            "record_measurement",
            &format!("measure-{id}"),
            json!({"inspection_id":id,"characteristic":"width",
            "value":value,"unit":"mm","lower_limit":1,"upper_limit":2}),
        )
        .await;
        let result = if quality_facts {
            let request = json!({"inspection_id":id,"expected_cursor":cursor().await,
                "idempotency_key":format!("complete-{id}")});
            let receipt = invoke("complete_inspection", request.clone()).await;
            assert_eq!(receipt["ok"], true, "{receipt}");
            assert_eq!(invoke("complete_inspection", request).await, receipt);
            receipt
        } else {
            apply(
                "complete_inspection",
                &format!("complete-{id}"),
                json!({"inspection_id":id}),
            )
            .await
        };
        (created, result)
    };
    let initial = if dashboard.is_some() || quality_facts {
        3.0
    } else {
        1.5
    };
    let (created, result) = inspect("FIRST", first_id, initial, None).await;
    assert_eq!(created["machining_inspection"]["kind"], "first_article");
    if let Some((host, reader)) = dashboard {
        assert_eq!(result["inspection"]["status"], "failed");
        let queue = call(
            host,
            "read_quality_disposition_queue",
            json!({"run_id":run}),
        )
        .await;
        assert_eq!(
            queue["items"][0]["first_article_not_recovered"], true,
            "{queue}"
        );
        assert_eq!(
            queue["items"][0]["failed_characteristics"],
            json!(["width"])
        );
        assert_eq!(queue["items"][0]["age_minutes"], 0);
        let mut attempt = report(9, "1");
        attempt["expected_cursor"] = cursor().await;
        attempt["idempotency_key"] = json!("failed-first-piece-report");
        let denied = json!({"run_id":run,"name":"post_operation_report","authorization_ref":"approved-report",
            "arguments":attempt});
        for _ in 0..2 {
            assert_eq!(
                call(host, "call_tool", denied.clone()).await["code"],
                "QUALITY_HOLD"
            );
        }
        assert_eq!(cursor().await, attempt["expected_cursor"]);
        let receipt = invoke(
            "complete_inspection",
            json!({"inspection_id":"FIRST","idempotency_key":"complete-FIRST",
            "expected_cursor":result["cursor"].as_i64().unwrap()-1}),
        )
        .await;
        assert_eq!(receipt, result);
        let events = call(reader, "read_events", json!({"run_id":run})).await;
        let failures: Vec<_> = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "first_article_inspection_failed")
            .collect();
        assert_eq!(failures.len(), 1, "{events}");
        assert_eq!(failures[0]["payload"]["inspection_id"], "FIRST");
        assert_eq!(failures[0]["payload"]["wip_batch_id"], *first_id);

        assert_eq!(failures[0]["payload"].as_object().unwrap().len(), 6);
        let cross_run = call(reader, "read_events", json!({"run_id":"unbound"})).await;
        assert_eq!(cross_run["code"], "RUN_NOT_FOUND");
        let replay = call(client, "inspect_run", json!({"run_id":run})).await;
        assert_eq!(replay["replay_verified"], true, "{replay}");

        let review = json!({"inspection_id":"FIRST","responsible":"QA-01","reason":"first article review","evidence":"QA-MEASURE"});
        apply("open_nonconformance", "first-open", review.clone()).await;
        apply("place_quality_hold", "first-hold", review.clone()).await;
        let (_, retest) = inspect("FIRST-RETEST", first_id, 1.5, Some("FIRST")).await;
        assert_eq!(retest["inspection"]["status"], "passed", "{retest}");
        let mut decision = review.clone();
        decision["decision"] = json!("reinspection");
        decision["reinspection_id"] = json!("FIRST-RETEST");
        apply("disposition_nonconformance", "first-disposition", decision).await;
        apply("release_quality_hold", "first-release", review).await;
        let readings = call(
            host,
            "read_quality_cohort",
            json!({"run_id":run,"from_minute":0,"operation":"machining"}),
        )
        .await;
        assert_eq!(readings["gate_denial_count"], 1, "{readings}");
        assert_eq!(readings["quality"]["first_pass_yield"], 0.0);
        assert_eq!(readings["quality"]["final_yield"], 1.0);
        let detail = call(
            host,
            "read_quality_observation",
            json!({"run_id":run,"work_order":order}),
        )
        .await;
        assert_eq!(
            detail["items"][0]["reinspections"][0]["status"], "passed",
            "{detail}"
        );
    } else if quality_facts {
        assert_eq!(result["inspection"]["status"], "failed");
        assert_eq!(
            write("post_operation_report", "failed-first", report(9, "1")).await["code"],
            "QUALITY_HOLD"
        );
        let review = json!({"inspection_id":"FIRST","responsible":"QA-01",
            "reason":"dimensional check","evidence":"QA-FIRST"});
        apply("open_nonconformance", "first-open", review.clone()).await;
        apply("place_quality_hold", "first-hold", review.clone()).await;
        let (_, checked) = inspect("FIRST-RETEST", first_id, 1.5, Some("FIRST")).await;
        assert_eq!(checked["inspection"]["status"], "passed");
        let mut disposition = review.clone();
        disposition["decision"] = json!("reinspection");
        disposition["reinspection_id"] = json!("FIRST-RETEST");
        apply(
            "disposition_nonconformance",
            "first-disposition",
            disposition,
        )
        .await;
        apply("release_quality_hold", "first-release", review).await;
        let trace = call(client, "inspect_run", json!({"run_id":run})).await;
        assert_eq!(trace["replay_verified"], true, "{trace}");
        let events = trace["replay"]["timeline"]["events"].as_array().unwrap();
        let first_failures: Vec<_> = events
            .iter()
            .filter(|e| e["kind"] == "first_article_inspection_failed")
            .collect();
        assert_eq!(first_failures.len(), 1, "{events:?}");
        assert_eq!(
            first_failures[0]["payload"],
            json!({"work_order":order,"operation":"machining",
            "equipment_id":"MILL-2","wip_batch_id":first_id,"inspection_id":"FIRST","failed_characteristics":["width"]})
        );
        assert!(
            events
                .iter()
                .any(|e| e["kind"] == "quality_inspection_completed"
                    && e["payload"]["inspection_id"] == "FIRST-RETEST"
                    && e["payload"]["reinspection_of"] == "FIRST"
                    && e["payload"]["stage"] == "reinspection")
        );
    } else {
        assert_eq!(result["inspection"]["status"], "passed");
    }
    if recovery {
        assert_eq!(first["report"]["tool_setup"]["work_center"], "MACH-01");
        let stopped = advance(client, run, 3).await;
        assert_eq!(stopped["ok"], true, "{stopped}");
        let status = invoke("mes_status", json!({"work_order":order})).await;
        assert_eq!(status["equipment_down"], true);
        let before = cursor().await;
        let target = json!({"work_order":order,"operation":"machining","work_center":"MACH-02"});
        assert_eq!(
            write("reassign_operation", "running-transfer", target.clone()).await["code"],
            "INVALID_STATE"
        );
        assert_eq!(
            write("post_operation_report", "stopped-report", report(1, "0.25")).await["code"],
            "EQUIPMENT_UNAVAILABLE"
        );
        assert_eq!(cursor().await, before);
        let mut pause = op.clone();
        pause["reason"] = json!("equipment stopped");
        apply("pause_operation", "pause-fault", pause).await;
        assert_eq!(
            write("resume_operation", "resume-fault", op.clone()).await["code"],
            "EQUIPMENT_UNAVAILABLE"
        );
        let mut reassignment = target;
        reassignment["expected_cursor"] = cursor().await;
        reassignment["idempotency_key"] = json!("move-to-backup");
        let moved = invoke("reassign_operation", reassignment.clone()).await;
        assert_eq!(moved["ok"], true, "{moved}");
        assert_eq!(invoke("reassign_operation", reassignment).await, moved);
        assert_eq!(moved["state"]["phase"], "paused");
        assert_eq!(
            write("resume_operation", "resume-unconfigured", op.clone()).await["code"],
            "TOOL_SETUP_REQUIRED"
        );
        assert_eq!(
            invoke("get_resource_capability", json!({"work_center":"MACH-01"})).await["resource"]["available"],
            false
        );
        let setup = json!({"work_order":order,"operation":"machining","tool_id":"CUT-B","reason":"alternate equipment"});
        apply("set_operation_tool", "mount-backup", setup).await;
        apply("resume_operation", "resume-backup", op.clone()).await;
        assert_eq!(
            write("post_operation_report", "skip-backup-first", report(9, "1")).await["code"],
            "FIRST_ARTICLE_QUANTITY_REQUIRED"
        );
        let backup = apply("post_operation_report", "backup-first", report(1, "0.25")).await;
        assert_eq!(backup["report"]["tool_setup"]["work_center"], "MACH-02");
        assert_ne!(
            backup["report"]["serial_numbers"],
            first["report"]["serial_numbers"]
        );
        assert_eq!(
            write(
                "post_operation_report",
                "blocked-backup-lot",
                report(8, "0.75")
            )
            .await["code"],
            "MACHINING_INSPECTION_REQUIRED"
        );
        let (created, passed) = inspect("BACKUP-FIRST", &backup["report"]["id"], 1.5, None).await;
        assert_eq!(created["machining_inspection"]["kind"], "first_article");
        assert_eq!(passed["inspection"]["status"], "passed");
        let reports = invoke("list_operation_reports", op.clone()).await;
        assert_eq!(reports["reports"][0], first["report"]);
        let movements = invoke("list_inventory_movements", json!({"movement_type":"issue"})).await;
        assert_eq!(movements["movements"].as_array().unwrap().len(), 1);
        assert_eq!(movements["movements"][0]["work_center"], "MACH-01");
    }
    let other = apply(
        "post_operation_report",
        "rest",
        if recovery {
            report(8, "0.75")
        } else {
            report(9, "1")
        },
    )
    .await;
    let other_id = &other["report"]["id"];
    assert_eq!(
        write("complete_operation", "early-complete", op.clone()).await["code"],
        "MACHINING_INSPECTION_REQUIRED"
    );
    let (created, result) = inspect("PROCESS", other_id, 3.0, None).await;
    assert_eq!(created["machining_inspection"]["kind"], "in_process");
    assert_eq!(result["inspection"]["status"], "failed");
    assert_eq!(
        write("complete_operation", "failed-complete", op.clone()).await["code"],
        "QUALITY_HOLD"
    );
    let invalid = json!({"work_order":order,"inspection_id":"WRONG","report_id":first_id,"specification_version":"QA@1","reinspection_of":"PROCESS"});
    assert_eq!(
        write("create_inspection", "wrong-reinspection", invalid).await["code"],
        "REINSPECTION_NOT_ACCEPTABLE"
    );
    let review = json!({"inspection_id":"PROCESS","responsible":"QA-01","reason":"dimensional check","evidence":"QA-MEASURE"});
    apply("open_nonconformance", "process-open", review.clone()).await;
    apply("place_quality_hold", "process-hold", review.clone()).await;
    let (_, result) = inspect("PROCESS-PASS", other_id, 1.5, Some("PROCESS")).await;
    assert_eq!(result["inspection"]["status"], "passed");
    let mut disposition = review.clone();
    disposition["decision"] = json!("reinspection");
    disposition["reinspection_id"] = json!("PROCESS-PASS");
    apply(
        "disposition_nonconformance",
        "process-disposition",
        disposition,
    )
    .await;
    apply("release_quality_hold", "process-release", review).await;
    apply("complete_operation", "inspected-complete", op.clone()).await;
    let original = invoke("get_inspection", json!({"inspection_id":"PROCESS"})).await;
    assert_eq!(original["machining_inspection"]["report_id"], *other_id);
    assert_eq!(original["inspection"]["status"], "failed");
    assert_eq!(
        invoke("reconcile_work_order", json!({"work_order":order})).await["balanced"],
        true
    );
}

async fn close_with_operation_genealogy(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
) {
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] = cursor().await;
        args["idempotency_key"] = json!(key);
        invoke(name, args).await
    };
    let apply = async |name: &str, key: &str, args| {
        let result = write(name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    let dispatch = json!({"work_order":order,"operation":"assembly","work_center":"ASM-01"});
    let before = cursor().await;
    assert_eq!(
        write("dispatch_operation", "early-assembly", dispatch.clone()).await["code"],
        "COATING_REQUIRED"
    );
    assert_eq!(cursor().await, before);
    let source = invoke(
        "list_operation_reports",
        json!({"work_order":order,"operation":"machining"}),
    )
    .await;
    let reports = source["reports"].as_array().unwrap();
    let ids: Vec<_> = reports.iter().map(|report| &report["id"]).collect();
    let serial = &reports[0]["serial_numbers"][0];
    let merged = apply(
        "consolidate_wip",
        "coat-load",
        json!({"work_order":order,"source_wip_ids":ids,"reason":"coating run"}),
    )
    .await;
    let parent = &merged["wip_id"];
    apply("complete_coating","coat-complete",json!({"work_order":order,"wip_id":parent,"work_center":"COAT-01","process_record":"COAT-CLOSE"})).await;
    let split=apply("split_wip","coat-split",json!({"work_order":order,"wip_id":parent,"selected_serial_numbers":[serial],"reason":"stage assembly"})).await;
    let [left, right] = split["partition"]["children"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("{split}")
    };
    apply("dispatch_operation", "assembly-dispatch", dispatch).await;
    for child in [left, right] {
        let id = child["id"].as_str().unwrap();
        apply("move_wip",id,json!({"work_order":order,"wip_id":id,"destination_operation":"assembly","reason":"handoff"})).await;
    }
    let operation = json!({"work_order":order,"operation":"assembly"});
    apply("start_operation", "assembly-start", operation.clone()).await;
    let inputs =
        json!({"work_order":order,"operation":"assembly","quantity":1,"wip_inputs":[left["id"]]});
    let original = apply("post_operation_report", "assembly-original", inputs.clone()).await;
    apply(
        "reverse_operation_report",
        "assembly-correct",
        json!({"work_order":order,"report_id":original["report"]["id"],"reason":"correct posting"}),
    )
    .await;
    let corrected = apply("post_operation_report", "assembly-corrected", inputs).await;
    apply(
        "post_operation_report",
        "assembly-balance",
        json!({"work_order":order,"operation":"assembly","quantity":9,"wip_inputs":[right["id"]]}),
    )
    .await;
    apply("complete_operation", "assembly-complete", operation).await;
    Box::pin(receive_finished_output(
        client, run, order, serial, false, false,
    ))
    .await;
    let backward = invoke(
        "trace_serial_backward",
        json!({"work_order":order,"serial_number":serial,"limit":100}),
    )
    .await;
    let forward = invoke(
        "trace_lot_forward",
        json!({"work_order":order,"lot_id":"LOT-1","limit":100}),
    )
    .await;
    for result in [backward, forward] {
        let edges = result["edges"].as_array().unwrap();
        assert!(
            edges
                .iter()
                .any(|edge| edge["operation"] == "machining" && edge["work_center"] == "MACH-01")
        );
        let coating = edges
            .iter()
            .find(|edge| edge["kind"] == "coating_input")
            .unwrap();
        assert_eq!(coating["process_record"], "COAT-CLOSE");
        assert!(edges.iter().any(|edge| edge["kind"] == "coating_output"
            && edge["source"] == coating["target"]
            && edge["target"]["id"] == left["id"]));
        assert!(edges.iter().any(|edge| edge["kind"] == "wip_consumption"
            && edge["source"]["id"] == left["id"]
            && edge["target"]["id"] == corrected["report"]["id"]));
        assert!(edges.iter().any(|edge| edge["kind"] == "operation_output"
            && edge["operation"] == "assembly"
            && edge["source"]["id"] == original["report"]["id"]
            && edge["target"]["id"] == *serial
            && edge["status"] == "reversed"));
        assert!(edges.iter().any(|edge| edge["kind"] == "operation_output"
            && edge["source"]["id"] == corrected["report"]["id"]
            && edge["target"]["id"] == *serial
            && edge["status"] == "active"));
        assert!(
            edges
                .iter()
                .any(|edge| edge["kind"] == "finished_output_receipt"
                    && edge["target"]["id"] == "FG-LOT-2")
        );
    }
    let settled = invoke("reconcile_work_order", json!({"work_order":order})).await;
    assert_eq!(settled["balanced"], true, "{settled}");
    assert_eq!(settled["settlement"]["closed"], true);
    assert_eq!(settled["settlement"]["production"]["wip_open"], 0);
    assert_eq!(settled["settlement"]["production"]["received"], 10);
}

async fn assert_genealogy(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    serial: &Value,
    reversed_report: &Value,
    active_report: &Value,
) {
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let stable_cursor = cursor().await;
    let tools = call(
        client,
        "search_tools",
        json!({"run_id":run,"query":"genealogy"}),
    )
    .await;
    for name in [
        "trace_lot_forward",
        "trace_serial_backward",
        "list_genealogy_edges",
    ] {
        assert!(
            tools["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == name)
        );
    }
    let forward = invoke("trace_lot_forward", json!({"lot_id":"LOT-1"})).await;
    let edges = forward["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 7, "{forward}");
    assert!(
        edges
            .iter()
            .any(|edge| edge["target"]["id"] == *reversed_report && edge["status"] == "reversed")
    );
    assert!(
        edges
            .iter()
            .any(|edge| edge["target"]["id"] == *active_report && edge["status"] == "active")
    );
    assert!(edges.iter().all(|edge| edge["source"]["id"] != "LOT-2"));
    let backward = invoke(
        "trace_serial_backward",
        json!({"serial_number":serial,"work_order":order}),
    )
    .await;
    let edges = backward["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 2, "{backward}");
    assert_eq!(edges[0]["source"]["id"], "LOT-2");
    assert_eq!(edges[1]["target"]["id"], *serial);
    let first_page = invoke(
        "list_genealogy_edges",
        json!({"work_order":order,"limit":1}),
    )
    .await;
    let next = invoke(
        "list_genealogy_edges",
        json!({"work_order":order,"limit":1,"after_edge_id":first_page["next_after_edge_id"]}),
    )
    .await;
    assert_ne!(
        first_page["edges"][0]["edge_id"],
        next["edges"][0]["edge_id"]
    );
    assert_eq!(
        invoke(
            "trace_lot_forward",
            json!({"lot_id":"LOT-1","work_order":"WO-2"})
        )
        .await["edges"],
        json!([])
    );
    let isolated = call(
        client,
        "open_scenario",
        json!({"scenario_id":"cnc","version":37}),
    )
    .await;
    assert_eq!(
        business(
            client,
            &isolated["run_id"],
            "trace_serial_backward",
            json!({"serial_number":serial})
        )
        .await["edges"],
        json!([])
    );
    assert_eq!(cursor().await, stable_cursor);
}
fn operation_issue_scenarios<'a>(
    scenarios: &'a [(&'a str, u64, &'a str, &'a str, &'a str)],
) -> std::pin::Pin<Box<impl std::future::Future<Output = ()> + 'a>> {
    Box::pin(operation_issue_scenarios_with_quality(
        scenarios, None, false,
    ))
}

async fn operation_issue_scenarios_with_quality(
    scenarios: &[(&str, u64, &str, &str, &str)],
    quality_recovery: Option<QualityCheckpoint>,
    quality_dashboard: bool,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("inventory.sqlite3");
    let quality_facts = scenarios
        .iter()
        .any(|(scenario, ..)| *scenario == "cnc-quality-facts");
    if quality_facts {
        let mut definition: Value =
            serde_json::from_str(include_str!("../fixtures/cnc-machining-inspections.json"))
                .unwrap();
        definition["scenario_id"] = json!("cnc-quality-facts");
        definition["manufacturing"]["first_article_facts"] = json!(true);
        definition["production_flow"] = json!({
            "workshops":["W-A"],
            "work_centers":[{"id":"MACH-01","workshop":"W-A"},{"id":"MACH-02","workshop":"W-A"},
                {"id":"COAT-01","workshop":"W-A"},{"id":"ASM-01","workshop":"W-A"},{"id":"QA-01","workshop":"W-A"}],
            "devices":[{"id":"MILL-1","work_center":"MACH-01"},{"id":"MILL-2","work_center":"MACH-02"},
                {"id":"COAT-DEVICE","work_center":"COAT-01"},{"id":"ASM-DEVICE","work_center":"ASM-01"},
                {"id":"QA-DEVICE","work_center":"QA-01"}]
        });
        let registered = register_definition(&db, definition);
        assert!(
            registered.status.success(),
            "{}",
            String::from_utf8_lossy(&registered.stderr)
        );
    }
    let needs_clock_control = scenarios.iter().any(|(scenario, version, ..)| {
        (*scenario == "assembly" && *version == 29)
            || (*scenario == "cnc" && matches!(*version, 48 | 49))
    });
    let settings = dir.path().join("production-settings.sqlite");
    let settings = settings.to_str().unwrap();
    let (client, _child) = Box::pin(async {
        if quality_dashboard {
            configure_site_a(
                settings,
                &["MACH-01", "MACH-02", "ASM-01", "QA-01", "COAT-01"],
            )
            .await;
            connect_with_flags(
                &db,
                "0",
                &[
                    "--scenario-tools",
                    "--control-tools",
                    "--production-site",
                    "SITE-A",
                    "--production-settings-db",
                    settings,
                ],
            )
            .await
        } else {
            connect_options(&db, "0", true, needs_clock_control || quality_facts).await
        }
    })
    .await;
    timeout(Duration::from_secs(30), Box::pin(async {
        for &(scenario,version,order,operation,center) in scenarios {
            let opened=call(&client,"open_scenario",json!({"scenario_id":scenario,"version":version})).await;
            assert_eq!(opened["ok"],true,"{opened}");
            let run=&opened["run_id"];
            let invoke=async |name:&str,args| business(&client,run,name,args).await;
            let cursor=async || call(&client,"get_run",json!({"run_id":run})).await["cursor"].clone();
            let write=async |name:&str,key:&str,mut args:Value| {
                args["expected_cursor"]=cursor().await;
                args["idempotency_key"]=json!(key);
                invoke(name,args).await
            };
            let apply=async |name:&str,key:&str,args| {
                let result=write(name,key,args).await;
                assert_eq!(result["ok"],true,"{name}: {result}");
                result
            };
            let mut route = json!({(operation):{"work_center":center,"predecessors":[]}});
            if matches!(version,36..=49) {
                route["assembly"]=json!({"work_center":"ASM-01","predecessors":["machining"]});
            }
            if matches!(version,45..=49) {
                route["coating"]=json!({"work_center":"COAT-01","predecessors":["machining"]});
                route["assembly"]["predecessors"]=json!(["coating"]);
            }
            if version >= 41 {
                route["inspection"]=json!({"work_center":"QA-01","predecessors":["assembly"]});
            }
            for (name,args) in [
                ("create_item",json!({"item_id":"FRAME","base_unit":"each"})),
                ("create_item",json!({"item_id":"WIRE","base_unit":"m"})),
                ("create_item_revision",json!({"item_id":"FRAME","revision":1,"name":"Frame"})),
                ("create_item_revision",json!({"item_id":"WIRE","revision":1,"name":"Wire"})),
                ("activate_revision",json!({"revision_type":"item","item_id":"FRAME","revision":1})),
                ("activate_revision",json!({"revision_type":"item","item_id":"WIRE","revision":1})),
                ("create_bom_revision",json!({"item_id":"FRAME","revision":1})),
                ("set_bom_components",json!({"item_id":"FRAME","revision":1,"components":{"WIRE":{"revision":1,"quantity":2,"unit":"m"}}})),
                ("activate_revision",json!({"revision_type":"bom","item_id":"FRAME","revision":1})),
                ("create_route_revision",json!({"item_id":"FRAME","revision":1})),
                ("set_route_operations",json!({"item_id":"FRAME","revision":1,"operations":route})),
                ("activate_revision",json!({"revision_type":"route","item_id":"FRAME","revision":1})),
                ("create_inspection_plan_revision",json!({"plan_id":"QA","revision":1,"characteristics":{"width":{"unit":"mm","lower_limit":1,"upper_limit":2}}})),
                ("activate_inspection_plan_revision",json!({"plan_id":"QA","revision":1})),
            ].into_iter().enumerate().map(|(i,(name,args))| (format!("setup-{i}"),(name,args))) {
                apply(args.0,&name,args.1).await;
            }
            let mut args=json!({"work_order":order,"definition_selection":{"item_id":"FRAME","inspection_plan_id":"QA"}});
            let readiness=invoke("get_release_readiness",args.clone()).await;
            assert_eq!(readiness["ready"],true,"{readiness}");
            args["snapshot_fingerprint"]=readiness["definition_snapshot"]["fingerprint"].clone();
            apply("release_work_order",order,args).await;

            apply("create_receipt","receipt",json!({"receipt_id":"RC-1","item_id":"WIRE","revision":1,"quantity":"2","requires_inspection":false})).await;
            apply("assign_receipt_tracking","track",json!({"receipt_id":"RC-1","lot_id":"LOT-1","supplier_lot":"SUP","location":"RAW-02"})).await;
            apply("post_receipt","post",json!({"receipt_id":"RC-1"})).await;
            let reserve=json!({"reservation_id":"RS-1","work_order":order,"lot_id":"LOT-1","quantity":"1.5"});
            if (scenario == "cnc" && version == 34) || (scenario == "assembly" && version == 28) {
                Box::pin(partial_lot_transfer(&client,run,order,operation,center)).await;
                continue;
            }
            if scenario == "assembly" && matches!(version, 27 | 29) {
                Box::pin(assembly_material_reconciliation(&client, run, order, operation, center, version == 29)).await;
                continue;
            }
            if version == 32 {
                let described=call(&client,"describe_tool",json!({"run_id":run,"name":"reverse_inventory_movement"})).await;
                assert_eq!(described["tool"]["input"]["properties"]["movement_type"]["enum"],json!(["transfer","receipt"]));
                let mut request=json!({"movement_type":"receipt","movement_id":"RC-1","reversal_id":"REV-1","reason":"receipt entry error"});
                let history=invoke("list_inventory_movements",json!({"movement_type":"receipt"})).await;
                let stock=||invoke("get_stock_balance",json!({"item_id":"WIRE","location":"RAW-02"}));
                assert_eq!(stock().await["balance"]["on_hand"],"2");
                apply("create_stock_transfer","draft",json!({"transfer_id":"TR-1","lot_id":"LOT-1",
                    "source_location":"RAW-02","destination_location":"RAW-01","reason":"reposition"})).await;
                apply("reserve_material","reserved",reserve.clone()).await;
                let before=cursor().await;
                assert_eq!(write("reverse_inventory_movement","in-use",request.clone()).await["code"],"RECEIPT_HAS_DEPENDENCIES");
                assert_eq!(cursor().await,before);
                apply("release_reservation","release",json!({"reservation_id":"RS-1"})).await;
                request["expected_cursor"]=cursor().await;
                request["idempotency_key"]=json!("reverse-receipt");
                let result=invoke("reverse_inventory_movement",request.clone()).await;
                assert_eq!(result["ok"],true,"{result}");
                assert_eq!(result["receipt_reversal"]["quantity"],"2");
                assert_eq!(result["receipt_reversal"]["location"],"RAW-02");
                assert_eq!(invoke("reverse_inventory_movement",request.clone()).await,result);
                assert_eq!(write("reverse_inventory_movement","duplicate",request.clone()).await["code"],"RECEIPT_ALREADY_REVERSED");
                assert_eq!(stock().await["balance"]["on_hand"],"0");
                assert_eq!(stock().await["balance"]["available"],"0");
                assert_eq!(invoke("get_lot",json!({"lot_id":"LOT-1"})).await["code"],"LOT_NOT_FOUND");
                assert_eq!(invoke("list_lots",json!({})).await["lots"],json!([]));
                assert_eq!(invoke("list_inventory_movements",json!({"movement_type":"receipt"})).await,history);
                assert_eq!(write("post_stock_transfer","post-after-reverse",json!({"transfer_id":"TR-1"})).await["code"],"LOT_NOT_FOUND");
                let mut attempted=reserve;
                attempted["reservation_id"]=json!("RS-2");
                assert_eq!(write("reserve_material","reserve-after-reverse",attempted).await["code"],"LOT_NOT_FOUND");
                apply("create_receipt","pending-receipt",json!({"receipt_id":"RC-2","item_id":"WIRE","revision":1,"quantity":"1","requires_inspection":true})).await;
                request["movement_id"]=json!("RC-2");
                assert_eq!(write("reverse_inventory_movement","unposted",request.clone()).await["code"],"RECEIPT_NOT_POSTED");
                apply("assign_receipt_tracking","pending-track",json!({"receipt_id":"RC-2","lot_id":"LOT-2","supplier_lot":"SUP","location":"RAW-02"})).await;
                apply("post_receipt","pending-post",json!({"receipt_id":"RC-2"})).await;
                assert_eq!(stock().await["balance"]["pending_inspection"],"1");
                assert_eq!(write("reverse_inventory_movement","id-taken",request.clone()).await["code"],"REVERSAL_ID_ALREADY_EXISTS");
                request["reversal_id"]=json!("REV-2");
                apply("reverse_inventory_movement","pending-reverse",request).await;
                assert_eq!(stock().await["balance"]["pending_inspection"],"0");
                let (peer,_child)=connect_mode(&db,"0",true).await;
                let page=business(&peer,run,"list_inventory_movements",json!({"movement_type":"receipt_reversal","limit":1,"location":"RAW-02"})).await;
                assert_eq!(page["movements"],json!([result["receipt_reversal"]]));
                assert_eq!(page["next_after_movement_id"],"REV-1");
                let next=invoke("list_inventory_movements",json!({"movement_type":"receipt_reversal","after_movement_id":"REV-1"})).await;
                assert_eq!(next["movements"][0]["reversal_id"],"REV-2");
                assert!(next["next_after_movement_id"].is_null());
                apply("create_receipt","inspected-receipt",json!({"receipt_id":"RC-3","item_id":"WIRE","revision":1,"quantity":"1","requires_inspection":true})).await;
                apply("assign_receipt_tracking","inspected-track",json!({"receipt_id":"RC-3","lot_id":"LOT-3","supplier_lot":"SUP","location":"RAW-02"})).await;
                apply("post_receipt","inspected-post",json!({"receipt_id":"RC-3"})).await;
                apply("create_inspection","receipt-inspection",json!({"work_order":order,"inspection_id":"IN-1","specification_version":"QA@1","receipt_id":"RC-3"})).await;
                let before=cursor().await;
                assert_eq!(write("reverse_inventory_movement","inspection-blocked",json!({"movement_type":"receipt","movement_id":"RC-3","reversal_id":"REV-3","reason":"correct entry"})).await["code"],"RECEIPT_HAS_DEPENDENCIES");
                assert_eq!(cursor().await,before);
                assert_eq!(stock().await["balance"]["pending_inspection"],"1");

                continue;
            }
            if (30..=31).contains(&version) {
                let search=call(&client,"search_tools",json!({"run_id":run})).await;
                for name in ["create_stock_transfer","post_stock_transfer"] {
                    assert!(search["tools"].as_array().unwrap().iter().any(|tool|tool["name"]==name));
                }
                let draft_args=json!({"transfer_id":"TR-1","lot_id":"LOT-1","source_location":"RAW-02",
                    "destination_location":"RAW-01","reason":"reposition"});
                let draft=apply("create_stock_transfer","draft",draft_args.clone()).await;
                assert_eq!(draft["transfer"]["status"],"draft");
                let mut competing=draft_args;
                competing["transfer_id"]=json!("TR-2");
                apply("create_stock_transfer","draft-competing",competing).await;
                let balance=|location:Option<&str>| invoke("get_stock_balance",if let Some(location)=location {json!({"item_id":"WIRE","location":location})} else {json!({"item_id":"WIRE"})});
                assert_eq!(balance(Some("RAW-02")).await["balance"]["on_hand"],"2");
                assert_eq!(balance(Some("RAW-01")).await["balance"]["on_hand"],"0");
                let post=json!({"transfer_id":"TR-1"});
                apply("reserve_material","reserved",reserve.clone()).await;
                let before=cursor().await;
                assert_eq!(write("post_stock_transfer","blocked",post.clone()).await["code"],"LOT_COMMITTED");
                assert_eq!(cursor().await,before);
                apply("release_reservation","release",json!({"reservation_id":"RS-1"})).await;
                let mut submitted=post;
                submitted["expected_cursor"]=cursor().await;
                submitted["idempotency_key"]=json!("transfer-post");
                let receipt=invoke("post_stock_transfer",submitted.clone()).await;
                assert_eq!(receipt["transfer"]["quantity"],"2","{receipt}");
                assert_eq!(invoke("post_stock_transfer",submitted).await,receipt);
                assert_eq!(write("post_stock_transfer","duplicate-post",json!({"transfer_id":"TR-1"})).await["code"],"TRANSFER_ALREADY_POSTED");
                assert_eq!(write("post_stock_transfer","stale-source",json!({"transfer_id":"TR-2"})).await["code"],"TRANSFER_SOURCE_CHANGED");
                assert_eq!(balance(Some("RAW-02")).await["balance"]["on_hand"],"0");
                assert_eq!(balance(Some("RAW-01")).await["balance"]["on_hand"],"2");
                assert_eq!(balance(None::<&str>).await["balance"]["on_hand"],"2");
                assert_eq!(invoke("get_lot",json!({"lot_id":"LOT-1"})).await["lot"]["location"],"RAW-01");
                assert_eq!(invoke("list_lots",json!({"location":"RAW-01"})).await["lots"][0]["lot_id"],"LOT-1");
                assert_eq!(invoke("list_inventory_movements",json!({"location":"RAW-02"})).await["movements"][0]["lot_id"],"LOT-1");
                let mut pick=reserve;
                pick["reservation_id"]=json!("RS-2");
                assert_eq!(apply("reserve_material","reserve-moved",pick).await["reservation"]["location"],"RAW-01");
                apply("pick_material","pick-moved",json!({"reservation_id":"RS-2"})).await;
                apply("dispatch_operation","dispatch-moved",json!({"work_order":order,"operation":operation,"work_center":center})).await;
                let issued=apply("issue_material_to_operation","issue-moved",json!({"reservation_id":"RS-2","operation":operation})).await;
                apply("create_stock_transfer","draft-back",json!({"transfer_id":"TR-3","lot_id":"LOT-1",
                    "source_location":"RAW-01","destination_location":"RAW-02","reason":"return to storage"})).await;
                assert_eq!(write("post_stock_transfer","issued-block",json!({"transfer_id":"TR-3"})).await["code"],"LOT_COMMITTED");
                let returned=apply("return_unused_material","returned",json!({"movement_id":"RET-1","reservation_id":"RS-2","quantity":"1.5","reason":"unused"})).await;
                if version == 31 {
                    assert_eq!(write("reverse_inventory_movement","dependent-issue",json!({
                        "movement_type":"transfer","movement_id":"TR-1","reversal_id":"TR-5","reason":"dependent issue"
                    })).await["code"],"TRANSFER_HAS_DEPENDENCIES");
                }
                apply("post_stock_transfer","posted-back",json!({"transfer_id":"TR-3"})).await;
                assert_eq!(invoke("list_inventory_movements",json!({"movement_type":"issue","location":"RAW-01"})).await["movements"],json!([issued["reservation"]]));
                assert_eq!(invoke("list_inventory_movements",json!({"movement_type":"return","location":"RAW-01"})).await["movements"],json!([returned["movement"]]));
                let (peer,_child)=connect_mode(&db,"0",true).await;
                let page=business(&peer,run,"list_inventory_movements",json!({"movement_type":"transfer","limit":1,"location":"RAW-02"})).await;
                assert_eq!(page["movements"],json!([receipt["transfer"]]));
                assert_eq!(page["next_after_movement_id"],"TR-1");
                let next=invoke("list_inventory_movements",json!({"movement_type":"transfer","after_movement_id":"TR-1"})).await;
                assert_eq!(next["movements"][0]["transfer_id"],"TR-3");
                apply("create_receipt","pending-receipt",json!({"receipt_id":"RC-2","item_id":"WIRE","revision":1,"quantity":"1","requires_inspection":true})).await;
                apply("assign_receipt_tracking","pending-track",json!({"receipt_id":"RC-2","lot_id":"LOT-2","supplier_lot":"SUP","location":"RAW-02"})).await;
                apply("post_receipt","pending-post",json!({"receipt_id":"RC-2"})).await;
                apply("create_stock_transfer","pending-draft",json!({"transfer_id":"TR-4","lot_id":"LOT-2",
                    "source_location":"RAW-02","destination_location":"RAW-01","reason":"pending inspection"})).await;
                assert_eq!(write("post_stock_transfer","pending-transfer",json!({"transfer_id":"TR-4"})).await["code"],"LOT_PENDING_INSPECTION");
                if version == 31 {
                    let tool=call(&client,"describe_tool",json!({"run_id":run,"name":"reverse_inventory_movement"})).await;
                    assert_eq!(tool["tool"]["input"]["properties"]["movement_type"]["enum"],json!(["transfer"]));
                    let mut reversal=json!({"movement_type":"transfer","movement_id":"TR-3","reversal_id":"TR-5","reason":"wrong destination"});
                    let mut attempt=reversal.clone();
                    attempt["movement_type"]=json!("receipt");
                    assert_eq!(write("reverse_inventory_movement","type-invalid",attempt).await["code"],"INVALID_ARGUMENT");
                    for (movement,code) in [("TR-2","TRANSFER_NOT_POSTED"),("TR-1","TRANSFER_HAS_DEPENDENCIES"),("missing","TRANSFER_NOT_FOUND")] {
                        let mut attempt=reversal.clone();
                        attempt["movement_id"]=json!(movement);
                        let before=cursor().await;
                        assert_eq!(write("reverse_inventory_movement",movement,attempt).await["code"],code);
                        assert_eq!(cursor().await,before);
                    }
                    apply("reserve_material","reserved-again",json!({"reservation_id":"RS-3","work_order":order,"lot_id":"LOT-1","quantity":"1"})).await;
                    assert_eq!(write("reverse_inventory_movement","committed-reversal",reversal.clone()).await["code"],"LOT_COMMITTED");
                    apply("release_reservation","release-again",json!({"reservation_id":"RS-3"})).await;
                    reversal["expected_cursor"]=cursor().await;
                    reversal["idempotency_key"]=json!("reverse-transfer");
                    let result=invoke("reverse_inventory_movement",reversal.clone()).await;
                    assert_eq!(result["ok"],true,"{result}");
                    assert_eq!(result["transfer"]["reverses_transfer_id"],"TR-3");
                    assert_eq!(result["transfer"]["source_location"],"RAW-02");
                    assert_eq!(result["transfer"]["destination_location"],"RAW-01");
                    assert_eq!(result["transfer"]["quantity"],"2");
                    assert_eq!(invoke("reverse_inventory_movement",reversal.clone()).await,result);
                    reversal["reversal_id"]=json!("TR-6");
                    assert_eq!(write("reverse_inventory_movement","already-reversed",reversal.clone()).await["code"],"TRANSFER_ALREADY_REVERSED");
                    reversal["movement_id"]=json!("TR-5");
                    assert_eq!(write("reverse_inventory_movement","reverse-reversal",reversal).await["code"],"TRANSFER_IS_REVERSAL");
                    assert_eq!(balance(Some("RAW-01")).await["balance"]["on_hand"],"2");
                    assert_eq!(balance(Some("RAW-02")).await["balance"]["on_hand"],"1");
                    assert_eq!(balance(Some("RAW-02")).await["balance"]["pending_inspection"],"1");
                    let journal=business(&peer,run,"list_inventory_movements",json!({"movement_type":"transfer","after_movement_id":"TR-1"})).await;
                    assert_eq!(journal["movements"],json!([next["movements"][0],result["transfer"]]));
                    continue;
                }

                assert_eq!(invoke("hold_material",json!({"batch":"LOT-1","reason":"segregate","idempotency_key":"hold-transfer"})).await["ok"],true);
                assert_eq!(write("post_stock_transfer","held-transfer",json!({"transfer_id":"TR-2"})).await["code"],"MATERIAL_HELD");

                continue;
            }

            apply("reserve_material","reserve",reserve.clone()).await;
            let issue=json!({"reservation_id":"RS-1","operation":operation});
            assert_eq!(write("issue_material_to_operation","issue",issue.clone()).await["code"],"RESERVATION_STATE_INVALID");
            apply("pick_material","pick",json!({"reservation_id":"RS-1"})).await;
            assert_eq!(write("issue_material_to_operation","issue",issue.clone()).await["code"],"ISSUE_OPERATION_NOT_ELIGIBLE");
            apply("dispatch_operation","dispatch",json!({"work_order":order,"operation":operation,"work_center":center})).await;
            if matches!(version,48 | 49) {
                apply("set_operation_tool","mount-primary",json!({"work_order":order,"operation":operation,"tool_id":"CUT-A","reason":"initial setup"})).await;
            }
            if matches!(version,46 | 47) {
                let prep=json!({"work_order":order,"operation":operation});
                let mut setup=json!({"work_order":order,"operation":operation,"tool_id":"CUT-A","reason":"initial setup"});
                apply("set_operation_tool","mount-primary",setup.clone()).await;
                apply("reassign_operation","switch-machine",json!({"work_order":order,"operation":operation,"work_center":"MACH-02"})).await;
                let before=cursor().await;
                assert_eq!(write("start_operation","start-unconfigured",prep).await["code"],"TOOL_SETUP_REQUIRED");
                assert_eq!(write("set_operation_tool","wrong-tool",setup.clone()).await["code"],"TOOL_NOT_QUALIFIED");
                assert_eq!(cursor().await,before);
                setup["tool_id"]=json!("CUT-B");
                setup["expected_cursor"]=before;
                setup["idempotency_key"]=json!("mount-alternate");
                let configured=invoke("set_operation_tool",setup.clone()).await;
                assert_eq!(configured["ok"],true,"{configured}");
                assert_eq!(invoke("set_operation_tool",setup).await,configured);
            }
            assert_eq!(write("issue_material_to_operation","issue",json!({"reservation_id":"RS-1","operation":"missing"})).await["code"],"ISSUE_OPERATION_NOT_FOUND");
            let balance=||invoke("get_stock_balance",json!({"item_id":"WIRE","location":"RAW-02"}));
            assert_eq!(balance().await["balance"]["on_hand"],"2");
            assert_eq!(balance().await["balance"]["reserved"],"1.5");
            let mut submitted=issue.clone();
            submitted["expected_cursor"]=cursor().await;
            submitted["idempotency_key"]=json!("issue");
            let first=invoke("issue_material_to_operation",submitted.clone()).await;
            assert_eq!(first["reservation"]["status"],"issued","{first}");
            assert_eq!(first["reservation"]["work_center"],if matches!(version,46 | 47) {"MACH-02"} else {center});
            assert_eq!(balance().await["balance"]["on_hand"],"0.5");
            assert_eq!(balance().await["balance"]["available"],"0.5");
            assert_eq!(balance().await["balance"]["reserved"],"0");
            assert_eq!(invoke("issue_material_to_operation",submitted).await,first);
            assert_eq!(write("issue_material_to_operation","duplicate",issue).await["code"],"RESERVATION_STATE_INVALID");
            if matches!(version,47..=49) {
                if quality_dashboard {
                    Box::pin(inspect_quality_dashboard(
                        &db, settings, &client, run, order, scenario == "cnc-quality-facts",
                    )).await;
                } else {
                    Box::pin(cnc_machining_inspections(&client, run, order, version >= 48, scenario == "cnc-quality-facts", None)).await;
                }
                if version == 49 {
                    Box::pin(close_with_operation_genealogy(&client,run,order)).await;
                }
                continue;
            }
            if matches!(version,36..=46) {
                Box::pin(move_and_consume_wip(&client,run,order,operation,version==37,version==38,version,quality_recovery)).await;
                let (peer,_child)=connect_mode(&db,"0",true).await;
                let lots=business(&peer,run,"get_wip",json!({"work_order":order})).await;
                let lots=lots["lots"].as_array().unwrap();
                assert_eq!(lots.iter().filter(|lot|lot["status"]=="consumed").count(),2);
                assert_eq!(lots.iter().filter(|lot|lot["status"]=="merged").count(),if matches!(version,39 | 40) {2} else {0});
                assert_eq!(lots.len(),match version { 44..=46 => 5, 39 | 40 => 4, _ => 2 });
                continue;
            }
            if version == 35 {
                Box::pin(reported_wip_output(&client,run,order,operation)).await;
                let (peer,_child)=connect_mode(&db,"0",true).await;
                let entries=business(&peer,run,"get_wip",json!({"work_order":order})).await;
                assert_eq!(entries["lots"][0]["status"],"held");
                assert_eq!(entries["lots"][1]["status"],"reversed");
                continue;
            }
            if version == 33 {
                let issue_reversal=json!({"movement_type":"issue","movement_id":"RS-1","reversal_id":"REV-ISSUE","reason":"incorrect issue"});
                apply("start_operation","start",json!({"work_order":order,"operation":operation})).await;
                let report=json!({"work_order":order,"operation":operation,"quantity":1,"material_inputs":{"RS-1":"0.25"}});
                let reported=apply("post_operation_report","report",report.clone()).await;
                assert_eq!(write("reverse_inventory_movement","report-dependent",issue_reversal.clone()).await["code"],"MOVEMENT_HAS_DEPENDENCIES");
                apply("reverse_operation_report","undo-report",json!({"work_order":order,"report_id":reported["report"]["id"],"reason":"correct issue"})).await;
                let returned=apply("return_unused_material","return-stock",json!({"movement_id":"RET-1","reservation_id":"RS-1","quantity":"0.5","reason":"unused"})).await;
                assert_eq!(balance().await["balance"]["on_hand"],"1");
                assert_eq!(write("reverse_inventory_movement","return-dependent",issue_reversal.clone()).await["code"],"MOVEMENT_HAS_DEPENDENCIES");
                apply("reserve_material","reserve-returned",json!({"reservation_id":"RS-2","work_order":order,"lot_id":"LOT-1","quantity":"0.75"})).await;
                let mut return_reversal=json!({"movement_type":"return","movement_id":"RET-1","reversal_id":"REV-RETURN","reason":"incorrect return"});
                let before=cursor().await;
                assert_eq!(write("reverse_inventory_movement","stock-committed",return_reversal.clone()).await["code"],"LOT_AVAILABLE_QUANTITY_EXCEEDED");
                assert_eq!(cursor().await,before);
                apply("release_reservation","release-returned",json!({"reservation_id":"RS-2"})).await;
                apply("create_receipt","replacement-receipt",json!({"receipt_id":"RC-2","item_id":"WIRE","revision":1,"quantity":"19","requires_inspection":false})).await;
                apply("assign_receipt_tracking","replacement-track",json!({"receipt_id":"RC-2","lot_id":"LOT-2","supplier_lot":"SUP","location":"RAW-01"})).await;
                apply("post_receipt","replacement-post",json!({"receipt_id":"RC-2"})).await;
                apply("reserve_material","replacement-reservation",json!({"reservation_id":"RS-3","work_order":order,"lot_id":"LOT-2","quantity":"19"})).await;
                assert_eq!(write("reverse_inventory_movement","over-order",return_reversal.clone()).await["code"],"ORDER_REQUIREMENT_EXCEEDED");
                apply("release_reservation","release-replacement",json!({"reservation_id":"RS-3"})).await;

                return_reversal["expected_cursor"]=cursor().await;
                return_reversal["idempotency_key"]=json!("reverse-return");
                let undo_return=invoke("reverse_inventory_movement",return_reversal.clone()).await;
                assert_eq!(undo_return["operation_reversal"]["quantity"],"0.5","{undo_return}");
                assert_eq!(invoke("reverse_inventory_movement",return_reversal.clone()).await,undo_return);
                assert_eq!(write("reverse_inventory_movement","duplicate-return",return_reversal).await["code"],"MOVEMENT_ALREADY_REVERSED");
                assert_eq!(balance().await["balance"]["on_hand"],"0.5");
                assert_eq!(invoke("get_material_requirements",json!({"work_order":order})).await["requirements"][0]["issued"],"1.5");
                let undo_issue=apply("reverse_inventory_movement","reverse-issue",issue_reversal.clone()).await;
                assert_eq!(undo_issue["operation_reversal"]["quantity"],"1.5");
                assert_eq!(write("reverse_inventory_movement","duplicate-issue",issue_reversal).await["code"],"MOVEMENT_ALREADY_REVERSED");
                assert_eq!(balance().await["balance"]["on_hand"],"2");
                assert!(invoke("get_material_requirements",json!({"work_order":order})).await["requirements"][0]["issued"].is_null());
                assert_eq!(write("post_operation_report","after-correction",report).await["code"],"MATERIAL_ISSUE_NOT_FOUND");
                assert_eq!(invoke("list_inventory_movements",json!({"movement_type":"issue"})).await["movements"],json!([first["reservation"]]));
                assert_eq!(invoke("list_inventory_movements",json!({"movement_type":"return"})).await["movements"],json!([returned["movement"]]));
                let (peer,_child)=connect_mode(&db,"0",true).await;
                let list=business(&peer,run,"list_inventory_movements",json!({"movement_type":"operation_reversal","location":"RAW-02","limit":1})).await;
                assert_eq!(list["movements"],json!([undo_issue["operation_reversal"]]));
                assert_eq!(list["next_after_movement_id"],"REV-ISSUE");
                let next=invoke("list_inventory_movements",json!({"movement_type":"operation_reversal","after_movement_id":"REV-ISSUE"})).await;
                assert_eq!(next["movements"],json!([undo_return["operation_reversal"]]));
                continue;
            }
            if version >= 28 {
                let descriptor = call(&client, "describe_tool", json!({"run_id":run,"name":"post_operation_report"})).await;
                assert_eq!(descriptor["tool"]["input"]["properties"]["material_inputs"]["type"], "object", "{descriptor}");
                assert_eq!(write("cancel_work_order","cancel",json!({"work_order":order,"reason":"cancel"})).await["code"],"ORDER_HAS_EXECUTION");
                apply("start_operation","start",json!({"work_order":order,"operation":operation})).await;
                let mut report = json!({"work_order":order,"operation":operation,"quantity":1});
                let before = cursor().await;
                assert_eq!(write("post_operation_report","missing",report.clone()).await["code"],"MATERIAL_INPUTS_REQUIRED");
                report["material_inputs"] = json!({"other-run":"0.5"});
                assert_eq!(write("post_operation_report","unissued",report.clone()).await["code"],"MATERIAL_ISSUE_NOT_FOUND");
                assert_eq!(cursor().await,before);
                report["material_inputs"] = json!({"RS-1":"1.125"});
                report["idempotency_key"] = json!("partial");
                report["expected_cursor"] = before;
                let first_report = invoke("post_operation_report",report.clone()).await;
                assert_eq!(first_report["ok"],true,"{first_report}");
                assert_eq!(first_report["report"]["material_inputs"],json!([{
                    "reservation_id":"RS-1","lot_id":"LOT-1","quantity":"1.125","unit":"m"
                }]));
                assert_eq!(first_report["remaining"],9);
                assert_eq!(invoke("post_operation_report",report.clone()).await,first_report);
                report["material_inputs"] = json!({"RS-1":"0.376"});
                let after = cursor().await;
                assert_eq!(write("post_operation_report","excess",report.clone()).await["code"],"MATERIAL_ISSUE_QUANTITY_EXCEEDED");
                assert_eq!(cursor().await,after);
                report["material_inputs"] = json!({"RS-1":"0.375"});
                let second = apply("post_operation_report","second",report.clone()).await;
                assert_eq!(second["reported_quantity"],2);
                apply("reverse_operation_report","reverse",json!({"work_order":order,"report_id":second["report"]["id"],"reason":"correct input"})).await;
                apply("post_operation_report","corrected",report).await;
                assert_eq!(balance().await["balance"]["on_hand"],"0.5");
                let reports=invoke("list_operation_reports",json!({"work_order":order,"operation":operation})).await;
                assert_eq!(reports["reports"].as_array().unwrap().len(),3);
                assert_eq!(reports["reports"][1]["reversed"],true);
                assert_eq!(reports["reports"][1]["material_inputs"],second["report"]["material_inputs"]);
                if version == 29 {
                    let search = call(&client,"search_tools",json!({"run_id":run})).await;
                    assert!(search["tools"].as_array().unwrap().iter().any(|tool|tool["name"]=="return_unused_material"));
                    let mut returned=json!({"movement_id":"RET-1","reservation_id":"RS-1","quantity":"0.25","reason":"unused"});
                    let before=cursor().await;
                    assert_eq!(write("return_unused_material","consumed",returned.clone()).await["code"],"RETURN_EXCEEDS_UNUSED_QUANTITY");
                    assert_eq!(cursor().await,before);
                    apply("reverse_operation_report","reverse-corrected",json!({"work_order":order,"report_id":reports["reports"][2]["id"],"reason":"correct input"})).await;
                    returned["expected_cursor"]=cursor().await;
                    returned["idempotency_key"]=json!("return");
                    let receipt=invoke("return_unused_material",returned.clone()).await;
                    assert_eq!(receipt["ok"],true,"{receipt}");
                    assert_eq!(receipt["movement"]["location"],"RAW-02");
                    assert_eq!(receipt["movement"]["lot_id"],"LOT-1");
                    assert_eq!(invoke("return_unused_material",returned.clone()).await,receipt);
                    assert_eq!(write("return_unused_material","duplicate-movement",returned).await["code"],"RETURN_MOVEMENT_ALREADY_EXISTS");
                    assert_eq!(write("post_operation_report","returned-input",json!({"work_order":order,"operation":operation,"quantity":1,"material_inputs":{"RS-1":"0.126"}})).await["code"],"MATERIAL_ISSUE_QUANTITY_EXCEEDED");
                    apply("return_unused_material","return-rest",json!({"movement_id":"RET-2","reservation_id":"RS-1","quantity":"0.125","reason":"unused"})).await;
                    assert_eq!(balance().await["balance"]["on_hand"],"0.875");
                    let requirements=invoke("get_material_requirements",json!({"work_order":order})).await;
                    assert_eq!(requirements["requirements"][0]["issued"],"1.125");
                    let (peer,_child)=connect_mode(&db,"0",true).await;
                    let page=business(&peer,run,"list_inventory_movements",json!({"movement_type":"return","limit":1,"location":"RAW-02"})).await;
                    assert_eq!(page["movements"],json!([receipt["movement"]]));
                    assert_eq!(page["next_after_movement_id"],"RET-1");
                    let next=invoke("list_inventory_movements",json!({"movement_type":"return","after_movement_id":"RET-1"})).await;
                    assert_eq!(next["movements"][0]["quantity"],"0.125");
                    assert!(next["next_after_movement_id"].is_null());
                    apply("reserve_material","reserve-again",json!({"reservation_id":"RS-4","work_order":order,"lot_id":"LOT-1","quantity":"0.875"})).await;
                    assert_eq!(balance().await["balance"]["available"],"0");
                    let issued=invoke("list_inventory_movements",json!({"movement_type":"issue"})).await;
                    assert_eq!(issued["movements"],json!([first["reservation"]]));
                    let held=invoke("hold_material",json!({"batch":"LOT-1","reason":"segregate lot","idempotency_key":"hold-return"})).await;
                    assert_eq!(held["ok"],true,"{held}");
                    let at_hold=cursor().await;
                    assert_eq!(write("return_unused_material","held-return",json!({"movement_id":"RET-3","reservation_id":"RS-1","quantity":"0.001","reason":"held"})).await["code"],"MATERIAL_HELD");
                    assert_eq!(cursor().await,at_hold);

                    continue;
                }

            }
            let counts=invoke("get_material_requirements",json!({"work_order":order})).await;
            assert_eq!(counts["requirements"][0]["issued"],"1.5");
            assert_eq!(counts["requirements"][0]["shortage"],if scenario=="cnc" {"18"} else {"0"});
            let mut unavailable=reserve;
            unavailable["reservation_id"]=json!("RS-2");
            unavailable["quantity"]=json!("0.6");
            assert_eq!(write("reserve_material","after-issue",unavailable).await["code"],
                if scenario=="cnc" {"LOT_AVAILABLE_QUANTITY_EXCEEDED"} else {"ORDER_REQUIREMENT_EXCEEDED"});
            apply("reserve_material","rs3",json!({"reservation_id":"RS-3","work_order":order,"lot_id":"LOT-1","quantity":"0.5"})).await;
            apply("pick_material","pick3",json!({"reservation_id":"RS-3"})).await;
            apply("create_inspection","qc",json!({"inspection_id":"QC-1","work_order":order,"specification_version":"QA@1"})).await;
            apply("record_measurement","out-of-range",json!({"inspection_id":"QC-1","characteristic":"width",
                "unit":"mm","value":3,"lower_limit":1,"upper_limit":2})).await;
            apply("complete_inspection","complete-qc",json!({"inspection_id":"QC-1"})).await;
            let blocked_at=cursor().await;
            assert_eq!(write("issue_material_to_operation","blocked",json!({"reservation_id":"RS-3","operation":operation})).await["code"],"QUALITY_HOLD");
            assert_eq!(cursor().await,blocked_at);
            assert_eq!(balance().await["balance"]["on_hand"],"0.5");
            let (peer,_child)=connect_mode(&db,"0",true).await;
            let journal=business(&peer,run,"list_inventory_movements",json!({"movement_type":"issue","location":"RAW-02"})).await;
            assert_eq!(journal["movements"],json!([first["reservation"]]));
            assert_eq!(invoke("list_inventory_movements",json!({})).await["movements"][0]["quantity"],"2");
        }
    })).await.unwrap();
}

#[tokio::test]
async fn p9d_22_smt_shared_material_and_genealogy() {
    smt_shared_material(3).await;
}

#[tokio::test]
async fn p9d_32_smt_lot_hold_recovery() {
    capture_p9d_evidence("p9d-smt-lot-holds.json", smt_shared_material(4)).await;
}

#[tokio::test]
async fn p11_01_smt_split_reel_placement() {
    smt_shared_material(5).await;
}

#[tokio::test]
async fn p11_02_smt_splice_allocates_by_serial() {
    smt_shared_material(6).await;
}

#[tokio::test]
async fn p11_04_smt_aoi_review_by_board() {
    smt_shared_material(7).await;
}

#[tokio::test]
async fn p11_06_smt_recall_impact_across_orders() {
    smt_shared_material(8).await;
}

#[tokio::test]
async fn p11_08_smt_rework_issued_replacement() {
    smt_shared_material(9).await;
}

async fn smt_shared_material(version: u64) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("smt-ledger.sqlite3");
    let (client, _child) = connect_options(&db, "0", true, version >= 8).await;
    timeout(WAIT, async {
        let opened = call(&client,"open_scenario",json!({"scenario_id":"smt","version":version})).await;
        assert_eq!(opened["ok"],true,"{opened}");
        let run=&opened["run_id"];
        let invoke=async |name:&str,args| business(&client,run,name,args).await;
        let cursor=async || call(&client,"get_run",json!({"run_id":run})).await["cursor"].clone();
        let write=async |name:&str,key:&str,mut args:Value| {
            args["idempotency_key"]=json!(key);
            if !matches!(name,"smt_load"|"smt_aoi"|"smt_split"|"smt_finish") {
                args["expected_cursor"]=cursor().await;
            }
            invoke(name,args).await
        };
        let apply=async |name:&str,key:&str,args| {
            let value=write(name,key,args).await;
            assert_eq!(value["ok"],true,"{name}: {value}");
            value
        };
        Box::pin(prepare_smt_shared_material(&client,run,false)).await;
        if matches!(version,6..=9) {
            Box::pin(smt_spliced_panel(&client,run,version)).await;
            return;
        }
        let reel = if version == 5 {
            apply("create_stock_transfer","split-reel",json!({"transfer_id":"TR-SMT","lot_id":"REEL-C","child_lot_id":"REEL-C-SPLIT","quantity":"2","source_location":"RAW-01","destination_location":"RAW-02","reason":"split for feeder"})).await;
            apply("post_stock_transfer","post-reel-split",json!({"transfer_id":"TR-SMT"})).await;
            assert_eq!(invoke("get_lot",json!({"lot_id":"REEL-C-SPLIT"})).await["lot"]["parent_lot_id"],"REEL-C");
            assert_eq!(write("smt_load","unknown-lot",json!({"slot":"F1","reel":"MISSING"})).await["code"],"REEL_NOT_FOUND");
            "REEL-C-SPLIT"
        } else {"REEL-C"};
        let mut reservation=json!({"reservation_id":"RS-1","work_order":"WO-A","lot_id":reel,"quantity":"3"});
        assert_eq!(write("reserve_material","excess-demand",reservation.clone()).await["code"],"ORDER_REQUIREMENT_EXCEEDED");
        reservation["quantity"]=json!("2");
        apply("reserve_material","reserve",reservation).await;
        apply("pick_material","pick",json!({"reservation_id":"RS-1"})).await;
        let issue=json!({"reservation_id":"RS-1","operation":"placement"});
        let placement=json!({"panel":"P-A","slot":"F1","reservation_id":"RS-1"});
        apply("smt_load","load-other",json!({"slot":"F1","reel":if version == 5 {"REEL-C"} else {"REEL-R"}})).await;
        assert_eq!(write("smt_place","unissued",placement.clone()).await["code"],"MATERIAL_ISSUE_NOT_FOUND");
        apply("create_inspection","inspect",json!({"work_order":"WO-A","inspection_id":"INS-1","specification_version":"QA@1"})).await;
        apply("record_measurement","measure",json!({"inspection_id":"INS-1","characteristic":"width","value":3,"unit":"mm","lower_limit":1,"upper_limit":2})).await;
        apply("complete_inspection","complete-inspection",json!({"inspection_id":"INS-1"})).await;
        let review=json!({"inspection_id":"INS-1","responsible":"QA","reason":"placement investigation","evidence":"QA-LOG"});
        apply("open_nonconformance","open",review.clone()).await;
        apply("place_quality_hold","hold",review.clone()).await;
        let frozen=cursor().await;
        assert_eq!(write("issue_material_to_operation","issue",issue.clone()).await["code"],"QUALITY_HOLD");
        assert_eq!(write("smt_place","place",placement.clone()).await["code"],"QUALITY_HOLD");
        assert_eq!(cursor().await,frozen);
        let mut conceded=review.clone();
        conceded["decision"]=json!("concession");
        apply("disposition_nonconformance","disposition",conceded).await;
        apply("release_quality_hold","release-quality",review).await;
        let issued=apply("issue_material_to_operation","issue",issue).await;
        assert_eq!(issued["reservation"]["work_center"],"SMT-1");
        assert_eq!(write("smt_place","wrong-reel",placement.clone()).await["code"],"FEEDER_LOT_MISMATCH");
        apply("smt_load","load-reel",json!({"slot":"F1","reel":reel})).await;
        if version >= 4 {
            apply("hold_stock_lot","hold-before-place",json!({"lot_id":"REEL-C","hold_id":"H-PRE","reason":"supplier review"})).await;
            let before=cursor().await;
            assert_eq!(write("smt_place","blocked-place",placement.clone()).await["code"],"MATERIAL_HELD");
            assert_eq!(cursor().await,before);
            assert_eq!(invoke("trace_lot_forward",json!({"lot_id":"REEL-C"})).await["edges"],json!([]));
            apply("release_stock_lot_hold","release-before-place",json!({"hold_id":"H-PRE","reason":"review cleared"})).await;
        }
        let mut placement=placement;
        placement["expected_cursor"]=cursor().await;
        placement["idempotency_key"]=json!("place");
        let placed=invoke("smt_place",placement.clone()).await;
        assert_eq!(placed["ok"],true,"{placed}");
        assert_eq!(invoke("smt_place",placement).await,placed);
        if version == 4 {
            apply("hold_stock_lot","hold-after-place",json!({"lot_id":"REEL-C","hold_id":"H-POST","reason":"supplier review"})).await;
            let before=cursor().await;
            assert_eq!(write("smt_aoi","aoi",json!({"panel":"P-A","result":"pass"})).await["code"],"MATERIAL_HELD");
            assert_eq!(write("smt_split","split",json!({"panel":"P-A"})).await["code"],"MATERIAL_HELD");
            assert_eq!(cursor().await,before);
            let mut release=json!({"work_order":"WO-B","definition_selection":{"item_id":"BOARD","inspection_plan_id":"QA"}});
            release["snapshot_fingerprint"]=invoke("get_release_readiness",release.clone()).await["definition_snapshot"]["fingerprint"].clone();
            apply("release_work_order","release-other-order",release).await;
            apply("create_receipt","other-receipt",json!({"receipt_id":"RC-2","item_id":"COMPONENT","revision":1,"quantity":"2","requires_inspection":false})).await;
            apply("assign_receipt_tracking","other-track",json!({"receipt_id":"RC-2","lot_id":"REEL-R","supplier_lot":"SUP-R","location":"RAW-02"})).await;
            apply("post_receipt","other-post",json!({"receipt_id":"RC-2"})).await;
            apply("reserve_material","other-reserve",json!({"reservation_id":"RS-2","work_order":"WO-B","lot_id":"REEL-R","quantity":"2"})).await;
            apply("pick_material","other-pick",json!({"reservation_id":"RS-2"})).await;
            apply("issue_material_to_operation","other-issue",json!({"reservation_id":"RS-2","operation":"placement"})).await;
            apply("smt_load","other-feed",json!({"slot":"F2","reel":"REEL-R"})).await;
            apply("smt_place","other-place",json!({"panel":"P-B","slot":"F2","reservation_id":"RS-2"})).await;
            apply("smt_aoi","other-aoi",json!({"panel":"P-B","result":"pass"})).await;
            apply("smt_split","other-split",json!({"panel":"P-B"})).await;
            apply("smt_finish","other-finish",json!({"serial":"B-01"})).await;
            assert_eq!(invoke("trace_serial_backward",json!({"serial_number":"B-01"})).await["edges"][0]["source"]["id"],"REEL-R");
            apply("release_stock_lot_hold","release-after-place",json!({"hold_id":"H-POST","reason":"review cleared"})).await;
        }
        apply("smt_aoi","aoi",json!({"panel":"P-A","result":"pass"})).await;
        let split=apply("smt_split","split",json!({"panel":"P-A"})).await;
        if version == 4 {
            apply("hold_stock_lot","hold-after-split",json!({"lot_id":"REEL-C","hold_id":"H-FIN","reason":"supplier review"})).await;
            let before=cursor().await;
            assert_eq!(write("smt_finish","finish-a",json!({"serial":"A-01"})).await["code"],"MATERIAL_HELD");
            assert_eq!(cursor().await,before);
            apply("release_stock_lot_hold","release-after-split",json!({"hold_id":"H-FIN","reason":"review cleared"})).await;
            assert_eq!(apply("smt_finish","finish-a",json!({"serial":"A-01"})).await["finished"],true);
        }
        assert_eq!(split["serial_numbers"],json!(["A-01","A-02"]));
        assert_eq!(invoke("get_stock_balance",json!({"item_id":"COMPONENT","location":"RAW-01"})).await["balance"]["on_hand"],"1");
        let forward=invoke("trace_lot_forward",json!({"lot_id":"REEL-C"})).await;
        assert_eq!(forward["edges"].as_array().unwrap().len(),if version == 5 {4} else {3});
        assert!(forward["edges"].as_array().unwrap().iter().any(|edge| edge["reservation_id"]=="RS-1"));
        if version == 5 {
            assert!(forward["edges"].as_array().unwrap().iter().any(|edge| edge["kind"]=="material_split"
                && edge["source"]["id"]=="REEL-C" && edge["target"]["id"]==reel));
            assert_eq!(write("reverse_inventory_movement","reverse-used-reel",json!({"movement_type":"transfer","movement_id":"TR-SMT","reversal_id":"REV-SMT","reason":"incorrect split"})).await["code"],"TRANSFER_HAS_DEPENDENCIES");
        }
        let (peer,_child)=connect_mode(&db,"0",true).await;
        let backward=business(&peer,run,"trace_serial_backward",json!({"serial_number":"A-01"})).await;
        assert_eq!(backward["edges"][0]["source"]["id"],reel);
        if version == 5 {
            assert!(backward["edges"].as_array().unwrap().iter().any(|edge| edge["kind"]=="material_split" && edge["source"]["id"]=="REEL-C"));
        }
        assert_eq!(backward["edges"][0]["quantity"],"2");
        let cnc=call(&client,"open_scenario",json!({"scenario_id":"cnc","version":42})).await;
        for name in ["reserve_material","issue_material_to_operation","trace_lot_forward","trace_serial_backward"] {
            let smt=call(&client,"describe_tool",json!({"run_id":run,"name":name})).await;
            let cnc=call(&client,"describe_tool",json!({"run_id":cnc["run_id"],"name":name})).await;
            assert_eq!(smt["tool"],cnc["tool"],"{name}");
        }
    }).await.unwrap();
}

async fn prepare_smt_shared_material(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    trusted_write: bool,
) {
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let apply = async |name: &str, key: &str, mut args: Value| {
        args["idempotency_key"] = json!(key);
        args["expected_cursor"] =
            call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
        let mut request = json!({"run_id":run,"name":name,"arguments":args});
        if trusted_write {
            request["authorization_ref"] = json!(format!("smt-setup-{key}"));
        }
        let result = call(client, "call_tool", request).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    for (index,(name,args)) in [
        ("create_item",json!({"item_id":"BOARD","base_unit":"each"})),
        ("create_item",json!({"item_id":"COMPONENT","base_unit":"each"})),
        ("create_item_revision",json!({"item_id":"BOARD","revision":1,"name":"Board"})),
        ("create_item_revision",json!({"item_id":"COMPONENT","revision":1,"name":"Component"})),
        ("activate_revision",json!({"revision_type":"item","item_id":"BOARD","revision":1})),
        ("activate_revision",json!({"revision_type":"item","item_id":"COMPONENT","revision":1})),
        ("create_bom_revision",json!({"item_id":"BOARD","revision":1})),
        ("set_bom_components",json!({"item_id":"BOARD","revision":1,"components":{"COMPONENT":{"revision":1,"quantity":1,"unit":"each"}}})),
        ("activate_revision",json!({"revision_type":"bom","item_id":"BOARD","revision":1})),
        ("create_route_revision",json!({"item_id":"BOARD","revision":1})),
        ("set_route_operations",json!({"item_id":"BOARD","revision":1,"operations":{"placement":{"work_center":"SMT-1","predecessors":[]}}})),
        ("activate_revision",json!({"revision_type":"route","item_id":"BOARD","revision":1})),
        ("create_inspection_plan_revision",json!({"plan_id":"QA","revision":1,"characteristics":{"width":{"unit":"mm","lower_limit":1,"upper_limit":2}}})),
        ("activate_inspection_plan_revision",json!({"plan_id":"QA","revision":1})),
    ].into_iter().enumerate() {
        apply(name,&format!("setup-{index}"),args).await;
    }
    let mut release = json!({"work_order":"WO-A","definition_selection":{"item_id":"BOARD","inspection_plan_id":"QA"}});
    let readiness = invoke("get_release_readiness", release.clone()).await;
    assert_eq!(readiness["ready"], true, "{readiness}");
    release["snapshot_fingerprint"] = readiness["definition_snapshot"]["fingerprint"].clone();
    assert_eq!(
        apply("release_work_order", "release", release).await["definition_snapshot"],
        readiness["definition_snapshot"]
    );
    let required = invoke("get_material_requirements", json!({"work_order":"WO-A"})).await;
    assert_eq!(required["requirements"][0]["required"], "2");
    apply("create_receipt","reel-receipt",json!({"receipt_id":"RC-1","item_id":"COMPONENT","revision":1,"quantity":"3","requires_inspection":false})).await;
    apply(
        "assign_receipt_tracking",
        "reel-tracking",
        json!({"receipt_id":"RC-1","lot_id":"REEL-C","supplier_lot":"SUP-C","location":"RAW-01"}),
    )
    .await;
    apply("post_receipt", "reel-post", json!({"receipt_id":"RC-1"})).await;
}

async fn smt_spliced_panel(client: &RunningService<RoleClient, ()>, run: &Value, version: u64) {
    let review_aoi = version == 7;
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["idempotency_key"] = json!(key);
        if !matches!(name, "smt_load" | "smt_aoi" | "smt_split" | "smt_finish") {
            args["expected_cursor"] = cursor().await;
        }
        invoke(name, args).await
    };
    let apply = async |name: &str, key: &str, args| {
        let result = write(name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    apply("create_receipt","new-receipt",json!({"receipt_id":"RC-2","item_id":"COMPONENT","revision":1,"quantity":"1","requires_inspection":false})).await;
    apply(
        "assign_receipt_tracking",
        "new-tracking",
        json!({"receipt_id":"RC-2","lot_id":"REEL-N","supplier_lot":"SUP-N","location":"RAW-02"}),
    )
    .await;
    apply("post_receipt", "new-post", json!({"receipt_id":"RC-2"})).await;
    for (lot, reservation, key) in [("REEL-C", "RS-OLD", "old"), ("REEL-N", "RS-NEW", "new")] {
        apply(
            "reserve_material",
            &format!("{key}-reserve"),
            json!({"reservation_id":reservation,"work_order":"WO-A","lot_id":lot,"quantity":"1"}),
        )
        .await;
        apply(
            "pick_material",
            &format!("{key}-pick"),
            json!({"reservation_id":reservation}),
        )
        .await;
        apply(
            "issue_material_to_operation",
            &format!("{key}-issue"),
            json!({"reservation_id":reservation,"operation":"placement"}),
        )
        .await;
    }
    let old = apply("smt_load", "load-old", json!({"slot":"F1","reel":"REEL-C"})).await;
    let splice = apply(
        "smt_splice_reel",
        "splice",
        json!({"slot":"F1","reel":"REEL-N"}),
    )
    .await;
    assert_ne!(splice["load_id"], old["load_id"]);
    let place = |ids| json!({"panel":"P-A","slot":"F1","reservation_ids":ids});
    let before = cursor().await;
    assert_eq!(
        write("smt_place", "wrong-order", place(["RS-NEW", "RS-OLD"])).await["code"],
        "SPLICE_SEQUENCE_INVALID"
    );
    assert_eq!(cursor().await, before);
    apply(
        "hold_stock_lot",
        "hold-old",
        json!({"lot_id":"REEL-C","hold_id":"H-PRE","reason":"supplier review"}),
    )
    .await;
    let before = cursor().await;
    assert_eq!(
        write("smt_place", "held-input", place(["RS-OLD", "RS-NEW"])).await["code"],
        "MATERIAL_HELD"
    );
    assert_eq!(cursor().await, before);
    apply(
        "release_stock_lot_hold",
        "release-old",
        json!({"hold_id":"H-PRE","reason":"review cleared"}),
    )
    .await;
    let mut request = place(["RS-OLD", "RS-NEW"]);
    request["expected_cursor"] = cursor().await;
    request["idempotency_key"] = json!("placement-splice");
    let placed = invoke("smt_place", request.clone()).await;
    assert_eq!(placed["ok"], true, "{placed}");
    assert_eq!(invoke("smt_place", request).await, placed);
    let split = json!({"panel":"P-A"});
    let mut review = json!({"panel":"P-A","decisions":{"A-01":"hold","A-02":"pass"},
        "responsible":"QA-01","reason":"manual board review","evidence":"AOI-IMAGE-1"});
    if review_aoi {
        assert_eq!(
            write("smt_review_aoi", "premature-review", review.clone()).await["code"],
            "AOI_REVIEW_NOT_ELIGIBLE"
        );
    }
    apply(
        "smt_aoi",
        "aoi-splice",
        json!({"panel":"P-A","result":if review_aoi {"fail"} else {"pass"}}),
    )
    .await;
    if review_aoi {
        let before = cursor().await;
        assert_eq!(
            write("smt_split", "no-review", split.clone()).await["code"],
            "AOI_REVIEW_REQUIRED"
        );
        let mut incomplete = review.clone();
        incomplete["decisions"] = json!({"A-01":"pass"});
        assert_eq!(
            write("smt_review_aoi", "incomplete-review", incomplete).await["code"],
            "INVALID_ARGUMENT"
        );
        assert_eq!(cursor().await, before);
        review["expected_cursor"] = before;
        review["idempotency_key"] = json!("board-review");
        let result = invoke("smt_review_aoi", review.clone()).await;
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(invoke("smt_review_aoi", review.clone()).await, result);
        assert_eq!(
            write("smt_review_aoi", "second-review", review).await["code"],
            "AOI_REVIEW_NOT_ELIGIBLE"
        );
    }
    apply("smt_split", "split-splice", split).await;
    if version >= 8 {
        Box::pin(smt_cross_order_recall(client, run, version == 9)).await;
        return;
    }
    for (serial, other, lot, load) in [
        ("A-01", "A-02", "REEL-C", &old),
        ("A-02", "A-01", "REEL-N", &splice),
    ] {
        let trace = invoke("trace_serial_backward", json!({"serial_number":serial})).await;
        let inputs: Vec<_> = trace["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|edge| edge["kind"] == "material_input")
            .collect();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0]["source"]["id"], lot);
        assert_eq!(inputs[0]["quantity"], "1");
        let forward = invoke("trace_lot_forward", json!({"lot_id":lot})).await;
        assert!(
            forward["edges"]
                .as_array()
                .unwrap()
                .iter()
                .all(|edge| edge["target"]["id"] != other)
        );
        let direct = invoke("smt_trace", json!({"subject":serial})).await;
        assert_eq!(direct["links"][0]["load_id"], load["load_id"]);
        assert_eq!(direct["links"][0]["reel"], lot);
        if review_aoi {
            assert_eq!(direct["links"][0]["aoi"], "fail");
            assert_eq!(
                direct["links"][0]["history"][1]["decision"],
                if serial == "A-01" { "hold" } else { "pass" }
            );
            assert_eq!(direct["links"][0]["history"][1]["evidence"], "AOI-IMAGE-1");
        }
    }
    apply(
        "hold_stock_lot",
        "hold-after-place",
        json!({"lot_id":"REEL-C","hold_id":"H-POST","reason":"supplier review"}),
    )
    .await;
    assert_eq!(
        write("smt_finish", "blocked-A", json!({"serial":"A-01"})).await["code"],
        "MATERIAL_HELD"
    );
    assert_eq!(
        apply("smt_finish", "clear-B", json!({"serial":"A-02"})).await["finished"],
        true
    );
    apply(
        "release_stock_lot_hold",
        "release-after-place",
        json!({"hold_id":"H-POST","reason":"review cleared"}),
    )
    .await;
    if review_aoi {
        assert_eq!(
            write("smt_finish", "resume-A", json!({"serial":"A-01"})).await["code"],
            "QUALITY_HOLD"
        );
    } else {
        assert_eq!(
            apply("smt_finish", "resume-A", json!({"serial":"A-01"})).await["finished"],
            true
        );
    }
    assert_eq!(
        invoke(
            "get_stock_balance",
            json!({"item_id":"COMPONENT","location":"RAW-01"})
        )
        .await["balance"]["on_hand"],
        "2"
    );
    assert_eq!(
        invoke(
            "get_stock_balance",
            json!({"item_id":"COMPONENT","location":"RAW-02"})
        )
        .await["balance"]["on_hand"],
        "0"
    );
}

async fn smt_cross_order_recall(
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    rework: bool,
) {
    let invoke = async |name: &str, args| business(client, run, name, args).await;
    let cursor = async || call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["idempotency_key"] = json!(key);
        if !matches!(
            name,
            "smt_load" | "smt_aoi" | "smt_split" | "smt_finish" | "smt_isolate" | "smt_retest"
        ) {
            args["expected_cursor"] = cursor().await;
        }
        invoke(name, args).await
    };
    let apply = async |name: &str, key: &str, args| {
        let result = write(name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    let mut release = json!({"work_order":"WO-B","definition_selection":{"item_id":"BOARD","inspection_plan_id":"QA"}});
    release["snapshot_fingerprint"]=invoke("get_release_readiness",release.clone()).await["definition_snapshot"]["fingerprint"].clone();
    apply("release_work_order", "release-recall-order", release).await;
    apply("create_stock_transfer","recall-split-reel",json!({"transfer_id":"TR-C","lot_id":"REEL-C","child_lot_id":"REEL-C-B","quantity":"2","source_location":"RAW-01","destination_location":"RAW-02","reason":"second feeder"})).await;
    apply(
        "post_stock_transfer",
        "recall-post-split",
        json!({"transfer_id":"TR-C"}),
    )
    .await;
    let reservation = json!({"reservation_id":"RS-B"});
    apply(
        "reserve_material",
        "reserve-recall",
        json!({"reservation_id":"RS-B","work_order":"WO-B","lot_id":"REEL-C-B","quantity":"2"}),
    )
    .await;
    apply("pick_material", "pick-recall", reservation.clone()).await;
    apply(
        "issue_material_to_operation",
        "issue-recall",
        json!({"reservation_id":"RS-B","operation":"placement"}),
    )
    .await;
    apply(
        "smt_load",
        "load-recall",
        json!({"slot":"F2","reel":"REEL-C-B"}),
    )
    .await;
    apply(
        "smt_place",
        "place-recall",
        json!({"panel":"P-B","slot":"F2","reservation_id":"RS-B"}),
    )
    .await;
    apply(
        "smt_aoi",
        "aoi-recall",
        json!({"panel":"P-B","result":"pass"}),
    )
    .await;
    apply("smt_finish", "finish-prior", json!({"serial":"A-01"})).await;
    assert_eq!(
        invoke("smt_get_recall_impact", json!({"event_cursor":1})).await["code"],
        "RECALL_NOT_DELIVERED"
    );
    assert_eq!(advance(client, run, 2).await["ok"], true);
    let read = delivered(client, run).await;
    let event = read["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "supplier_recall")
        .unwrap();
    let args = json!({"event_cursor":event["cursor"]});
    let current = cursor().await;
    let impact = invoke("smt_get_recall_impact", args.clone()).await;
    assert_eq!(cursor().await, current);
    assert_eq!(
        impact["targets"],
        json!([
            {"work_order":"WO-A","panel":"P-A","serial":"A-01","actual_reel":"REEL-C","split":true,"previously_finished":true},
            {"work_order":"WO-B","panel":"P-B","serial":"B-01","actual_reel":"REEL-C-B","split":false,"previously_finished":false},
            {"work_order":"WO-B","panel":"P-B","serial":"B-02","actual_reel":"REEL-C-B","split":false,"previously_finished":false}
        ])
    );
    let isolated = apply("smt_isolate", "isolate-recall", args.clone()).await;
    assert_eq!(isolated["affected"], json!(["A-01"]));
    assert_eq!(isolated["pending_serials"], json!(["B-01", "B-02"]));
    assert_eq!(
        write("smt_isolate", "isolate-second", args).await["code"],
        "RECALL_ALREADY_ISOLATED"
    );
    apply("smt_split", "split-after-recall", json!({"panel":"P-B"})).await;
    assert_eq!(
        apply("smt_finish", "finish-unaffected", json!({"serial":"A-02"})).await["finished"],
        true
    );
    for serial in ["A-01", "B-01", "B-02"] {
        assert_eq!(
            write("smt_finish", serial, json!({"serial":serial})).await["code"],
            "QUALITY_HOLD"
        );
        let trace = invoke("smt_trace", json!({"subject":serial})).await;
        assert_eq!(trace["links"][0]["finished"], false);
        assert_eq!(trace["links"][0]["quality"], "held");
    }
    let trace = invoke("trace_serial_backward", json!({"serial_number":"B-01"})).await;
    assert!(
        trace["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|edge| edge["kind"] == "material_split"
                && edge["source"]["id"] == "REEL-C"
                && edge["target"]["id"] == "REEL-C-B")
    );
    if rework {
        let args = json!({"serial":"A-01","replacement_reel":"REEL-F","reservation_id":"RS-F","reason":"supplier recall"});
        let before = cursor().await;
        assert_eq!(
            write("smt_rework", "unissued-replacement", args.clone()).await["code"],
            "MATERIAL_ISSUE_NOT_FOUND"
        );
        assert_eq!(cursor().await, before);
        apply("create_receipt","rework-receipt",json!({"receipt_id":"RC-F","item_id":"COMPONENT","revision":1,"quantity":"2","requires_inspection":false})).await;
        apply("assign_receipt_tracking","rework-track",json!({"receipt_id":"RC-F","lot_id":"REEL-F","supplier_lot":"SUP-F","location":"RAW-02"})).await;
        apply("post_receipt", "rework-post", json!({"receipt_id":"RC-F"})).await;
        let mut reserve =
            json!({"reservation_id":"RS-F","work_order":"WO-A","lot_id":"REEL-F","quantity":"2"});
        assert_eq!(
            write("reserve_material", "too-many-replacements", reserve.clone()).await["code"],
            "ORDER_REQUIREMENT_EXCEEDED"
        );
        reserve["quantity"] = json!("1");
        apply("reserve_material", "reserve-replacement", reserve).await;
        apply(
            "pick_material",
            "pick-replacement",
            json!({"reservation_id":"RS-F"}),
        )
        .await;
        apply(
            "issue_material_to_operation",
            "issue-replacement",
            json!({"reservation_id":"RS-F","operation":"placement"}),
        )
        .await;
        let mut request = args;
        request["expected_cursor"] = cursor().await;
        request["idempotency_key"] = json!("rework-A");
        let replaced = invoke("smt_rework", request.clone()).await;
        assert_eq!(replaced["quality"], "awaiting_retest", "{replaced}");
        assert_eq!(invoke("smt_rework", request).await, replaced);
        assert_eq!(
            write("smt_finish", "before-retest", json!({"serial":"A-01"})).await["code"],
            "RETEST_REQUIRED"
        );
        apply(
            "hold_stock_lot",
            "hold-replacement",
            json!({"hold_id":"H-F","lot_id":"REEL-F","reason":"incoming review"}),
        )
        .await;
        assert_eq!(
            write(
                "smt_retest",
                "held-retest",
                json!({"serial":"A-01","result":"pass"})
            )
            .await["code"],
            "MATERIAL_HELD"
        );
        apply(
            "release_stock_lot_hold",
            "release-replacement",
            json!({"hold_id":"H-F","reason":"review cleared"}),
        )
        .await;
        apply(
            "smt_retest",
            "retest-A",
            json!({"serial":"A-01","result":"pass"}),
        )
        .await;
        assert_eq!(
            apply("smt_finish", "finish-reworked", json!({"serial":"A-01"})).await["finished"],
            true
        );
        let trace = invoke("trace_serial_backward", json!({"serial_number":"A-01"})).await;
        let inputs: Vec<_> = trace["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|edge| edge["kind"] == "material_input")
            .collect();
        assert_eq!(inputs.len(), 2);
        assert!(
            inputs
                .iter()
                .any(|edge| edge["source"]["id"] == "REEL-C" && edge["quantity"] == "1")
        );
        assert!(inputs.iter().any(|edge| edge["source"]["id"] == "REEL-F"
            && edge["quantity"] == "1"
            && edge["operation"] == "rework"
            && edge["target"]["id"] == replaced["report_id"]));
        let stock = invoke(
            "get_stock_balance",
            json!({"item_id":"COMPONENT","location":"RAW-02"}),
        )
        .await;
        assert_eq!(stock["balance"]["on_hand"], "1");
    }
}

#[tokio::test]
async fn p12_01_assembly_configuration_bom_effectivity() {
    assembly_configuration_bom(30, false).await;
}

#[tokio::test]
async fn p12_02_assembly_frozen_substitute() {
    assembly_configuration_bom(31, false).await;
}

#[tokio::test]
async fn p12_04_assembly_shared_resources() {
    assembly_configuration_bom(31, true).await;
}

#[tokio::test]
async fn p12_06_assembly_as_built_correction() {
    assembly_configuration_bom(32, false).await;
}

#[tokio::test]
async fn p12_08_assembly_versioned_retest() {
    assembly_configuration_bom(33, false).await;
}

async fn assembly_configuration_bom(version: u64, shared_resources: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_options(
        &dir.path().join("configuration.sqlite3"),
        "0",
        true,
        version == 33,
    )
    .await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"assembly","version":version}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let invoke = async |name: &str, args| business(&client, run, name, args).await;
    let write = async |name: &str, mut args: Value| {
        let cursor = call(&client, "get_run", json!({"run_id":run})).await["cursor"].clone();
        if !name.starts_with("assembly_") {
            args["expected_cursor"] = cursor.clone();
        }
        args["idempotency_key"] = json!(format!("{name}-{cursor}"));
        invoke(name, args).await
    };
    let apply = async |name: &str, args| {
        let result = write(name, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    let manifest = async || {
        invoke(
            "get_assembly_as_built",
            json!({"serial_number":"UNIT-E-01"}),
        )
        .await
    };
    if version == 32 {
        let search = call(
            &client,
            "search_tools",
            json!({"run_id":run,"query":"get_assembly_as_built"}),
        )
        .await;
        assert!(
            search["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "get_assembly_as_built")
        );
        let spec = call(
            &client,
            "describe_tool",
            json!({"run_id":run,"name":"get_assembly_as_built"}),
        )
        .await;
        assert_eq!(spec["tool"]["effect"], "read");
        let original = manifest().await;
        assert_eq!(original["builds"], json!([]));
        assert_eq!(original["work_order"], "WO-E");
        assert_eq!(
            invoke("get_assembly_as_built", json!({"serial_number":"UNKNOWN"})).await["code"],
            "SERIAL_NOT_FOUND"
        );
    }
    for item in ["FRAME", "BASE", "STANDARD", "RUGGED", "ALT"] {
        apply("create_item", json!({"item_id":item,"base_unit":"each"})).await;
        if item != "FRAME" {
            apply(
                "create_item_revision",
                json!({"item_id":item,"revision":1,"name":item}),
            )
            .await;
            apply(
                "activate_revision",
                json!({"item_id":item,"revision":1,"revision_type":"item"}),
            )
            .await;
        }
    }
    apply("create_inspection_plan_revision",json!({"plan_id":"QA","revision":1,"characteristics":{"width":{"unit":"mm","lower_limit":1,"upper_limit":2}}})).await;
    apply(
        "activate_inspection_plan_revision",
        json!({"plan_id":"QA","revision":1}),
    )
    .await;
    let activate = async |revision, rugged_quantity| {
        apply(
            "create_item_revision",
            json!({"item_id":"FRAME","revision":revision,"name":"Frame"}),
        )
        .await;
        apply(
            "activate_revision",
            json!({"item_id":"FRAME","revision":revision,"revision_type":"item"}),
        )
        .await;
        apply(
            "create_bom_revision",
            json!({"item_id":"FRAME","revision":revision}),
        )
        .await;
        let mut components = json!({"item_id":"FRAME","revision":revision,"components":{
            "BASE":{"revision":1,"quantity":1,"unit":"each"},
            "STANDARD":{"revision":1,"quantity":1,"unit":"each","configurations":["standard"]},
            "RUGGED":{"revision":1,"quantity":rugged_quantity,"unit":"each","configurations":["rugged"]}
        }});
        if version >= 31 && revision == 1 {
            components["components"]["STANDARD"]["alternate"] =
                json!({"item_id":"ALT","revision":1,"qualification_id":"QA-ALT-1"});
        }
        apply("set_bom_components", components).await;
        apply(
            "activate_revision",
            json!({"item_id":"FRAME","revision":revision,"revision_type":"bom"}),
        )
        .await;
        apply(
            "create_route_revision",
            json!({"item_id":"FRAME","revision":revision}),
        )
        .await;
        apply("set_route_operations",json!({"item_id":"FRAME","revision":revision,"operations":{"build":{"work_center":"CELL-A","predecessors":[]}}})).await;
        apply(
            "activate_revision",
            json!({"item_id":"FRAME","revision":revision,"revision_type":"route"}),
        )
        .await;
    };
    let selection = |order| json!({"work_order":order,"definition_selection":{"item_id":"FRAME","inspection_plan_id":"QA"}});
    let release = async |order| {
        let mut args = selection(order);
        let ready = invoke("get_release_readiness", args.clone()).await;
        assert_eq!(ready["ready"], true, "{ready}");
        args["snapshot_fingerprint"] = ready["definition_snapshot"]["fingerprint"].clone();
        args
    };
    activate(1, 2).await;
    let mut spoofed = selection("WO-E");
    spoofed["definition_selection"]["configuration"] = json!("rugged");
    assert_eq!(
        invoke("get_release_readiness", spoofed).await["code"],
        "INVALID_ARGUMENT"
    );
    let early = apply("release_work_order", release("WO-E").await).await;
    let stale = release("WO-L").await;
    activate(2, 3).await;
    assert_eq!(
        write("release_work_order", stale).await["code"],
        "SNAPSHOT_CHANGED"
    );
    let late = apply("release_work_order", release("WO-L").await).await;
    for (order, config, revision, required, excluded, released) in [
        ("WO-E", "standard", 1, "STANDARD", "RUGGED", &early),
        ("WO-L", "rugged", 2, "RUGGED", "STANDARD", &late),
    ] {
        let snapshot =
            invoke("get_order_snapshot", json!({"work_order":order})).await["snapshot"].clone();
        assert_eq!(snapshot, released["definition_snapshot"]);
        assert_eq!(snapshot["definition_selection"]["configuration"], config);
        assert_eq!(snapshot["bom"]["revision"], revision);
        let items = snapshot["bom"]["components"].as_object().unwrap();
        assert_eq!(items.len(), 2);
        assert!(
            items.contains_key("BASE")
                && items.contains_key(required)
                && !items.contains_key(excluded)
        );
        let material = invoke("get_material_requirements", json!({"work_order":order})).await;
        let rows = material["requirements"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let variant = rows.iter().find(|row| row["item_id"] == required).unwrap();
        assert_eq!(variant["required"], if order == "WO-E" { "1" } else { "3" });
    }
    let impact = invoke("assess_engineering_change", json!({"work_order":"WO-E"})).await;
    assert_eq!(impact["requires_review"], true, "{impact}");
    assert_eq!(
        impact["current"]["definition_selection"]["configuration"],
        "standard"
    );
    assert!(impact["current"]["bom"]["components"]["RUGGED"].is_null());
    if version >= 31 {
        assert_eq!(
            early["definition_snapshot"]["bom"]["components"]["STANDARD"]["alternate"]["qualification_id"],
            "QA-ALT-1"
        );
        assert!(impact["current"]["bom"]["components"]["STANDARD"]["alternate"].is_null());
        for item in ["BASE", "STANDARD", "ALT"] {
            let receipt = format!("RC-{item}");
            let lot = format!("LOT-{item}");
            apply("create_receipt",json!({"receipt_id":receipt,"item_id":item,"revision":1,"quantity":"1","requires_inspection":false})).await;
            apply("assign_receipt_tracking",json!({"receipt_id":receipt,"lot_id":lot,"supplier_lot":format!("SUP-{item}"),"location":"RAW-02"})).await;
            apply("post_receipt", json!({"receipt_id":receipt})).await;
        }
        let alt = json!({"reservation_id":"RS-ALT","work_order":"WO-E","lot_id":"LOT-ALT","quantity":"1"});
        let mut unqualified = alt.clone();
        unqualified["work_order"] = json!("WO-L");
        assert_eq!(
            write("reserve_material", unqualified).await["code"],
            "MATERIAL_NOT_REQUIRED"
        );
        apply("reserve_material", alt).await;
        assert_eq!(write("reserve_material",json!({"reservation_id":"RS-STD","work_order":"WO-E","lot_id":"LOT-STANDARD","quantity":"1"})).await["code"],"ORDER_REQUIREMENT_EXCEEDED");
        apply("reserve_material",json!({"reservation_id":"RS-BASE","work_order":"WO-E","lot_id":"LOT-BASE","quantity":"1"})).await;
        let scope = json!({"work_order":"WO-E","operation":"build"});
        apply(
            "dispatch_operation",
            json!({"work_order":"WO-E","operation":"build","work_center":"CELL-A"}),
        )
        .await;
        let list = async |center| {
            invoke("list_dispatch_queue", json!({"work_center":center})).await["operations"].clone()
        };
        let late_dispatch = json!({"work_order":"WO-L","operation":"build","work_center":"CELL-A"});
        if shared_resources {
            assert_eq!(list("CELL-A").await[0]["blocking"], "RESOURCE_BUSY");
            assert_eq!(list("CELL-B").await[0]["work_order"], "WO-L");
            assert!(list("CELL-B").await[0]["blocking"].is_null());
        }
        for reservation in ["RS-ALT", "RS-BASE"] {
            apply("pick_material", json!({"reservation_id":reservation})).await;
            apply(
                "issue_material_to_operation",
                json!({"reservation_id":reservation,"operation":"build"}),
            )
            .await;
        }
        apply("start_operation", scope.clone()).await;
        if shared_resources {
            apply(
                "pause_operation",
                json!({"work_order":"WO-E","operation":"build","reason":"inspect fixture"}),
            )
            .await;
            let before = call(&client, "get_run", json!({"run_id":run})).await["cursor"].clone();
            let busy = write("dispatch_operation", late_dispatch.clone()).await;
            assert_eq!(busy["code"], "RESOURCE_BUSY");
            assert_eq!(busy["occupied_by"], "WO-E");
            assert_eq!(
                call(&client, "get_run", json!({"run_id":run})).await["cursor"],
                before
            );
            assert_eq!(list("CELL-A").await[0]["blocking"], "RESOURCE_BUSY");
            apply("resume_operation", scope.clone()).await;
        }
        let report = apply(
            "post_operation_report",
            json!({"work_order":"WO-E","operation":"build","quantity":1,
            "material_inputs":{"RS-ALT":"1","RS-BASE":"1"}}),
        )
        .await;
        let inputs = report["report"]["material_inputs"].as_array().unwrap();
        let usage = inputs
            .iter()
            .find(|input| input["reservation_id"] == "RS-ALT")
            .unwrap();
        assert_eq!(usage["lot_id"], "LOT-ALT");
        assert_eq!(
            usage["substitute"],
            json!({"required_item_id":"STANDARD","qualification_id":"QA-ALT-1"})
        );
        let trace = invoke(
            "trace_serial_backward",
            json!({"serial_number":"UNIT-E-01"}),
        )
        .await;
        assert!(
            trace["edges"]
                .as_array()
                .unwrap()
                .iter()
                .any(|edge| edge["source"]["id"] == "LOT-ALT")
        );
        if shared_resources {
            assert_eq!(list("CELL-A").await[0]["blocking"], "RESOURCE_BUSY");
        }
        apply("complete_operation", scope).await;
        if version == 33 {
            let order = json!({"work_order":"WO-E"});
            apply("create_inspection_plan_revision",json!({"plan_id":"QA","revision":2,"characteristics":{"width":{"unit":"mm","lower_limit":1,"upper_limit":3}}})).await;
            apply(
                "activate_inspection_plan_revision",
                json!({"plan_id":"QA","revision":2}),
            )
            .await;
            let start = apply("assembly_start_test", order.clone()).await;
            let first = &start["state"]["tests"][0];
            assert_eq!(first["basis"]["specification_version"], "QA@1");
            assert_eq!(
                first["basis"]["snapshot_fingerprint"],
                early["definition_snapshot"]["fingerprint"]
            );
            assert_eq!(first["basis"]["build_report_id"], report["report"]["id"]);
            assert_eq!(
                write("assembly_finish_test", order.clone()).await["code"],
                "TEST_NOT_READY"
            );
            advance(&client, run, 2).await;
            let failed = apply("assembly_finish_test", order.clone()).await;
            assert_eq!(failed["state"]["tests"][0]["result"], "fail");
            assert_eq!(
                write("assembly_deliver", order.clone()).await["code"],
                "TEST_PASS_REQUIRED"
            );
            apply(
                "assembly_repair",
                json!({"work_order":"WO-E","reason":"adjust fixture alignment"}),
            )
            .await;
            let retry = apply("assembly_start_test", order.clone()).await;
            let second = &retry["state"]["tests"][1];
            assert_eq!(second["basis"]["specification_version"], "QA@1");
            assert_eq!(second["basis"]["build_report_id"], report["report"]["id"]);
            assert_eq!(
                second["basis"]["repair"],
                json!({"failed_test_ticket":first["ticket"],"reason":"adjust fixture alignment"})
            );
            advance(&client, run, 1).await;
            let passed = apply("assembly_finish_test", order.clone()).await;
            assert_eq!(passed["state"]["tests"][1]["result"], "pass");
            apply("assembly_deliver", order).await;
            let trace = invoke("assembly_trace", json!({"subject":"UNIT-E-01"})).await;
            assert_eq!(trace["links"][0]["tests"], passed["state"]["tests"]);
            assert_eq!(trace["links"][0]["delivery"]["serial"], "UNIT-E-01");
        }
        if version == 32 {
            let first = manifest().await;
            assert_eq!(first["bom_revision"], 1);
            assert_eq!(
                first["snapshot_fingerprint"],
                early["definition_snapshot"]["fingerprint"]
            );
            assert_eq!(first["builds"][0]["status"], "active");
            assert_eq!(
                first["builds"][0]["material_inputs"][0],
                json!({
                    "item_id":"ALT","revision":1,"reservation_id":"RS-ALT","lot_id":"LOT-ALT",
                    "quantity":"1","unit":"each","substitute":{"required_item_id":"STANDARD","qualification_id":"QA-ALT-1"}
                })
            );
            apply("reverse_operation_report", json!({"work_order":"WO-E","report_id":report["report"]["id"],"reason":"correct actual inputs"})).await;
            assert_eq!(manifest().await["builds"][0]["status"], "reversed");
            apply("return_unused_material", json!({"movement_id":"RET-ALT","reservation_id":"RS-ALT","quantity":"1","reason":"replace part"})).await;
            apply("reserve_material", json!({"reservation_id":"RS-STD","work_order":"WO-E","lot_id":"LOT-STANDARD","quantity":"1"})).await;
            apply("pick_material", json!({"reservation_id":"RS-STD"})).await;
            apply(
                "issue_material_to_operation",
                json!({"reservation_id":"RS-STD","operation":"build"}),
            )
            .await;
            let corrected = apply("post_operation_report", json!({
                "work_order":"WO-E","operation":"build","quantity":1,"material_inputs":{"RS-BASE":"1","RS-STD":"1"}
            })).await;
            let after = manifest().await;
            assert_eq!(
                after["builds"][0]["material_inputs"],
                first["builds"][0]["material_inputs"]
            );
            assert_eq!(after["builds"][0]["status"], "reversed");
            assert_eq!(after["builds"][1]["report_id"], corrected["report"]["id"]);
            assert_eq!(after["builds"][1]["status"], "active");
            assert!(
                after["builds"][1]["material_inputs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|input| input["lot_id"] == "LOT-STANDARD"
                        && input["item_id"] == "STANDARD"
                        && input["substitute"].is_null())
            );
            let edges = invoke(
                "trace_serial_backward",
                json!({"serial_number":"UNIT-E-01"}),
            )
            .await;
            let edges = edges["edges"].as_array().unwrap();
            assert!(
                edges
                    .iter()
                    .any(|edge| edge["source"]["id"] == "LOT-STANDARD")
            );
            assert!(
                edges
                    .iter()
                    .any(|edge| edge["source"]["id"] == "LOT-ALT" && edge["status"] == "reversed")
            );
        }
        if shared_resources {
            assert!(list("CELL-A").await[0]["blocking"].is_null());
            apply("dispatch_operation", late_dispatch).await;
            let reverse = json!({"work_order":"WO-E","report_id":report["report"]["id"],"reason":"correct the report"});
            assert_eq!(
                write("reverse_operation_report", reverse.clone()).await["code"],
                "RESOURCE_BUSY"
            );
            let current = invoke(
                "list_operation_reports",
                json!({"work_order":"WO-E","operation":"build"}),
            )
            .await;
            assert_eq!(current["reports"][0]["reversed"], false);
            apply(
                "reassign_operation",
                json!({"work_order":"WO-L","operation":"build","work_center":"CELL-C"}),
            )
            .await;
            apply("reverse_operation_report", reverse).await;
            let cell = invoke("get_resource_capability", json!({"work_center":"CELL-A"})).await;
            assert_eq!(cell["resource"]["occupied_by"], "WO-E");
        }
    }
}

#[tokio::test]
async fn p13_01_sheet_multi_order_nesting() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("nesting.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    let (peer, _peer_child) = connect_mode(&db, "0", true).await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"sheet-metal","version":2}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let search = call(
        &client,
        "search_tools",
        json!({"run_id":run,"query":"create_sheet_nest"}),
    )
    .await;
    assert!(
        search["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "create_sheet_nest")
    );
    let create = |id, stock, orders| json!({"nest_id":id,"stock":stock,"work_orders":orders});
    let orders = ["WO-SHEET-A", "WO-SHEET-B"];
    let (a, b) = tokio::join!(
        shop_action(
            &client,
            run,
            "create_sheet_nest",
            "a",
            create("N-A", "SHEET-FULL", orders)
        ),
        shop_action(
            &peer,
            run,
            "create_sheet_nest",
            "b",
            json!({"nest_id":"N-B","stock":"SHEET-FULL","work_orders":["WO-SHEET-C"]})
        )
    );
    let (owner, loser) = if a["ok"] == true {
        ("N-A", b)
    } else {
        ("N-B", a)
    };
    assert_eq!(loser["code"], "STOCK_RESERVED", "{loser}");
    assert_eq!(
        shop_action(
            &client,
            run,
            "cancel_sheet_nest",
            "cancel-owner",
            json!({"nest_id":owner})
        )
        .await["nest"]["status"],
        "cancelled"
    );
    let too_small = shop_action(
        &client,
        run,
        "create_sheet_nest",
        "small",
        create("N-S", "REM-OK", orders),
    )
    .await;
    assert_eq!(too_small["code"], "INSUFFICIENT_AREA");
    let duplicate = shop_action(
        &client,
        run,
        "create_sheet_nest",
        "duplicate",
        create("N-S", "SHEET-FULL", ["WO-SHEET-A", "WO-SHEET-A"]),
    )
    .await;
    assert_eq!(duplicate["code"], "DUPLICATE_WORK_ORDER");
    let request = create("N-FINAL", "SHEET-FULL", orders);
    let planned = shop_action(&client, run, "create_sheet_nest", "plan", request.clone()).await;
    assert_eq!(planned["cursor"], 3, "{planned}");
    assert_eq!(
        shop_action(&peer, run, "create_sheet_nest", "plan", request).await,
        planned
    );
    let conflict = shop_action(
        &peer,
        run,
        "create_sheet_nest",
        "conflict",
        create("N-X", "REM-OK", orders),
    )
    .await;
    assert_eq!(conflict["code"], "WORK_ORDER_ALLOCATED");
    let invalid = shop_action(
        &client,
        run,
        "cut_sheet_nest",
        "cut",
        json!({"nest_id":"N-FINAL","machine":"OTHER"}),
    )
    .await;
    assert_eq!(invalid["code"], "MACHINE_NOT_CAPABLE");
    let cut = shop_action(
        &client,
        run,
        "cut_sheet_nest",
        "cut",
        json!({"nest_id":"N-FINAL","machine":"LASER-B"}),
    )
    .await;
    assert_eq!(cut["cursor"], 4, "{cut}");
    let nest = &cut["nest"];
    assert_eq!(nest["status"], "cut");
    assert_eq!(
        nest["order_area_mm2"],
        json!({"WO-SHEET-A":600,"WO-SHEET-B":600})
    );
    assert_eq!(nest["lot"], "LOT-AL-1");
    assert_eq!(nest["input_mm2"], 1800);
    assert_eq!(nest["product_mm2"], 1200);
    assert_eq!(nest["scrap_mm2"], 100);
    assert_eq!(nest["remnant_mm2"], 500);
    assert_eq!(
        business(&peer, run, "get_sheet_nest", json!({"nest_id":"N-FINAL"})).await["nest"],
        *nest
    );
    assert_eq!(
        shop_action(
            &peer,
            run,
            "cut_sheet_nest",
            "repeat",
            json!({"nest_id":"N-FINAL","machine":"LASER-A"})
        )
        .await["code"],
        "INVALID_STATE"
    );
}

#[tokio::test]
async fn p13_03_sheet_dimensional_compatibility() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("dimensions.sqlite3"), "0", true).await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"sheet-metal","version":3}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let create = |id, stock, orders| json!({"nest_id":id,"stock":stock,"work_orders":orders});
    let write =
        async |name: &str, key: &str, args| shop_action(&client, run, name, key, args).await;
    assert_eq!(
        write(
            "create_sheet_nest",
            "strip",
            create("N-S", "REM-STRIP", vec!["WO-SHEET-C"])
        )
        .await["code"],
        "STOCK_DIMENSIONS_INSUFFICIENT"
    );
    let wide = write(
        "create_sheet_nest",
        "wide",
        create("N-W", "SHEET-FULL", vec!["WO-SHEET-A", "WO-SHEET-B"]),
    )
    .await;
    assert_eq!(wide["cursor"], 1, "{wide}");
    let fit = &wide["nest"]["dimensional_fit"];
    assert_eq!(
        fit["stock_dimensions"],
        json!({"length_mm":60,"width_mm":30})
    );
    assert_eq!(fit["size_grade"], "wide");
    assert_eq!(fit["eligible_machines"], json!(["LASER-B"]));
    assert_eq!(
        fit["order_footprints"]["WO-SHEET-A"],
        json!({"length_mm":30,"width_mm":20})
    );
    let bad = write(
        "cut_sheet_nest",
        "cut-wide",
        json!({"nest_id":"N-W","machine":"LASER-A"}),
    )
    .await;
    assert_eq!(bad["code"], "MACHINE_NOT_CAPABLE");
    assert_eq!(
        business(&client, run, "get_sheet_nest", json!({"nest_id":"N-W"})).await["nest"],
        wide["nest"]
    );
    let cut = write(
        "cut_sheet_nest",
        "cut-wide",
        json!({"nest_id":"N-W","machine":"LASER-B"}),
    )
    .await;
    assert_eq!(cut["cursor"], 2, "{cut}");
    assert_eq!(cut["nest"]["dimensional_fit"], *fit);
    let standard = write(
        "create_sheet_nest",
        "standard",
        create("N-STD", "REM-OK", vec!["WO-SHEET-C"]),
    )
    .await;
    assert_eq!(
        standard["nest"]["dimensional_fit"]["size_grade"],
        "standard"
    );
    assert_eq!(
        standard["nest"]["dimensional_fit"]["eligible_machines"],
        json!(["LASER-A", "LASER-B"])
    );
    assert_eq!(
        write(
            "cut_sheet_nest",
            "cut-standard",
            json!({"nest_id":"N-STD","machine":"LASER-A"})
        )
        .await["nest"]["status"],
        "cut"
    );
}

#[tokio::test]
async fn p13_05_sheet_remnant_return_and_reuse() {
    sheet_remnant_workflow(4).await;
}

#[tokio::test]
async fn p13_07_sheet_material_lineage() {
    sheet_remnant_workflow(5).await;
}

async fn sheet_remnant_workflow(version: u64) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("remnants.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    let (peer, _peer_child) = connect_mode(&db, "0", true).await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"sheet-metal","version":version}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let write =
        async |name: &str, key: &str, args| shop_action(&client, run, name, key, args).await;
    let plan = |nest, stock, order| json!({"nest_id":nest,"stock":stock,"work_orders":[order]});
    let request = json!({"nest_id":"FIRST","remnant_id":"REM-NEW"});
    assert_eq!(
        write(
            "create_sheet_nest",
            "plan",
            plan("FIRST", "SHEET-FULL", "WO-SHEET-A")
        )
        .await["cursor"],
        1
    );
    assert_eq!(
        write("return_sheet_remnant", "return", request.clone()).await["code"],
        "INVALID_STATE"
    );
    assert_eq!(
        write(
            "create_sheet_nest",
            "early",
            plan("SECOND", "REM-NEW", "WO-SHEET-B")
        )
        .await["code"],
        "STOCK_NOT_FOUND"
    );
    let cut = write(
        "cut_sheet_nest",
        "cut",
        json!({"nest_id":"FIRST","machine":"LASER-B"}),
    )
    .await;
    assert_eq!(cut["cursor"], 2);
    assert_eq!(cut["nest"]["remnant_mm2"], 900);
    assert_eq!(cut["nest"]["scrap_mm2"], 300);
    assert_eq!(
        cut["nest"]["remnant_dimensions"],
        json!({"length_mm":30,"width_mm":30})
    );
    let returned = write("return_sheet_remnant", "return", request.clone()).await;
    assert_eq!(returned["cursor"], 3, "{returned}");
    assert_eq!(returned["nest"]["returned_remnant"], "REM-NEW");
    assert_eq!(
        shop_action(
            &peer,
            run,
            "return_sheet_remnant",
            "return",
            request.clone()
        )
        .await,
        returned
    );
    assert_eq!(
        write("return_sheet_remnant", "duplicate", request).await["code"],
        "REMNANT_ALREADY_RETURNED"
    );
    let (a, b) = tokio::join!(
        write(
            "create_sheet_nest",
            "left",
            plan("LEFT", "REM-NEW", "WO-SHEET-B")
        ),
        shop_action(
            &peer,
            run,
            "create_sheet_nest",
            "right",
            plan("RIGHT", "REM-NEW", "WO-SHEET-D")
        )
    );
    let (winner, loser) = if a["ok"] == true { (a, b) } else { (b, a) };
    assert_eq!(winner["cursor"], 4, "{winner}");
    assert_eq!(loser["code"], "STOCK_RESERVED");
    assert_eq!(winner["nest"]["lot"], "LOT-AL-1");
    assert_eq!(winner["nest"]["parent_stock"], "SHEET-FULL");
    assert_eq!(winner["nest"]["input_mm2"], 900);
    let id = &winner["nest"]["nest_id"];
    let cut = write(
        "cut_sheet_nest",
        "reuse",
        json!({"nest_id":id,"machine":"LASER-A"}),
    )
    .await;
    assert_eq!(cut["cursor"], 5, "{cut}");
    assert_eq!(cut["nest"]["product_mm2"], 600);
    assert_eq!(cut["nest"]["scrap_mm2"], 300);
    assert_eq!(cut["nest"]["remnant_mm2"], 0);
    assert_eq!(
        write(
            "return_sheet_remnant",
            "empty",
            json!({"nest_id":id,"remnant_id":"EMPTY"})
        )
        .await["code"],
        "NO_REUSABLE_REMNANT"
    );
    if version == 5 {
        let trace = async |kind, subject| {
            business(
                &peer,
                run,
                "trace_sheet_material",
                json!({"subject_type":kind,"subject":subject}),
            )
            .await
        };
        let search = call(
            &peer,
            "search_tools",
            json!({"run_id":run,"query":"trace_sheet_material"}),
        )
        .await;
        assert!(
            search["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "trace_sheet_material")
        );
        assert_eq!(
            write(
                "create_sheet_nest",
                "unrelated",
                plan("UNRELATED", "REM-OK", "WO-SHEET-C")
            )
            .await["cursor"],
            6
        );
        assert_eq!(trace("work_order", "WO-SHEET-C").await["cuts"], json!([]));
        assert_eq!(
            write(
                "cut_sheet_nest",
                "cut-unrelated",
                json!({"nest_id":"UNRELATED","machine":"LASER-A"})
            )
            .await["cursor"],
            7
        );
        let root = trace("stock", "SHEET-FULL").await;
        assert_eq!(root["cuts"].as_array().unwrap().len(), 2);
        assert_eq!(root["cuts"][0]["nest_id"], "FIRST");
        assert_eq!(root["cuts"][0]["returned_remnant"], "REM-NEW");
        assert_eq!(root["cuts"][1]["nest_id"], *id);
        assert_eq!(root["cuts"][1]["parent_stock"], "SHEET-FULL");
        assert_eq!(trace("lot", "LOT-AL-1").await["cuts"], root["cuts"]);
        assert_eq!(
            trace("lot", "LOT-AL-2").await["cuts"][0]["nest_id"],
            "UNRELATED"
        );
        let order = winner["nest"]["order_area_mm2"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap();
        assert_eq!(trace("work_order", order).await["cuts"], root["cuts"]);
        assert_eq!(
            trace("stock", "REM-NEW").await["cuts"],
            json!([root["cuts"][1]])
        );
        assert_eq!(
            trace("stock", "UNKNOWN").await["code"],
            "TRACE_SUBJECT_NOT_FOUND"
        );
        assert_eq!(
            call(&peer, "get_run", json!({"run_id":run})).await["cursor"],
            7
        );
    }
}

#[tokio::test]
async fn p13_09_sheet_geometric_layout() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("layout.sqlite3"), "0", true).await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"sheet-metal","version":6}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let plan = |orders| json!({"nest_id":"LAYOUT","stock":"SHEET-FULL","work_orders":orders});
    let incompatible = shop_action(
        &client,
        run,
        "create_sheet_nest",
        "plan",
        plan(["WO-SHEET-A", "WO-SHEET-C"]),
    )
    .await;
    assert_eq!(incompatible["code"], "NEST_LAYOUT_UNAVAILABLE");
    assert_eq!(
        call(&client, "get_run", json!({"run_id":run})).await["cursor"],
        0
    );
    let planned = shop_action(
        &client,
        run,
        "create_sheet_nest",
        "plan",
        plan(["WO-SHEET-B", "WO-SHEET-A"]),
    )
    .await;
    assert_eq!(planned["cursor"], 1, "{planned}");
    let placements = json!({
        "WO-SHEET-A":{"x_mm":0,"y_mm":0,"length_mm":30,"width_mm":20},
        "WO-SHEET-B":{"x_mm":30,"y_mm":0,"length_mm":30,"width_mm":20}
    });
    assert_eq!(planned["nest"]["placements"], placements);
    let cut = shop_action(
        &client,
        run,
        "cut_sheet_nest",
        "cut",
        json!({"nest_id":"LAYOUT","machine":"LASER-B"}),
    )
    .await;
    assert_eq!(cut["cursor"], 2, "{cut}");
    assert_eq!(cut["nest"]["placements"], placements);
    assert_eq!(cut["nest"]["product_mm2"], 1200);
    assert_eq!(cut["nest"]["scrap_mm2"], 600);
    assert_eq!(cut["nest"]["remnant_mm2"], 0);
    let trace = business(
        &client,
        run,
        "trace_sheet_material",
        json!({"subject_type":"lot","subject":"LOT-AL-1"}),
    )
    .await;
    assert_eq!(trace["cuts"], json!([cut["nest"]]));
}

#[tokio::test]
async fn p14_01_harness_cut_batch_length_and_retry() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("harness-cut.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    let (peer, _peer_child) = connect_mode(&db, "0", true).await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"wire-harness","version":2}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let search = call(
        &client,
        "search_tools",
        json!({"run_id":run,"query":"cut_harness_batch"}),
    )
    .await;
    assert!(
        search["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "cut_harness_batch")
    );
    let request =
        |batch, lot, serials| json!({"batch_id":batch,"wire_lot":lot,"serial_numbers":serials});
    let cut =
        async |key: &str, args| shop_action(&client, run, "cut_harness_batch", key, args).await;
    assert_eq!(
        cut(
            "duplicate",
            request("FIRST", "WIRE-CU-1", vec!["WIRE-01", "WIRE-01"])
        )
        .await["code"],
        "DUPLICATE_SERIAL"
    );
    assert_eq!(
        cut("wire", request("FIRST", "WIRE-OTHER", vec!["WIRE-01"])).await["code"],
        "WIRE_LOT_NOT_QUALIFIED"
    );
    let first = request("FIRST", "WIRE-CU-1", vec!["WIRE-02", "WIRE-01"]);
    let (left, right) = tokio::join!(
        cut("first", first.clone()),
        shop_action(&peer, run, "cut_harness_batch", "first", first.clone())
    );
    assert_eq!(left, right);
    assert_eq!(left["cursor"], 1, "{left}");
    let batch = &left["batch"];
    assert_eq!(batch["work_order"], "WO-HARNESS");
    assert_eq!(batch["process_revision"], "HARNESS-CUT-1");
    assert_eq!(
        batch["segments"]["WIRE-01"],
        json!([{"segment_id":"POWER","length_mm":400},{"segment_id":"SIGNAL","length_mm":250}])
    );
    assert_eq!(batch["segments"]["WIRE-01"], batch["segments"]["WIRE-02"]);
    assert_eq!(batch["input_mm"], 1320);
    assert_eq!(batch["product_mm"], 1300);
    assert_eq!(batch["trim_mm"], 20);
    assert_eq!(batch["remaining_mm"], 180);
    assert_eq!(
        cut(
            "overlap",
            request("SECOND", "WIRE-CU-2", vec!["WIRE-02", "WIRE-03"])
        )
        .await["code"],
        "SERIAL_ALREADY_CUT"
    );
    assert_eq!(
        cut("second", request("SECOND", "WIRE-CU-1", vec!["WIRE-03"])).await["code"],
        "INSUFFICIENT_WIRE_LENGTH"
    );
    let second = cut("second", request("SECOND", "WIRE-CU-2", vec!["WIRE-03"])).await;
    assert_eq!(second["cursor"], 2, "{second}");
    assert_eq!(second["batch"]["remaining_mm"], 140);
    assert_eq!(
        business(
            &peer,
            run,
            "get_harness_cut_batch",
            json!({"batch_id":"FIRST"})
        )
        .await["batch"],
        *batch
    );
    assert_eq!(
        call(&peer, "get_run", json!({"run_id":run})).await["cursor"],
        2
    );
}

#[tokio::test]
async fn p14_03_harness_crimp_qualification() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) = connect_mode(&dir.path().join("qualification.sqlite3"), "0", true).await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"wire-harness","version":3}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let tool = "check_harness_crimp_qualification";
    let description = call(&client, "describe_tool", json!({"run_id":run,"name":tool})).await;
    assert_eq!(description["tool"]["effect"], "read");
    let check = async |segment, end, terminal, tooling| {
        business(&client,run,tool,json!({
        "serial_number":"WIRE-01","segment_id":segment,"end":end,"terminal_lot":terminal,"tooling_id":tooling
    })).await
    };
    assert_eq!(
        check("POWER", "B", "TERM-PWR-ALT", "TOOL-PWR-1").await["code"],
        "SERIAL_NOT_CUT"
    );
    let batch = shop_action(
        &client,
        run,
        "cut_harness_batch",
        "cut",
        json!({
            "batch_id":"CUT-Q","wire_lot":"WIRE-CU-1","serial_numbers":["WIRE-01"]
        }),
    )
    .await;
    assert_eq!(batch["cursor"], 1, "{batch}");
    for (segment, end, terminal, tooling, code) in [
        (
            "POWER",
            "A",
            "TERM-PWR-ALT",
            "TOOL-PWR-1",
            "TERMINAL_LOT_NOT_QUALIFIED",
        ),
        (
            "POWER",
            "B",
            "TERM-PWR-ALT",
            "TOOL-SIG-1",
            "TOOLING_NOT_QUALIFIED",
        ),
        (
            "POWER",
            "B",
            "TERM-PWR-ALT",
            "TOOL-PWR-EXPIRED",
            "TOOLING_CALIBRATION_EXPIRED",
        ),
        (
            "UNKNOWN",
            "B",
            "TERM-PWR-ALT",
            "TOOL-PWR-1",
            "ENDPOINT_NOT_FOUND",
        ),
    ] {
        assert_eq!(check(segment, end, terminal, tooling).await["code"], code);
    }
    let accepted = check("POWER", "B", "TERM-PWR-ALT", "TOOL-PWR-1").await;
    assert_eq!(
        accepted["qualification"],
        json!({
            "serial_number":"WIRE-01","segment_id":"POWER","end":"B","cut_batch_id":"CUT-Q",
            "terminal_lot":"TERM-PWR-ALT","tooling_id":"TOOL-PWR-1","terminal_qualification":"TERM-PWR-B-ALT@1",
            "tooling_qualification":"TOOL-PWR@1","process_revision":"HARNESS-CRIMP-1"
        })
    );
    assert_eq!(
        check("SIGNAL", "A", "TERM-SIG-1", "TOOL-SIG-1").await["qualified"],
        true
    );
    assert_eq!(
        call(&client, "get_run", json!({"run_id":run})).await["cursor"],
        1
    );
}

#[tokio::test]
async fn p14_05_harness_segment_crimp() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("segment-crimp.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    let (peer, _peer_child) = connect_mode(&db, "0", true).await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"wire-harness","version":4}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let status = async |serial| {
        business(
            &peer,
            run,
            "get_harness_crimp_status",
            json!({"serial_number":serial}),
        )
        .await
    };
    assert_eq!(status("WIRE-01").await["code"], "SERIAL_NOT_CUT");
    let batch = shop_action(
        &client,
        run,
        "cut_harness_batch",
        "cut",
        json!({
            "batch_id":"CUT-Q","wire_lot":"WIRE-CU-1","serial_numbers":["WIRE-01","WIRE-02"]
        }),
    )
    .await;
    assert_eq!(batch["cursor"], 1, "{batch}");
    let endpoint = |serial, segment, end, lot, tool| {
        json!({
            "serial_number":serial,"segment_id":segment,"end":end,"terminal_lot":lot,"tooling_id":tool
        })
    };
    let crimp = async |key: &str, args| {
        shop_action(&client, run, "crimp_harness_endpoint", key, args).await
    };
    let first = endpoint("WIRE-01", "POWER", "B", "TERM-PWR-ALT", "TOOL-PWR-1");
    let mut invalid = first.clone();
    invalid["tooling_id"] = json!("TOOL-PWR-EXPIRED");
    assert_eq!(
        crimp("first", invalid).await["code"],
        "TOOLING_CALIBRATION_EXPIRED"
    );
    let (left, right) = tokio::join!(
        crimp("first", first.clone()),
        shop_action(&peer, run, "crimp_harness_endpoint", "first", first.clone())
    );
    assert_eq!(left, right);
    assert_eq!(left["cursor"], 2, "{left}");
    assert_eq!(left["remaining_terminals"], 0);
    assert_eq!(left["crimp"]["cut_batch_id"], "CUT-Q");
    assert_eq!(left["crimp"]["terminal_qualification"], "TERM-PWR-B-ALT@1");
    assert_eq!(
        crimp("duplicate", first).await["code"],
        "ENDPOINT_ALREADY_CRIMPED"
    );
    assert_eq!(
        crimp(
            "shortage",
            endpoint("WIRE-02", "POWER", "B", "TERM-PWR-ALT", "TOOL-PWR-1")
        )
        .await["code"],
        "TERMINAL_STOCK_EXHAUSTED"
    );
    assert_eq!(status("WIRE-02").await["crimps"], json!([]));
    assert_eq!(status("WIRE-01").await["complete"], false);
    for (segment, end, lot, tool) in [
        ("POWER", "A", "TERM-PWR-1", "TOOL-PWR-1"),
        ("SIGNAL", "A", "TERM-SIG-1", "TOOL-SIG-1"),
        ("SIGNAL", "B", "TERM-SIG-1", "TOOL-SIG-1"),
    ] {
        let result = crimp(
            &format!("{segment}-{end}"),
            endpoint("WIRE-01", segment, end, lot, tool),
        )
        .await;
        assert_eq!(result["ok"], true, "{result}");
    }
    let complete = status("WIRE-01").await;
    assert_eq!(complete["complete"], true);
    assert_eq!(complete["required_endpoints"], 4);
    assert_eq!(complete["crimps"].as_array().unwrap().len(), 4);
    assert_eq!(complete["crimps"][0], left["crimp"]);
    assert_eq!(
        call(&client, "get_run", json!({"run_id":run})).await["cursor"],
        5
    );
}

#[tokio::test]
async fn p14_07_harness_sample_endpoint_scope() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) =
        connect_options(&dir.path().join("sample.sqlite3"), "0", true, true).await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"wire-harness","version":5}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let write =
        async |name: &str, key: &str, args| shop_action(&client, run, name, key, args).await;
    let cut = write(
        "cut_harness_batch",
        "cut",
        json!({"batch_id":"CUT-S","wire_lot":"WIRE-CU-1",
        "serial_numbers":["WIRE-01","WIRE-02"]}),
    )
    .await;
    assert_eq!(cut["cursor"], 1);
    let power = |serial, end| {
        json!({"serial_number":serial,"segment_id":"POWER","end":end,
        "terminal_lot":"TERM-PWR-1","tooling_id":"TOOL-PWR-1"})
    };
    for serial in ["WIRE-01", "WIRE-02"] {
        assert_eq!(
            write("crimp_harness_endpoint", serial, power(serial, "A")).await["ok"],
            true
        );
    }
    let signal = json!({"serial_number":"WIRE-01","segment_id":"SIGNAL","end":"A",
        "terminal_lot":"TERM-SIG-1","tooling_id":"TOOL-SIG-1"});
    assert_eq!(
        write("crimp_harness_endpoint", "signal-a", signal.clone()).await["ok"],
        true
    );
    let sample = json!({"event_cursor":1});
    let hold = "apply_harness_sample_hold";
    assert_eq!(
        write(hold, "hold", sample.clone()).await["code"],
        "SAMPLE_NOT_DELIVERED"
    );
    assert_eq!(advance(&client, run, 1).await["ok"], true);
    let applied = write(hold, "hold", sample.clone()).await;
    assert_eq!(applied["cursor"], 5, "{applied}");
    let expected = json!([
        {"serial_number":"WIRE-01","segment_id":"POWER","end":"A","terminal_lot":"TERM-PWR-1"},
        {"serial_number":"WIRE-02","segment_id":"POWER","end":"A","terminal_lot":"TERM-PWR-1"}
    ]);
    assert_eq!(applied["affected_endpoints"], expected);
    assert_eq!(write(hold, "hold", sample.clone()).await, applied);
    assert_eq!(
        write(hold, "other", sample).await["code"],
        "TERMINAL_LOT_ALREADY_HELD"
    );
    assert_eq!(
        write("crimp_harness_endpoint", "power-b", power("WIRE-01", "B")).await["code"],
        "TERMINAL_QUALITY_HOLD"
    );
    let mut alternate = power("WIRE-01", "B");
    alternate["terminal_lot"] = json!("TERM-PWR-ALT");
    assert_eq!(
        write("crimp_harness_endpoint", "power-b", alternate).await["cursor"],
        6
    );
    let mut signal = signal;
    signal["end"] = json!("B");
    assert_eq!(
        write("crimp_harness_endpoint", "signal-b", signal).await["cursor"],
        7
    );
    let status = business(
        &client,
        run,
        "get_harness_crimp_status",
        json!({"serial_number":"WIRE-01"}),
    )
    .await;
    assert_eq!(status["complete"], true);
    assert_eq!(status["held_endpoints"], json!([expected[0]]));
    assert_eq!(status["crimps"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn p14_09_harness_rework_test_release() {
    let dir = tempfile::tempdir().unwrap();
    let (client, _child) =
        connect_options(&dir.path().join("rework.sqlite3"), "0", true, true).await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"wire-harness","version":6}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let write =
        async |name: &str, key: &str, args| shop_action(&client, run, name, key, args).await;
    let serial = json!({"serial_number":"WIRE-01"});
    assert_eq!(
        write(
            "cut_harness_batch",
            "cut",
            json!({"batch_id":"CUT-R","wire_lot":"WIRE-CU-1","serial_numbers":["WIRE-01"]})
        )
        .await["ok"],
        true
    );
    assert_eq!(
        write(
            "record_harness_continuity_test",
            "initial",
            json!({"serial_number":"WIRE-01","result":"pass","evidence":"E1","revision":1})
        )
        .await["code"],
        "ENDPOINTS_INCOMPLETE"
    );
    for (segment, end, lot, tool) in [
        ("POWER", "A", "TERM-PWR-1", "TOOL-PWR-1"),
        ("POWER", "B", "TERM-PWR-ALT", "TOOL-PWR-1"),
        ("SIGNAL", "A", "TERM-SIG-1", "TOOL-SIG-1"),
        ("SIGNAL", "B", "TERM-SIG-1", "TOOL-SIG-1"),
    ] {
        let result = write("crimp_harness_endpoint",&format!("{segment}-{end}"),json!({"serial_number":"WIRE-01","segment_id":segment,"end":end,"terminal_lot":lot,"tooling_id":tool})).await;
        assert_eq!(result["ok"], true, "{result}");
    }
    let test = async |key: &str, result, evidence, revision| {
        write(
            "record_harness_continuity_test",
            key,
            json!({"serial_number":"WIRE-01","result":result,"evidence":evidence,"revision":revision}),
        )
        .await
    };
    assert_eq!(test("initial", "pass", "E1", 1).await["revision"], 1);
    assert_eq!(advance(&client, run, 1).await["ok"], true);
    assert_eq!(
        write(
            "apply_harness_sample_hold",
            "hold",
            json!({"event_cursor":1})
        )
        .await["ok"],
        true
    );
    let release = "release_harness_serial";
    assert_eq!(
        write(release, "release", serial.clone()).await["code"],
        "TERMINAL_QUALITY_HOLD"
    );
    let request = json!({"serial_number":"WIRE-01","segment_id":"POWER","end":"A","terminal_lot":"TERM-PWR-2","tooling_id":"TOOL-PWR-1","reason":"replace held terminal"});
    let repaired = write("rework_harness_endpoint", "rework", request.clone()).await;
    assert_eq!(repaired["revision"], 2, "{repaired}");
    assert_eq!(repaired["rework"]["previous"]["terminal_lot"], "TERM-PWR-1");
    assert_eq!(
        repaired["rework"]["replacement"]["process_revision"],
        "HARNESS-REWORK-1"
    );
    assert_eq!(
        write("rework_harness_endpoint", "rework", request).await,
        repaired
    );
    assert_eq!(
        write(release, "release", serial.clone()).await["code"],
        "TEST_PASS_REQUIRED"
    );
    assert_eq!(
        test("stale", "pass", "E1", 1).await["code"],
        "TEST_REVISION_MISMATCH"
    );
    assert_eq!(test("fail", "fail", "E2", 2).await["revision"], 2);
    assert_eq!(
        write(release, "release", serial.clone()).await["code"],
        "TEST_PASS_REQUIRED"
    );
    assert_eq!(test("pass", "pass", "E3", 2).await["revision"], 2);
    assert_eq!(
        write(release, "release", serial.clone()).await["released"],
        true
    );
    let status = business(&client, run, "get_harness_crimp_status", serial).await;
    assert_eq!(status["held_endpoints"], json!([]));
    assert_eq!(status["disposition"]["tests"].as_array().unwrap().len(), 3);
    assert_eq!(status["disposition"]["released"], true);
    assert_eq!(
        status["disposition"]["reworks"],
        json!([repaired["rework"]])
    );
}

#[tokio::test]
async fn p16_01_settings_scope_and_production_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let (production, _child) = connect_mode(&dir.path().join("production.db"), "0", true).await;
    let tool = "get_mes_settings";
    assert!(
        !production
            .peer()
            .list_tools(None)
            .await
            .unwrap()
            .tools
            .iter()
            .any(|entry| entry.name == tool)
    );
    let run = open(&production, "cnc").await;
    let search = call(
        &production,
        "search_tools",
        json!({"run_id":run,"query":tool}),
    )
    .await;
    assert!(search["tools"].as_array().unwrap().is_empty());
    assert_eq!(
        business(&production, &run, tool, json!({})).await["code"],
        "UNKNOWN_TOOL"
    );
    assert_eq!(
        call(
            &production,
            "describe_tool",
            json!({"run_id":run,"name":tool})
        )
        .await["code"],
        "UNKNOWN_TOOL"
    );
    assert_eq!(
        call(&production, tool, json!({})).await["code"],
        "UNKNOWN_TOOL"
    );
    for (site, center) in [("SITE-A", "MACH-01"), ("SITE-B", "CELL-A")] {
        let mut command = Command::new(acceptance_binary());
        command.args(["settings-stdio", "--site", site]);
        let transport = rmcp::transport::TokioChildProcess::new(command).unwrap();
        let client = ().serve(transport).await.unwrap();
        let listed = client.peer().list_tools(None).await.unwrap().tools;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, tool);
        let settings = call(&client, tool, json!({})).await;
        assert_eq!(settings["site_id"], site);
        assert_eq!(settings["active_version"], 1);
        assert_eq!(settings["work_centers"][0]["work_center"], center);
        assert_eq!(settings["shifts"][0]["work_center"], center);
        assert_eq!(
            call(&client, tool, json!({"site_id":"OTHER"})).await["code"],
            "INVALID_ARGUMENT"
        );
        assert_eq!(
            call(&client, "create_mes_settings_draft", json!({})).await["code"],
            "UNKNOWN_TOOL"
        );
        client.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn p16_02_settings_draft_validation_and_preview() {
    let mut command = Command::new(acceptance_binary());
    command.args(["settings-stdio", "--site", "SITE-A", "--draft-tools"]);
    let client = ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap()).await.unwrap();
    let get = "get_mes_settings";
    let create = "create_mes_settings_draft";
    let validate = "validate_mes_settings_draft";
    let preview = "preview_mes_settings_draft";
    let before = call(&client, get, json!({})).await;
    let mut draft = json!({"draft_id":"NIGHT","base_version":1,"idempotency_key":"night",
        "work_centers":[{"work_center":"MACH-01","active":true}],
        "shifts":[{"shift_id":"NIGHT","work_center":"MACH-01","start_local":"22:00","end_local":"06:00"}]});
    let saved = call(&client, create, draft.clone()).await;
    assert_eq!(saved["ok"], true, "{saved}");
    assert_eq!(call(&client, create, draft.clone()).await, saved);
    let mut stale = draft.clone();
    stale["base_version"] = json!(2);
    stale["idempotency_key"] = json!("stale");
    assert_eq!(
        call(&client, create, stale).await["code"],
        "VERSION_CONFLICT"
    );
    assert_eq!(
        call(&client, validate, json!({"draft_id":"NIGHT"})).await["valid"],
        true
    );
    let planned = call(&client, preview, json!({"draft_id":"NIGHT"})).await;
    assert_eq!(planned["changed"], json!(["shifts"]));
    assert_eq!(planned["existing_runs_affected"], false);
    assert_eq!(planned["candidate_fingerprint"].as_str().unwrap().len(), 64);
    assert_eq!(
        call(&client, preview, json!({"draft_id":"NIGHT"})).await,
        planned
    );
    draft["draft_id"] = json!("INVALID");
    assert_eq!(
        call(&client, create, draft.clone()).await["code"],
        "IDEMPOTENCY_CONFLICT"
    );
    draft["idempotency_key"] = json!("invalid");
    draft["shifts"].as_array_mut().unwrap().push(json!({
        "shift_id":"EARLY","work_center":"MACH-01","start_local":"05:00","end_local":"09:00"
    }));
    draft["shifts"].as_array_mut().unwrap().push(json!({
        "shift_id":"UNKNOWN","work_center":"OTHER","start_local":"9:00","end_local":"17:00"
    }));
    assert_eq!(call(&client, create, draft).await["ok"], true);
    let invalid = call(&client, validate, json!({"draft_id":"INVALID"})).await;
    assert_eq!(invalid["valid"], false);
    let issues: Vec<_> = invalid["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| issue["code"].as_str().unwrap())
        .collect();
    assert_eq!(
        issues,
        [
            "SHIFT_OVERLAP",
            "WORK_CENTER_UNAVAILABLE",
            "INVALID_SHIFT_TIME"
        ]
    );
    assert_eq!(
        call(&client, preview, json!({"draft_id":"INVALID"})).await["code"],
        "DRAFT_INVALID"
    );
    assert_eq!(call(&client, get, json!({})).await, before);
    let mut command = Command::new(acceptance_binary());
    command.args(["settings-stdio", "--site", "SITE-B", "--draft-tools"]);
    let other = ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap()).await.unwrap();
    assert_eq!(
        call(&other, preview, json!({"draft_id":"NIGHT"})).await["code"],
        "DRAFT_NOT_FOUND"
    );
}

#[tokio::test]
async fn p16_04_settings_drafts_survive_restart_and_isolate_sites() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("settings.sqlite3");
    let connect = |site: &'static str| {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["settings-stdio", "--site", site, "--draft-tools", "--db"])
            .arg(&database);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let (first, second) = tokio::join!(connect("SITE-A"), connect("SITE-A"));
    let first = first.unwrap();
    let second = second.unwrap();
    let get = "get_mes_settings";
    let create = "create_mes_settings_draft";
    let preview = "preview_mes_settings_draft";
    let before = call(&first, get, json!({})).await;
    let night = json!({"draft_id":"NIGHT","base_version":1,"idempotency_key":"shared-key",
        "work_centers":[{"work_center":"MACH-01","active":true}],
        "shifts":[{"shift_id":"NIGHT","work_center":"MACH-01","start_local":"22:00","end_local":"06:00"}]});
    let mut other_draft = night.clone();
    other_draft["draft_id"] = json!("ALTERNATE");
    let (a, b) = tokio::join!(
        call(&first, create, night.clone()),
        call(&second, create, other_draft.clone())
    );
    let (saved, receipt, rejected, rejection) = if a["ok"] == true {
        (night, a, other_draft, b)
    } else {
        (other_draft, b, night, a)
    };
    assert_eq!(receipt["ok"], true, "{receipt}");
    assert_eq!(rejection["code"], "IDEMPOTENCY_CONFLICT");
    first.cancel().await.unwrap();
    second.cancel().await.unwrap();

    let restarted = connect("SITE-A").await.unwrap();
    assert_eq!(call(&restarted, create, saved.clone()).await, receipt);
    assert_eq!(
        call(&restarted, create, rejected.clone()).await["code"],
        "IDEMPOTENCY_CONFLICT"
    );
    assert_eq!(
        call(
            &restarted,
            preview,
            json!({"draft_id":rejected["draft_id"]})
        )
        .await["code"],
        "DRAFT_NOT_FOUND"
    );
    let mut duplicate = saved.clone();
    duplicate["idempotency_key"] = json!("distinct-key");
    assert_eq!(
        call(&restarted, create, duplicate).await["code"],
        "DRAFT_ALREADY_EXISTS"
    );
    let lookup = json!({"draft_id":saved["draft_id"]});
    assert_eq!(
        call(&restarted, "validate_mes_settings_draft", lookup.clone()).await["valid"],
        true
    );
    assert_eq!(
        call(&restarted, preview, lookup.clone()).await["proposed"]["shifts"],
        saved["shifts"]
    );
    assert_eq!(call(&restarted, get, json!({})).await, before);

    let other_site = connect("SITE-B").await.unwrap();
    assert_eq!(
        call(&other_site, preview, lookup).await["code"],
        "DRAFT_NOT_FOUND"
    );
    assert_eq!(call(&other_site, create, saved).await["ok"], true);
    assert_eq!(call(&other_site, get, json!({})).await["site_id"], "SITE-B");
}

#[tokio::test]
async fn p16_05_settings_activation_restore_and_audit() {
    for (path, options) in [
        (":memory:", &["--activation-actor", "planner-a"][..]),
        ("file::memory:?cache=shared", &["--audit-tools"][..]),
    ] {
        let result = Command::new(acceptance_binary())
            .args(["settings-stdio", "--site", "SITE-A", "--db", path])
            .args(options)
            .output()
            .await
            .unwrap();
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("require a file-backed database"),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("settings.sqlite3");
    let connect = |site: &str, options: &[&str]| {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["settings-stdio", "--site", site, "--db"])
            .arg(&database)
            .args(options);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let editor = connect("SITE-A", &["--draft-tools"]).await.unwrap();
    let activate = "activate_mes_settings_draft";
    let restore = "restore_mes_settings_version";
    let audit = "list_mes_settings_changes";
    let get = "get_mes_settings";
    let reason = "试行夜班".repeat(50);
    let draft = |id, end| {
        json!({"draft_id":id,"base_version":1,"idempotency_key":id,
        "work_centers":[{"work_center":"MACH-01","active":true}],
        "shifts":[{"shift_id":id,"work_center":"MACH-01","start_local":"22:00","end_local":end}]})
    };
    let mut requests = Vec::new();
    for (id, end) in [
        ("FIRST", "05:00"),
        ("SECOND", "06:00"),
        ("INVALID", "22:00"),
    ] {
        assert_eq!(
            call(&editor, "create_mes_settings_draft", draft(id, end)).await["ok"],
            true
        );
        let preview = call(
            &editor,
            "preview_mes_settings_draft",
            json!({"draft_id":id}),
        )
        .await;
        requests.push(json!({"draft_id":id,"candidate_fingerprint":preview["candidate_fingerprint"].as_str().unwrap_or(&"0".repeat(64)),
            "idempotency_key":id,"reason":reason}));
    }
    for tool in [activate, restore, audit] {
        assert_eq!(call(&editor, tool, json!({})).await["code"], "UNKNOWN_TOOL");
    }
    let first = connect("SITE-A", &["--activation-actor", "planner-a"])
        .await
        .unwrap();
    let second = connect("SITE-A", &["--activation-actor", "planner-b"])
        .await
        .unwrap();
    let initial = call(&editor, get, json!({})).await;
    let mut tampered = requests[0].clone();
    tampered["candidate_fingerprint"] = json!("f".repeat(64));
    assert_eq!(
        call(&first, activate, tampered).await["code"],
        "CANDIDATE_MISMATCH"
    );
    let mut forged = requests[0].clone();
    forged["actor"] = json!("forged");
    assert_eq!(
        call(&first, activate, forged).await["code"],
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        call(&first, activate, requests[2].clone()).await["code"],
        "DRAFT_INVALID"
    );
    let (a, b) = tokio::join!(
        call(&first, activate, requests[0].clone()),
        call(&second, activate, requests[1].clone())
    );
    let (index, actor, receipt, conflict) = if a["ok"] == true {
        (0, "planner-a", a, b)
    } else {
        (1, "planner-b", b, a)
    };
    assert_eq!(receipt["active_version"], 2, "{receipt}");
    assert_eq!(conflict["code"], "VERSION_CONFLICT");
    let stale_preview = call(
        &editor,
        "preview_mes_settings_draft",
        json!({"draft_id":requests[1 - index]["draft_id"]}),
    )
    .await;
    assert_eq!(stale_preview["code"], "VERSION_CONFLICT");
    assert_eq!(stale_preview["base_version"], 1);
    assert_eq!(stale_preview["active_version"], 2);
    first.cancel().await.unwrap();
    second.cancel().await.unwrap();

    let reader = connect("SITE-A", &[]).await.unwrap();
    let listed = reader.peer().list_tools(None).await.unwrap().tools;
    assert_eq!(listed.len(), 1);
    let active = call(&reader, get, json!({})).await;
    assert_eq!(active["active_version"], 2);
    assert_eq!(active["shifts"][0]["shift_id"], requests[index]["draft_id"]);
    let reopened = connect("SITE-A", &["--activation-actor", actor])
        .await
        .unwrap();
    assert_eq!(
        call(&reopened, activate, requests[index].clone()).await,
        receipt
    );
    let other_actor = connect("SITE-A", &["--activation-actor", "other"])
        .await
        .unwrap();
    assert_eq!(
        call(&other_actor, activate, requests[index].clone()).await["code"],
        "IDEMPOTENCY_CONFLICT"
    );
    let recovery =
        json!({"version":1,"expected_version":2,"idempotency_key":"restore","reason":"恢复日班"});
    let mut stale = recovery.clone();
    stale["expected_version"] = json!(1);
    assert_eq!(
        call(&reopened, restore, stale).await["code"],
        "VERSION_CONFLICT"
    );
    let restored = call(&reopened, restore, recovery.clone()).await;
    assert_eq!(restored["active_version"], 3);
    assert_eq!(call(&reopened, restore, recovery).await, restored);
    assert_eq!(
        call(&reopened, activate, requests[index].clone()).await,
        receipt
    );
    let current = call(&reader, get, json!({})).await;
    assert_eq!(current["active_version"], 3);
    assert_eq!(current["shifts"], initial["shifts"]);
    assert_eq!(
        call(&reopened, audit, json!({})).await["code"],
        "UNKNOWN_TOOL"
    );

    let auditor = connect("SITE-A", &["--audit-tools"]).await.unwrap();
    let page = call(&auditor, audit, json!({"limit":1})).await;
    assert_eq!(page["next_cursor"], 2);
    let change = &page["changes"][0];
    assert_eq!(change["actor"], actor);
    assert_eq!(change["reason"], reason);
    assert_eq!(change["previous_version"], 1);
    assert_eq!(change["active_version"], 2);
    let page = call(&auditor, audit, json!({"after":2})).await;
    assert!(page["next_cursor"].is_null());
    assert_eq!(page["changes"][0]["previous_version"], 2);
    assert_eq!(page["changes"][0]["restored_from_version"], 1);
    let return_to_night = json!({"version":2,"expected_version":3,"idempotency_key":"restore-night","reason":"恢复试行夜班"});
    assert_eq!(
        call(&reopened, restore, return_to_night).await["active_version"],
        4
    );
    assert_eq!(
        call(&reader, get, json!({})).await["shifts"],
        active["shifts"]
    );
    let other = connect("SITE-B", &["--audit-tools", "--activation-actor", "site-b"])
        .await
        .unwrap();
    assert_eq!(call(&other, get, json!({})).await["active_version"], 1);
    assert_eq!(call(&other, audit, json!({})).await["changes"], json!([]));
    assert_eq!(
        call(&other, activate, requests[index].clone()).await["code"],
        "DRAFT_NOT_FOUND"
    );

    let (production, _child) = connect_mode(&dir.path().join("production.db"), "0", true).await;
    let listed = production.peer().list_tools(None).await.unwrap().tools;
    let run = open(&production, "cnc").await;
    for tool in [activate, restore, audit] {
        assert!(!listed.iter().any(|entry| entry.name == tool));
        assert_eq!(
            call(
                &production,
                "search_tools",
                json!({"run_id":run,"query":tool})
            )
            .await["tools"],
            json!([])
        );
        assert_eq!(
            call(
                &production,
                "describe_tool",
                json!({"run_id":run,"name":tool})
            )
            .await["code"],
            "UNKNOWN_TOOL"
        );
        assert_eq!(
            call(&production, tool, json!({})).await["code"],
            "UNKNOWN_TOOL"
        );
    }
}

#[tokio::test]
async fn p16_07_production_runs_use_pinned_site_shifts() {
    let dir = tempfile::tempdir().unwrap();
    let settings_db = dir.path().join("settings.sqlite3");
    let runs_db = dir.path().join("runs.sqlite3");
    let mut command = Command::new(acceptance_binary());
    command
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
            .await
            .unwrap();
    let connect = |site: &str, source: &Path, start: &str| {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["stdio", "--scenario-tools", "--control-tools", "--db"])
            .arg(&runs_db)
            .args(["--production-site", site, "--production-settings-db"])
            .arg(source)
            .args(["--production-start", start]);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let start = "2026-03-08T07:59:00Z";
    let production = connect("SITE-A", &settings_db, start).await.unwrap();
    assert_eq!(
        call(
            &production,
            "open_scenario",
            json!({"scenario_id":"cnc","version":11,"site_id":"SITE-B"})
        )
        .await["code"],
        "INVALID_ARGUMENT"
    );
    let old = call(
        &production,
        "open_scenario",
        json!({"scenario_id":"cnc","version":11}),
    )
    .await;
    assert_eq!(old["settings_version"], 1);
    let candidate = json!({"draft_id":"NIGHT","base_version":1,"idempotency_key":"draft",
        "work_centers":[{"work_center":"MACH-01","active":true},{"work_center":"CELL-A","active":true},
            {"work_center":"CELL-B","active":false}],
        "shifts":[{"shift_id":"MACH-NIGHT","work_center":"MACH-01","start_local":"22:00","end_local":"06:00"},
            {"shift_id":"CELL-NIGHT","work_center":"CELL-A","start_local":"22:00","end_local":"06:00"}]});
    assert_eq!(
        call(&settings, "create_mes_settings_draft", candidate).await["ok"],
        true
    );
    let preview = call(
        &settings,
        "preview_mes_settings_draft",
        json!({"draft_id":"NIGHT"}),
    )
    .await;
    assert_eq!(call(&settings,"activate_mes_settings_draft",json!({"draft_id":"NIGHT",
        "idempotency_key":"activate","reason":"夜班","candidate_fingerprint":preview["candidate_fingerprint"]})).await["active_version"],2);

    let cnc = call(
        &production,
        "open_scenario",
        json!({"scenario_id":"cnc","version":11}),
    )
    .await;
    let assembly = call(
        &production,
        "open_scenario",
        json!({"scenario_id":"assembly","version":2}),
    )
    .await;
    for opened in [&cnc, &assembly] {
        assert_eq!(opened["settings_version"], 2);
        assert_eq!(opened["site_id"], "SITE-A");
    }
    for (run, tool) in [
        (&cnc["run_id"], "dispatch_operation"),
        (&assembly["run_id"], "assembly_dispatch"),
    ] {
        let described = call(
            &production,
            "describe_tool",
            json!({"run_id":run,"name":tool}),
        )
        .await;
        let errors = described["tool"]["errors"].as_array().unwrap();
        assert!(errors.contains(&json!("WORK_CENTER_OFF_SHIFT")));
        assert!(errors.contains(&json!("WORK_CENTER_UNAVAILABLE")));
    }
    let release =
        json!({"work_orders":["WO-1","WO-2"],"expected_cursor":0,"idempotency_key":"release"});
    for opened in [&old, &cnc] {
        assert_eq!(
            business(
                &production,
                &opened["run_id"],
                "release_work_orders",
                release.clone()
            )
            .await["cursor"],
            2
        );
    }
    let dispatch = json!({"work_order":"WO-1","operation":"machining","work_center":"MACH-01",
        "expected_cursor":2,"idempotency_key":"first"});
    assert_eq!(
        business(
            &production,
            &old["run_id"],
            "dispatch_operation",
            dispatch.clone()
        )
        .await["code"],
        "WORK_CENTER_OFF_SHIFT"
    );
    let receipt = business(
        &production,
        &cnc["run_id"],
        "dispatch_operation",
        dispatch.clone(),
    )
    .await;
    assert_eq!(receipt["cursor"], 3, "{receipt}");
    let reassign_case = call(
        &production,
        "open_scenario",
        json!({"scenario_id":"cnc","version":12}),
    )
    .await;
    let reassign_run = &reassign_case["run_id"];
    assert_eq!(
        business(
            &production,
            reassign_run,
            "release_work_orders",
            release.clone()
        )
        .await["cursor"],
        2
    );
    assert_eq!(
        business(
            &production,
            reassign_run,
            "dispatch_operation",
            dispatch.clone()
        )
        .await["cursor"],
        3
    );
    let reassigned = business(&production, reassign_run, "reassign_operation", json!({"work_order":"WO-1",
        "operation":"machining","work_center":"MACH-02","expected_cursor":3,"idempotency_key":"reassign"})).await;
    assert_eq!(reassigned["code"], "WORK_CENTER_UNAVAILABLE");

    let restored = call(
        &settings,
        "restore_mes_settings_version",
        json!({
            "version":1,"expected_version":2,"idempotency_key":"restore","reason":"恢复日班"
        }),
    )
    .await;
    assert_eq!(restored["active_version"], 3);
    production.cancel().await.unwrap();
    let uri = format!("file:{}", settings_db.display());
    let production = connect("SITE-A", Path::new(&uri), start).await.unwrap();
    let after = call(
        &production,
        "open_scenario",
        json!({"scenario_id":"cnc","version":11}),
    )
    .await;
    assert_eq!(after["settings_version"], 3);
    assert_eq!(
        business(
            &production,
            &after["run_id"],
            "release_work_orders",
            release
        )
        .await["cursor"],
        2
    );
    assert_eq!(
        business(
            &production,
            &after["run_id"],
            "dispatch_operation",
            dispatch.clone()
        )
        .await["code"],
        "WORK_CENTER_OFF_SHIFT"
    );
    for (run, minutes, clock) in [(&cnc["run_id"], 301, 301), (&assembly["run_id"], 300, 300)] {
        assert_eq!(
            call(
                &production,
                "advance_run",
                json!({"run_id":run,"max_minutes":minutes,"max_events":100})
            )
            .await["clock"],
            clock
        );
        assert_eq!(
            call(&production, "get_run", json!({"run_id":run})).await["settings_version"],
            2
        );
        assert_eq!(
            call(&production, "inspect_run", json!({"run_id":run})).await["replay_verified"],
            true
        );
    }
    assert_eq!(
        business(
            &production,
            &cnc["run_id"],
            "dispatch_operation",
            dispatch.clone()
        )
        .await,
        receipt
    );
    assert_eq!(
        business(
            &production,
            &cnc["run_id"],
            "dispatch_operation",
            json!({"work_order":"WO-2","operation":"machining",
        "work_center":"MACH-01","expected_cursor":3,"idempotency_key":"second"})
        )
        .await["code"],
        "WORK_CENTER_OFF_SHIFT"
    );
    assert_eq!(
        call(&production, "get_run", json!({"run_id":cnc["run_id"]})).await["cursor"],
        3
    );
    assert_eq!(
        business(
            &production,
            &assembly["run_id"],
            "assembly_dispatch",
            json!({"work_order":"WO-L","cell":"CELL-B",
        "idempotency_key":"disabled"})
        )
        .await["code"],
        "WORK_CENTER_UNAVAILABLE"
    );
    assert_eq!(
        business(
            &production,
            &assembly["run_id"],
            "assembly_dispatch",
            json!({"work_order":"WO-E","cell":"CELL-A",
        "idempotency_key":"provide"})
        )
        .await["ok"],
        true
    );
    let cached_run = connect(
        "SITE-A",
        &dir.path().join("missing.sqlite3"),
        "2026-03-08T20:00:00Z",
    )
    .await
    .unwrap();
    assert_eq!(
        call(
            &cached_run,
            "open_scenario",
            json!({"scenario_id":"cnc","version":11})
        )
        .await["code"],
        "PRODUCTION_SETTINGS_UNAVAILABLE"
    );
    assert_eq!(
        call(&cached_run, "get_run", json!({"run_id":cnc["run_id"]})).await["settings_version"],
        2
    );
    assert_eq!(
        call(
            &cached_run,
            "advance_run",
            json!({"run_id":after["run_id"],"max_minutes":421,"max_events":100})
        )
        .await["clock"],
        421
    );
    assert_eq!(
        business(
            &cached_run,
            &after["run_id"],
            "dispatch_operation",
            dispatch
        )
        .await["cursor"],
        3
    );

    let other = connect("SITE-B", &settings_db, start).await.unwrap();
    assert_eq!(
        call(&other, "get_run", json!({"run_id":cnc["run_id"]})).await["code"],
        "RUN_NOT_FOUND"
    );
    let (unbound, _child) = connect_mode(&runs_db, "0", true).await;
    assert_eq!(
        call(&unbound, "get_run", json!({"run_id":cnc["run_id"]})).await["code"],
        "RUN_NOT_FOUND"
    );
    assert_eq!(
        call(
            &production,
            "search_tools",
            json!({"run_id":cnc["run_id"],"query":"get_mes_settings"})
        )
        .await["tools"],
        json!([])
    );
    assert_eq!(
        call(
            &production,
            "describe_tool",
            json!({"run_id":cnc["run_id"],"name":"get_mes_settings"})
        )
        .await["code"],
        "UNKNOWN_TOOL"
    );
    assert_eq!(
        call(&production, "get_mes_settings", json!({})).await["code"],
        "UNKNOWN_TOOL"
    );
}

#[tokio::test]
async fn p17_01_settings_show_the_bound_site_structure() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("settings.sqlite3");
    let connect = |site: &str, options: &[&str]| {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["settings-stdio", "--site", site, "--db"])
            .arg(&db)
            .args(options);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let site_a = connect(
        "SITE-A",
        &["--draft-tools", "--activation-actor", "planner"],
    )
    .await
    .unwrap();
    let site_b = connect("SITE-B", &[]).await.unwrap();
    let tool = "get_mes_settings";
    let tools = site_b.peer().list_tools(None).await.unwrap().tools;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, tool);
    assert_eq!(
        tools[0].annotations.as_ref().unwrap().read_only_hint,
        Some(true)
    );
    let original = call(&site_a, tool, json!({})).await;
    let other = call(&site_b, tool, json!({})).await;
    let structure = "site_structure";
    assert_eq!(
        original[structure]["organization"]["organization_id"],
        "ORG-A"
    );
    assert_eq!(other[structure]["organization"]["organization_id"], "ORG-B");
    assert_eq!(original[structure]["plant"]["site_id"], "SITE-A");
    assert_eq!(other[structure]["plant"]["site_id"], "SITE-B");
    let workshops = |value: &Value| value[structure]["plant"]["workshops"].clone();
    assert_eq!(
        workshops(&original)[0]["work_centers"],
        json!([{"work_center":"MACH-01","active":true}])
    );
    assert_eq!(
        workshops(&other)[0]["work_centers"],
        json!([{"work_center":"CELL-A","active":true}])
    );
    assert_eq!(
        call(&site_b, tool, json!({"site_id":"SITE-A"})).await["code"],
        "INVALID_ARGUMENT"
    );

    let draft = json!({"draft_id":"STRUCTURE","base_version":1,"idempotency_key":"draft",
        "work_centers":[{"work_center":"LOCAL-01","active":true},{"work_center":"CELL-A","active":true},
            {"work_center":"MACH-02","active":true},{"work_center":"MACH-01","active":false}],"shifts":[]});
    assert_eq!(
        call(&site_a, "create_mes_settings_draft", draft).await["ok"],
        true
    );
    let preview = call(
        &site_a,
        "preview_mes_settings_draft",
        json!({"draft_id":"STRUCTURE"}),
    )
    .await;
    assert_eq!(call(&site_a, tool, json!({})).await, original);
    let activated = call(&site_a, "activate_mes_settings_draft", json!({"draft_id":"STRUCTURE",
        "candidate_fingerprint":preview["candidate_fingerprint"],"idempotency_key":"activate","reason":"调整工位"
    })).await;
    assert_eq!(activated["active_version"], 2);
    let active = call(&site_a, tool, json!({})).await;
    assert_eq!(active["active_version"], 2);
    let a_workshops = workshops(&active);
    assert_eq!(a_workshops[0]["workshop_id"], "SHOP-A-MACHINING");
    assert_eq!(
        a_workshops[0]["work_centers"],
        json!([
            {"work_center":"MACH-01","active":false},{"work_center":"MACH-02","active":true}
        ])
    );
    assert_eq!(a_workshops[1]["workshop_id"], "SHOP-A-ASSEMBLY");
    assert_eq!(
        a_workshops[1]["work_centers"],
        json!([{"work_center":"CELL-A","active":true}])
    );
    assert_eq!(workshops(&other)[0]["workshop_id"], "SHOP-B-ASSEMBLY");
    assert_eq!(a_workshops[2]["work_centers"], json!([]));
    assert_eq!(
        active[structure]["plant"]["unassigned_work_centers"],
        json!([{"work_center":"LOCAL-01","active":true}])
    );
    assert_eq!(call(&site_b, tool, json!({})).await, other);
    assert_eq!(
        call(
            &site_a,
            "restore_mes_settings_version",
            json!({"version":1,"expected_version":2,
        "idempotency_key":"restore","reason":"恢复原配置"})
        )
        .await["active_version"],
        3
    );
    let restored = call(&site_a, tool, json!({})).await;
    assert_eq!(restored["active_version"], 3);
    assert_eq!(restored[structure], original[structure]);

    let (production, _child) =
        connect_mode(&dir.path().join("production.sqlite3"), "0", true).await;
    let list = production.peer().list_tools(None).await.unwrap().tools;
    assert!(!list.iter().any(|entry| entry.name == tool));
    let run = open(&production, "cnc").await;
    assert_eq!(
        call(
            &production,
            "search_tools",
            json!({"run_id":run,"query":tool})
        )
        .await["tools"],
        json!([])
    );
    assert_eq!(
        call(
            &production,
            "describe_tool",
            json!({"run_id":run,"name":tool})
        )
        .await["code"],
        "UNKNOWN_TOOL"
    );
    assert_eq!(
        call(&production, tool, json!({})).await["code"],
        "UNKNOWN_TOOL"
    );
}

#[tokio::test]
async fn p17_03_workshop_assignments_follow_settings_versions() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("settings.sqlite3");
    let connect = |site: &str| {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["settings-stdio", "--site", site, "--db"])
            .arg(&db)
            .args(["--draft-tools", "--activation-actor", "planner"]);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let settings = connect("SITE-A").await.unwrap();
    let create = "create_mes_settings_draft";
    let validate = "validate_mes_settings_draft";
    let preview = "preview_mes_settings_draft";
    let activate = "activate_mes_settings_draft";
    let get = "get_mes_settings";
    let draft = |id, base| {
        json!({"draft_id":id,"base_version":base,"idempotency_key":id,
        "work_centers":[{"work_center":"MACH-01","active":true}],
        "shifts":[{"shift_id":"SHIFT-1","work_center":"MACH-01","start_local":"08:00","end_local":"16:00"}]})
    };
    let mut invalid = draft("BAD", 1);
    invalid["workshop_assignments"] =
        json!({"MACH-01":"SHOP-B-ASSEMBLY","MISSING":"SHOP-A-QUALITY"});
    assert_eq!(call(&settings, create, invalid).await["ok"], true);
    let errors = call(&settings, validate, json!({"draft_id":"BAD"})).await;
    assert_eq!(
        errors["issues"],
        json!([
            {"code":"WORKSHOP_NOT_FOUND","work_center":"MACH-01","workshop_id":"SHOP-B-ASSEMBLY"},
            {"code":"WORK_CENTER_NOT_FOUND","work_center":"MISSING"}
        ])
    );
    assert_eq!(
        call(&settings, preview, json!({"draft_id":"BAD"})).await["code"],
        "DRAFT_INVALID"
    );
    assert_eq!(
        call(
            &settings,
            activate,
            json!({"draft_id":"BAD","candidate_fingerprint":"0".repeat(64),
            "idempotency_key":"bad","reason":"校验无效归属"})
        )
        .await["code"],
        "DRAFT_INVALID"
    );

    let original = call(&settings, get, json!({})).await;
    assert_eq!(
        call(&settings, create, draft("LEGACY", 1)).await["ok"],
        true
    );
    let legacy = call(&settings, preview, json!({"draft_id":"LEGACY"})).await;
    assert!(legacy["proposed"].get("workshop_assignments").is_none());
    let mut move_center = draft("MOVE", 1);
    move_center["workshop_assignments"] = json!({"MACH-01":"SHOP-A-ASSEMBLY"});
    let created = call(&settings, create, move_center.clone()).await;
    assert_eq!(created["ok"], true);
    let changed = call(&settings, preview, json!({"draft_id":"MOVE"})).await;
    assert_eq!(changed["changed"], json!(["workshop_assignments"]));
    let tree = &changed["site_structure"]["plant"];
    assert_eq!(tree["workshops"][0]["work_centers"], json!([]));
    assert_eq!(
        tree["workshops"][1]["work_centers"][0]["work_center"],
        "MACH-01"
    );
    assert_ne!(
        changed["candidate_fingerprint"],
        legacy["candidate_fingerprint"]
    );
    assert_eq!(call(&settings, get, json!({})).await, original);
    let activation = |draft_id, key, fingerprint: &Value| {
        json!({"draft_id":draft_id,"idempotency_key":key,
        "candidate_fingerprint":fingerprint,"reason":"调整车间"})
    };
    assert_eq!(
        call(
            &settings,
            activate,
            activation("MOVE", "wrong", &legacy["candidate_fingerprint"])
        )
        .await["code"],
        "CANDIDATE_MISMATCH"
    );
    let first_request = activation("MOVE", "move", &changed["candidate_fingerprint"]);
    let first = call(&settings, activate, first_request.clone()).await;
    assert_eq!(first["active_version"], 2);
    settings.cancel().await.unwrap();
    let settings = connect("SITE-A").await.unwrap();
    assert_eq!(call(&settings, create, move_center).await, created);
    assert_eq!(call(&settings, activate, first_request).await, first);
    assert_eq!(
        call(&settings, get, json!({})).await["site_structure"],
        changed["site_structure"]
    );

    let retain = draft("RETAIN", 2);
    assert_eq!(call(&settings, create, retain).await["ok"], true);
    let retained = call(&settings, preview, json!({"draft_id":"RETAIN"})).await;
    assert_eq!(
        retained["proposed"]["workshop_assignments"],
        json!({"MACH-01":"SHOP-A-ASSEMBLY"})
    );
    assert_eq!(
        call(
            &settings,
            activate,
            activation("RETAIN", "retain", &retained["candidate_fingerprint"])
        )
        .await["active_version"],
        3
    );
    let mut unlink = draft("UNLINK", 3);
    unlink["workshop_assignments"] = json!({"MACH-01":null});
    assert_eq!(call(&settings, create, unlink).await["ok"], true);
    let unassigned = call(&settings, preview, json!({"draft_id":"UNLINK"})).await;
    assert_eq!(
        unassigned["site_structure"]["plant"]["unassigned_work_centers"][0]["work_center"],
        "MACH-01"
    );
    assert_eq!(
        call(
            &settings,
            activate,
            activation("UNLINK", "unlink", &unassigned["candidate_fingerprint"])
        )
        .await["active_version"],
        4
    );
    assert_eq!(
        call(&settings, get, json!({})).await["site_structure"],
        unassigned["site_structure"]
    );

    let restored = call(
        &settings,
        "restore_mes_settings_version",
        json!({"version":2,"expected_version":4,
        "idempotency_key":"restore","reason":"恢复历史归属"}),
    )
    .await;
    assert_eq!(restored["active_version"], 5);
    assert_eq!(
        call(&settings, get, json!({})).await["site_structure"],
        changed["site_structure"]
    );
    let mut removed = draft("REMOVE", 5);
    removed["work_centers"] = json!([{"work_center":"MACH-02","active":true}]);
    removed["shifts"] = json!([]);
    assert_eq!(call(&settings, create, removed).await["ok"], true);
    let removed = call(&settings, preview, json!({"draft_id":"REMOVE"})).await;
    assert!(removed["proposed"].get("workshop_assignments").is_none());
    assert_eq!(
        call(
            &settings,
            activate,
            activation("REMOVE", "remove", &removed["candidate_fingerprint"])
        )
        .await["active_version"],
        6
    );
    assert_eq!(
        call(&settings, create, draft("REINTRODUCE", 6)).await["ok"],
        true
    );
    let reintroduced = call(&settings, preview, json!({"draft_id":"REINTRODUCE"})).await;
    assert_eq!(reintroduced["site_structure"], original["site_structure"]);
    assert_eq!(
        call(
            &settings,
            activate,
            activation(
                "REINTRODUCE",
                "reintroduce",
                &reintroduced["candidate_fingerprint"]
            )
        )
        .await["active_version"],
        7
    );
    assert_eq!(
        call(&settings, get, json!({})).await["site_structure"],
        original["site_structure"]
    );
    let other = connect("SITE-B").await.unwrap();
    assert_eq!(call(&other, get, json!({})).await["active_version"], 1);
    assert_eq!(
        call(&other, preview, json!({"draft_id":"MOVE"})).await["code"],
        "DRAFT_NOT_FOUND"
    );
}

#[tokio::test]
async fn p18_01_default_item_unit_is_pinned_to_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let settings_db = dir.path().join("settings.sqlite3");
    let runs_db = dir.path().join("runs.sqlite3");
    let mut editor = Command::new(acceptance_binary());
    editor
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(editor).unwrap())
            .await
            .unwrap();
    let connect = |site: &str| {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["stdio", "--scenario-tools", "--db"])
            .arg(&runs_db)
            .args(["--production-site", site, "--production-settings-db"])
            .arg(&settings_db);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let production = connect("SITE-A").await.unwrap();
    let scenario = json!({"scenario_id":"cnc","version":20});
    let before = call(&production, "open_scenario", scenario.clone()).await;
    let active = call(&settings, "get_mes_settings", json!({})).await;
    assert!(active["default_item_unit"].is_null());
    let save = "create_mes_settings_draft";
    let validate = "validate_mes_settings_draft";
    let preview = "preview_mes_settings_draft";
    let activate = "activate_mes_settings_draft";
    let make_draft = |id, version| {
        json!({"draft_id":id,"base_version":version,"idempotency_key":id,
        "work_centers":active["work_centers"],"shifts":active["shifts"]})
    };
    let mut bad = make_draft("INVALID", 1);
    bad["default_item_unit"] = json!("x".repeat(17));
    assert_eq!(
        call(&settings, save, bad.clone()).await["code"],
        "INVALID_ARGUMENT"
    );
    bad["default_item_unit"] = json!("tonne");
    assert_eq!(call(&settings, save, bad).await["ok"], true);
    assert_eq!(
        call(&settings, validate, json!({"draft_id":"INVALID"})).await["issues"][0]["code"],
        "UNSUPPORTED_ITEM_UNIT"
    );
    assert_eq!(
        call(&settings, preview, json!({"draft_id":"INVALID"})).await["code"],
        "DRAFT_INVALID"
    );
    let mut kg = make_draft("KG", 1);
    kg["default_item_unit"] = json!("kg");
    assert_eq!(call(&settings, save, kg).await["ok"], true);
    let planned = call(&settings, preview, json!({"draft_id":"KG"})).await;
    assert_eq!(planned["changed"], json!(["default_item_unit"]));
    assert_eq!(planned["proposed"]["default_item_unit"], "kg");
    let activate_request = |id: &str, candidate: &Value| {
        json!({"draft_id":id,"idempotency_key":id,
        "candidate_fingerprint":candidate["candidate_fingerprint"],"reason":"设置物料默认单位"})
    };
    assert_eq!(
        call(&settings, activate, activate_request("KG", &planned)).await["active_version"],
        2
    );
    assert_eq!(
        call(&settings, save, make_draft("INHERIT", 2)).await["ok"],
        true
    );
    let inherited = call(&settings, preview, json!({"draft_id":"INHERIT"})).await;
    assert_eq!(inherited["proposed"]["default_item_unit"], "kg");
    assert_eq!(inherited["changed"], json!([]));
    let run = call(&production, "open_scenario", scenario.clone()).await;
    assert_eq!(run["settings_version"], 2);
    let details = call(
        &production,
        "describe_tool",
        json!({"run_id":run["run_id"],"name":"create_item"}),
    )
    .await;
    assert_eq!(
        details["tool"]["input"]["properties"]["base_unit"]["default"],
        "kg"
    );
    assert!(
        !details["tool"]["input"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("base_unit"))
    );
    let create = json!({"item_id":"DEFAULT","expected_cursor":0,"idempotency_key":"default"});
    assert_eq!(
        business(
            &production,
            &before["run_id"],
            "create_item",
            create.clone()
        )
        .await["field"],
        "base_unit"
    );
    let mut invalid = create.clone();
    invalid["base_unit"] = Value::Null;
    assert_eq!(
        business(&production, &run["run_id"], "create_item", invalid).await["field"],
        "base_unit"
    );
    let receipt = business(&production, &run["run_id"], "create_item", create.clone()).await;
    assert_eq!(receipt["item"]["base_unit"], "kg");
    let mut changed_request = create.clone();
    changed_request["base_unit"] = json!("kg");
    assert_eq!(
        business(&production, &run["run_id"], "create_item", changed_request).await["code"],
        "IDEMPOTENCY_CONFLICT"
    );
    let explicit = json!({"item_id":"EXPLICIT","base_unit":"mm","expected_cursor":1,"idempotency_key":"explicit"});
    assert_eq!(
        business(&production, &run["run_id"], "create_item", explicit).await["item"]["base_unit"],
        "mm"
    );
    let mut cleared = make_draft("CLEAR", 2);
    cleared["default_item_unit"] = Value::Null;
    assert_eq!(call(&settings, save, cleared).await["ok"], true);
    let cleared = call(&settings, preview, json!({"draft_id":"CLEAR"})).await;
    assert_eq!(cleared["changed"], json!(["default_item_unit"]));
    assert_eq!(
        call(&settings, activate, activate_request("CLEAR", &cleared)).await["active_version"],
        3
    );
    let cleared_run = call(&production, "open_scenario", scenario.clone()).await;
    assert_eq!(
        business(
            &production,
            &cleared_run["run_id"],
            "create_item",
            create.clone()
        )
        .await["field"],
        "base_unit"
    );
    let other = connect("SITE-B").await.unwrap();
    let other_run = call(&other, "open_scenario", scenario.clone()).await;
    assert_eq!(
        business(&other, &other_run["run_id"], "create_item", create.clone()).await["field"],
        "base_unit"
    );
    assert_eq!(
        business(
            &production,
            &run["run_id"],
            "create_item",
            json!({
                "item_id":"STILL-KG","expected_cursor":2,"idempotency_key":"still-kg"
            })
        )
        .await["item"]["base_unit"],
        "kg"
    );
    assert_eq!(
        business(&production, &run["run_id"], "create_item", create.clone()).await,
        receipt
    );
    assert_eq!(
        call(
            &settings,
            "restore_mes_settings_version",
            json!({"version":2,"expected_version":3,
        "idempotency_key":"restore","reason":"恢复默认单位"})
        )
        .await["active_version"],
        4
    );
    production.cancel().await.unwrap();
    let production = connect("SITE-A").await.unwrap();
    let restored = call(&production, "open_scenario", scenario).await;
    assert_eq!(
        business(&production, &restored["run_id"], "create_item", create).await["item"]["base_unit"],
        "kg"
    );
    assert_eq!(
        business(
            &production,
            &run["run_id"],
            "get_item",
            json!({"item_id":"EXPLICIT"})
        )
        .await["item"]["base_unit"],
        "mm"
    );
}

#[tokio::test]
async fn p18_02_item_numbering_is_pinned_and_transactional() {
    let dir = tempfile::tempdir().unwrap();
    let settings_db = dir.path().join("settings.sqlite3");
    let runs_db = dir.path().join("runs.sqlite3");
    let mut editor = Command::new(acceptance_binary());
    editor
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(editor).unwrap())
            .await
            .unwrap();
    let connect = |site: &str| {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["stdio", "--scenario-tools", "--db"])
            .arg(&runs_db)
            .args(["--production-site", site, "--production-settings-db"])
            .arg(&settings_db);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let agent = connect("SITE-A").await.unwrap();
    let scenario = json!({"scenario_id":"cnc","version":20});
    let before = call(&agent, "open_scenario", scenario.clone()).await;
    let active = call(&settings, "get_mes_settings", json!({})).await;
    let draft = |id: &str, base, prefix: Value| {
        json!({
            "draft_id":id,"base_version":base,"idempotency_key":id,
            "work_centers":active["work_centers"],"shifts":active["shifts"],"item_number_prefix":prefix
        })
    };
    let save = "create_mes_settings_draft";
    let preview = "preview_mes_settings_draft";
    let activate = "activate_mes_settings_draft";
    assert_eq!(
        call(&settings, save, draft("BAD", 1, json!("mat-1"))).await["code"],
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        call(&settings, save, draft("MAT", 1, json!("MAT"))).await["ok"],
        true
    );
    let planned = call(&settings, preview, json!({"draft_id":"MAT"})).await;
    assert_eq!(planned["changed"], json!(["item_number_prefix"]));
    let activate_args = |id: &str, candidate: &Value| {
        json!({
            "draft_id":id,"idempotency_key":id,"candidate_fingerprint":candidate["candidate_fingerprint"],"reason":"配置物料编号"
        })
    };
    assert_eq!(
        call(&settings, activate, activate_args("MAT", &planned)).await["active_version"],
        2
    );
    let opened = call(&agent, "open_scenario", scenario.clone()).await;
    let run = &opened["run_id"];
    let describe = call(
        &agent,
        "describe_tool",
        json!({"run_id":run,"name":"create_item"}),
    )
    .await;
    assert!(
        !describe["tool"]["input"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("item_id"))
    );
    assert!(
        describe["tool"]["input"]["properties"]["item_id"]["description"]
            .as_str()
            .unwrap()
            .contains("MAT-000001")
    );
    let create = |key: &str, cursor| json!({"base_unit":"each","expected_cursor":cursor,"idempotency_key":key});
    assert_eq!(
        business(&agent, &before["run_id"], "create_item", create("old", 0)).await["field"],
        "item_id"
    );
    let mut explicit = create("manual", 0);
    explicit["item_id"] = json!("MAT-000001");
    assert_eq!(
        business(&agent, run, "create_item", explicit).await["item"]["item_id"],
        "MAT-000001"
    );
    let first = business(&agent, run, "create_item", create("first", 1)).await;
    assert_eq!(first["item"]["item_id"], "MAT-000002");
    assert_eq!(
        business(&agent, run, "create_item", create("first", 1)).await,
        first
    );
    let other_writer = connect("SITE-A").await.unwrap();
    let (a, b) = tokio::join!(
        business(&agent, run, "create_item", create("a", 2)),
        business(&other_writer, run, "create_item", create("b", 2))
    );
    let (winner, loser, failed) = if a["ok"] == true {
        (a, "b", b)
    } else {
        (b, "a", a)
    };
    assert_eq!(winner["item"]["item_id"], "MAT-000003");
    assert_eq!(failed["code"], "VERSION_CONFLICT");
    assert_eq!(
        business(&agent, run, "create_item", create(loser, 3)).await["item"]["item_id"],
        "MAT-000004"
    );
    assert_eq!(
        call(&settings, save, draft("PART", 2, json!("PART"))).await["ok"],
        true
    );
    let planned = call(&settings, preview, json!({"draft_id":"PART"})).await;
    assert_eq!(
        call(&settings, activate, activate_args("PART", &planned)).await["active_version"],
        3
    );
    agent.cancel().await.unwrap();
    other_writer.cancel().await.unwrap();
    let agent = connect("SITE-A").await.unwrap();
    assert_eq!(
        business(&agent, run, "create_item", create("after-restart", 4)).await["item"]["item_id"],
        "MAT-000005"
    );
    rusqlite::Connection::open(&runs_db)
        .unwrap()
        .execute(
            "WITH RECURSIVE numbers(n) AS (
                 VALUES (6) UNION ALL SELECT n+1 FROM numbers WHERE n<999999
             )
             INSERT INTO master_items (run,item,unit)
             SELECT ?1,printf('MAT-%06d', n),'each' FROM numbers
             UNION ALL SELECT ?1,'MAT-0000060','each'",
            [run.as_str().unwrap()],
        )
        .unwrap();
    assert_eq!(
        business(&agent, run, "create_item", create("exhausted", 5)).await["code"],
        "ITEM_NUMBER_EXHAUSTED"
    );
    let mut explicit = create("exhausted", 5);
    explicit["item_id"] = json!("MANUAL");
    assert_eq!(
        business(&agent, run, "create_item", explicit).await["cursor"],
        6
    );
    let next = call(&agent, "open_scenario", scenario.clone()).await;
    assert_eq!(
        business(&agent, &next["run_id"], "create_item", create("new-run", 0)).await["item"]["item_id"],
        "PART-000001"
    );
    let other_site = connect("SITE-B").await.unwrap();
    let other_run = call(&other_site, "open_scenario", scenario.clone()).await;
    assert_eq!(
        business(
            &other_site,
            &other_run["run_id"],
            "create_item",
            create("other", 0)
        )
        .await["field"],
        "item_id"
    );
    assert_eq!(
        call(&settings, save, draft("CLEAR-PREFIX", 3, Value::Null)).await["ok"],
        true
    );
    let cleared = call(&settings, preview, json!({"draft_id":"CLEAR-PREFIX"})).await;
    assert_eq!(
        call(&settings, activate, activate_args("CLEAR-PREFIX", &cleared)).await["active_version"],
        4
    );
    let cleared = call(&agent, "open_scenario", scenario).await;
    assert_eq!(
        business(
            &agent,
            &cleared["run_id"],
            "create_item",
            create("cleared", 0)
        )
        .await["field"],
        "item_id"
    );
}

#[tokio::test]
async fn p19_01_receipt_inspection_default_is_pinned_to_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let settings_db = dir.path().join("settings.sqlite3");
    let runs_db = dir.path().join("runs.sqlite3");
    let mut editor = Command::new(acceptance_binary());
    editor
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(editor).unwrap())
            .await
            .unwrap();
    let connect = |site: &str| {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["stdio", "--scenario-tools", "--db"])
            .arg(&runs_db)
            .args(["--production-site", site, "--production-settings-db"])
            .arg(&settings_db);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let scenario = json!({"scenario_id":"cnc","version":24});
    let agent = connect("SITE-A").await.unwrap();
    let before = call(&agent, "open_scenario", scenario.clone()).await;
    let active = call(&settings, "get_mes_settings", json!({})).await;
    let draft = |id: &str, base, policy: Value| {
        json!({
            "draft_id":id,"base_version":base,"idempotency_key":id,
            "work_centers":active["work_centers"],"shifts":active["shifts"],"default_receipt_inspection":policy
        })
    };
    let save = "create_mes_settings_draft";
    let preview = "preview_mes_settings_draft";
    let activate = "activate_mes_settings_draft";
    let apply_setting = async |id: &str, base: u64, policy: Value| {
        let saved = call(&settings, save, draft(id, base, policy.clone())).await;
        assert_eq!(saved["ok"], true, "{saved}");
        let planned = call(&settings, preview, json!({"draft_id":id})).await;
        assert_eq!(planned["changed"], json!(["default_receipt_inspection"]));
        assert_eq!(planned["proposed"]["default_receipt_inspection"], policy);
        assert_eq!(
            call(&settings, activate, json!({
                "draft_id":id,"idempotency_key":id,
                "candidate_fingerprint":planned["candidate_fingerprint"],"reason":"调整收货检验策略"
            })).await["active_version"], base + 1
        );
    };
    assert_eq!(
        call(&settings, save, draft("BAD", 1, json!("false"))).await["code"],
        "INVALID_ARGUMENT"
    );
    apply_setting("REQUIRE", 1, json!(true)).await;
    let required = call(&agent, "open_scenario", scenario.clone()).await;
    apply_setting("SKIP", 2, json!(false)).await;
    let skipped = call(&agent, "open_scenario", scenario.clone()).await;
    let mut inherited = draft("INHERIT", 3, Value::Null);
    inherited
        .as_object_mut()
        .unwrap()
        .remove("default_receipt_inspection");
    assert_eq!(call(&settings, save, inherited).await["ok"], true);
    let inherited = call(&settings, preview, json!({"draft_id":"INHERIT"})).await;
    assert_eq!(inherited["proposed"]["default_receipt_inspection"], false);
    assert_eq!(inherited["changed"], json!([]));
    apply_setting("CLEAR", 3, Value::Null).await;
    let cleared = call(&agent, "open_scenario", scenario.clone()).await;
    let other = connect("SITE-B").await.unwrap();
    let isolated = call(&other, "open_scenario", scenario).await;
    agent.cancel().await.unwrap();
    let agent = connect("SITE-A").await.unwrap();

    let receipt = |id: &str, cursor| {
        json!({
            "receipt_id":id,"item_id":"WIRE","revision":1,"quantity":"2",
            "expected_cursor":cursor,"idempotency_key":id
        })
    };
    for (client, opened, policy) in [
        (&agent, before, None),
        (&agent, required, Some(true)),
        (&agent, skipped, Some(false)),
        (&agent, cleared, None),
        (&other, isolated, None),
    ] {
        let run = &opened["run_id"];
        let tool = call(
            client,
            "describe_tool",
            json!({"run_id":run,"name":"create_receipt"}),
        )
        .await;
        let input = &tool["tool"]["input"];
        assert_eq!(
            input["required"]
                .as_array()
                .unwrap()
                .contains(&json!("requires_inspection")),
            policy.is_none()
        );
        assert_eq!(
            input["properties"]["requires_inspection"]["default"],
            json!(policy)
        );
        let invoke = async |name: &str, args| business(client, run, name, args).await;
        if let Some(policy) = policy {
            for (cursor, (name, mut args)) in [
                ("create_item", json!({"item_id":"WIRE","base_unit":"m"})),
                (
                    "create_item_revision",
                    json!({"item_id":"WIRE","revision":1,"name":"Wire"}),
                ),
                (
                    "activate_revision",
                    json!({"revision_type":"item","item_id":"WIRE","revision":1}),
                ),
            ]
            .into_iter()
            .enumerate()
            {
                args["expected_cursor"] = json!(cursor);
                args["idempotency_key"] = json!(name);
                let result = invoke(name, args).await;
                assert_eq!(result["ok"], true, "{name}: {result}");
            }
            let automatic = receipt("AUTO", 3);
            let mut invalid = automatic.clone();
            invalid["requires_inspection"] = Value::Null;
            assert_eq!(
                invoke("create_receipt", invalid).await["field"],
                "requires_inspection"
            );
            let saved = invoke("create_receipt", automatic.clone()).await;
            assert_eq!(saved["receipt"]["requires_inspection"], policy);
            assert_eq!(invoke("create_receipt", automatic).await, saved);
            let mut manual = receipt("EXPLICIT", 4);
            manual["requires_inspection"] = json!(!policy);
            assert_eq!(
                invoke("create_receipt", manual).await["receipt"]["requires_inspection"],
                !policy
            );
            for (index, (id, pending)) in [("AUTO", policy), ("EXPLICIT", !policy)]
                .into_iter()
                .enumerate()
            {
                let cursor = 5 + index * 2;
                let tracked = invoke("assign_receipt_tracking", json!({
                    "receipt_id":id,"lot_id":format!("LOT-{id}"),"supplier_lot":"SUP",
                    "location":"RAW-01","expected_cursor":cursor,"idempotency_key":format!("track-{id}")
                })).await;
                assert_eq!(tracked["receipt"]["status"], "tracked");
                let posted = invoke("post_receipt", json!({
                    "receipt_id":id,"expected_cursor":cursor+1,"idempotency_key":format!("post-{id}")
                })).await;
                let availability = if pending {
                    "pending_inspection"
                } else {
                    "available"
                };
                assert_eq!(posted["receipt"]["availability"], availability);
            }
            let stock = invoke("get_stock_balance", json!({"item_id":"WIRE"})).await;
            assert_eq!(stock["balance"]["pending_inspection"], "2");
            assert_eq!(stock["balance"]["available"], "2");
        } else {
            assert_eq!(
                invoke("create_receipt", receipt("REQUIRED", 0)).await["field"],
                "requires_inspection"
            );
        }
    }
}

#[tokio::test]
async fn p19_02_route_operations_use_the_pinned_default_work_center() {
    let dir = tempfile::tempdir().unwrap();
    let settings_db = dir.path().join("settings.sqlite3");
    let runs_db = dir.path().join("runs.sqlite3");
    let mut editor = Command::new(acceptance_binary());
    editor
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(editor).unwrap())
            .await
            .unwrap();
    let start = || {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["stdio", "--scenario-tools", "--db"])
            .arg(&runs_db)
            .args(["--production-site", "SITE-A", "--production-settings-db"])
            .arg(&settings_db);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let agent = start().await.unwrap();
    let scenario = json!({"scenario_id":"cnc","version":24});
    let before = call(&agent, "open_scenario", scenario.clone()).await;
    let active = call(&settings, "get_mes_settings", json!({})).await;
    let draft = |id: &str, version, center: Value| {
        json!({
            "draft_id":id,"base_version":version,"idempotency_key":id,
            "work_centers":[{"work_center":"MACH-01","active":true},
                {"work_center":"MACH-02","active":true},{"work_center":"OFF","active":false}],
            "shifts":active["shifts"],"default_route_work_center":center,
        })
    };
    let save = "create_mes_settings_draft";
    let check = "validate_mes_settings_draft";
    let preview = "preview_mes_settings_draft";
    let activate = "activate_mes_settings_draft";
    let apply = async |id: &str, version, center: Value| {
        assert_eq!(
            call(&settings, save, draft(id, version, center.clone())).await["ok"],
            true
        );
        let proposed = call(&settings, preview, json!({"draft_id":id})).await;
        assert_eq!(proposed["proposed"]["default_route_work_center"], center);
        assert_eq!(call(&settings, activate, json!({
            "draft_id":id,"idempotency_key":id,
            "candidate_fingerprint":proposed["candidate_fingerprint"],"reason":"默认工艺工作中心"
        })).await["active_version"], version+1);
    };
    for (id, center) in [("UNKNOWN", "MISSING"), ("INACTIVE", "OFF")] {
        assert_eq!(
            call(&settings, save, draft(id, 1, json!(center))).await["ok"],
            true
        );
        let checked = call(&settings, check, json!({"draft_id":id})).await;
        assert_eq!(checked["valid"], false);
        assert_eq!(checked["issues"][0]["field"], "default_route_work_center");
        assert_eq!(
            call(&settings, preview, json!({"draft_id":id})).await["code"],
            "DRAFT_INVALID"
        );
    }
    apply("FIRST", 1, json!("MACH-01")).await;
    let first = call(&agent, "open_scenario", scenario.clone()).await;
    apply("SECOND", 2, json!("MACH-02")).await;
    let second = call(&agent, "open_scenario", scenario.clone()).await;
    let mut removed = draft("REMOVED", 3, Value::Null);
    let fields = removed.as_object_mut().unwrap();
    fields.remove("default_route_work_center");
    fields.insert("work_centers".to_owned(), active["work_centers"].clone());
    assert_eq!(call(&settings, save, removed).await["ok"], true);
    let checked = call(&settings, check, json!({"draft_id":"REMOVED"})).await;
    assert_eq!(checked["valid"], false);
    assert_eq!(checked["issues"][0]["work_center"], "MACH-02");
    assert_eq!(
        call(&settings, preview, json!({"draft_id":"REMOVED"})).await["code"],
        "DRAFT_INVALID"
    );
    apply("CLEAR", 3, Value::Null).await;
    let historical = call(&settings, check, json!({"draft_id":"REMOVED"})).await;
    assert_eq!(historical["valid"], false);
    assert_eq!(historical["issues"][0]["work_center"], "MACH-02");
    let cleared = call(&agent, "open_scenario", scenario).await;
    agent.cancel().await.unwrap();
    let agent = start().await.unwrap();

    for (opened, center) in [
        (before, None),
        (first, Some("MACH-01")),
        (second, Some("MACH-02")),
        (cleared, None),
    ] {
        let run = &opened["run_id"];
        let describe = call(
            &agent,
            "describe_tool",
            json!({"run_id":run,"name":"set_route_operations"}),
        )
        .await;
        let operation =
            &describe["tool"]["input"]["properties"]["operations"]["additionalProperties"];
        assert_eq!(
            operation["required"]
                .as_array()
                .unwrap()
                .contains(&json!("work_center")),
            center.is_none()
        );
        assert_eq!(
            operation["properties"]["work_center"]["default"],
            json!(center)
        );
        let invoke = async |name: &str, args| business(&agent, run, name, args).await;
        for (cursor, (name, mut args)) in [
            ("create_item", json!({"item_id":"FRAME","base_unit":"each"})),
            (
                "create_item_revision",
                json!({"item_id":"FRAME","revision":1,"name":"Frame"}),
            ),
            (
                "activate_revision",
                json!({"item_id":"FRAME","revision":1,"revision_type":"item"}),
            ),
            (
                "create_route_revision",
                json!({"item_id":"FRAME","revision":1}),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            args["expected_cursor"] = json!(cursor);
            args["idempotency_key"] = json!(name);
            let result = invoke(name, args).await;
            assert_eq!(result["ok"], true, "{name}: {result}");
        }
        let ops = |operations| {
            json!({
                "item_id":"FRAME","revision":1,"operations":operations,
                "expected_cursor":4,"idempotency_key":"set-route"
            })
        };
        let request = ops(json!({
            "machine":{"predecessors":[]},
            "finish":{"work_center":"EXPLICIT","predecessors":["machine"]}
        }));
        let invalid = ops(json!({"machine":{"work_center":null,"predecessors":[]}}));
        assert_eq!(
            invoke("set_route_operations", invalid).await["field"],
            "operations"
        );
        let result = invoke("set_route_operations", request.clone()).await;
        if let Some(center) = center {
            assert_eq!(
                result["route_revision"]["operations"]["machine"]["work_center"],
                center
            );
            assert_eq!(
                result["route_revision"]["operations"]["finish"]["work_center"],
                "EXPLICIT"
            );
            assert_eq!(
                result["route_revision"]["execution_order"],
                json!(["machine", "finish"])
            );
            assert_eq!(invoke("set_route_operations", request).await, result);
            let active = invoke("activate_revision", json!({
                "item_id":"FRAME","revision":1,"revision_type":"route","expected_cursor":5,"idempotency_key":"publish"
            })).await;
            assert_eq!(active["route_revision"]["status"], "active");
            let read = invoke(
                "get_route_revision",
                json!({"item_id":"FRAME","revision":1}),
            )
            .await;
            assert_eq!(read["route_revision"], active["route_revision"]);
        } else {
            assert_eq!(result["field"], "operations");
        }
    }
}

#[tokio::test]
async fn p20_01_template_import_uses_the_settings_draft_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("settings.sqlite3");
    let connect = |site: &str, flags: &[&str]| {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["settings-stdio", "--site", site, "--db"])
            .arg(&db)
            .args(flags);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let reader = connect("SITE-A", &[]).await.unwrap();
    let editor = connect("SITE-A", &["--draft-tools"]).await.unwrap();
    let approver = connect(
        "SITE-A",
        &["--activation-actor", "planner", "--audit-tools"],
    )
    .await
    .unwrap();
    let other_site = connect("SITE-B", &["--draft-tools"]).await.unwrap();
    let get = "get_mes_settings";
    let import = "import_mes_settings_template";
    let preview = "preview_mes_settings_draft";
    let activate = "activate_mes_settings_draft";
    let audit = "list_mes_settings_changes";
    let mut production = Command::new(acceptance_binary());
    production
        .args(["stdio", "--scenario-tools", "--db"])
        .arg(dir.path().join("runs.sqlite3"))
        .args(["--production-site", "SITE-A", "--production-settings-db"])
        .arg(&db);
    let production =
        ().serve(rmcp::transport::TokioChildProcess::new(production).unwrap())
            .await
            .unwrap();
    let scenario = json!({"scenario_id":"cnc","version":24});
    let old_run = call(&production, "open_scenario", scenario.clone()).await;
    let initial = call(&reader, get, json!({})).await;
    let source = json!({
        "draft_id":"CONFIG-A","base_version":1,"idempotency_key":"import-a",
        "template":{"format_version":1,"settings":{
            "work_centers":initial["work_centers"],"shifts":initial["shifts"],
            "default_item_unit":"kg","item_number_prefix":"PART",
            "default_receipt_inspection":false,"default_route_work_center":"MACH-01"
        }}
    });
    for client in [&reader, &approver, &production] {
        let tools = client.peer().list_tools(None).await.unwrap().tools;
        assert!(!tools.iter().any(|tool| tool.name == import));
        assert_eq!(
            call(client, import, source.clone()).await["code"],
            "UNKNOWN_TOOL"
        );
    }
    let list = editor.peer().list_tools(None).await.unwrap().tools;
    let import_tool = list
        .iter()
        .find(|tool| tool.name == import)
        .expect("draft editors can discover template import");
    let templates = &import_tool.input_schema["properties"]["template"]["properties"];
    assert_eq!(templates["format_version"]["const"], 1);
    assert!(
        templates["settings"]["properties"]
            .get("base_version")
            .is_none()
    );
    assert!(!list.iter().any(|tool| tool.name == activate));

    let mut future = source.clone();
    future["template"]["format_version"] = json!(2);
    assert_eq!(
        call(&editor, import, future).await["code"],
        "UNSUPPORTED_TEMPLATE_VERSION"
    );
    let mut foreign = source.clone();
    foreign["template"]["settings"]["site_id"] = json!("SITE-B");
    assert_eq!(
        call(&editor, import, foreign).await["code"],
        "INVALID_ARGUMENT"
    );
    let mut injected = source.clone();
    injected["template"]["settings"]["base_version"] = json!(2);
    assert_eq!(
        call(&editor, import, injected).await["code"],
        "INVALID_ARGUMENT"
    );
    let mut incomplete = source.clone();
    incomplete["template"]["settings"]
        .as_object_mut()
        .unwrap()
        .remove("shifts");
    assert_eq!(
        call(&editor, import, incomplete).await["code"],
        "INVALID_ARGUMENT"
    );
    let saved = call(&editor, import, source.clone()).await;
    assert_eq!(saved["draft_id"], "CONFIG-A", "{saved}");
    assert_eq!(call(&editor, import, source.clone()).await, saved);
    let mut drifted = source.clone();
    drifted["template"]["settings"]["default_item_unit"] = json!("each");
    assert_eq!(
        call(&editor, import, drifted).await["code"],
        "IDEMPOTENCY_CONFLICT"
    );
    assert_eq!(call(&reader, get, json!({})).await, initial);
    assert_eq!(
        call(&approver, audit, json!({})).await["changes"],
        json!([])
    );
    assert_eq!(
        call(&other_site, preview, json!({"draft_id":"CONFIG-A"})).await["code"],
        "DRAFT_NOT_FOUND"
    );

    let mut invalid = source.clone();
    invalid["draft_id"] = json!("BAD-REFERENCE");
    invalid["idempotency_key"] = json!("import-invalid-center");
    invalid["template"]["settings"]["default_route_work_center"] = json!("OTHER-SITE");
    assert_eq!(call(&editor, import, invalid).await["ok"], true);
    assert_eq!(
        call(&editor, preview, json!({"draft_id":"BAD-REFERENCE"})).await["code"],
        "DRAFT_INVALID"
    );
    let mut stale = source.clone();
    stale["draft_id"] = json!("STALE");
    stale["idempotency_key"] = json!("import-stale");
    assert_eq!(call(&editor, import, stale.clone()).await["ok"], true);
    let candidate = call(&editor, preview, json!({"draft_id":"CONFIG-A"})).await;
    assert_eq!(
        candidate["changed"],
        json!([
            "default_item_unit",
            "item_number_prefix",
            "default_receipt_inspection",
            "default_route_work_center"
        ])
    );
    let mut apply = json!({
        "draft_id":"CONFIG-A","idempotency_key":"apply-a",
        "candidate_fingerprint":"0".repeat(64),"reason":"应用配置模板"
    });
    assert_eq!(
        call(&editor, activate, apply.clone()).await["code"],
        "UNKNOWN_TOOL"
    );
    assert_eq!(
        call(&approver, activate, apply.clone()).await["code"],
        "CANDIDATE_MISMATCH"
    );
    apply["candidate_fingerprint"] = candidate["candidate_fingerprint"].clone();
    let applied = call(&approver, activate, apply.clone()).await;
    assert_eq!(applied["active_version"], 2);
    assert_eq!(call(&approver, activate, apply).await, applied);
    assert_eq!(
        call(&editor, preview, json!({"draft_id":"STALE"})).await["code"],
        "VERSION_CONFLICT"
    );
    assert_eq!(call(&other_site, get, json!({})).await["active_version"], 1);

    let new_run = call(&production, "open_scenario", scenario.clone()).await;
    let lookup = async |opened: &Value| {
        call(
            &production,
            "describe_tool",
            json!({"run_id":opened["run_id"],"name":"create_receipt"}),
        )
        .await
    };
    assert!(
        lookup(&old_run).await["tool"]["input"]["properties"]["requires_inspection"]
            .get("default")
            .is_none()
    );
    assert_eq!(
        lookup(&new_run).await["tool"]["input"]["properties"]["requires_inspection"]["default"],
        false
    );
    let item = business(
        &production,
        &new_run["run_id"],
        "create_item",
        json!({
            "expected_cursor":0,"idempotency_key":"new-part"
        }),
    )
    .await;
    assert_eq!(item["item"]["item_id"], "PART-000001");
    assert_eq!(item["item"]["base_unit"], "kg");

    assert_eq!(call(&approver, "restore_mes_settings_version", json!({
        "version":1,"expected_version":2,"idempotency_key":"undo-template","reason":"恢复原配置"
    })).await["active_version"], 3);
    let restored = call(&production, "open_scenario", scenario).await;
    assert!(
        lookup(&restored).await["tool"]["input"]["properties"]["requires_inspection"]
            .get("default")
            .is_none()
    );
    assert_eq!(
        lookup(&new_run).await["tool"]["input"]["properties"]["requires_inspection"]["default"],
        false
    );
    let changes = call(&approver, audit, json!({})).await;
    assert_eq!(changes["changes"].as_array().unwrap().len(), 2);
    assert_eq!(changes["changes"][0], applied);
    assert_eq!(changes["changes"][1]["restored_from_version"], 1);
    stale["draft_id"] = json!("LATE");
    stale["idempotency_key"] = json!("import-late");
    assert_eq!(
        call(&editor, import, stale).await["code"],
        "VERSION_CONFLICT"
    );
}

#[tokio::test]
async fn p21_01_cnc_work_survives_a_shift_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let settings_db = dir.path().join("settings.sqlite3");
    let runs_db = dir.path().join("runs.sqlite3");
    let mut command = Command::new(acceptance_binary());
    command
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
            .await
            .unwrap();
    let draft = json!({
        "draft_id":"HANDOFF","base_version":1,"idempotency_key":"handoff-draft",
        "work_centers":[{"work_center":"MACH-01","active":true},{"work_center":"MACH-02","active":true}],
        "shifts":[
            {"shift_id":"DAY","work_center":"MACH-01","start_local":"08:00","end_local":"16:00"},
            {"shift_id":"EVENING","work_center":"MACH-01","start_local":"16:05","end_local":"23:00"},
            {"shift_id":"DAY-BACKUP","work_center":"MACH-02","start_local":"08:00","end_local":"16:00"},
            {"shift_id":"EVENING-BACKUP","work_center":"MACH-02","start_local":"16:05","end_local":"23:00"}
        ]
    });
    assert_eq!(
        call(&settings, "create_mes_settings_draft", draft).await["ok"],
        true
    );
    let preview = call(
        &settings,
        "preview_mes_settings_draft",
        json!({"draft_id":"HANDOFF"}),
    )
    .await;
    assert_eq!(
        call(
            &settings,
            "activate_mes_settings_draft",
            json!({
                "draft_id":"HANDOFF","idempotency_key":"activate",
                "candidate_fingerprint":preview["candidate_fingerprint"],"reason":"验证跨班交接"
            })
        )
        .await["active_version"],
        2
    );
    let connect = || {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["stdio", "--scenario-tools", "--control-tools", "--db"])
            .arg(&runs_db)
            .args(["--production-site", "SITE-A", "--production-settings-db"])
            .arg(&settings_db)
            .args(["--production-start", "2026-01-15T23:58:00Z"]);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let day = connect().await.unwrap();
    let opened = call(
        &day,
        "open_scenario",
        json!({"scenario_id":"cnc","version":13,"seed":0}),
    )
    .await;
    assert_eq!(opened["settings_version"], 2, "{opened}");
    let run = &opened["run_id"];
    let dispatch = |order, center, cursor, key| {
        json!({
            "work_order":order,"operation":"machining","work_center":center,
            "expected_cursor":cursor,"idempotency_key":key
        })
    };
    let order_op = json!({"work_order":"WO-1","operation":"machining"});
    let operation_write = |cursor, key| {
        json!({
            "work_order":"WO-1","operation":"machining","expected_cursor":cursor,"idempotency_key":key
        })
    };
    assert_eq!(
        business(
            &day,
            run,
            "release_work_orders",
            json!({
                "work_orders":["WO-1","WO-2"],"expected_cursor":0,"idempotency_key":"release"
            })
        )
        .await["cursor"],
        2
    );
    assert_eq!(
        business(
            &day,
            run,
            "dispatch_operation",
            dispatch("WO-1", "MACH-01", 2, "first")
        )
        .await["cursor"],
        3
    );
    assert_eq!(
        mes(
            &day,
            run,
            "issue_material",
            "WO-1",
            "issue",
            json!({"batch":"LOT-1"})
        )
        .await["cursor"],
        4
    );
    assert_eq!(
        business(&day, run, "start_operation", operation_write(4, "start")).await["cursor"],
        5
    );
    let mut pause = operation_write(5, "pause");
    pause["reason"] = json!("换班交接");
    let paused = business(&day, run, "pause_operation", pause.clone()).await;
    assert_eq!(paused["cursor"], 6, "{paused}");
    let advance = async |client: &RunningService<RoleClient, ()>, max_minutes| {
        call(
            client,
            "advance_run",
            json!({
                "run_id":run,"max_minutes":max_minutes,"max_events":100
            }),
        )
        .await
    };
    assert_eq!(advance(&day, 2).await["clock"], 2);
    let blocked = business(
        &day,
        run,
        "dispatch_operation",
        dispatch("WO-2", "MACH-02", 6, "backlog"),
    )
    .await;
    assert_eq!(blocked["code"], "WORK_CENTER_OFF_SHIFT", "{blocked}");
    assert_eq!(blocked["local_time"], "2026-01-15T16:00:00-08:00");
    let before = call(&day, "get_run", json!({"run_id":run})).await;
    assert_eq!(before["cursor"], 6);
    day.cancel().await.unwrap();

    let evening = connect().await.unwrap();
    assert_eq!(
        call(&evening, "get_run", json!({"run_id":run})).await,
        before
    );
    let invoke = async |name, args| business(&evening, run, name, args).await;
    assert_eq!(
        invoke("get_operation", order_op.clone()).await["operation"]["status"],
        "paused"
    );
    assert_eq!(
        invoke("get_resource_capability", json!({"work_center":"MACH-01"})).await["resource"]["occupied_by"],
        "WO-1"
    );
    let queue = invoke("list_dispatch_queue", json!({})).await;
    assert_eq!(queue["operations"].as_array().unwrap().len(), 1);
    assert_eq!(queue["operations"][0]["work_order"], "WO-2");
    assert_eq!(invoke("pause_operation", pause).await, paused);
    assert_eq!(advance(&evening, 5).await["clock"], 7);
    assert_eq!(
        invoke("resume_operation", operation_write(5, "resume")).await["code"],
        "VERSION_CONFLICT"
    );
    assert_eq!(
        invoke("resume_operation", operation_write(6, "resume")).await["cursor"],
        7
    );
    let resumed = invoke("get_operation", order_op.clone()).await;
    assert_eq!(resumed["operation"]["status"], "running");
    let dispatched = invoke(
        "dispatch_operation",
        dispatch("WO-2", "MACH-02", 7, "backlog"),
    )
    .await;
    assert_eq!(dispatched["cursor"], 8, "{dispatched}");
    let report = mes(
        &evening,
        run,
        "report_operation",
        "WO-1",
        "finish",
        json!({"operation":"machining","quantity":10}),
    )
    .await;
    assert_eq!(report["remaining"], 0, "{report}");
    assert_eq!(report["cursor"], 9);
    let resource = invoke("get_resource_capability", json!({"work_center":"MACH-01"})).await;
    assert_eq!(resource["resource"].get("occupied_by"), Some(&Value::Null));
    assert_eq!(
        call(&evening, "inspect_run", json!({"run_id":run})).await["replay_verified"],
        true
    );
}

#[tokio::test]
async fn p21_02_shift_handoff_projects_open_work_without_writes() {
    let dir = tempfile::tempdir().unwrap();
    let settings_db = dir.path().join("settings.sqlite3");
    let runs_db = dir.path().join("runs.sqlite3");
    let mut editor = Command::new(acceptance_binary());
    editor
        .args(["settings-stdio", "--site", "SITE-A", "--db"])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(editor).unwrap())
            .await
            .unwrap();
    assert_eq!(
        call(&settings, "get_mes_settings", json!({})).await["active_version"],
        1
    );
    let mut command = Command::new(acceptance_binary());
    command
        .args(["stdio", "--scenario-tools", "--control-tools", "--db"])
        .arg(&runs_db)
        .args(["--production-site", "SITE-A", "--production-settings-db"])
        .arg(&settings_db)
        .args(["--production-start", "2026-01-15T23:58:00Z"]);
    let client = ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap()).await.unwrap();
    let tool = "list_shift_handoff";
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-operation-lifecycle.json")).unwrap();
    definition["version"] = json!(99);
    definition["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!(tool));
    let invalid = register_definition(&runs_db, definition);
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("unknown variant `list_shift_handoff`")
    );
    let open_run = async |scenario, version| {
        call(
            &client,
            "open_scenario",
            json!({"scenario_id":scenario,"version":version}),
        )
        .await["run_id"]
            .clone()
    };
    let run = open_run("cnc", 13).await;
    let search =
        async |run: &Value| call(&client, "search_tools", json!({"run_id":run,"query":tool})).await;
    for unsupported in [open_run("cnc", 1).await, open_run("assembly", 13).await] {
        assert_eq!(search(&unsupported).await["tools"], json!([]));
        assert_eq!(
            business(
                &client,
                &unsupported,
                tool,
                json!({"work_center":"MACH-01"})
            )
            .await["code"],
            "TOOL_UNAVAILABLE"
        );
    }
    let (unbound, _child) = connect_mode(&runs_db, "0", true).await;
    let unbound_run = call(
        &unbound,
        "open_scenario",
        json!({"scenario_id":"cnc","version":13}),
    )
    .await;
    assert_eq!(
        business(
            &unbound,
            &unbound_run["run_id"],
            tool,
            json!({"work_center":"MACH-01"})
        )
        .await["code"],
        "TOOL_UNAVAILABLE"
    );
    let discovered = search(&run).await;
    assert_eq!(discovered["tools"][0]["name"], tool, "{discovered}");
    assert_eq!(discovered["tools"][0]["effect"], "read");
    let described = call(&client, "describe_tool", json!({"run_id":run,"name":tool})).await;
    assert_eq!(described["tool"]["side_effect"], "none");
    assert_eq!(
        described["tool"]["input"]["required"],
        json!(["work_center"])
    );
    let invoke = async |name, args| business(&client, &run, name, args).await;
    assert_eq!(invoke(tool, json!({})).await["field"], "work_center");
    assert_eq!(
        invoke(tool, json!({"work_center":"MISSING"})).await["code"],
        "WORK_CENTER_NOT_FOUND"
    );
    let read = async || invoke(tool, json!({"work_center":"MACH-01"})).await;
    assert_eq!(read().await["operations"], json!([]));
    assert_eq!(
        invoke(
            "release_work_orders",
            json!({
                "work_orders":["WO-1","WO-2"],"expected_cursor":0,"idempotency_key":"release"
            })
        )
        .await["cursor"],
        2
    );
    assert_eq!(invoke("dispatch_operation", json!({
        "work_order":"WO-1","operation":"machining","work_center":"MACH-01","expected_cursor":2,"idempotency_key":"dispatch"
    })).await["cursor"], 3);
    assert_eq!(
        mes(
            &client,
            &run,
            "issue_material",
            "WO-1",
            "issue",
            json!({"batch":"LOT-1"})
        )
        .await["cursor"],
        4
    );
    assert_eq!(invoke("start_operation", json!({
        "work_order":"WO-1","operation":"machining","expected_cursor":4,"idempotency_key":"start"
    })).await["cursor"], 5);
    assert_eq!(invoke("pause_operation", json!({
        "work_order":"WO-1","operation":"machining","expected_cursor":5,"idempotency_key":"pause","reason":"换班"
    })).await["cursor"], 6);
    let before = call(&client, "get_run", json!({"run_id":run})).await;
    let handoff = read().await;
    assert_eq!(
        handoff["shift"],
        json!({
            "work_center":"MACH-01","active":true,"shift_id":"SHIFT-1","local_time":"2026-01-15T15:58:00-08:00"
        })
    );
    assert_eq!(handoff["settings_version"], 1);
    assert_eq!(handoff["operations"].as_array().unwrap().len(), 2);
    assert_eq!(handoff["operations"][0]["work_order"], "WO-1");
    assert_eq!(handoff["operations"][0]["status"], "paused");
    assert_eq!(handoff["operations"][1]["work_order"], "WO-2");
    assert_eq!(handoff["operations"][1]["status"], "ready");
    assert_eq!(handoff["operations"][1]["blocking"], "RESOURCE_BUSY");
    assert_eq!(
        call(&client, "get_run", json!({"run_id":run})).await,
        before
    );
    assert_eq!(
        call(
            &client,
            "advance_run",
            json!({"run_id":run,"max_minutes":2,"max_events":100})
        )
        .await["clock"],
        2
    );
    let gap = read().await;
    assert_eq!(gap["shift"].get("shift_id"), Some(&Value::Null));
    assert_eq!(gap["operations"], handoff["operations"]);
    assert_eq!(
        call(&client, "get_run", json!({"run_id":run})).await["cursor"],
        6
    );
    assert_eq!(
        call(
            &client,
            "advance_run",
            json!({"run_id":run,"max_minutes":960,"max_events":100})
        )
        .await["clock"],
        962
    );
    assert_eq!(
        invoke(
            "resume_operation",
            json!({"work_order":"WO-1","operation":"machining",
        "expected_cursor":6,"idempotency_key":"resume"})
        )
        .await["cursor"],
        7
    );
    assert_eq!(
        mes(
            &client,
            &run,
            "report_operation",
            "WO-1",
            "report",
            json!({"operation":"machining","quantity":10})
        )
        .await["remaining"],
        0
    );
    let next_day = read().await;
    assert_eq!(next_day["shift"]["shift_id"], "SHIFT-1");
    assert_eq!(next_day["operations"].as_array().unwrap().len(), 1);
    assert_eq!(next_day["operations"][0]["work_order"], "WO-2");
}

#[tokio::test]
async fn p22_01_cnc_reports_and_rolling_orders_survive_multiple_days() {
    let dir = tempfile::tempdir().unwrap();
    let settings_db = dir.path().join("settings.sqlite3");
    let runs_db = dir.path().join("runs.sqlite3");
    let mut editor = Command::new(acceptance_binary());
    editor
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(editor).unwrap())
            .await
            .unwrap();
    assert_eq!(call(&settings, "create_mes_settings_draft", json!({
        "draft_id":"MULTIDAY","base_version":1,"idempotency_key":"draft",
        "work_centers":[{"work_center":"MACH-01","active":true}],
        "shifts":[
            {"shift_id":"NIGHT","work_center":"MACH-01","start_local":"22:00","end_local":"06:00"},
            {"shift_id":"DAY","work_center":"MACH-01","start_local":"08:00","end_local":"16:00"}
        ]
    })).await["ok"], true);
    let preview = call(
        &settings,
        "preview_mes_settings_draft",
        json!({"draft_id":"MULTIDAY"}),
    )
    .await;
    assert_eq!(
        call(
            &settings,
            "activate_mes_settings_draft",
            json!({
                "draft_id":"MULTIDAY","idempotency_key":"activate",
                "candidate_fingerprint":preview["candidate_fingerprint"],"reason":"验证跨日连续运行"
            })
        )
        .await["active_version"],
        2
    );
    let connect = || {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["stdio", "--scenario-tools", "--control-tools", "--db"])
            .arg(&runs_db)
            .args(["--production-site", "SITE-A", "--production-settings-db"])
            .arg(&settings_db)
            .args(["--production-start", "2026-01-16T07:58:00Z"]);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let first = connect().await.unwrap();
    let opened = call(
        &first,
        "open_scenario",
        json!({"scenario_id":"cnc","version":13,"seed":0}),
    )
    .await;
    assert_eq!(opened["settings_version"], 2, "{opened}");
    let run = &opened["run_id"];
    let advance = async |client: &RunningService<RoleClient, ()>, max_minutes| {
        call(
            client,
            "advance_run",
            json!({"run_id":run,"max_minutes":max_minutes,"max_events":100}),
        )
        .await
    };
    let handoff = async |client: &RunningService<RoleClient, ()>| {
        business(
            client,
            run,
            "list_shift_handoff",
            json!({"work_center":"MACH-01"}),
        )
        .await
    };
    let work = |cursor, key| {
        json!({
            "work_order":"WO-1","operation":"machining","expected_cursor":cursor,"idempotency_key":key
        })
    };
    let report = |quantity, key| {
        json!({
            "work_order":"WO-1","operation":"machining","idempotency_key":key,"quantity":quantity
        })
    };
    for (name, args, cursor) in [
        (
            "release_work_order",
            json!({"work_order":"WO-1","expected_cursor":0,"idempotency_key":"release"}),
            1,
        ),
        (
            "dispatch_operation",
            json!({"work_order":"WO-1","operation":"machining","work_center":"MACH-01","expected_cursor":1,"idempotency_key":"dispatch"}),
            2,
        ),
        (
            "issue_material",
            json!({"work_order":"WO-1","batch":"LOT-1","idempotency_key":"issue"}),
            3,
        ),
        ("start_operation", work(3, "start"), 4),
    ] {
        let response = business(&first, run, name, args).await;
        assert_eq!(response["cursor"], cursor, "{name}: {response}");
    }
    let stock = async |client: &RunningService<RoleClient, ()>| {
        business(client, run, "mes_status", json!({"work_order":"WO-1"})).await
    };
    let initial_report = business(&first, run, "report_operation", report(4, "partial")).await;
    assert_eq!(initial_report["cursor"], 5, "{initial_report}");
    assert_eq!(initial_report["remaining"], 6);
    assert_eq!(stock(&first).await["on_hand"], 6);
    let mut pause = work(5, "pause");
    pause["reason"] = json!("夜班交接");
    assert_eq!(
        business(&first, run, "pause_operation", pause).await["cursor"],
        6
    );
    let before = handoff(&first).await;
    assert_eq!(before["shift"]["local_time"], "2026-01-15T23:58:00-08:00");
    assert_eq!(before["shift"]["shift_id"], "NIGHT");
    assert_eq!(before["operations"][0]["status"], "paused");
    assert_eq!(advance(&first, 2).await["clock"], 2);
    first.cancel().await.unwrap();

    let second = connect().await.unwrap();
    let midnight = handoff(&second).await;
    assert_eq!(midnight["shift"]["local_time"], "2026-01-16T00:00:00-08:00");
    assert_eq!(midnight["shift"]["shift_id"], "NIGHT");
    assert_eq!(midnight["operations"], before["operations"]);
    assert_eq!(
        business(&second, run, "report_operation", report(4, "partial")).await,
        initial_report
    );
    assert_eq!(stock(&second).await["on_hand"], 6);
    let rolling = json!({"work_order":"WO-ROLL","template_work_order":"WO-2",
        "source_demand":"DAY-2-DEMAND","expected_cursor":6,"idempotency_key":"roll"});
    let created = business(&second, run, "create_work_order", rolling.clone()).await;
    assert_eq!(created["cursor"], 7, "{created}");
    assert_eq!(advance(&second, 360).await["clock"], 362);
    assert_eq!(
        handoff(&second).await["shift"].get("shift_id"),
        Some(&Value::Null)
    );
    assert_eq!(advance(&second, 120).await["clock"], 482);
    assert_eq!(handoff(&second).await["shift"]["shift_id"], "DAY");
    assert_eq!(advance(&second, 1440).await["clock"], 1922);
    second.cancel().await.unwrap();

    let third = connect().await.unwrap();
    let read = handoff(&third).await;
    assert_eq!(read["shift"]["local_time"], "2026-01-17T08:00:00-08:00");
    assert_eq!(read["shift"]["shift_id"], "DAY");
    assert_eq!(read["operations"], before["operations"]);
    let state = call(&third, "get_run", json!({"run_id":run})).await;
    assert_eq!(state["clock"], 1922);
    assert_eq!(state["cursor"], 7);
    let invoke = async |name, args| business(&third, run, name, args).await;
    let detail = invoke("get_work_order", json!({"work_order":"WO-ROLL"})).await;
    assert_eq!(detail["source_demand"], "DAY-2-DEMAND");
    assert_eq!(detail["status"], "planned");
    assert_eq!(invoke("create_work_order", rolling).await, created);
    let resource =
        async || invoke("get_resource_capability", json!({"work_center":"MACH-01"})).await;
    assert_eq!(resource().await["resource"]["occupied_by"], "WO-1");
    assert_eq!(
        invoke("resume_operation", work(6, "resume")).await["code"],
        "VERSION_CONFLICT"
    );
    assert_eq!(
        invoke("resume_operation", work(7, "resume")).await["cursor"],
        8
    );
    let excessive = invoke("report_operation", report(7, "finish")).await;
    assert_eq!(excessive["code"], "REPORT_EXCEEDS_REMAINING");
    assert_eq!(excessive["remaining"], 6);
    assert_eq!(stock(&third).await["on_hand"], 6);
    let final_report = invoke("report_operation", report(6, "finish")).await;
    assert_eq!(final_report["reported_quantity"], 10, "{final_report}");
    assert_eq!(final_report["remaining"], 0);
    assert_eq!(final_report["cursor"], 9);
    let ledger = stock(&third).await;
    assert_eq!(ledger["on_hand"], 0);
    let debits: Vec<_> = ledger["ledger"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == "consumption")
        .map(|entry| entry["delta"].as_i64().unwrap())
        .collect();
    assert_eq!(debits, [-4, -6]);
    assert_eq!(
        resource().await["resource"].get("occupied_by"),
        Some(&Value::Null)
    );
    assert_eq!(
        call(&third, "inspect_run", json!({"run_id":run})).await["replay_verified"],
        true
    );
}

#[tokio::test]
async fn p23_01_cnc_recovers_from_overlapping_operations_exceptions() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (public, _public_child) = connect_mode(&db, "0", true).await;
    let (control, _control_child) = connect_options(&db, "0", true, true).await;
    let opened = call(
        &public,
        "open_scenario",
        json!({"scenario_id":"cnc","version":15}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let read_run = async || call(&public, "get_run", json!({"run_id":run})).await;
    let invoke = async |name: &str, args| business(&public, run, name, args).await;
    let write = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] = read_run().await["cursor"].clone();
        args["idempotency_key"] = json!(key);
        invoke(name, args).await
    };
    let apply = async |name: &str, key: &str, args| {
        let result = write(name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    let operation = json!({"work_order":"WO-1","operation":"machining"});
    let report =
        |quantity| json!({"work_order":"WO-1","operation":"machining","quantity":quantity});
    apply(
        "release_work_order",
        "release",
        json!({"work_order":"WO-1"}),
    )
    .await;
    apply(
        "dispatch_operation",
        "dispatch",
        json!({
            "work_order":"WO-1","operation":"machining","work_center":"MACH-01"
        }),
    )
    .await;
    apply(
        "issue_material",
        "issue",
        json!({"work_order":"WO-1","batch":"LOT-1"}),
    )
    .await;
    apply("start_operation", "start", operation.clone()).await;
    let first = apply("post_operation_report", "first", report(4)).await;
    assert_eq!(first["remaining"], 6);
    apply(
        "create_work_order",
        "roll",
        json!({
            "work_order":"WO-ROLL","template_work_order":"WO-2","source_demand":"ROLLING-DEMAND"
        }),
    )
    .await;

    advance(&control, run, 3).await;
    let stopped = mes_status(&public, run).await;
    assert_eq!(stopped["blocking"], "EQUIPMENT_UNAVAILABLE");
    assert_eq!(stopped["on_hand"], 6);
    let stopped_run = read_run().await;
    assert_eq!(
        write("post_operation_report", "remaining", report(6)).await["code"],
        "EQUIPMENT_UNAVAILABLE"
    );
    assert_eq!(read_run().await, stopped_run);
    apply(
        "hold_work_order",
        "hold",
        json!({"work_order":"WO-1","reason":"交班复核"}),
    )
    .await;
    let frozen = read_run().await;
    let rolling = json!({"work_order":"WO-ROLL"});
    let readiness = async || invoke("get_release_readiness", rolling.clone()).await;
    assert_eq!(readiness().await["blocking"], "MATERIAL_SHORTAGE");
    assert_eq!(
        write("release_work_order", "release-rolling", rolling.clone()).await["code"],
        "MATERIAL_SHORTAGE"
    );
    let current = mes_status(&public, run).await;
    assert_eq!(current["blocking"], "WORK_ORDER_HELD");
    assert_eq!(current["equipment_down"], true);
    assert_eq!(current["reports"].as_array().unwrap().len(), 1);
    let resource =
        async || invoke("get_resource_capability", json!({"work_center":"MACH-01"})).await;
    assert_eq!(resource().await["resource"]["occupied_by"], "WO-1");
    assert_eq!(read_run().await, frozen);

    let mut repair = json!({"asset":"CNC-1","idempotency_key":"repair"});
    repair["expected_cursor"] = frozen["cursor"].clone();
    let receipt = invoke("request_maintenance", repair.clone()).await;
    assert_eq!(receipt["status"], "maintenance_requested", "{receipt}");
    let unhold = json!({"work_order":"WO-1"});
    let repairing = read_run().await;
    assert_eq!(
        write("resume_work_order", "resume", unhold.clone()).await["code"],
        "EQUIPMENT_UNAVAILABLE"
    );
    assert_eq!(read_run().await, repairing);
    advance(&control, run, 2).await;
    let repaired = mes_status(&public, run).await;
    assert_eq!(repaired["equipment_down"], false);
    assert_eq!(repaired["blocking"], "WORK_ORDER_HELD");
    assert_eq!(repaired["on_hand"], 6);
    let repaired_run = read_run().await;
    assert_eq!(invoke("request_maintenance", repair).await, receipt);
    assert_eq!(
        write("post_operation_report", "remaining", report(6)).await["code"],
        "WORK_ORDER_HELD"
    );
    assert_eq!(readiness().await["blocking"], "MATERIAL_SHORTAGE");

    assert_eq!(read_run().await, repaired_run);
    apply("resume_work_order", "resume", unhold).await;
    let final_report = apply("post_operation_report", "remaining", report(6)).await;
    assert_eq!(final_report["reported_quantity"], 10);
    assert_eq!(final_report["remaining"], 0);
    apply("complete_operation", "complete", operation).await;
    let finished = mes_status(&public, run).await;
    assert_eq!(finished["on_hand"], 0);
    let debits: Vec<_> = finished["ledger"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "consumption")
        .map(|row| row["delta"].as_i64().unwrap())
        .collect();
    assert_eq!(debits, [-4, -6]);
    assert_eq!(
        resource().await["resource"].get("occupied_by"),
        Some(&Value::Null)
    );
    assert_eq!(invoke("get_work_order", rolling).await["status"], "planned");
    assert_eq!(
        call(&control, "inspect_run", json!({"run_id":run})).await["replay_verified"],
        true
    );
}

#[tokio::test]
async fn p24_01_running_cnc_orders_keep_their_released_versions() {
    let dir = tempfile::tempdir().unwrap();
    let settings_db = dir.path().join("settings.sqlite3");
    let runs_db = dir.path().join("runs.sqlite3");
    let mut settings_command = Command::new(acceptance_binary());
    settings_command
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(settings_command).unwrap())
            .await
            .unwrap();
    let activate = async |id: &str, base: u64, start: &str, end: &str| {
        let centers = ["MACH-01", "ASM-01", "ASM-02"];
        let work_centers: Vec<_> = centers
            .iter()
            .map(|center| json!({"work_center":center,"active":true}))
            .collect();
        let shifts: Vec<_> = centers.iter().map(|center| json!({
            "shift_id":format!("{id}-{center}"),"work_center":center,"start_local":start,"end_local":end
        })).collect();
        let draft = call(&settings, "create_mes_settings_draft", json!({
            "draft_id":id,"base_version":base,"idempotency_key":id,"work_centers":work_centers,"shifts":shifts
        })).await;
        assert_eq!(draft["ok"], true, "{draft}");
        let preview = call(
            &settings,
            "preview_mes_settings_draft",
            json!({"draft_id":id}),
        )
        .await;
        let receipt = call(&settings, "activate_mes_settings_draft", json!({
            "draft_id":id,"idempotency_key":id,"candidate_fingerprint":preview["candidate_fingerprint"],
            "reason":"核对生产中的设置版本"
        })).await;
        assert_eq!(receipt["active_version"], base + 1, "{receipt}");
    };
    activate("DAY", 1, "08:00", "16:00").await;
    let connect = || {
        let mut command = Command::new(acceptance_binary());
        command
            .args(["stdio", "--scenario-tools", "--db"])
            .arg(&runs_db)
            .args(["--production-site", "SITE-A", "--production-settings-db"])
            .arg(&settings_db)
            .args(["--production-start", "2026-01-15T23:58:00Z"]);
        ().serve(rmcp::transport::TokioChildProcess::new(command).unwrap())
    };
    let first = connect().await.unwrap();
    let scenario = json!({"scenario_id":"cnc","version":13});
    let old = call(&first, "open_scenario", scenario.clone()).await;
    assert_eq!(old["settings_version"], 2, "{old}");
    let run = &old["run_id"];
    let command = |cursor, key| json!({"expected_cursor":cursor,"idempotency_key":key});
    let scoped = |cursor, key, order, operation| {
        let mut args = command(cursor, key);
        args["work_order"] = json!(order);
        args["operation"] = json!(operation);
        args
    };
    let release = |order, cursor, key| json!({"work_order":order,"expected_cursor":cursor,"idempotency_key":key});
    let dispatch = |order, operation, center, cursor, key| {
        let mut args = scoped(cursor, key, order, operation);
        args["work_center"] = json!(center);
        args
    };
    let first_release = release("WO-1", 0, "release-original");
    let frozen = business(&first, run, "release_work_order", first_release.clone()).await;
    assert_eq!(frozen["snapshot"]["route_version"], "route-1");
    let issue =
        json!({"work_order":"WO-1","batch":"LOT-1","expected_cursor":2,"idempotency_key":"issue"});
    for (name, args, cursor) in [
        (
            "dispatch_operation",
            dispatch("WO-1", "machining", "MACH-01", 1, "first-machining"),
            2,
        ),
        ("issue_material", issue, 3),
        (
            "start_operation",
            scoped(3, "start", "WO-1", "machining"),
            4,
        ),
    ] {
        let response = business(&first, run, name, args).await;
        assert_eq!(response["cursor"], cursor, "{name}: {response}");
    }
    assert_eq!(
        business(
            &first,
            run,
            "revise_route",
            json!({
                "route_version":"route-2","work_centers":["MACH-01","ASM-02","QA-01"],
                "expected_cursor":4,"idempotency_key":"engineering-change"
            })
        )
        .await["cursor"],
        5
    );
    let later = business(
        &first,
        run,
        "release_work_order",
        release("WO-2", 5, "release-updated"),
    )
    .await;
    assert_eq!(later["snapshot"]["route_version"], "route-2");
    assert_eq!(later["snapshot"]["work_centers"][1], "ASM-02");
    activate("EVENING", 2, "18:00", "23:00").await;
    let changed = call(&first, "open_scenario", scenario.clone()).await;
    assert_eq!(changed["settings_version"], 3);
    let changed_run = &changed["run_id"];
    assert_eq!(
        business(
            &first,
            changed_run,
            "release_work_order",
            release("WO-1", 0, "new-run")
        )
        .await["cursor"],
        1
    );
    let pending = dispatch("WO-1", "machining", "MACH-01", 1, "dispatch-new");
    let off_shift = business(&first, changed_run, "dispatch_operation", pending.clone()).await;
    assert_eq!(off_shift["code"], "WORK_CENTER_OFF_SHIFT");
    assert_eq!(off_shift["settings_version"], 3);
    assert_eq!(off_shift["local_time"], "2026-01-15T15:58:00-08:00");
    first.cancel().await.unwrap();

    let resumed = connect().await.unwrap();
    let original = async |name, args| business(&resumed, run, name, args).await;
    assert_eq!(
        original("get_work_order", json!({"work_order":"WO-1"})).await["snapshot"],
        frozen["snapshot"]
    );
    assert_eq!(
        original("get_work_order", json!({"work_order":"WO-2"})).await["snapshot"],
        later["snapshot"]
    );
    assert_eq!(original("release_work_order", first_release).await, frozen);
    let handoff = original("list_shift_handoff", json!({"work_center":"MACH-01"})).await;
    assert_eq!(handoff["settings_version"], 2);
    assert_eq!(handoff["shift"]["shift_id"], "DAY-MACH-01");
    assert_eq!(handoff["operations"][0]["status"], "running");
    let mut report = scoped(6, "finish", "WO-1", "machining");
    report["quantity"] = json!(10);
    assert_eq!(original("report_operation", report).await["remaining"], 0);
    let wrong = original(
        "dispatch_operation",
        dispatch("WO-1", "assembly", "ASM-02", 7, "assembly"),
    )
    .await;
    assert_eq!(wrong["code"], "WORK_CENTER_MISMATCH", "{wrong}");
    assert_eq!(wrong["required_work_center"], "ASM-01");
    assert_eq!(
        original(
            "dispatch_operation",
            dispatch("WO-1", "assembly", "ASM-01", 7, "assembly")
        )
        .await["cursor"],
        8
    );
    assert_eq!(
        original(
            "get_operation",
            json!({"work_order":"WO-1","operation":"assembly"})
        )
        .await["operation"]["work_center"],
        "ASM-01"
    );

    let rollback = call(
        &settings,
        "restore_mes_settings_version",
        json!({
            "expected_version":3,"version":2,"idempotency_key":"restore","reason":"恢复白班"
        }),
    )
    .await;
    assert_eq!(rollback["active_version"], 4, "{rollback}");
    let mut after_restore = pending.clone();
    after_restore["idempotency_key"] = json!("dispatch-after-restore");
    let changed_state = call(&resumed, "get_run", json!({"run_id":changed_run})).await;
    assert_eq!(changed_state["settings_version"], 3);
    assert_eq!(
        business(&resumed, changed_run, "dispatch_operation", after_restore).await,
        off_shift
    );
    assert_eq!(
        call(&resumed, "get_run", json!({"run_id":changed_run})).await,
        changed_state
    );
    assert_eq!(
        call(&resumed, "get_run", json!({"run_id":run})).await["settings_version"],
        2
    );
    let restored = call(&resumed, "open_scenario", scenario).await;
    assert_eq!(restored["settings_version"], 4);
    let restored_run = &restored["run_id"];
    assert_eq!(
        business(
            &resumed,
            restored_run,
            "release_work_order",
            release("WO-1", 0, "restored-run")
        )
        .await["cursor"],
        1
    );
    assert_eq!(
        business(&resumed, restored_run, "dispatch_operation", pending).await["cursor"],
        2
    );
}

#[tokio::test]
async fn p25_01_cnc_reconciles_concurrent_dispatch_and_reporting() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (first, _first_child) = connect_mode(&db, "0", true).await;
    let (second, _second_child) = connect_mode(&db, "0", true).await;
    let opened = call(
        &first,
        "open_scenario",
        json!({"scenario_id":"cnc","version":13}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let args = async |name| call(&first, "describe_tool", json!({"run_id":run,"name":name})).await;
    for (name, query) in [
        ("dispatch_operation", "dispatch"),
        ("report_operation", "report"),
    ] {
        let found = call(&first, "search_tools", json!({"run_id":run,"query":query})).await;
        assert!(
            found["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == name),
            "{found}"
        );
        let contract = args(name).await;
        assert_eq!(
            contract["tool"]["input"]["properties"]["expected_cursor"]["type"],
            "integer"
        );
    }

    let invoke = async |name, args| business(&first, run, name, args).await;
    let released = invoke(
        "release_work_orders",
        json!({
            "work_orders":["WO-1","WO-2"],"expected_cursor":0,"idempotency_key":"release"
        }),
    )
    .await;
    assert_eq!(released["cursor"], 2, "{released}");
    let dispatch = |order, cursor, key| {
        json!({
            "work_order":order,"operation":"machining","work_center":"MACH-01",
            "expected_cursor":cursor,"idempotency_key":key
        })
    };
    let (a, b) = tokio::join!(
        invoke("dispatch_operation", dispatch("WO-1", 2, "dispatch-1")),
        business(
            &second,
            run,
            "dispatch_operation",
            dispatch("WO-2", 2, "dispatch-2")
        )
    );
    let (owner, waiting, accepted, rejected) = if a["ok"] == true {
        ("WO-1", "WO-2", a, b)
    } else {
        ("WO-2", "WO-1", b, a)
    };
    assert_eq!(accepted["ok"], true, "{accepted}");
    assert_eq!(accepted["cursor"], 3);
    assert_eq!(
        rejected,
        json!({"ok":false,"code":"VERSION_CONFLICT","cursor":3})
    );
    let blocked = invoke("dispatch_operation", dispatch(waiting, 3, "retry-dispatch")).await;
    assert_eq!(blocked["code"], "RESOURCE_BUSY", "{blocked}");
    assert_eq!(blocked["occupied_by"], owner);

    let issued = invoke(
        "issue_material",
        json!({
            "work_order":owner,"batch":"LOT-1","expected_cursor":3,"idempotency_key":"issue"
        }),
    )
    .await;
    assert_eq!(issued["cursor"], 4, "{issued}");
    let started = invoke(
        "start_operation",
        json!({
            "work_order":owner,"operation":"machining","expected_cursor":4,"idempotency_key":"start"
        }),
    )
    .await;
    assert_eq!(started["cursor"], 5, "{started}");

    let report = |quantity, cursor, key| {
        json!({
            "work_order":owner,"operation":"machining","quantity":quantity,
            "expected_cursor":cursor,"idempotency_key":key
        })
    };
    let partial = report(4, 5, "partial");
    let (receipt, duplicate) = tokio::join!(
        invoke("report_operation", partial.clone()),
        business(&second, run, "report_operation", partial.clone())
    );
    assert_eq!(receipt["cursor"], 6, "{receipt}");
    assert_eq!(receipt["remaining"], 6);
    assert_eq!(duplicate, receipt);

    first.cancel().await.unwrap();
    second.cancel().await.unwrap();
    let (incoming, _incoming_child) = connect_mode(&db, "0", true).await;
    let invoke = async |name, args| business(&incoming, run, name, args).await;
    let state = call(&incoming, "get_run", json!({"run_id":run})).await;
    assert_eq!(state["cursor"], 6, "{state}");

    let premature = invoke("report_operation", report(6, 5, "finish")).await;
    assert_eq!(
        premature,
        json!({"ok":false,"code":"VERSION_CONFLICT","cursor":6})
    );
    let pending = invoke("list_dispatch_queue", json!({})).await;
    assert_eq!(
        pending["operations"].as_array().unwrap().len(),
        1,
        "{pending}"
    );
    assert_eq!(pending["operations"][0]["work_order"], waiting);

    let finish = invoke("report_operation", report(6, 6, "finish")).await;
    assert_eq!(finish["cursor"], 7, "{finish}");
    assert_eq!(finish["remaining"], 0);
    assert_eq!(invoke("report_operation", partial).await, receipt);
    assert_eq!(
        invoke("report_operation", report(5, 5, "partial")).await["code"],
        "IDEMPOTENCY_CONFLICT"
    );
    assert_eq!(
        call(&incoming, "get_run", json!({"run_id":run})).await["cursor"],
        7
    );
    let ledger = invoke("mes_status", json!({"work_order":owner})).await;
    assert_eq!(ledger["on_hand"], 0, "{ledger}");
    let debits: Vec<_> = ledger["ledger"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == "consumption")
        .map(|entry| entry["delta"].as_i64().unwrap())
        .collect();
    assert_eq!(debits, [-4, -6]);
    let resource = invoke("get_resource_capability", json!({"work_center":"MACH-01"})).await;
    assert_eq!(resource["resource"].get("occupied_by"), Some(&Value::Null));
    let following = invoke("dispatch_operation", dispatch(waiting, 7, "retry-dispatch")).await;
    assert_eq!(following["code"], "MATERIAL_SHORTAGE", "{following}");
    assert_eq!(
        call(&incoming, "get_run", json!({"run_id":run})).await["cursor"],
        7
    );
}

#[tokio::test]
async fn p25_03_world_write_requires_trusted_channel_and_approval_reference() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("world.sqlite3");
    for world_mode in ["--world-read-only", "--world-execute"] {
        let result = Command::new(acceptance_binary())
            .args(["stdio", "--db"])
            .arg(&db)
            .args([world_mode, "--control-tools"])
            .output()
            .await
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
    }
    let (trusted, mut trusted_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let run = open(&trusted, "cnc").await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let tools = reader.list_all_tools().await.unwrap();
    assert!(!tools.iter().any(|tool| matches!(
        tool.name.as_ref(),
        "open_scenario" | "close_run" | "advance_run"
    )));
    let scenarios = call(&reader, "list_scenarios", json!({})).await;
    let cnc = scenarios["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scenario| scenario["scenario_id"] == "cnc" && scenario["version"] == 1)
        .unwrap();
    let capabilities = cnc["capabilities"].as_array().unwrap();
    assert!(capabilities.contains(&json!("get_material")));
    assert!(!capabilities.contains(&json!("hold_material")));
    let visible = call(
        &reader,
        "search_tools",
        json!({"run_id":run,"effect":"write"}),
    )
    .await;
    assert_eq!(visible["tools"], json!([]));
    assert_eq!(
        call(
            &reader,
            "describe_tool",
            json!({"run_id":run,"name":"hold_material"})
        )
        .await["code"],
        "ACCESS_DENIED"
    );
    assert_eq!(
        call(&reader, "close_run", json!({"run_id":run})).await["code"],
        "ACCESS_DENIED"
    );

    let original = business(&reader, &run, "get_material", json!({"batch":"LOT-1"})).await;
    assert_eq!(original["held"], false);
    let mut request = json!({"run_id":run,"name":"hold_material","arguments":{
        "batch":"LOT-1","reason":"inspection","idempotency_key":"hold"
    }});
    assert_eq!(
        call(&reader, "call_tool", request.clone()).await["code"],
        "ACCESS_DENIED"
    );
    assert_eq!(
        call(&trusted, "call_tool", request.clone()).await["code"],
        "APPROVAL_REQUIRED"
    );
    request["authorization_ref"] = json!(" ");
    assert_eq!(
        call(&trusted, "call_tool", request.clone()).await["field"],
        "authorization_ref"
    );
    request["authorization_ref"] = json!("approval-42");
    assert_eq!(
        call(&reader, "call_tool", request.clone()).await["code"],
        "ACCESS_DENIED"
    );
    assert_eq!(
        business(&reader, &run, "get_material", json!({"batch":"LOT-1"})).await,
        original
    );

    let receipt = call(&trusted, "call_tool", request.clone()).await;
    assert_eq!(receipt["ok"], true, "{receipt}");
    assert_eq!(receipt["held"], true);
    assert_eq!(receipt["authorization_ref"], "approval-42");
    assert_eq!(
        receipt["cursor"].as_u64().unwrap(),
        original["cursor"].as_u64().unwrap() + 1
    );
    let current = business(&reader, &run, "get_material", json!({"batch":"LOT-1"})).await;
    assert_eq!(current["held"], true);
    assert!(current.get("authorization_ref").is_none());

    trusted_child.kill().await.unwrap();
    let (restarted, _restarted_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    assert_eq!(
        call(&restarted, "call_tool", request.clone()).await,
        receipt
    );
    request["authorization_ref"] = json!("approval-43");
    assert_eq!(
        call(&restarted, "call_tool", request).await["code"],
        "IDEMPOTENCY_CONFLICT"
    );
    assert_eq!(
        business(&reader, &run, "get_material", json!({"batch":"LOT-1"})).await,
        current
    );

    let (fixture, _fixture_child) = connect_mode(&db, "0", true).await;
    let fixture_run = open(&fixture, "cnc").await;
    let parameters = json!({"batch":"LOT-1","reason":"fixture","idempotency_key":"fixture"});
    assert_eq!(
        business(&fixture, &fixture_run, "hold_material", parameters.clone()).await["ok"],
        true
    );
    let relabel = json!({"run_id":fixture_run,"name":"hold_material","arguments":parameters,
        "authorization_ref":"approval-44"});
    assert_eq!(
        call(&restarted, "call_tool", relabel).await["code"],
        "IDEMPOTENCY_CONFLICT"
    );
}

#[tokio::test]
async fn p25_04_smt_concurrent_lot_hold_preserves_genealogy() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("smt-concurrency.sqlite3");
    let (production, _production_child) = connect_mode(&db, "0", true).await;
    let (quality, _quality_child) = connect_mode(&db, "0", true).await;
    let opened = call(
        &production,
        "open_scenario",
        json!({"scenario_id":"smt","version":4}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    prepare_smt_shared_material(&production, run, false).await;

    let invoke = async |name, args| business(&production, run, name, args).await;
    let cursor = async || {
        call(&production, "get_run", json!({"run_id":run})).await["cursor"]
            .as_u64()
            .unwrap()
    };
    for (name, mut args) in [
        (
            "reserve_material",
            json!({"reservation_id":"RS-1","work_order":"WO-A","lot_id":"REEL-C","quantity":"2"}),
        ),
        ("pick_material", json!({"reservation_id":"RS-1"})),
        (
            "issue_material_to_operation",
            json!({"reservation_id":"RS-1","operation":"placement"}),
        ),
        ("smt_load", json!({"slot":"F1","reel":"REEL-C"})),
    ] {
        args["idempotency_key"] = json!(name);
        if name != "smt_load" {
            args["expected_cursor"] = json!(cursor().await);
        }
        let result = invoke(name, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
    }

    let at_race = cursor().await;
    let mut placement = json!({"panel":"P-A","slot":"F1","reservation_id":"RS-1",
        "expected_cursor":at_race,"idempotency_key":"place"});
    let mut hold = json!({"hold_id":"H-1","lot_id":"REEL-C","reason":"supplier review",
        "expected_cursor":at_race,"idempotency_key":"hold"});
    let (mut placed, mut frozen) = tokio::join!(
        invoke("smt_place", placement.clone()),
        business(&quality, run, "hold_stock_lot", hold.clone()),
    );
    assert_eq!(cursor().await, at_race + 1);
    let placed_first = placed["ok"] == true;
    if placed_first {
        assert_eq!(frozen["code"], "VERSION_CONFLICT", "{frozen}");
        hold["expected_cursor"] = json!(at_race + 1);
        frozen = business(&quality, run, "hold_stock_lot", hold.clone()).await;
    } else {
        assert_eq!(placed["code"], "VERSION_CONFLICT", "{placed}");
    }
    assert_eq!(frozen["held"], true, "{frozen}");

    let aoi = json!({"panel":"P-A","result":"pass","idempotency_key":"aoi"});
    let lot = json!({"lot_id":"REEL-C"});
    let stock = json!({"item_id":"COMPONENT","location":"RAW-01"});
    let frozen_cursor = cursor().await;
    let before = invoke("trace_lot_forward", lot.clone()).await;
    let balance = invoke("get_stock_balance", stock.clone()).await;
    if placed_first {
        assert_eq!(
            invoke("smt_aoi", aoi.clone()).await["code"],
            "MATERIAL_HELD"
        );
        assert_eq!(invoke("smt_place", placement.clone()).await, placed);
    } else {
        placement["expected_cursor"] = json!(frozen_cursor);
        assert_eq!(
            invoke("smt_place", placement.clone()).await["code"],
            "MATERIAL_HELD"
        );
        assert_eq!(before["edges"], json!([]));
    }
    assert_eq!(invoke("trace_lot_forward", lot.clone()).await, before);
    assert_eq!(invoke("get_stock_balance", stock.clone()).await, balance);
    assert_eq!(cursor().await, frozen_cursor);

    production.cancel().await.unwrap();
    quality.cancel().await.unwrap();
    let (incoming, _incoming_child) = connect_mode(&db, "0", true).await;
    let invoke = async |name, args| business(&incoming, run, name, args).await;
    assert_eq!(invoke("hold_stock_lot", hold).await, frozen);
    assert_eq!(invoke("trace_lot_forward", lot.clone()).await, before);
    let cleared = invoke(
        "release_stock_lot_hold",
        json!({
            "hold_id":"H-1","reason":"review cleared","expected_cursor":frozen_cursor,
            "idempotency_key":"release-hold"
        }),
    )
    .await;
    assert_eq!(cleared["held"], false, "{cleared}");
    if !placed_first {
        placement["expected_cursor"] = cleared["cursor"].clone();
        placed = invoke("smt_place", placement.clone()).await;
        assert_eq!(placed["ok"], true, "{placed}");
    }
    assert_eq!(invoke("smt_place", placement).await, placed);
    assert_eq!(invoke("smt_aoi", aoi).await["ok"], true);
    let split = invoke(
        "smt_split",
        json!({"panel":"P-A","idempotency_key":"split"}),
    )
    .await;
    assert_eq!(split["serial_numbers"], json!(["A-01", "A-02"]), "{split}");
    assert_eq!(
        invoke("get_stock_balance", stock).await["balance"]["on_hand"],
        "1"
    );

    let forward = invoke("trace_lot_forward", lot).await;
    let edges = forward["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 3, "{forward}");
    assert_eq!(
        edges
            .iter()
            .filter(|edge| edge["reservation_id"] == "RS-1")
            .count(),
        1
    );
    for serial in ["A-01", "A-02"] {
        let backward = invoke("trace_serial_backward", json!({"serial_number":serial})).await;
        assert_eq!(backward["edges"][0]["source"]["id"], "REEL-C", "{backward}");
        assert_eq!(backward["edges"][0]["quantity"], "2", "{backward}");
    }
}

#[tokio::test]
async fn p25_05_partial_receipt_disposition_conserves_stock() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("receipts.sqlite3");
    let (client, _child) = connect_mode(&db, "0", true).await;
    let (peer, _peer_child) = connect_mode(&db, "0", true).await;
    let opened = call(
        &client,
        "open_scenario",
        json!({"scenario_id":"cnc","version":50}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = &opened["run_id"];
    let invoke = async |name: &str, args| business(&client, run, name, args).await;
    let cursor = async || call(&client, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] = cursor().await;
        args["idempotency_key"] = json!(key);
        invoke(name, args).await
    };
    let apply = async |name: &str, key: &str, args| {
        let result = write(name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };

    let found = call(
        &client,
        "search_tools",
        json!({"run_id":run,"query":"record_receipt_disposition","effect":"write"}),
    )
    .await;
    assert_eq!(found["tools"][0]["name"], "record_receipt_disposition");
    let contract = call(
        &client,
        "describe_tool",
        json!({"run_id":run,"name":"record_receipt_disposition"}),
    )
    .await;
    assert_eq!(
        contract["tool"]["input"]["properties"]["decision"]["enum"],
        json!(["accept", "reject"])
    );

    for (id, unit) in [("FRAME", "each"), ("WIRE", "m")] {
        apply("create_item", id, json!({"item_id":id,"base_unit":unit})).await;
        apply(
            "create_item_revision",
            &format!("{id}-create"),
            json!({"item_id":id,"revision":1,"name":id}),
        )
        .await;
        apply(
            "activate_revision",
            &format!("{id}-activate"),
            json!({"revision_type":"item","item_id":id,"revision":1}),
        )
        .await;
    }
    for (index, (name, args)) in [
        ("create_bom_revision",json!({"item_id":"FRAME","revision":1})),
        ("set_bom_components",json!({"item_id":"FRAME","revision":1,"components":{"WIRE":{"revision":1,"quantity":1,"unit":"m"}}})),
        ("activate_revision", json!({"revision_type":"bom","item_id":"FRAME","revision":1})),
        ("create_route_revision",json!({"item_id":"FRAME","revision":1})),
        ("set_route_operations",json!({"item_id":"FRAME","revision":1,"operations":{"machining":{"work_center":"MACH-01","predecessors":[]}}})),
        ("activate_revision",json!({"revision_type":"route","item_id":"FRAME","revision":1})),
        ("create_inspection_plan_revision",json!({"plan_id":"QA","revision":1,"characteristics":{"width":{"unit":"mm","lower_limit":1,"upper_limit":2}}})),
        ("activate_inspection_plan_revision",json!({"plan_id":"QA","revision":1})),
        ("create_receipt",json!({"receipt_id":"RC-1","item_id":"WIRE","revision":1,"quantity":"10","requires_inspection":true})),
        ("assign_receipt_tracking",json!({"receipt_id":"RC-1","lot_id":"WIRE-1","supplier_lot":"SUP-1","location":"RAW-01"})),
        ("post_receipt", json!({"receipt_id":"RC-1"})),
    ].into_iter().enumerate() {
        apply(name, &format!("setup-{index}"),args).await;
    }
    let mut release = json!({"work_order":"WO-1","definition_selection":{"item_id":"FRAME","inspection_plan_id":"QA"}});
    let readiness = invoke("get_release_readiness", release.clone()).await;
    assert_eq!(readiness["ready"], true, "{readiness}");
    release["snapshot_fingerprint"] = readiness["definition_snapshot"]["fingerprint"].clone();
    apply("release_work_order", "release-order", release).await;

    for (id, value) in [("PASS-A", 2), ("FAIL-B", 3), ("PASS-C", 1)] {
        apply("create_inspection", id, json!({"work_order":"WO-1","receipt_id":"RC-1","inspection_id":id,"specification_version":"QA@1"})).await;
        apply("record_measurement", &format!("{id}-measure"), json!({"inspection_id":id,"characteristic":"width","unit":"mm","value":value,"lower_limit":1,"upper_limit":2})).await;
        apply(
            "complete_inspection",
            &format!("{id}-complete"),
            json!({"inspection_id":id}),
        )
        .await;
    }
    let disposition = |id, decision, amount| json!({"receipt_id":"RC-1","inspection_id":id,"decision":decision,"quantity":amount});
    let stock = async || {
        invoke(
            "get_stock_balance",
            json!({"item_id":"WIRE","location":"RAW-01"}),
        )
        .await["balance"]
            .clone()
    };
    let before = cursor().await;
    assert_eq!(
        write(
            "record_receipt_disposition",
            "wrong-quality",
            disposition("FAIL-B", "accept", "2")
        )
        .await["code"],
        "RECEIPT_INSPECTION_RESULT_MISMATCH"
    );
    assert_eq!(cursor().await, before);

    let mut accept = disposition("PASS-A", "accept", "4");
    let mut reject = disposition("FAIL-B", "reject", "2");
    for (request, key) in [(&mut accept, "accept"), (&mut reject, "reject")] {
        request["expected_cursor"] = before.clone();
        request["idempotency_key"] = json!(key);
    }
    let (accepted, rejected) = tokio::join!(
        invoke("record_receipt_disposition", accept.clone()),
        business(&peer, run, "record_receipt_disposition", reject.clone()),
    );
    assert_eq!(
        cursor().await.as_i64().unwrap(),
        before.as_i64().unwrap() + 1
    );
    let accepted = if accepted["ok"] == true {
        assert_eq!(rejected["code"], "VERSION_CONFLICT", "{rejected}");
        reject["expected_cursor"] = cursor().await;
        let result = invoke("record_receipt_disposition", reject).await;
        assert_eq!(result["ok"], true, "{result}");
        accepted
    } else {
        assert_eq!(accepted["code"], "VERSION_CONFLICT", "{accepted}");
        assert_eq!(rejected["ok"], true, "{rejected}");
        accept["expected_cursor"] = cursor().await;
        let result = invoke("record_receipt_disposition", accept.clone()).await;
        assert_eq!(result["ok"], true, "{result}");
        result
    };

    let lot = invoke("get_lot", json!({"lot_id":"WIRE-1"})).await;
    assert_eq!(
        lot["lot"]["inspection_quantities"],
        json!({"accepted":"4","pending":"4","rejected":"2"})
    );
    assert_eq!(lot["lot"]["availability"], "partially_available");
    let balance = stock().await;
    assert_eq!(balance["on_hand"], "8");
    assert_eq!(balance["available"], "4");
    assert_eq!(balance["pending_inspection"], "4");
    let stable = cursor().await;
    assert_eq!(
        business(&peer, run, "record_receipt_disposition", accept.clone()).await,
        accepted
    );
    let mut changed = accept;
    changed["quantity"] = json!("3");
    assert_eq!(
        invoke("record_receipt_disposition", changed).await["code"],
        "IDEMPOTENCY_CONFLICT"
    );
    assert_eq!(
        write(
            "record_receipt_disposition",
            "reuse",
            disposition("PASS-A", "accept", "1")
        )
        .await["code"],
        "RECEIPT_INSPECTION_ALREADY_USED"
    );
    assert_eq!(
        write(
            "record_receipt_disposition",
            "over",
            disposition("PASS-C", "accept", "5")
        )
        .await["code"],
        "RECEIPT_PENDING_QUANTITY_EXCEEDED"
    );
    let reserve = |amount| json!({"work_order":"WO-1","lot_id":"WIRE-1","reservation_id":"RES-1","quantity":amount});
    assert_eq!(
        write("reserve_material", "reserve", reserve("5")).await["code"],
        "LOT_AVAILABLE_QUANTITY_EXCEEDED"
    );
    assert_eq!(cursor().await, stable);
    apply("reserve_material", "reserve", reserve("4")).await;

    let released = apply(
        "release_receipt_inspection",
        "rest",
        json!({"receipt_id":"RC-1","inspection_id":"PASS-C"}),
    )
    .await;
    assert_eq!(
        released["receipt"]["inspection_quantities"],
        json!({"accepted":"8","pending":"0","rejected":"2"})
    );
    assert_eq!(stock().await["available"], "4");
    apply(
        "create_stock_transfer",
        "whole-lot",
        json!({"transfer_id":"TR-WHOLE","lot_id":"WIRE-1","source_location":"RAW-01",
            "destination_location":"RAW-02","reason":"replenish"}),
    )
    .await;
    assert_eq!(
        write(
            "post_stock_transfer",
            "whole-post",
            json!({"transfer_id":"TR-WHOLE"})
        )
        .await["code"],
        "LOT_SPLIT_NOT_ALLOWED"
    );
    let transfer = |id, child, quantity| {
        json!({"transfer_id":id,"child_lot_id":child,"quantity":quantity,
        "lot_id":"WIRE-1","source_location":"RAW-01","destination_location":"RAW-02","reason":"replenish"})
    };
    apply(
        "create_stock_transfer",
        "large",
        transfer("TR-LARGE", "WIRE-LARGE", "5"),
    )
    .await;
    assert_eq!(
        write(
            "post_stock_transfer",
            "large-post",
            json!({"transfer_id":"TR-LARGE"})
        )
        .await["code"],
        "LOT_AVAILABLE_QUANTITY_EXCEEDED"
    );
    apply(
        "create_stock_transfer",
        "accepted",
        transfer("TR-ACCEPTED", "WIRE-CHILD", "4"),
    )
    .await;
    apply(
        "post_stock_transfer",
        "accepted-post",
        json!({"transfer_id":"TR-ACCEPTED"}),
    )
    .await;
    let child = invoke("get_lot", json!({"lot_id":"WIRE-CHILD"})).await;
    assert_eq!(child["lot"]["availability"], "available");
    assert_eq!(child["lot"]["quantity"], "4");
    assert_eq!(stock().await["on_hand"], "4");
    apply("reverse_inventory_movement","reverse-transfer",json!({"movement_type":"transfer","movement_id":"TR-ACCEPTED","reversal_id":"REV-TR","reason":"misrouted"})).await;
    assert_eq!(stock().await["on_hand"], "8");
    assert_eq!(stock().await["available"], "4");
    assert_eq!(
        invoke("get_lot", json!({"lot_id":"WIRE-1"})).await["lot"]["inspection_quantities"],
        released["receipt"]["inspection_quantities"]
    );
}

#[tokio::test]
async fn p25_06_trusted_minute_advance_retries_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (trusted, mut child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let opened = call(
        &trusted,
        "open_scenario",
        json!({"scenario_id":"cnc","version":15}),
    )
    .await;
    let run = &opened["run_id"];
    let target = |minute| json!({"run_id":run,"target_minute":minute});
    let names = |tools: Vec<rmcp::model::Tool>| {
        tools
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect::<Vec<_>>()
    };
    let tools = names(trusted.list_all_tools().await.unwrap());
    assert!(tools.iter().any(|name| name == "advance_to"));
    for hidden in ["advance_run", "intervene_run", "inspect_run"] {
        assert!(!tools.iter().any(|name| name == hidden));
    }
    assert!(
        !names(reader.list_all_tools().await.unwrap())
            .iter()
            .any(|name| name == "advance_to")
    );
    assert_eq!(
        call(&reader, "advance_to", target(1)).await["code"],
        "UNKNOWN_TOOL"
    );
    assert_eq!(
        call(&trusted, "advance_to", target(2)).await["code"],
        "TARGET_MINUTE_CONFLICT"
    );
    for (name, key, args) in [
        (
            "release_work_order",
            "release",
            json!({"expected_cursor":0}),
        ),
        (
            "dispatch_operation",
            "dispatch",
            json!({"operation":"machining","work_center":"MACH-01","expected_cursor":1}),
        ),
        ("issue_material", "issue", json!({"batch":"LOT-1"})),
        (
            "start_operation",
            "start",
            json!({"operation":"machining","expected_cursor":3}),
        ),
    ] {
        let mut args = args;
        args["work_order"] = json!("WO-1");
        args["idempotency_key"] = json!(key);
        let response = call(
            &trusted,
            "call_tool",
            json!({"run_id":run,"name":name,
            "authorization_ref":format!("test-{key}"),"arguments":args}),
        )
        .await;
        assert_eq!(response["ok"], true, "{response}");
    }

    let (peer, _peer_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (original, duplicate) = tokio::join!(
        call(&trusted, "advance_to", target(1)),
        call(&peer, "advance_to", target(1))
    );
    assert_eq!(original["ok"], true, "{original}");
    assert_eq!(original["committed_minute"], 1);
    assert_eq!(original, duplicate);
    for minute in [2, 3] {
        let receipt = call(&trusted, "advance_to", target(minute)).await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let page = call(&reader, "read_events", json!({"run_id":run,"after":0})).await;
    assert!(
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["kind"] == "cnc_equipment_stopped")
    );
    assert_eq!(
        mes_status(&reader, run).await["blocking"],
        "EQUIPMENT_UNAVAILABLE"
    );
    assert!(
        call(
            &reader,
            "read_events",
            json!({"run_id":run,"after":page["event_cursor"]})
        )
        .await["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    child.kill().await.unwrap();
    let (restarted, _restarted_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    assert_eq!(call(&restarted, "advance_to", target(1)).await, original);
    let idle = call(&restarted, "advance_to", target(4)).await;
    assert_eq!(idle["committed_minute"], 4, "{idle}");
    assert_eq!(idle["event_cursor"], page["event_cursor"]);
    assert_eq!(
        call(&reader, "get_run", json!({"run_id":run})).await["cursor"],
        idle["business_cursor"]
    );

    let fixture = json!({"scenario_id":"minute-overload","version":1,"title":"Minute overload",
        "model":"smt","work_orders":["WO"],"materials":{},"capabilities":["get_work_order"],
        "event_rules":(0..17).map(|n|json!({"event":format!("arrival-{n}"),
            "delay":{"distribution":"uniform","min_minutes":0.1,"max_minutes":0.2}})).collect::<Vec<_>>()});
    assert!(register_definition(&db, fixture).status.success());
    let overloaded = open(&restarted, "minute-overload").await;
    let rejected = call(
        &restarted,
        "advance_to",
        json!({"run_id":overloaded,"target_minute":1}),
    )
    .await;
    assert_eq!(rejected["code"], "ADVANCE_LIMIT_REACHED", "{rejected}");
    assert_eq!(rejected["stop"], "same_tick_limit");
    let after = call(&reader, "get_run", json!({"run_id":overloaded})).await;
    assert_eq!(after["clock"], 0);
    assert_eq!(after["event_cursor"], 0);
}

#[tokio::test]
async fn p25_07_cnc_replay_matches_events_and_business_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("replay.sqlite3");
    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let play = async |run: &Value| {
        let status = async || call(&reader, "get_run", json!({"run_id":run})).await;
        let write = async |name: &str, key: &str, mut args: Value| {
            args["idempotency_key"] = json!(key);
            let mut result = call(&host, "call_tool", json!({
                "run_id":run,"name":name,"authorization_ref":format!("decision-{key}"),"arguments":args
            })).await;
            assert_eq!(result["ok"], true, "{name}: {result}");
            assert_eq!(result["authorization_ref"], format!("decision-{key}"));
            if let Some(id) = result.as_object_mut().unwrap().remove("run_id") {
                assert_eq!(&id, run);
            }
            result
        };
        let advance = async |minute| {
            let result = call(
                &host,
                "advance_to",
                json!({"run_id":run,"target_minute":minute}),
            )
            .await;
            assert_eq!(result["committed_minute"], minute, "{result}");
        };
        for (name, args) in [
            (
                "release_work_order",
                json!({"work_order":"WO-1","expected_cursor":0}),
            ),
            (
                "dispatch_operation",
                json!({"work_order":"WO-1","operation":"machining","work_center":"MACH-01","expected_cursor":1}),
            ),
            (
                "issue_material",
                json!({"work_order":"WO-1","batch":"LOT-1"}),
            ),
            (
                "start_operation",
                json!({"work_order":"WO-1","operation":"machining","expected_cursor":3}),
            ),
        ] {
            write(name, name, args).await;
        }
        for minute in 1..=3 {
            advance(minute).await;
        }
        assert_eq!(
            mes_status(&reader, run).await["blocking"],
            "EQUIPMENT_UNAVAILABLE"
        );
        let paused = write(
            "pause_operation",
            "pause",
            json!({"work_order":"WO-1","operation":"machining",
            "reason":"equipment stopped","expected_cursor":status().await["cursor"]}),
        )
        .await;
        let repair_request = json!({"asset":"CNC-1","expected_cursor":status().await["cursor"]});
        let repair = write("request_maintenance", "repair", repair_request.clone()).await;
        assert_eq!(
            write("request_maintenance", "repair", repair_request).await,
            repair
        );

        let mut minute = 3;
        loop {
            minute += 1;
            assert!(minute <= 20, "CNC repair did not complete");
            advance(minute).await;
            if mes_status(&reader, run).await["equipment_down"] == false {
                break;
            }
        }
        let resumed = write(
            "resume_operation",
            "resume",
            json!({"work_order":"WO-1","operation":"machining",
            "expected_cursor":status().await["cursor"]}),
        )
        .await;
        let report = write(
            "post_operation_report",
            "report",
            json!({"work_order":"WO-1","operation":"machining",
            "quantity":1,"expected_cursor":status().await["cursor"]}),
        )
        .await;
        assert_eq!(report["remaining"], 9, "{report}");

        let events = call(&reader, "read_events", json!({"run_id":run})).await;
        for (kind, expected_minute) in [
            ("cnc_equipment_stopped", 3),
            ("cnc_repair_completed", minute),
        ] {
            assert!(
                events["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|event| event["kind"] == kind && event["minute"] == expected_minute),
                "{events}"
            );
        }
        let mut ledger = mes_status(&reader, run).await;
        if let Some(id) = ledger.as_object_mut().unwrap().remove("run_id") {
            assert_eq!(&id, run);
        }
        assert_eq!(ledger["ok"], true, "{ledger}");
        assert!(
            ledger["ledger"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["kind"] == "consumption")
        );
        json!({"repair_minute":minute,"events":events,"ledger":ledger,
            "business_cursor":status().await["cursor"],"receipts":[paused,repair,resumed,report]})
    };

    let scenario = json!({"scenario_id":"cnc","version":15});
    let first = call(&host, "open_scenario", scenario.clone()).await;
    let second = call(&host, "open_scenario", scenario).await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(second["ok"], true, "{second}");
    assert_ne!(first["run_id"], second["run_id"]);
    assert_eq!(play(&first["run_id"]).await, play(&second["run_id"]).await);
}

#[tokio::test]
async fn p25_08_factory_fingerprint_uses_frozen_effective_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let settings_db = dir.path().join("settings.sqlite3");
    let mut editor = Command::new(acceptance_binary());
    editor
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(editor).unwrap())
            .await
            .unwrap();
    let connect = async |mode: &str, start: &str| {
        let mut cmd = Command::new(acceptance_binary());
        cmd.args(["stdio", mode, "--db"])
            .arg(&db)
            .args(["--production-site", "SITE-A", "--production-settings-db"])
            .arg(&settings_db)
            .args(["--production-start", start]);
        ().serve(rmcp::transport::TokioChildProcess::new(cmd).unwrap())
            .await
            .unwrap()
    };
    for (scenario, parameters) in [
        ("fp-default", json!({})),
        (
            "fp-explicit",
            json!({"alarm_mean_minutes":24,"repair_mean_minutes":5.0,"wear_per_minute":0.03,
            "stop_on_alarm":false,"alarm_enabled":true}),
        ),
        ("fp-changed", json!({"repair_mean_minutes":6})),
    ] {
        let definition = json!({"scenario_id":scenario,"version":1,"title":scenario,"model":"cnc_wear",
            "model_parameters":parameters,"work_orders":["WO"],"materials":{},"capabilities":["get_work_order"]});
        assert!(register_definition(&db, definition).status.success());
    }
    for (scenario, events) in [
        ("fp-ordered", ["arrival", "inspection"]),
        ("fp-reordered", ["inspection", "arrival"]),
    ] {
        let rules = events.map(|event| {
            json!({"event":event,
            "delay":{"distribution":"uniform","min_minutes":1,"max_minutes":2}})
        });
        let definition = json!({"scenario_id":scenario,"version":1,"title":scenario,"model":"cnc_wear",
            "event_rules":rules,"work_orders":["WO"],"materials":{},"capabilities":["get_work_order"]});
        assert!(register_definition(&db, definition).status.success());
    }
    let host = connect("--world-execute", "2026-01-15T16:00:00Z").await;
    let reader = connect("--world-read-only", "2026-01-16T16:00:00Z").await;
    let request = |scenario| json!({"scenario_id":scenario,"version":1});
    let first = call(&host, "open_scenario", request("fp-default")).await;
    let fp = first["scenario_fingerprint"].as_str().unwrap();
    assert!(fp.starts_with("factory-v1:sha256:"));
    assert_eq!(fp.len(), "factory-v1:sha256:".len() + 64);
    let different_time = connect("--world-execute", "2026-01-17T16:00:00Z").await;
    assert_eq!(
        call(&different_time, "open_scenario", request("fp-explicit")).await["scenario_fingerprint"],
        fp
    );
    assert_ne!(
        call(&host, "open_scenario", request("fp-changed")).await["scenario_fingerprint"],
        fp
    );
    let ordered = call(&host, "open_scenario", request("fp-ordered")).await;
    let reordered = call(&host, "open_scenario", request("fp-reordered")).await;
    assert_ne!(
        ordered["scenario_fingerprint"].as_str().unwrap(),
        reordered["scenario_fingerprint"].as_str().unwrap(),
    );
    let public_run = call(&reader, "get_run", json!({"run_id":first["run_id"]})).await;
    assert_eq!(public_run["ok"], true, "{public_run}");
    assert!(public_run.get("scenario_fingerprint").is_none());

    let active = call(&settings, "get_mes_settings", json!({})).await;
    let draft = call(
        &settings,
        "create_mes_settings_draft",
        json!({"draft_id":"FINGERPRINT","base_version":1,
        "idempotency_key":"draft","work_centers":active["work_centers"],
        "shifts":active["shifts"],"default_item_unit":"kg"}),
    )
    .await;
    assert_eq!(draft["ok"], true, "{draft}");
    let preview = call(
        &settings,
        "preview_mes_settings_draft",
        json!({"draft_id":"FINGERPRINT"}),
    )
    .await;
    let activated = call(&settings,"activate_mes_settings_draft",json!({"draft_id":"FINGERPRINT",
        "idempotency_key":"activate","candidate_fingerprint":preview["candidate_fingerprint"],"reason":"Fingerprint test"})).await;
    assert_eq!(activated["active_version"], 2, "{activated}");
    let new = call(&host, "open_scenario", request("fp-default")).await;
    assert_ne!(new["scenario_fingerprint"].as_str().unwrap(), fp);
    let reopened = connect("--world-execute", "2026-01-16T16:00:00Z").await;
    assert_eq!(
        call(&reopened, "get_run", json!({"run_id":first["run_id"]})).await["scenario_fingerprint"],
        fp
    );
    // Reconstruct a legacy run from its pinned definition and settings after activation.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "DELETE FROM scenario_factory_fingerprints WHERE run=?1",
            [first["run_id"].as_str().unwrap()],
        )
        .unwrap();
    assert_eq!(
        call(&reopened, "get_run", json!({"run_id":first["run_id"]})).await["scenario_fingerprint"],
        fp
    );
    // A legacy run without a readable frozen definition still returns its identity.
    let updated = rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE scenario_definitions SET definition = '{}' WHERE id = ?1 AND version = 1",
            ["fp-default"],
        )
        .unwrap();
    assert_eq!(updated, 1);
    let legacy = call(&reopened, "get_run", json!({"run_id":first["run_id"]})).await;
    assert_eq!(legacy["ok"], true, "{legacy}");
    assert_eq!(legacy["run_id"], first["run_id"]);
    assert!(legacy.get("scenario_fingerprint").is_none(), "{legacy}");
}

#[tokio::test]
async fn p25_09_truncated_normal_delay_replays_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("normal-delay.sqlite");
    let definition = json!({
        "scenario_id":"normal-delay","version":1,"title":"Normal delay","model":"smt",
        "work_orders":["WO"],"materials":{},"capabilities":[],
        "event_rules":[{"event":"service_due","delay":{
            "distribution":"truncated_normal","mean_minutes":10.0,
            "standard_deviation_minutes":3.0,"min_minutes":10.0
        }}]
    });
    let result = register_definition(&db, definition.clone());
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    for (field, invalid) in [
        ("mean_minutes", 0.0),
        ("standard_deviation_minutes", 0.0),
        ("min_minutes", 11.0),
    ] {
        let mut invalid_definition = definition.clone();
        invalid_definition["version"] = json!(2);
        invalid_definition["event_rules"][0]["delay"][field] = json!(invalid);
        let result = register_definition(&db, invalid_definition);
        assert!(!result.status.success(), "{field} accepted {invalid}");
    }

    let (controller, _child) = connect_options(&db, "0", true, true).await;
    let uninterrupted = open(&controller, "normal-delay").await;
    let resumed = open(&controller, "normal-delay").await;
    assert_eq!(
        advance(&controller, &uninterrupted, 26).await["event_cursor"],
        26
    );
    assert_eq!(advance(&controller, &resumed, 9).await["event_cursor"], 9);
    let expected = delivered(&controller, &uninterrupted).await;
    let events = expected["events"].as_array().unwrap();
    assert_eq!(events.len(), 26);
    let mut previous = 0;
    for event in events.iter().filter(|event| event["kind"] == "service_due") {
        let minute = event["minute"].as_u64().unwrap();
        assert!(minute - previous >= 10, "{event}");
        previous = minute;
    }

    controller.cancel().await.unwrap();
    let (reopened, _child) = connect_options(&db, "0", true, true).await;
    assert_eq!(advance(&reopened, &resumed, 17).await["event_cursor"], 26);
    assert_eq!(delivered(&reopened, &resumed).await, expected);
    let inspection = call(&reopened, "inspect_run", json!({"run_id":resumed})).await;
    assert_eq!(inspection["replay_verified"], true, "{inspection}");
    let uniforms = inspection["replay"]["timeline"]["draws"]["rule:0:service_due"]
        .as_u64()
        .unwrap();
    assert!(
        uniforms > 2 * 25,
        "expected rejected samples in the stored stream"
    );
}

#[tokio::test]
async fn p25_10_production_flow_validates_topology_and_frozen_site() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("production-flow.sqlite");
    let settings_db = directory.path().join("flow-settings.sqlite");
    let definition = json!({
        "scenario_id":"wa-topology","version":1,"title":"W-A topology","model":"cnc_wear",
        "work_orders":["WO"],"materials":{},"capabilities":["get_work_order"],
        "production_flow":{
            "workshops":["W-A"],
            "lines":[{"id":"LINE-1","workshop":"W-A"}],
            "work_centers":[{"id":"MACH-01","workshop":"W-A","line":"LINE-1"},
                {"id":"QC-01","workshop":"W-A","line":"LINE-1"}],
            "buffers":[{"id":"BUFFER-1","workshop":"W-A","capacity":10}],
            "devices":[{"id":"MACHINE-A","work_center":"MACH-01"},
                {"id":"MACHINE-B","work_center":"MACH-01"},{"id":"GAUGE-A","work_center":"QC-01"}],
            "links":[{"from":"MACH-01","to":"BUFFER-1"},{"from":"BUFFER-1","to":"QC-01"}]
        }
    });
    let registered = register_definition(&db, definition.clone());
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    for (pointer, invalid, reason) in [
        (
            "/work_centers/0/workshop",
            json!("UNKNOWN"),
            "unknown workshop",
        ),
        ("/lines/0/workshop", json!("UNKNOWN"), "unknown workshop"),
        ("/work_centers/1/line", json!("UNKNOWN"), "unknown line"),
        (
            "/devices/2/work_center",
            json!("UNKNOWN"),
            "unknown work center",
        ),
        ("/devices/2/id", json!("MACHINE-A"), "duplicate device"),
        ("/buffers/0/id", json!("QC-01"), "duplicate topology node"),
        ("/buffers/0/capacity", json!(0), "positive capacity"),
        ("/links/1/to", json!("UNKNOWN"), "unknown topology node"),
        ("/links/1/to", json!("BUFFER-1"), "links itself"),
        (
            "/links/1",
            json!({"from":"MACH-01","to":"BUFFER-1"}),
            "duplicate link",
        ),
    ] {
        let mut invalid_definition = definition.clone();
        invalid_definition["version"] = json!(2);
        *invalid_definition["production_flow"]
            .pointer_mut(pointer)
            .unwrap() = invalid;
        let rejected = register_definition(&db, invalid_definition);
        let stderr = String::from_utf8_lossy(&rejected.stderr);
        assert!(
            !rejected.status.success() && stderr.contains(reason),
            "{pointer}: {stderr}"
        );
    }
    let mut wrong_workshop = definition.clone();
    wrong_workshop["version"] = json!(2);
    wrong_workshop["production_flow"]["workshops"] = json!(["W-A", "W-B"]);
    wrong_workshop["production_flow"]["work_centers"][1]["workshop"] = json!("W-B");
    let rejected = register_definition(&db, wrong_workshop);
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        !rejected.status.success() && stderr.contains("line belongs to workshop"),
        "{stderr}"
    );

    let mut renamed = definition.clone();
    renamed["version"] = json!(2);
    let flow = &mut renamed["production_flow"];
    flow["lines"] = json!([]);
    flow["work_centers"] =
        json!([{"id":"CELL-A","workshop":"W-A"},{"id":"CELL-Q","workshop":"W-A"}]);
    flow["devices"][0]["id"] = json!("CELL-DEVICE");
    flow["devices"][0]["work_center"] = json!("CELL-A");
    flow["devices"][1]["work_center"] = json!("CELL-A");
    flow["devices"][2]["work_center"] = json!("CELL-Q");
    flow["links"][0]["from"] = json!("CELL-A");
    flow["links"][1]["to"] = json!("CELL-Q");
    assert!(register_definition(&db, renamed).status.success());

    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let request = |version| json!({"scenario_id":"wa-topology","version":version});
    let first = call(&host, "open_scenario", request(1)).await;
    let second = call(&host, "open_scenario", request(2)).await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(second["ok"], true, "{second}");
    assert_ne!(
        first["scenario_fingerprint"].as_str().unwrap(),
        second["scenario_fingerprint"].as_str().unwrap()
    );

    let mut editor = Command::new(acceptance_binary());
    editor
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(editor).unwrap())
            .await
            .unwrap();
    let mut production = Command::new(acceptance_binary());
    production
        .args(["stdio", "--world-execute", "--db"])
        .arg(&db)
        .args(["--production-site", "SITE-A", "--production-settings-db"])
        .arg(&settings_db);
    let bound =
        ().serve(rmcp::transport::TokioChildProcess::new(production).unwrap())
            .await
            .unwrap();
    let missing = call(&bound, "open_scenario", request(1)).await;
    assert_eq!(
        missing,
        json!({"ok":false,"code":"SCENARIO_CONFIGURATION_INVALID","field":"scenario_id"})
    );
    let runs: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row("SELECT count(*) FROM scenario_runs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(runs, 2, "rejected bindings must not create a run");

    let active = call(&settings, "get_mes_settings", json!({})).await;
    let mut centers = active["work_centers"].as_array().unwrap().clone();
    centers.push(json!({"work_center":"QC-01","active":true}));
    let mut shifts = active["shifts"].as_array().unwrap().clone();
    shifts.push(json!({"shift_id":"QC-DAY","work_center":"QC-01","start_local":"08:00","end_local":"16:00"}));
    let draft = call(
        &settings,
        "create_mes_settings_draft",
        json!({"draft_id":"WA","base_version":1,
        "idempotency_key":"draft","work_centers":centers,"shifts":shifts}),
    )
    .await;
    assert_eq!(draft["ok"], true, "{draft}");
    let preview = call(
        &settings,
        "preview_mes_settings_draft",
        json!({"draft_id":"WA"}),
    )
    .await;
    let activated = call(
        &settings,
        "activate_mes_settings_draft",
        json!({"draft_id":"WA",
        "idempotency_key":"activate","candidate_fingerprint":preview["candidate_fingerprint"],
        "reason":"Configure the inspection center"}),
    )
    .await;
    assert_eq!(activated["active_version"], 2, "{activated}");
    let compatible = call(&bound, "open_scenario", request(1)).await;
    assert_eq!(compatible["ok"], true, "{compatible}");
    assert_eq!(compatible["settings_version"], 2, "{compatible}");

    let (reader, _reader_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings_db.to_str().unwrap(),
        ],
    )
    .await;
    let scenarios = call(&reader, "list_scenarios", json!({})).await;
    assert!(
        scenarios["scenarios"]
            .as_array()
            .unwrap()
            .iter()
            .any(|scenario| scenario["scenario_id"] == "wa-topology")
    );
    let view = call(&reader, "get_run", json!({"run_id":compatible["run_id"]})).await;
    assert_eq!(view["ok"], true, "{view}");
    assert_eq!(view["settings_version"], 2, "{view}");
    assert!(view.get("production_flow").is_none());
    assert!(view.get("scenario_fingerprint").is_none());
    assert!(!scenarios.to_string().contains("production_flow"));
}

#[tokio::test]
async fn p25_11_route_and_dispatch_respect_production_topology() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("topology-dispatch.sqlite");
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-route-revisions.json")).unwrap();
    definition["scenario_id"] = json!("wa-dispatch");
    definition["version"] = json!(1);
    definition["production_flow"] = json!({
        "workshops":["W-A"],
        "work_centers":[{"id":"MACH-01","workshop":"W-A"},
            {"id":"ASM-01","workshop":"W-A"},{"id":"QA-01","workshop":"W-A"}],
        "devices":[{"id":"MILL-1","work_center":"MACH-01"},
            {"id":"LATHE-1","work_center":"ASM-01"},{"id":"GAUGE-1","work_center":"QA-01"}]
    });
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    let (host, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let run = open(&host, "wa-dispatch").await;
    let cursor = async || call(&host, "get_run", json!({"run_id":run})).await["cursor"].clone();
    let write = async |name: &str, key: &str, mut args: Value| {
        args["idempotency_key"] = json!(key);
        if args.get("expected_cursor").is_none() {
            args["expected_cursor"] = cursor().await;
        }
        call(
            &host,
            "call_tool",
            json!({"run_id":run,"name":name,"arguments":args,
            "authorization_ref":format!("approval-{key}")}),
        )
        .await
    };
    let revision = json!({"item_id":"FRAME","revision":1});
    let publish = |kind: &str| json!({"revision_type":kind,"item_id":"FRAME","revision":1});
    for (tool, key, args) in [
        (
            "create_item",
            "item",
            json!({"item_id":"FRAME","base_unit":"each"}),
        ),
        (
            "create_item_revision",
            "item-rev",
            json!({"item_id":"FRAME","revision":1,"name":"Frame"}),
        ),
        ("activate_revision", "item-publish", publish("item")),
        ("create_route_revision", "route", revision.clone()),
    ] {
        let result = write(tool, key, args).await;
        assert_eq!(result["ok"], true, "{tool}: {result}");
    }
    let set_route = |center| {
        json!({"item_id":"FRAME","revision":1,"operations":{
            "machine":{"work_center":center,"predecessors":[]},
            "inspect":{"work_center":"QA-01","predecessors":["machine"]}
        }})
    };
    let before = cursor().await;
    let rejected = write("set_route_operations", "set-route", set_route("MACH-02")).await;
    assert_eq!(
        rejected,
        json!({"ok":false,"code":"INVALID_ARGUMENT","field":"operations"})
    );
    assert_eq!(cursor().await, before);
    // Populate a draft that a topology-aware scenario could save before these checks.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE master_routes SET operations=?1 WHERE run=?2 AND item='FRAME' AND revision=1",
            rusqlite::params![
                set_route("MACH-02")["operations"].to_string(),
                run.as_str().unwrap()
            ],
        )
        .unwrap();
    let validation = business(&host, &run, "validate_revision", publish("route")).await;
    assert_eq!(validation, rejected);
    assert_eq!(
        write("activate_revision", "route-publish", publish("route")).await,
        rejected
    );
    assert_eq!(cursor().await, before);
    let valid = write("set_route_operations", "set-route", set_route("MACH-01")).await;
    assert_eq!(
        valid["route_revision"]["execution_order"],
        json!(["machine", "inspect"]),
        "{valid}"
    );
    let active = write("activate_revision", "route-publish", publish("route")).await;
    assert_eq!(active["route_revision"]["status"], "active", "{active}");

    let released = write(
        "release_work_orders",
        "release",
        json!({"work_orders":["WO-1","WO-2"]}),
    )
    .await;
    assert_eq!(released["ok"], true, "{released}");
    let before = cursor().await;
    let dispatch = |order, center| {
        json!({"work_order":order,"operation":"machining",
        "work_center":center,"expected_cursor":before})
    };
    let description = call(
        &host,
        "describe_tool",
        json!({"run_id":run,"name":"dispatch_operation"}),
    )
    .await;
    assert!(
        description["tool"]["errors"]
            .as_array()
            .unwrap()
            .contains(&json!("WORK_CENTER_UNAVAILABLE"))
    );
    let outside = write(
        "dispatch_operation",
        "dispatch-first",
        dispatch("WO-1", "MACH-02"),
    )
    .await;
    assert_eq!(
        outside,
        json!({"ok":false,"code":"WORK_CENTER_UNAVAILABLE","field":"work_center"})
    );
    assert_eq!(cursor().await, before);
    let accepted = write(
        "dispatch_operation",
        "dispatch-first",
        dispatch("WO-1", "MACH-01"),
    )
    .await;
    assert_eq!(accepted["ok"], true, "{accepted}");
    let blocked = write(
        "dispatch_operation",
        "dispatch-second",
        json!({"work_order":"WO-2",
        "operation":"machining","work_center":"MACH-01"}),
    )
    .await;
    assert_eq!(blocked["code"], "RESOURCE_BUSY", "{blocked}");
    assert_eq!(blocked["occupied_by"], "WO-1");
    let issued = write(
        "issue_material",
        "issue",
        json!({"work_order":"WO-1","batch":"LOT-1"}),
    )
    .await;
    assert_eq!(issued["ok"], true, "{issued}");
    let started = write(
        "start_operation",
        "start",
        json!({"work_order":"WO-1","operation":"machining"}),
    )
    .await;
    assert_eq!(started["ok"], true, "{started}");
    assert_eq!(
        write(
            "dispatch_operation",
            "dispatch-first",
            dispatch("WO-1", "MACH-01")
        )
        .await,
        accepted
    );
}

#[tokio::test]
async fn p25_12_work_order_arrivals_commit_with_the_virtual_minute() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("arrivals.sqlite");
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-route-revisions.json")).unwrap();
    definition["scenario_id"] = json!("wa-arrivals");
    definition["version"] = json!(1);
    definition["model_parameters"]["alarm_enabled"] = json!(false);
    definition["production_flow"] = json!({
        "workshops":["W-A"],"work_centers":[{"id":"MACH-01","workshop":"W-A"}],
        "devices":[{"id":"MILL-1","work_center":"MACH-01"}]
    });
    definition["order_arrival_template"] = json!("WO-1");
    let delay = json!({"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2});
    definition["event_rules"] = json!([{"event":"work_order_arrival","delay":delay}]);
    let registered = register_definition(&db, definition.clone());
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    for invalid in [
        json!({"order_arrival_template":"UNKNOWN"}),
        json!({"event_rules":[]}),
        json!({"production_flow":null}),
        json!({"work_orders":["WO-1","ARRIVAL-1"]}),
    ] {
        let mut invalid_definition = definition.clone();
        invalid_definition["version"] = json!(3);
        invalid_definition
            .as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        assert!(
            !register_definition(&db, invalid_definition)
                .status
                .success(),
            "{invalid}"
        );
    }

    let mut crowded = definition;
    crowded["version"] = json!(2);
    let rules = crowded["event_rules"].as_array_mut().unwrap();
    rules.extend(
        (0..16).map(|index| json!({"event":format!("busy-{index}"),"delay":delay,"repeat":false})),
    );
    assert!(register_definition(&db, crowded).status.success());

    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (peer, _peer_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let run = open(&host, "wa-arrivals").await;
    let advance_args = |run: &Value, minute| json!({"run_id":run,"target_minute":minute});
    let order = |id| json!({"work_order":id});
    let first = call(&host, "advance_to", advance_args(&run, 1)).await;
    assert_eq!(first["business_cursor"], 0, "{first}");
    assert_eq!(
        business(&reader, &run, "get_work_order", order("ARRIVAL-1")).await["code"],
        "WORK_ORDER_NOT_FOUND"
    );

    let (receipt, duplicate) = tokio::join!(
        call(&host, "advance_to", advance_args(&run, 2)),
        call(&peer, "advance_to", advance_args(&run, 2))
    );
    assert_eq!(receipt, duplicate);
    assert_eq!(receipt["committed_minute"], 2, "{receipt}");
    assert_eq!(receipt["event_cursor"], 1, "{receipt}");
    assert_eq!(receipt["business_cursor"], 1, "{receipt}");
    let planned = business(&reader, &run, "get_work_order", order("ARRIVAL-1")).await;
    assert_eq!(planned["status"], "planned", "{planned}");
    assert_eq!(planned["template_work_order"], "WO-1", "{planned}");
    assert_eq!(planned["source_demand"], "DEMAND-1", "{planned}");
    let events = call(&reader, "read_events", json!({"run_id":run})).await;
    assert_eq!(events["events"][0]["kind"], "work_order_arrival");
    assert_eq!(events["events"][0]["minute"], 2);
    let listed = business(&reader, &run, "list_work_orders", json!({})).await;
    assert_eq!(
        listed["orders"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["work_order"] == "ARRIVAL-1")
            .count(),
        1,
        "{listed}"
    );

    let rejected_id = call(&host,"call_tool",json!({"run_id":run,"name":"create_work_order",
        "authorization_ref":"test-arrival-id","arguments":{"work_order":"ARRIVAL-2",
        "source_demand":"manual","template_work_order":"WO-1","expected_cursor":1,"idempotency_key":"reserved"}})).await;
    assert_eq!(rejected_id["code"], "INVALID_ARGUMENT", "{rejected_id}");

    host.cancel().await.unwrap();
    peer.cancel().await.unwrap();
    let (reopened, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    assert_eq!(
        call(&reopened, "advance_to", advance_args(&run, 2)).await,
        receipt
    );
    assert_eq!(
        call(&reopened, "advance_to", advance_args(&run, 3)).await["business_cursor"],
        1
    );
    let next = call(&reopened, "advance_to", advance_args(&run, 4)).await;
    assert_eq!(next["business_cursor"], 2, "{next}");
    assert_eq!(
        business(&reader, &run, "get_work_order", order("ARRIVAL-2")).await["status"],
        "planned"
    );
    assert_eq!(
        business(&reader, &run, "get_work_order", order("ARRIVAL-1")).await,
        planned
    );
    let released = call(
        &reopened,
        "call_tool",
        json!({"run_id":run,"name":"release_work_order",
        "authorization_ref":"release-arrival","arguments":{"work_order":"ARRIVAL-1",
        "expected_cursor":2,"idempotency_key":"release-arrival"}}),
    )
    .await;
    assert_eq!(released["status"], "released", "{released}");

    let overflow = call(
        &reopened,
        "open_scenario",
        json!({"scenario_id":"wa-arrivals","version":2}),
    )
    .await;
    let crowded_run = &overflow["run_id"];
    assert_eq!(
        call(&reopened, "advance_to", advance_args(crowded_run, 1)).await["committed_minute"],
        1
    );
    let rolled_back = call(&reopened, "advance_to", advance_args(crowded_run, 2)).await;
    assert_eq!(
        rolled_back["code"], "ADVANCE_LIMIT_REACHED",
        "{rolled_back}"
    );
    assert_eq!(
        business(&reader, crowded_run, "get_work_order", order("ARRIVAL-1")).await["code"],
        "WORK_ORDER_NOT_FOUND"
    );
    let after = call(&reopened, "get_run", json!({"run_id":crowded_run})).await;
    assert_eq!(after["clock"], 1, "{after}");
    assert_eq!(after["cursor"], 0, "{after}");
    assert_eq!(after["event_cursor"], 0, "{after}");
}

#[tokio::test]
async fn p25_13_cnc_dispatch_uses_device_capacity_and_preserves_material_blocking() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("device-dispatch.sqlite");
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-operation-lifecycle.json")).unwrap();
    definition["scenario_id"] = json!("wa-machines");
    definition["version"] = json!(1);
    definition["work_orders"] = json!(["WO-1", "WO-2", "WO-3"]);
    definition["manufacturing"]["initial_stock"] = json!(20);
    definition["production_flow"] = json!({
        "workshops":["W-A"],
        "work_centers":[{"id":"MACH-01","workshop":"W-A"},
            {"id":"ASM-01","workshop":"W-A"},{"id":"QA-01","workshop":"W-A"}],
        "devices":[{"id":"MILL-B","work_center":"MACH-01"},{"id":"MILL-A","work_center":"MACH-01"},
            {"id":"ASSEMBLY-A","work_center":"ASM-01"},{"id":"GAUGE-A","work_center":"QA-01"}]
    });
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let (host, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let run = open(&host, "wa-machines").await;
    let write =
        async |client: &RunningService<RoleClient, ()>, name: &str, key: &str, mut args: Value| {
            if args.get("expected_cursor").is_none() {
                args["expected_cursor"] =
                    call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
            }
            args["idempotency_key"] = json!(key);
            call(
                client,
                "call_tool",
                json!({"run_id":run,"name":name,"arguments":args,
            "authorization_ref":format!("approval-{key}")}),
            )
            .await
        };
    let dispatch = |order, operation, center| json!({"work_order":order,"operation":operation,"work_center":center});
    let released = write(
        &host,
        "release_work_orders",
        "release",
        json!({"work_orders":["WO-1","WO-2","WO-3"]}),
    )
    .await;
    assert_eq!(released["cursor"], 3, "{released}");
    let mut first_request = dispatch("WO-1", "machining", "MACH-01");
    first_request["expected_cursor"] = json!(3);
    let first = write(&host, "dispatch_operation", "one", first_request.clone()).await;
    assert_eq!(first["ok"], true, "{first}");
    let available = business(
        &host,
        &run,
        "get_resource_capability",
        json!({"work_center":"MACH-01"}),
    )
    .await;
    assert_eq!(available["resource"]["available"], true, "{available}");

    let saved_state: String = {
        let store = rusqlite::Connection::open(&db).unwrap();
        let data: String = store
            .query_row(
                "SELECT state FROM mes_runs WHERE run=?1",
                [run.as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        let mut legacy: Value = serde_json::from_str(&data).unwrap();
        let earlier_order = legacy["orders"]["WO-1"].as_object_mut().unwrap();
        earlier_order.remove("assigned_devices");
        earlier_order.remove("assigned_centers");
        store
            .execute(
                "UPDATE mes_runs SET state=?1 WHERE run=?2",
                rusqlite::params![legacy.to_string(), run.as_str().unwrap()],
            )
            .unwrap();
        data
    };
    let legacy_busy = write(
        &host,
        "dispatch_operation",
        "two",
        dispatch("WO-2", "machining", "MACH-01"),
    )
    .await;
    assert_eq!(legacy_busy["code"], "RESOURCE_BUSY", "{legacy_busy}");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE mes_runs SET state=?1 WHERE run=?2",
            rusqlite::params![saved_state, run.as_str().unwrap()],
        )
        .unwrap();

    let second = write(
        &host,
        "dispatch_operation",
        "two",
        dispatch("WO-2", "machining", "MACH-01"),
    )
    .await;
    assert_eq!(second["ok"], true, "{second}");
    let busy = write(
        &host,
        "dispatch_operation",
        "three",
        dispatch("WO-3", "machining", "MACH-01"),
    )
    .await;
    assert_eq!(busy["code"], "RESOURCE_BUSY", "{busy}");
    let state = business(&host, &run, "mes_status", json!({"work_order":"WO-1"})).await;
    let ledger = state["ledger"].as_array().unwrap();
    let allocations: Vec<_> = ledger
        .iter()
        .filter(|entry| entry["kind"] == "operation_dispatch")
        .map(|entry| {
            (
                entry["work_order"].as_str().unwrap(),
                entry["device"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(allocations, [("WO-1", "MILL-A"), ("WO-2", "MILL-B")]);

    for order in ["WO-1", "WO-2"] {
        for (tool, args) in [
            (
                "issue_material",
                json!({"work_order":order,"batch":"LOT-1"}),
            ),
            (
                "start_operation",
                json!({"work_order":order,"operation":"machining"}),
            ),
            (
                "report_operation",
                json!({"work_order":order,"operation":"machining","quantity":10}),
            ),
        ] {
            let receipt = write(&host, tool, &format!("{tool}-{order}"), args).await;
            assert_eq!(receipt["ok"], true, "{tool}: {receipt}");
            if order == "WO-1" && tool == "report_operation" {
                let reversal = write(
                    &host,
                    "reverse_report",
                    "reverse-first",
                    json!({"work_order":order,"report_id":receipt["report"]["id"],
                        "reason":"Correct machining output"}),
                )
                .await;
                assert_eq!(reversal["ok"], true, "{reversal}");
                let corrected = write(
                    &host,
                    "report_operation",
                    "correct-first",
                    json!({"work_order":order,"operation":"machining","quantity":10}),
                )
                .await;
                assert_eq!(corrected["ok"], true, "{corrected}");
            }
        }
    }
    let missing = write(
        &host,
        "dispatch_operation",
        "three",
        dispatch("WO-3", "machining", "MACH-01"),
    )
    .await;
    assert_eq!(missing["code"], "MATERIAL_SHORTAGE", "{missing}");
    let waiting = business(&host, &run, "list_operations", json!({"work_order":"WO-3"})).await;
    assert_eq!(
        waiting["operations"][0]["blocking"], "MATERIAL_SHORTAGE",
        "{waiting}"
    );
    let downstream = write(
        &host,
        "dispatch_operation",
        "assembly",
        dispatch("WO-1", "assembly", "ASM-01"),
    )
    .await;
    assert_eq!(downstream["ok"], true, "{downstream}");
    let started = write(
        &host,
        "start_operation",
        "start-assembly",
        json!({"work_order":"WO-1","operation":"assembly"}),
    )
    .await;
    assert_eq!(started["ok"], true, "{started}");
    host.cancel().await.unwrap();
    let (reopened, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    assert_eq!(
        write(&reopened, "dispatch_operation", "one", first_request).await,
        first
    );
    let state = business(&reopened, &run, "mes_status", json!({"work_order":"WO-1"})).await;
    assert_eq!(
        state["ledger"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["device"] == "MILL-A")
            .count(),
        1,
        "{state}"
    );
}

#[tokio::test]
async fn p25_14_preheat_snapshot_saves_watermarks_and_retries_atomically() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("preheat-snapshots.sqlite");
    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (peer, _peer_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let (test_control, _test_child) = connect_options(&db, "0", true, true).await;
    let opened = call(
        &host,
        "open_scenario",
        json!({"scenario_id":"cnc","version":15}),
    )
    .await;
    let run = &opened["run_id"];
    let advance = |minute| json!({"run_id":run,"target_minute":minute});
    let first = call(&host, "advance_to", advance(1)).await;
    assert_eq!(first["committed_minute"], 1, "{first}");
    let request = |business| {
        json!({"run_id":run,
        "expected_committed_minute":first["committed_minute"],
        "expected_event_cursor":first["event_cursor"],
        "expected_business_cursor":business,"idempotency_key":"save-preheat"})
    };

    let has_snapshot_tool = async |client: &RunningService<RoleClient, ()>| {
        client
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == "save_snapshot")
    };
    assert!(has_snapshot_tool(&host).await);
    for client in [&reader, &test_control] {
        assert!(!has_snapshot_tool(client).await);
        let denied = call(
            client,
            "save_snapshot",
            request(first["business_cursor"].clone()),
        )
        .await;
        assert_eq!(denied["code"], "UNKNOWN_TOOL", "{denied}");
    }
    let release = call(
        &peer,
        "call_tool",
        json!({"run_id":run,"name":"release_work_order",
        "authorization_ref":"approved-release",
        "arguments":{"work_order":"WO-1","expected_cursor":first["business_cursor"],
            "idempotency_key":"release"}}),
    )
    .await;
    assert_eq!(release["status"], "released", "{release}");
    let stale = call(
        &host,
        "save_snapshot",
        request(first["business_cursor"].clone()),
    )
    .await;
    assert_eq!(stale["code"], "SNAPSHOT_WATERMARK_CONFLICT", "{stale}");
    let count_snapshots = || {
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM scenario_run_snapshots", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(count_snapshots(), 0);

    let save = request(release["cursor"].clone());
    for field in ["expected_committed_minute", "expected_event_cursor"] {
        let mut wrong = save.clone();
        wrong[field] = json!(save[field].as_u64().unwrap() + 1);
        let rejected = call(&host, "save_snapshot", wrong).await;
        assert_eq!(
            rejected["code"], "SNAPSHOT_WATERMARK_CONFLICT",
            "{rejected}"
        );
    }
    assert_eq!(count_snapshots(), 0);
    let (snapshot, retry) = tokio::join!(
        call(&host, "save_snapshot", save.clone()),
        call(&peer, "save_snapshot", save.clone())
    );
    assert_eq!(snapshot, retry);
    assert_eq!(snapshot["ok"], true, "{snapshot}");
    assert!(
        snapshot["snapshot_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert_eq!(snapshot["run_id"], *run);
    assert_eq!(snapshot["committed_minute"], first["committed_minute"]);
    assert_eq!(snapshot["event_cursor"], first["event_cursor"]);
    assert_eq!(snapshot["business_cursor"], release["cursor"]);
    assert_eq!(
        snapshot["scenario_fingerprint"],
        opened["scenario_fingerprint"]
    );
    assert_eq!(snapshot.as_object().unwrap().len(), 7, "{snapshot}");
    assert_eq!(count_snapshots(), 1);
    let frozen_payload = || {
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row(
                "SELECT payload FROM scenario_run_snapshots WHERE id=?1",
                [snapshot["snapshot_id"].as_str().unwrap()],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    let frozen = frozen_payload();
    let payload: Value = serde_json::from_str(&frozen).unwrap();
    assert_eq!(payload["format_version"], 1);
    assert_eq!(payload["des"]["timeline"]["clock"], 1);
    let mes: Value =
        serde_json::from_str(payload["tables"]["mes_runs"][0]["state"].as_str().unwrap()).unwrap();
    assert_eq!(mes["orders"]["WO-1"]["phase"], "ready");
    assert!(!frozen.contains("approved-release"));
    let store = rusqlite::Connection::open(&db).unwrap();
    let mut tables = store
        .prepare(
            "SELECT name FROM sqlite_schema WHERE type='table' AND EXISTS
             (SELECT 1 FROM pragma_table_info(sqlite_schema.name) WHERE name='run')",
        )
        .unwrap();
    let expected_tables: std::collections::BTreeSet<String> = tables
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .filter(|name| {
            !matches!(
                name.as_str(),
                "scenario_run_settings"
                    | "scenario_factory_fingerprints"
                    | "des_runs"
                    | "scenario_requests"
                    | "scenario_write_authorizations"
                    | "scenario_advance_receipts"
                    | "scenario_run_control"
                    | "scenario_run_control_audit"
                    | "scenario_run_snapshots"
                    | "warehouse_advancing"
            )
        })
        .collect();
    let captured_tables = payload["tables"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(expected_tables, captured_tables);

    let next = call(&host, "advance_to", advance(2)).await;
    assert_eq!(next["committed_minute"], 2, "{next}");
    host.cancel().await.unwrap();
    peer.cancel().await.unwrap();
    let (reopened, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    assert_eq!(
        call(&reopened, "save_snapshot", save.clone()).await,
        snapshot
    );
    let mut changed = save;
    changed["expected_committed_minute"] = json!(2);
    let conflict = call(&reopened, "save_snapshot", changed).await;
    assert_eq!(conflict["code"], "IDEMPOTENCY_CONFLICT", "{conflict}");
    assert_eq!(frozen_payload(), frozen);
    assert_eq!(count_snapshots(), 1);
}

#[tokio::test]
async fn p25_15_arrivals_start_within_the_minute_without_double_issuing_stock() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("auto-start.sqlite");
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-route-revisions.json")).unwrap();
    definition["scenario_id"] = json!("wa-auto-start");
    definition["version"] = json!(1);
    definition["model_parameters"]["alarm_enabled"] = json!(false);
    definition["production_flow"] = json!({
        "workshops":["W-A"],"work_centers":[{"id":"MACH-01","workshop":"W-A"}],
        "devices":[{"id":"MILL-1","work_center":"MACH-01"},
                   {"id":"MILL-2","work_center":"MACH-01"},
                   {"id":"MILL-3","work_center":"MACH-01"}]
    });
    definition["order_arrival_template"] = json!("WO-1");
    definition["manufacturing"]["auto_start_arrivals"] = json!(true);
    definition["manufacturing"]["initial_stock"] = json!(20);
    definition["event_rules"] = json!([
        {"event":"work_order_arrival",
         "delay":{"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2}},
        {"event":"receipt_arrival","repeat":false,
         "delay":{"distribution":"uniform","min_minutes":6.1,"max_minutes":6.2}}
    ]);
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let (peer, _peer_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let run = open(&host, "wa-auto-start").await;
    let advance = |minute| json!({"run_id":run,"target_minute":minute});
    let order = |id| json!({"work_order":id});
    assert_eq!(
        call(&host, "advance_to", advance(1)).await["business_cursor"],
        0
    );
    let (first, same) = tokio::join!(
        call(&host, "advance_to", advance(2)),
        call(&peer, "advance_to", advance(2))
    );
    assert_eq!(first, same);
    assert_eq!(first["business_cursor"], 5, "{first}");
    assert_eq!(first["event_cursor"], 1, "{first}");
    for minute in 3..=6 {
        let receipt = call(&host, "advance_to", advance(minute)).await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    for (id, device) in [("ARRIVAL-1", "MILL-1"), ("ARRIVAL-2", "MILL-2")] {
        let state = business(&reader, &run, "mes_status", order(id)).await;
        assert_eq!(state["state"]["phase"], "running", "{state}");
        assert_eq!(state["state"]["batch"], "LOT-1", "{state}");
        assert_eq!(state["state"]["assigned_devices"]["0"], device, "{state}");
    }
    let waiting = business(&reader, &run, "list_operations", order("ARRIVAL-3")).await;
    assert_eq!(waiting["operations"][0]["status"], "pending", "{waiting}");
    assert_eq!(
        waiting["operations"][0]["blocking"], "MATERIAL_SHORTAGE",
        "{waiting}"
    );
    let manual = call(
        &host,
        "call_tool",
        json!({"run_id":run,"name":"release_work_order",
        "authorization_ref":"manual-release","arguments":{"work_order":"WO-1",
        "expected_cursor":11,"idempotency_key":"manual-release"}}),
    )
    .await;
    assert_eq!(manual["code"], "MATERIAL_SHORTAGE", "{manual}");

    host.cancel().await.unwrap();
    let (reopened, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    assert_eq!(call(&reopened, "advance_to", advance(2)).await, first);
    let restocked = call(&reopened, "advance_to", advance(7)).await;
    assert_eq!(restocked["business_cursor"], 16, "{restocked}");
    let third = business(&reader, &run, "mes_status", order("ARRIVAL-3")).await;
    assert_eq!(third["state"]["phase"], "running", "{third}");
    assert_eq!(third["state"]["assigned_devices"]["0"], "MILL-3", "{third}");
    for kind in [
        "work_order_release",
        "operation_dispatch",
        "operation_material_issue",
        "operation_start",
    ] {
        assert_eq!(
            third["ledger"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|entry| entry["kind"] == kind && entry["work_order"] == "ARRIVAL-3")
                .count(),
            1,
            "{kind}: {third}"
        );
    }
    let write = async |name, arguments| {
        call(
            &reopened,
            "call_tool",
            json!({"run_id":run,"name":name,"authorization_ref":name,"arguments":arguments}),
        )
        .await
    };
    let report = write(
        "post_operation_report",
        json!({"work_order":"ARRIVAL-1","operation":"machining","quantity":5,
            "expected_cursor":16,"idempotency_key":"partial-report"}),
    )
    .await;
    assert_eq!(report["cursor"], 17, "{report}");
    let physical = business(&reader, &run, "mes_status", order("ARRIVAL-2")).await;
    assert_eq!(physical["on_hand"], 25, "{physical}");
    let readiness = business(&reader, &run, "get_release_readiness", order("WO-1")).await;
    assert_eq!(readiness["blocking"], "MATERIAL_SHORTAGE", "{readiness}");
    let reversal = write(
        "reverse_operation_report",
        json!({"work_order":"ARRIVAL-1","report_id":report["report"]["id"],
            "reason":"Correct partial report","expected_cursor":17,"idempotency_key":"reverse-report"}),
    )
    .await;
    assert_eq!(reversal["cursor"], 18, "{reversal}");
    let restored = business(&reader, &run, "mes_status", order("ARRIVAL-2")).await;
    assert_eq!(restored["on_hand"], 30, "{restored}");
    assert_eq!(
        business(&reader, &run, "get_release_readiness", order("WO-1")).await["blocking"],
        "MATERIAL_SHORTAGE"
    );
}

#[tokio::test]
async fn p25_16_machining_completion_replays_with_one_report_and_releases_the_device() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("auto-report.sqlite");
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-route-revisions.json")).unwrap();
    definition["scenario_id"] = json!("wa-auto-report");
    definition["version"] = json!(1);
    definition["model_parameters"]["alarm_enabled"] = json!(false);
    definition["production_flow"] = json!({
        "workshops":["W-A"],"work_centers":[{"id":"MACH-01","workshop":"W-A"}],
        "devices":[{"id":"MILL-1","work_center":"MACH-01"}]
    });
    definition["order_arrival_template"] = json!("WO-1");
    definition["manufacturing"]["auto_start_arrivals"] = json!(true);
    definition["manufacturing"]["machining_duration_minutes"] = json!(2);
    definition["manufacturing"]["initial_stock"] = json!(20);
    definition["event_rules"] = json!([{"event":"work_order_arrival",
        "delay":{"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2}}]);
    let registered = register_definition(&db, definition.clone());
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let mut concurrent = definition.clone();
    concurrent["scenario_id"] = json!("wa-auto-report-batch");
    concurrent["manufacturing"]["machining_duration_minutes"] = json!(3);
    concurrent["production_flow"]["devices"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"MILL-2","work_center":"MACH-01"}));
    assert!(register_definition(&db, concurrent).status.success());
    definition["version"] = json!(2);
    definition["manufacturing"]["machining_duration_minutes"] = json!(0);
    assert!(!register_definition(&db, definition).status.success());

    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let (control, _control_child) = connect_options(&db, "0", true, true).await;
    let run = open(&host, "wa-auto-report").await;
    let advance = |minute| json!({"run_id":run,"target_minute":minute});
    let first = json!({"work_order":"ARRIVAL-1"});
    let second = json!({"work_order":"ARRIVAL-2"});
    let write = async |tool, arguments| {
        call(
            &host,
            "call_tool",
            json!({"run_id":run,"name":tool,
            "authorization_ref":tool,"arguments":arguments}),
        )
        .await
    };
    for minute in 1..=3 {
        let receipt = call(&host, "advance_to", advance(minute)).await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let partial = write(
        "post_operation_report",
        json!({"work_order":"ARRIVAL-1","operation":"machining",
        "quantity":4,"expected_cursor":5,"idempotency_key":"manual-partial"}),
    )
    .await;
    assert_eq!(partial["cursor"], 6, "{partial}");
    let paused = write(
        "pause_operation",
        json!({"work_order":"ARRIVAL-1","operation":"machining",
        "reason":"Wait for operator","expected_cursor":6,"idempotency_key":"pause"}),
    )
    .await;
    assert_eq!(paused["cursor"], 7, "{paused}");
    let blocked = call(&host, "advance_to", advance(4)).await;
    assert_eq!(blocked["business_cursor"], 8, "{blocked}");
    assert_eq!(blocked["event_cursor"], 2, "{blocked}");
    assert_eq!(
        business(&reader, &run, "get_work_order", first.clone()).await["status"],
        "paused"
    );
    assert_eq!(
        business(&reader, &run, "get_work_order", second.clone()).await["status"],
        "planned"
    );
    let resumed = write(
        "resume_operation",
        json!({"work_order":"ARRIVAL-1","operation":"machining",
        "expected_cursor":8,"idempotency_key":"resume"}),
    )
    .await;
    assert_eq!(resumed["cursor"], 9, "{resumed}");

    host.cancel().await.unwrap();
    let (reopened, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (peer, _peer_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (completed, retry) = tokio::join!(
        call(&reopened, "advance_to", advance(5)),
        call(&peer, "advance_to", advance(5))
    );
    assert_eq!(completed, retry);
    assert_eq!(completed["business_cursor"], 15, "{completed}");
    assert_eq!(completed["event_cursor"], 3, "{completed}");
    let events = call(&reader, "read_events", json!({"run_id":run,"after":2})).await;
    assert_eq!(
        events["events"][0]["kind"], "machining_operations_completed",
        "{events}"
    );
    assert_eq!(events["events"][0]["minute"], 5, "{events}");
    assert_eq!(
        events["events"][0]["payload"]["completions"],
        json!([
            {"work_order":"ARRIVAL-1","work_center":"MACH-01","device":"MILL-1","quantity":6}
        ])
    );
    let state = business(&reader, &run, "mes_status", first.clone()).await;
    assert_eq!(state["state"]["step"], 1, "{state}");
    assert_eq!(state["on_hand"], 10, "{state}");
    let starts = business(&reader, &run, "mes_status", second).await;
    assert_eq!(starts["state"]["phase"], "running", "{starts}");
    assert_eq!(
        starts["state"]["assigned_devices"]["0"], "MILL-1",
        "{starts}"
    );
    let reports = business(
        &reader,
        &run,
        "list_operation_reports",
        json!({"work_order":"ARRIVAL-1","operation":"machining"}),
    )
    .await;
    let rows = reports["reports"]
        .as_array()
        .unwrap_or_else(|| panic!("{reports}"));
    assert_eq!(
        rows.iter()
            .map(|row| row["quantity"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [4, 6]
    );
    let ledger = state["ledger"].as_array().unwrap();
    assert!(
        ledger.iter().any(|entry| {
            entry["kind"] == "consumption"
                && entry["report_id"] == rows[1]["id"]
                && entry["delta"] == -6
                && entry["event_cursor"] == 3
        }),
        "{state}"
    );
    let replay = call(&control, "inspect_run", json!({"run_id":run})).await;
    assert_eq!(replay["replay_verified"], true, "{replay}");

    let batch = open(&reopened, "wa-auto-report-batch").await;
    let advance_batch = async |minute| {
        call(
            &reopened,
            "advance_to",
            json!({"run_id":batch,"target_minute":minute}),
        )
        .await
    };
    for minute in 1..=3 {
        assert_eq!(advance_batch(minute).await["committed_minute"], minute);
    }
    let paused = call(&reopened, "call_tool", json!({"run_id":batch,"name":"pause_operation",
        "authorization_ref":"pause-batch","arguments":{"work_order":"ARRIVAL-1","operation":"machining",
        "reason":"Align completion times","expected_cursor":5,"idempotency_key":"pause-batch"}})).await;
    assert_eq!(paused["cursor"], 6, "{paused}");
    for minute in 4..=5 {
        assert_eq!(advance_batch(minute).await["committed_minute"], minute);
    }
    let resumed = call(&reopened, "call_tool", json!({"run_id":batch,"name":"resume_operation",
        "authorization_ref":"resume-batch","arguments":{"work_order":"ARRIVAL-1","operation":"machining",
        "expected_cursor":11,"idempotency_key":"resume-batch"}})).await;
    assert_eq!(resumed["cursor"], 12, "{resumed}");
    assert_eq!(advance_batch(6).await["event_cursor"], 3);
    let grouped = advance_batch(7).await;
    assert_eq!(grouped["event_cursor"], 4, "{grouped}");
    assert_eq!(grouped["business_cursor"], 17, "{grouped}");
    let events = call(&reader, "read_events", json!({"run_id":batch,"after":3})).await;
    assert_eq!(
        events["events"][0]["kind"], "machining_operations_completed",
        "{events}"
    );
    assert_eq!(
        events["events"][0]["payload"]["completions"],
        json!([
            {"work_order":"ARRIVAL-1","work_center":"MACH-01","device":"MILL-1","quantity":10},
            {"work_order":"ARRIVAL-2","work_center":"MACH-01","device":"MILL-2","quantity":10}
        ])
    );
}

#[tokio::test]
async fn p25_17_downstream_assembly_queues_and_reports_without_consuming_raw_stock_again() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("downstream.sqlite");
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-route-revisions.json")).unwrap();
    definition["scenario_id"] = json!("wa-downstream");
    definition["version"] = json!(1);
    definition["model_parameters"]["alarm_enabled"] = json!(false);
    definition["production_flow"] = json!({
        "workshops":["W-A"],
        "work_centers":[{"id":"MACH-01","workshop":"W-A"},{"id":"ASM-01","workshop":"W-A"}],
        "devices":[{"id":"MILL-1","work_center":"MACH-01"},{"id":"CELL-1","work_center":"ASM-01"}]
    });
    definition["order_arrival_template"] = json!("WO-1");
    definition["manufacturing"]["auto_start_arrivals"] = json!(true);
    definition["manufacturing"]["machining_duration_minutes"] = json!(1);
    definition["manufacturing"]["assembly_duration_minutes"] = json!(2);
    definition["manufacturing"]["initial_stock"] = json!(20);
    definition["event_rules"] = json!([{"event":"work_order_arrival",
        "delay":{"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2}}]);
    let registered = register_definition(&db, definition.clone());
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    for (key, value) in [
        ("assembly_duration_minutes", json!(0)),
        ("machining_duration_minutes", Value::Null),
        ("wip_movements", json!(true)),
    ] {
        let mut invalid = definition.clone();
        invalid["version"] = json!(2);
        invalid["manufacturing"][key] = value;
        assert!(!register_definition(&db, invalid).status.success(), "{key}");
    }

    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let (control, _control_child) = connect_options(&db, "0", true, true).await;
    let run = open(&host, "wa-downstream").await;
    let advance = |minute| json!({"run_id":run,"target_minute":minute});
    let write = async |tool, arguments| {
        call(
            &host,
            "call_tool",
            json!({"run_id":run,"name":tool,
            "authorization_ref":tool,"arguments":arguments}),
        )
        .await
    };
    for minute in 1..=4 {
        let receipt = call(&host, "advance_to", advance(minute)).await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let first = json!({"work_order":"ARRIVAL-1","operation":"assembly"});
    let second = json!({"work_order":"ARRIVAL-3","operation":"assembly"});
    let status = business(&reader, &run, "get_operation", first.clone()).await;
    assert_eq!(status["operation"]["status"], "running", "{status}");
    let paused = write(
        "pause_operation",
        json!({"work_order":"ARRIVAL-1","operation":"assembly",
        "reason":"Check fixture","expected_cursor":14,"idempotency_key":"pause-assembly"}),
    )
    .await;
    assert_eq!(paused["cursor"], 15, "{paused}");
    let receipt = call(&host, "advance_to", advance(5)).await;
    assert_eq!(receipt["business_cursor"], 17, "{receipt}");
    let waiting = business(&reader, &run, "get_operation", second.clone()).await;
    assert_eq!(waiting["operation"]["status"], "ready", "{waiting}");
    assert_eq!(
        waiting["operation"]["blocking"], "RESOURCE_BUSY",
        "{waiting}"
    );
    let resumed = write(
        "resume_operation",
        json!({"work_order":"ARRIVAL-1","operation":"assembly",
        "expected_cursor":17,"idempotency_key":"resume-assembly"}),
    )
    .await;
    assert_eq!(resumed["cursor"], 18, "{resumed}");
    host.cancel().await.unwrap();

    let (reopened, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (peer, _peer_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (handoff, retry) = tokio::join!(
        call(&reopened, "advance_to", advance(6)),
        call(&peer, "advance_to", advance(6))
    );
    assert_eq!(handoff, retry);
    assert_eq!(handoff["business_cursor"], 23, "{handoff}");
    let started = business(
        &reader,
        &run,
        "mes_status",
        json!({"work_order":"ARRIVAL-3"}),
    )
    .await;
    assert_eq!(
        started["state"]["assigned_devices"]["1"], "CELL-1",
        "{started}"
    );
    assert_eq!(started["state"]["phase"], "running", "{started}");
    assert_eq!(started["on_hand"], 0, "{started}");
    let completed = business(&reader, &run, "list_operation_reports", first).await;
    let reports = completed["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1, "{completed}");
    assert_eq!(reports[0]["quantity"], 10);
    let events = call(&reader, "read_events", json!({"run_id":run,"after":5})).await;
    assert_eq!(
        events["events"][0]["kind"], "assembly_operations_completed",
        "{events}"
    );
    assert_eq!(
        events["events"][0]["payload"]["completions"],
        json!([
            {"work_order":"ARRIVAL-1","work_center":"ASM-01","device":"CELL-1","quantity":10}
        ])
    );
    for minute in 7..=8 {
        let receipt = call(&reopened, "advance_to", advance(minute)).await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let finished = business(&reader, &run, "get_operation", second).await;
    assert_eq!(finished["operation"]["status"], "completed", "{finished}");
    let inspection = business(
        &reader,
        &run,
        "get_operation",
        json!({"work_order":"ARRIVAL-3","operation":"inspection"}),
    )
    .await;
    assert_eq!(inspection["operation"]["status"], "ready", "{inspection}");
    let replay = call(&control, "inspect_run", json!({"run_id":run})).await;
    assert_eq!(replay["replay_verified"], true, "{replay}");
}

#[tokio::test]
async fn p25_18_automatic_inspection_receives_only_passed_serials() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("inspection-output.sqlite");
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-route-revisions.json")).unwrap();
    definition["scenario_id"] = json!("wa-inspection-output");
    definition["version"] = json!(1);
    definition["model_parameters"]["alarm_enabled"] = json!(false);
    definition["production_flow"] = json!({
        "workshops":["W-A"],
        "work_centers":[{"id":"MACH-01","workshop":"W-A"},{"id":"ASM-01","workshop":"W-A"},
                        {"id":"QA-01","workshop":"W-A"}],
        "devices":[{"id":"MILL-1","work_center":"MACH-01"},{"id":"CELL-1","work_center":"ASM-01"},
                   {"id":"BENCH-1","work_center":"QA-01"}]
    });
    definition["order_arrival_template"] = json!("WO-1");
    definition["manufacturing"]["auto_start_arrivals"] = json!(true);
    definition["manufacturing"]["machining_duration_minutes"] = json!(1);
    definition["manufacturing"]["assembly_duration_minutes"] = json!(1);
    definition["manufacturing"]["automatic_inspection"] = json!({
        "duration_minutes":3,"reject_every":2,"item_id":"WIDGET","revision":1,"location":"RAW-02"
    });
    definition["manufacturing"]["initial_stock"] = json!(20);
    definition["event_rules"] = json!([{"event":"work_order_arrival",
        "delay":{"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2}}]);
    definition["capabilities"].as_array_mut().unwrap().extend([
        json!("get_lot"),
        json!("get_stock_balance"),
        json!("list_inventory_movements"),
    ]);
    let registered = register_definition(&db, definition.clone());
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    for (key, value) in [
        ("duration_minutes", json!(0)),
        ("reject_every", json!(0)),
        ("revision", json!(0)),
        ("location", json!("MISSING")),
    ] {
        let mut invalid = definition.clone();
        invalid["version"] = json!(2);
        invalid["manufacturing"]["automatic_inspection"][key] = value;
        assert!(!register_definition(&db, invalid).status.success(), "{key}");
    }

    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let (control, _control_child) = connect_options(&db, "0", true, true).await;
    let run = open(&host, "wa-inspection-output").await;
    let advance = |minute| json!({"run_id":run,"target_minute":minute});
    for minute in 1..=6 {
        let receipt = call(&host, "advance_to", advance(minute)).await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let waiting = business(
        &reader,
        &run,
        "get_operation",
        json!({"work_order":"ARRIVAL-3","operation":"inspection"}),
    )
    .await;
    assert_eq!(
        waiting["operation"]["blocking"], "RESOURCE_BUSY",
        "{waiting}"
    );
    host.cancel().await.unwrap();

    let (reopened, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (peer, _peer_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (passed, duplicate) = tokio::join!(
        call(&reopened, "advance_to", advance(7)),
        call(&peer, "advance_to", advance(7))
    );
    assert_eq!(passed, duplicate);
    assert_eq!(passed["committed_minute"], 7, "{passed}");
    let lot = business(&reader, &run, "get_lot", json!({"lot_id":"FG-ARRIVAL-1"})).await;
    assert_eq!(lot["lot"]["work_order"], "ARRIVAL-1", "{lot}");
    assert_eq!(lot["lot"]["item_id"], "WIDGET", "{lot}");
    assert_eq!(lot["lot"]["location"], "RAW-02", "{lot}");
    assert_eq!(
        lot["lot"]["serial_numbers"].as_array().unwrap().len(),
        10,
        "{lot}"
    );
    assert_eq!(lot["lot"]["quantity"], "10", "{lot}");
    let state = business(
        &reader,
        &run,
        "mes_status",
        json!({"work_order":"ARRIVAL-1"}),
    )
    .await;
    assert_eq!(state["state"]["inspection"], "pass", "{state}");
    assert_eq!(state["on_hand"], 0, "{state}");
    let next = business(
        &reader,
        &run,
        "get_operation",
        json!({"work_order":"ARRIVAL-3","operation":"inspection"}),
    )
    .await;
    assert_eq!(next["operation"]["status"], "dispatched", "{next}");
    for minute in 8..=10 {
        let receipt = call(&reopened, "advance_to", advance(minute)).await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let failed = business(
        &reader,
        &run,
        "mes_status",
        json!({"work_order":"ARRIVAL-3"}),
    )
    .await;
    assert_eq!(failed["state"]["inspection"], "fail", "{failed}");
    assert_eq!(failed["blocking"], "QUALITY_HOLD", "{failed}");
    let moves = business(
        &reader,
        &run,
        "list_inventory_movements",
        json!({"item_id":"WIDGET","movement_type":"receipt"}),
    )
    .await;
    assert_eq!(moves["movements"].as_array().unwrap().len(), 1, "{moves}");
    let events = call(&reader, "read_events", json!({"run_id":run})).await;
    let results: Vec<_> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["kind"] == "inspection_operations_completed")
        .collect();
    assert_eq!(results.len(), 2, "{events}");
    assert_eq!(results[0]["minute"], 7);
    assert_eq!(
        results[0]["payload"]["completions"][0]["lot_id"],
        "FG-ARRIVAL-1"
    );
    assert_eq!(results[1]["minute"], 10);
    assert_eq!(results[1]["payload"]["completions"][0]["result"], "fail");
    assert!(
        results[1]["payload"]["completions"][0]
            .get("lot_id")
            .is_none()
    );
    let replay = call(&control, "inspect_run", json!({"run_id":run})).await;
    assert_eq!(replay["replay_verified"], true, "{replay}");

    let trend_tool = "read_production_trend";
    let window =
        |run: &Value, after, limit| json!({"run_id":run,"after_minute":after,"limit":limit});
    assert!(
        reopened
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == trend_tool)
    );
    assert!(
        !reader
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == trend_tool)
    );
    assert_eq!(
        call(&reader, trend_tool, window(&run, 0, 8)).await["code"],
        "UNKNOWN_TOOL"
    );
    let first = call(&reopened, trend_tool, window(&run, 0, 8)).await;
    assert_eq!(first["committed_minute"], 10, "{first}");
    assert_eq!(first["next_after_minute"], 8);
    assert_eq!(first["has_more"], true);
    assert_eq!(
        first["trend"]["series"][0],
        json!({"key":"good_output_cum","label":"累计合格产出",
        "unit":"件","points":[[1,0],[2,0],[3,0],[4,0],[5,0],[6,0],[7,10],[8,10]]})
    );
    let last = call(&reopened, trend_tool, window(&run, 8, 8)).await;
    assert_eq!(
        last["trend"]["series"][0]["points"],
        json!([[9, 10], [10, 10]])
    );
    assert_eq!(last["has_more"], false);
    assert_eq!(
        call(&reopened, trend_tool, window(&run, 11, 8)).await["code"],
        "INVALID_CURSOR"
    );
    assert_eq!(call(&reopened, trend_tool, window(&run, 8, 8)).await, last);

    let current = call(&reopened, "get_run", json!({"run_id":run})).await;
    let saved = call(
        &reopened,
        "save_snapshot",
        json!({"run_id":run,
        "expected_committed_minute":10,"expected_event_cursor":current["event_cursor"],
        "expected_business_cursor":current["cursor"],"idempotency_key":"output-preheat"}),
    )
    .await;
    assert_eq!(saved["ok"], true, "{saved}");
    let fork = call(
        &reopened,
        "open_from_snapshot",
        json!({"snapshot_id":saved["snapshot_id"],
        "idempotency_key":"output-fork"}),
    )
    .await;
    let fork_run = &fork["run_id"];
    assert_eq!(
        call(&reopened, trend_tool, window(fork_run, 8, 8)).await["trend"],
        last["trend"]
    );
    let advanced = call(
        &reopened,
        "advance_to",
        json!({"run_id":fork_run,"target_minute":11}),
    )
    .await;
    assert_eq!(advanced["committed_minute"], 11, "{advanced}");
    assert_eq!(
        call(&reopened, trend_tool, window(fork_run, 10, 8)).await["trend"]["series"][0]["points"],
        json!([[11, 10]])
    );
    let base = call(
        &reopened,
        "open_from_base",
        json!({"run_id":run,"idempotency_key":"output-reset"}),
    )
    .await;
    assert_eq!(
        call(&reopened, trend_tool, window(&base["run_id"], 0, 8)).await["trend"]["series"][0]["points"],
        json!([])
    );
    assert_eq!(
        call(&reopened, "close_run", json!({"run_id":run})).await["ok"],
        true
    );
    assert_eq!(call(&reopened, trend_tool, window(&run, 8, 8)).await, last);
    let evaluation = open(&control, "wa-inspection-output").await;
    let advanced = call(
        &control,
        "advance_run",
        json!({"run_id":evaluation,"max_minutes":2}),
    )
    .await;
    assert_eq!(advanced["clock"], 2, "{advanced}");
    assert_eq!(
        call(&reopened, trend_tool, window(&evaluation, 0, 8)).await["code"],
        "TREND_UNAVAILABLE"
    );
}

#[tokio::test]
async fn p25_19_host_minutes_cross_legacy_command_limit_and_replay() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("command-budget.sqlite");
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-route-revisions.json")).unwrap();
    definition["scenario_id"] = json!("command-budget");
    definition["version"] = json!(1);
    definition["model_parameters"]["alarm_enabled"] = json!(false);
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (control, _control_child) = connect_options(&db, "0", true, true).await;
    let run = open(&host, "command-budget").await;
    let args = |minute| json!({"run_id":run,"target_minute":minute});
    let first = call(&host, "advance_to", args(1)).await;
    assert_eq!(first["committed_minute"], 1, "{first}");
    {
        // Simulate an upgraded run with 9,999 legacy empty-queue commands.
        let store = rusqlite::Connection::open(&db).unwrap();
        let saved: String = store
            .query_row(
                "SELECT state FROM des_runs WHERE run=?1",
                [run.as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        let mut saved: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(saved["timeline"]["events"], json!([]));
        let mut command = saved["commands"][0].clone();
        command.as_object_mut().unwrap().remove("repetitions");
        saved.as_object_mut().unwrap().remove("host_history");
        saved["commands"] = json!(vec![command; 9_999]);
        saved["timeline"]["clock"] = json!(9_999);
        store
            .execute(
                "UPDATE des_runs SET state=?1 WHERE run=?2",
                rusqlite::params![saved.to_string(), run.as_str().unwrap()],
            )
            .unwrap();
    }
    let last_legacy = call(&host, "advance_to", args(10_000)).await;
    assert_eq!(last_legacy["committed_minute"], 10_000, "{last_legacy}");
    host.cancel().await.unwrap();
    let (reopened, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    assert_eq!(
        call(&reopened, "advance_to", args(10_000)).await,
        last_legacy
    );
    for minute in 10_001..=10_080 {
        let receipt = call(&reopened, "advance_to", args(minute)).await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    assert_eq!(call(&reopened, "advance_to", args(1)).await, first);
    let replay = call(&control, "inspect_run", json!({"run_id":run})).await;
    assert_eq!(replay["replay_verified"], true);
    let commands = replay["replay"]["commands"].as_array().unwrap();
    assert!(commands.len() < 10_000);
    assert_eq!(
        commands
            .iter()
            .map(|command| command["repetitions"].as_u64().unwrap_or(1))
            .sum::<u64>(),
        10_080
    );
}

#[tokio::test]
async fn p25_20_default_wa_workshop_exposes_discoverable_production() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("wa-default.sqlite");
    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let (control, _control_child) = connect_options(&db, "0", true, true).await;
    let scenarios = call(&reader, "list_scenarios", json!({})).await;
    let scene = scenarios["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scenario| scenario["scenario_id"] == "wa-cnc")
        .expect("W-A must be available without scenario registration");
    assert_eq!(scene["version"], 1);
    assert!(scene.get("production_flow").is_none(), "{scene}");
    let opened = call(
        &host,
        "open_scenario",
        json!({"scenario_id":"wa-cnc","version":1}),
    )
    .await;
    let run = &opened["run_id"];
    assert!(run.is_string(), "{opened}");
    assert!(opened["scenario_fingerprint"].as_str().is_some());
    let advance = |minute| json!({"run_id":run,"target_minute":minute});
    for minute in 1..=180 {
        let receipt = call(&host, "advance_to", advance(minute)).await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let inspection = call(&control, "inspect_run", json!({"run_id":run})).await;
    assert_eq!(inspection["replay_verified"], true, "{inspection}");
    let topology = &inspection["definition"]["production_flow"];
    assert_eq!(topology["workshops"], json!(["W-A"]));
    let devices = topology["devices"].as_array().unwrap();
    for (center, count) in [
        ("WA-VMC", 10),
        ("WA-HMC", 6),
        ("WA-TURN", 6),
        ("WA-5AX", 2),
        ("WA-ASM", 1),
        ("WA-QA", 1),
    ] {
        assert_eq!(
            devices
                .iter()
                .filter(|device| device["work_center"] == center)
                .count(),
            count,
            "{center}"
        );
    }
    assert_eq!(devices.len(), 26);
    let orders = business(&reader, run, "list_work_orders", json!({})).await;
    let arrivals: Vec<_> = orders["orders"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|order| {
            order["work_order"]
                .as_str()
                .unwrap()
                .starts_with("ARRIVAL-")
        })
        .collect();
    for status in ["planned", "running", "complete"] {
        assert!(
            arrivals.iter().any(|order| order["status"] == status),
            "{status}: {orders}"
        );
    }

    let first = business(
        &reader,
        run,
        "mes_status",
        json!({"work_order":"ARRIVAL-1"}),
    )
    .await;
    assert_eq!(first["state"]["assigned_devices"]["0"], "VMC-01", "{first}");
    assert_eq!(
        first["state"]["assigned_devices"]["1"], "ASM-FIXTURE-01",
        "{first}"
    );
    assert_eq!(
        first["state"]["assigned_devices"]["2"], "QA-BENCH-01",
        "{first}"
    );
    let lot = business(&reader, run, "get_lot", json!({"lot_id":"FG-ARRIVAL-1"})).await;
    assert_eq!(lot["lot"]["work_order"], "ARRIVAL-1", "{lot}");
    assert_eq!(lot["lot"]["serial_numbers"].as_array().unwrap().len(), 10);

    let second = call(
        &host,
        "open_scenario",
        json!({"scenario_id":"wa-cnc","version":1}),
    )
    .await;
    assert_eq!(
        second["scenario_fingerprint"],
        opened["scenario_fingerprint"]
    );
    assert_eq!(
        call(&reader, "get_run", json!({"run_id":second["run_id"]})).await["clock"],
        0
    );
}

#[tokio::test]
async fn p25_21_open_preheat_snapshot_creates_isolated_replayable_runs() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("snapshot-forks.sqlite");
    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (peer, _peer_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let source = open(&host, "wa-cnc").await;
    let advance = async |run: &Value, minute| {
        let result = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(result["committed_minute"], minute, "{result}");
    };
    for minute in 1..=170 {
        advance(&source, minute).await;
    }
    let current = call(&host, "get_run", json!({"run_id":source})).await;
    let priority = call(
        &host,
        "call_tool",
        json!({"run_id":source,"name":"set_dispatch_priority",
        "authorization_ref":"source-approval","arguments":{"work_order":"WO-1","priority":4,
            "expected_cursor":current["cursor"],"idempotency_key":"source-priority"}}),
    )
    .await;
    assert_eq!(priority["ok"], true, "{priority}");

    let save = async |run: &Value, key| {
        let state = call(&host, "get_run", json!({"run_id":run})).await;
        let saved = call(
            &host,
            "save_snapshot",
            json!({"run_id":run,
            "expected_committed_minute":state["clock"],"expected_business_cursor":state["cursor"],
            "expected_event_cursor":state["event_cursor"],"idempotency_key":key}),
        )
        .await;
        assert_eq!(saved["ok"], true, "{saved}");
        saved
    };
    let origin = save(&source, "preheat").await;
    let fork_args = |key| json!({"snapshot_id":origin["snapshot_id"],"idempotency_key":key});
    let new_run = "open_from_snapshot";
    assert!(
        host.list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == new_run)
    );
    assert!(
        !reader
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == new_run)
    );
    assert_eq!(
        call(&reader, new_run, fork_args("hidden")).await["code"],
        "UNKNOWN_TOOL"
    );
    for minute in 171..=180 {
        advance(&source, minute).await;
    }
    let continued = save(&source, "later").await;

    let (first, duplicate) = tokio::join!(
        call(&host, new_run, fork_args("fork-a")),
        call(&peer, new_run, fork_args("fork-a"))
    );
    assert_eq!(first, duplicate);
    assert_eq!(first["ok"], true, "{first}");
    let a = &first["run_id"];
    let second = call(&host, new_run, fork_args("fork-b")).await;
    let b = &second["run_id"];
    assert!(a.is_string() && b.is_string());
    assert_ne!(a, b);
    assert_ne!(a, &source);
    for field in [
        "committed_minute",
        "event_cursor",
        "business_cursor",
        "scenario_fingerprint",
    ] {
        assert_eq!(first[field], origin[field], "{field}");
        assert_eq!(second[field], origin[field], "{field}");
    }
    let changed = call(
        &host,
        new_run,
        json!({"snapshot_id":continued["snapshot_id"],
        "idempotency_key":"fork-a"}),
    )
    .await;
    assert_eq!(changed["code"], "IDEMPOTENCY_CONFLICT", "{changed}");

    let old_receipt = json!({"idempotency_key":"source-priority"});
    assert_eq!(
        business(&reader, &source, "get_command_result", old_receipt.clone()).await["ok"],
        true
    );
    assert_eq!(
        business(&reader, a, "get_command_result", old_receipt).await["code"],
        "COMMAND_RESULT_NOT_FOUND"
    );
    assert_eq!(
        call(&host, "advance_to", json!({"run_id":a,"target_minute":170})).await["code"],
        "TARGET_MINUTE_CONFLICT"
    );
    let lot = business(&reader, a, "get_lot", json!({"lot_id":"FG-ARRIVAL-1"})).await;
    assert_eq!(lot["lot"]["work_order"], "ARRIVAL-1", "{lot}");
    for minute in 171..=180 {
        advance(a, minute).await;
    }
    let resumed = save(a, "continued-from-fork").await;
    let payload = |id: &Value| {
        let conn = rusqlite::Connection::open(&db).unwrap();
        let text: String = conn
            .query_row(
                "SELECT payload FROM scenario_run_snapshots WHERE id=?1",
                [id.as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str::<Value>(&text).unwrap()
    };
    assert_eq!(
        payload(&continued["snapshot_id"]),
        payload(&resumed["snapshot_id"])
    );
    assert_eq!(
        call(&reader, "get_run", json!({"run_id":b})).await["clock"],
        170
    );

    peer.cancel().await.unwrap();
    let (reopened, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    assert_eq!(call(&reopened, new_run, fork_args("fork-a")).await, first);
}

fn wa_device_fault_definition(scenario_id: &str) -> Value {
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["scenario_id"] = json!(scenario_id);
    definition["model_parameters"] = json!({"asset":"VMC-01","alarm_mean_minutes":45,
        "stop_on_alarm":true,"repair_mean_minutes":0.001});
    definition["manufacturing"]["equipment_events"] = json!(true);
    definition["manufacturing"]["machining_duration_minutes"] = json!(4);
    definition["event_rules"][0]["delay"] =
        json!({"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2});
    definition["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("request_maintenance"));
    definition
}

#[tokio::test]
async fn p25_22_cnc_fault_and_repair_follow_configured_device() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("wa-device-fault.sqlite");
    let mut definition = wa_device_fault_definition("wa-device-fault");
    let registered = register_definition(&db, definition.clone());
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    definition["version"] = json!(2);
    definition["model_parameters"]["asset"] = json!("MISSING");
    assert!(!register_definition(&db, definition).status.success());

    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let (control, _control_child) = connect_options(&db, "0", true, true).await;
    let run = open(&host, "wa-device-fault").await;
    let advance = async |minute| {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
        receipt
    };
    for minute in 1..=7 {
        advance(minute).await;
    }
    let first = json!({"work_order":"ARRIVAL-1","operation":"machining"});
    let second = json!({"work_order":"ARRIVAL-2","operation":"machining"});
    let stopped = business(&reader, &run, "get_operation", first.clone()).await;
    assert_eq!(
        stopped["operation"]["blocking"], "EQUIPMENT_UNAVAILABLE",
        "{stopped}"
    );
    let healthy = business(&reader, &run, "get_operation", second.clone()).await;
    assert_eq!(healthy["operation"]["status"], "running", "{healthy}");
    assert!(healthy["operation"]["blocking"].is_null(), "{healthy}");
    let at_eight = advance(8).await;
    let completed = business(&reader, &run, "get_operation", second).await;
    assert_eq!(completed["operation"]["status"], "completed", "{completed}");

    let repair = |asset| {
        json!({"run_id":run,"name":"request_maintenance",
        "authorization_ref":"approve-vmc-repair","arguments":{"asset":asset,
        "expected_cursor":at_eight["business_cursor"],"idempotency_key":"repair"}})
    };
    let wrong = call(&host, "call_tool", repair("VMC-02")).await;
    assert_eq!(wrong["code"], "ASSET_NOT_FOUND", "{wrong}");
    let accepted = call(&host, "call_tool", repair("VMC-01")).await;
    assert_eq!(accepted["asset"], "VMC-01", "{accepted}");
    assert_eq!(accepted["status"], "maintenance_requested", "{accepted}");
    assert_eq!(call(&host, "call_tool", repair("VMC-01")).await, accepted);
    advance(9).await;
    let recovered = business(&reader, &run, "get_operation", first.clone()).await;
    assert!(recovered["operation"]["blocking"].is_null(), "{recovered}");
    advance(10).await;
    let finished = business(&reader, &run, "get_operation", first).await;
    assert_eq!(finished["operation"]["status"], "completed", "{finished}");

    let events = call(&reader, "read_events", json!({"run_id":run,"limit":100})).await;
    let events = events["events"].as_array().unwrap();
    for kind in [
        "cnc_equipment_stopped",
        "cnc_repair_started",
        "cnc_repair_completed",
    ] {
        let matching: Vec<_> = events
            .iter()
            .filter(|event| event["kind"] == kind)
            .collect();
        assert_eq!(matching.len(), 1, "{kind}: {events:?}");
        assert_eq!(matching[0]["payload"]["asset"], "VMC-01");
    }
    let inspection = call(&control, "inspect_run", json!({"run_id":run})).await;
    assert_eq!(inspection["replay_verified"], true, "{inspection}");
}

#[tokio::test]
async fn p25_23_host_resets_preheat_or_base_as_independent_runs() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("reset.sqlite");
    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (peer, _peer_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let source = open(&host, "wa-cnc").await;
    let base_tool = "open_from_base";
    let args = json!({"run_id":source,"idempotency_key":"reset-base"});
    assert!(
        host.list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == base_tool)
    );
    assert!(
        !reader
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == base_tool)
    );
    assert_eq!(
        call(&reader, base_tool, args.clone()).await["code"],
        "UNKNOWN_TOOL"
    );

    for minute in 1..=13 {
        let result = call(
            &host,
            "advance_to",
            json!({"run_id":source,"target_minute":minute}),
        )
        .await;
        assert_eq!(result["committed_minute"], minute, "{result}");
    }
    let preheat = call(&host, "get_run", json!({"run_id":source})).await;
    let saved = call(&host, "save_snapshot", json!({"run_id":source,
        "expected_committed_minute":preheat["clock"],"expected_event_cursor":preheat["event_cursor"],
        "expected_business_cursor":preheat["cursor"],"idempotency_key":"save-preheat"})).await;
    assert_eq!(saved["ok"], true, "{saved}");
    let approval = call(
        &host,
        "call_tool",
        json!({"run_id":source,
        "name":"set_dispatch_priority","authorization_ref":"approved-priority",
        "arguments":{"work_order":"WO-1","priority":4,"expected_cursor":preheat["cursor"],
        "idempotency_key":"source-priority"}}),
    )
    .await;
    assert_eq!(approval["ok"], true, "{approval}");

    let warm = call(
        &host,
        "open_from_snapshot",
        json!({"snapshot_id":saved["snapshot_id"],
        "idempotency_key":"reset-preheat"}),
    )
    .await;
    let (base, duplicate) = tokio::join!(
        call(&host, base_tool, args.clone()),
        call(&peer, base_tool, args.clone())
    );
    assert_eq!(base["ok"], true, "{base}");
    assert_eq!(base, duplicate);
    assert_ne!(base["run_id"], source);
    assert_ne!(base["run_id"], warm["run_id"]);
    assert_eq!(base["source_run_id"], source);
    for key in ["committed_minute", "event_cursor", "business_cursor"] {
        assert_eq!(base[key], 0);
        assert_eq!(warm[key], saved[key]);
    }
    for result in [&base, &warm] {
        assert_eq!(
            result["scenario_fingerprint"],
            preheat["scenario_fingerprint"]
        );
        assert!(result.get("seed").is_none());
    }
    let warm_arrival = business(
        &reader,
        &warm["run_id"],
        "get_work_order",
        json!({"work_order":"ARRIVAL-1"}),
    )
    .await;
    let base_arrival = business(
        &reader,
        &base["run_id"],
        "get_work_order",
        json!({"work_order":"ARRIVAL-1"}),
    )
    .await;
    assert_eq!(warm_arrival["ok"], true, "{warm_arrival}");
    assert_eq!(
        base_arrival["code"], "WORK_ORDER_NOT_FOUND",
        "{base_arrival}"
    );
    let original = call(&host, "get_run", json!({"run_id":source})).await;
    assert_eq!(original["clock"], preheat["clock"]);
    assert_eq!(original["cursor"], approval["cursor"]);

    let wrong_source = call(
        &host,
        base_tool,
        json!({"run_id":base["run_id"],
        "idempotency_key":"reset-base"}),
    )
    .await;
    assert_eq!(wrong_source["code"], "IDEMPOTENCY_CONFLICT");
    let changed_seed = call(
        &host,
        base_tool,
        json!({"run_id":source,"seed":7,
        "idempotency_key":"reset-base"}),
    )
    .await;
    assert_eq!(changed_seed["code"], "IDEMPOTENCY_CONFLICT");
    let reseeded = call(
        &host,
        base_tool,
        json!({"run_id":source,"seed":7,
        "idempotency_key":"reset-new-seed"}),
    )
    .await;
    assert_eq!(reseeded["ok"], true, "{reseeded}");
    assert_eq!(
        reseeded["scenario_fingerprint"],
        base["scenario_fingerprint"]
    );

    peer.cancel().await.unwrap();
    let (reopened, _child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    assert_eq!(call(&reopened, base_tool, args).await, base);

    let settings_db = directory.path().join("site-settings.sqlite");
    let mut editor = Command::new(acceptance_binary());
    editor
        .args([
            "settings-stdio",
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
            "--db",
        ])
        .arg(&settings_db);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(editor).unwrap())
            .await
            .unwrap();
    let mut production = Command::new(acceptance_binary());
    production
        .args(["stdio", "--world-execute", "--db"])
        .arg(&db)
        .args(["--production-site", "SITE-A", "--production-settings-db"])
        .arg(&settings_db);
    let bound =
        ().serve(rmcp::transport::TokioChildProcess::new(production).unwrap())
            .await
            .unwrap();
    let open_site = json!({"scenario_id":"cnc","version":11});
    let old = call(&bound, "open_scenario", open_site.clone()).await;
    assert_eq!(old["settings_version"], 1, "{old}");
    assert_eq!(
        call(
            &bound,
            base_tool,
            json!({"run_id":source,
        "idempotency_key":"unbound-from-site"})
        )
        .await["code"],
        "RUN_NOT_FOUND"
    );
    assert_eq!(
        call(
            &host,
            base_tool,
            json!({"run_id":old["run_id"],
        "idempotency_key":"site-from-unbound"})
        )
        .await["code"],
        "RUN_NOT_FOUND"
    );

    let candidate = json!({"draft_id":"NIGHT","base_version":1,"idempotency_key":"draft",
        "work_centers":[{"work_center":"MACH-01","active":true},{"work_center":"CELL-A","active":true},
            {"work_center":"CELL-B","active":false}],
        "shifts":[{"shift_id":"MACH-NIGHT","work_center":"MACH-01","start_local":"22:00","end_local":"06:00"},
            {"shift_id":"CELL-NIGHT","work_center":"CELL-A","start_local":"22:00","end_local":"06:00"}]});
    assert_eq!(
        call(&settings, "create_mes_settings_draft", candidate).await["ok"],
        true
    );
    let preview = call(
        &settings,
        "preview_mes_settings_draft",
        json!({"draft_id":"NIGHT"}),
    )
    .await;
    let activated = call(&settings, "activate_mes_settings_draft", json!({"draft_id":"NIGHT",
        "idempotency_key":"activate","reason":"Night shift","candidate_fingerprint":preview["candidate_fingerprint"]})).await;
    assert_eq!(activated["active_version"], 2, "{activated}");

    let site_reset = call(
        &bound,
        base_tool,
        json!({"run_id":old["run_id"],
        "idempotency_key":"reset-base"}),
    )
    .await;
    assert_eq!(
        site_reset["scenario_fingerprint"],
        old["scenario_fingerprint"]
    );
    let restored = call(&bound, "get_run", json!({"run_id":site_reset["run_id"]})).await;
    assert_eq!(restored["settings_version"], 1, "{restored}");
    let latest = call(&bound, "open_scenario", open_site).await;
    assert_eq!(latest["settings_version"], 2, "{latest}");
    assert_ne!(
        latest["scenario_fingerprint"],
        restored["scenario_fingerprint"]
    );
}

#[tokio::test]
async fn p25_24_wb_layout_validates_serial_parallel_and_linked_lines() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("wb-layout.sqlite");
    let layout: Value =
        serde_json::from_str(include_str!("../fixtures/wb-cnc-layout.json")).unwrap();
    let lines = layout["lines"].as_array().unwrap();
    let centers = layout["work_centers"].as_array().unwrap();
    let devices = layout["devices"].as_array().unwrap();
    let buffers = layout["buffers"].as_array().unwrap();
    let links = layout["links"].as_array().unwrap();
    let linked = |from: &str, to: &str| {
        links
            .iter()
            .any(|edge| edge["from"] == from && edge["to"] == to)
    };

    assert_eq!(lines.len(), 12);
    assert_eq!(centers.len(), 72);
    for (family, count) in [
        ("BLOCK", 3),
        ("HEAD", 3),
        ("CRANK-ROUGH", 2),
        ("CRANK-FINISH", 2),
        ("GEAR", 2),
    ] {
        assert_eq!(
            lines
                .iter()
                .filter(|line| line["id"].as_str().unwrap().starts_with(family))
                .count(),
            count
        );
    }
    for line in lines {
        let line = line["id"].as_str().unwrap();
        for step in 1..=6 {
            let center = format!("{line}-OP{:02}", step * 10);
            assert!(
                centers
                    .iter()
                    .any(|row| row["id"] == center && row["line"] == line)
            );
            let cell_count = devices
                .iter()
                .filter(|device| device["work_center"] == center)
                .count();
            assert_eq!(cell_count, if step == 3 { 2 } else { 1 });
            if step < 6 {
                let buffer = format!("{center}-BUF");
                let next = format!("{line}-OP{:02}", (step + 1) * 10);
                assert!(linked(&center, &buffer) && linked(&buffer, &next));
            }
        }
    }
    for n in 1..=2 {
        let buffer = format!("CRANK-TRANSFER-{n:02}");
        assert!(
            buffers
                .iter()
                .any(|row| row["id"] == buffer && row["capacity"] == 20),
            "missing inter-line buffer {buffer}"
        );
        assert!(linked(&format!("CRANK-ROUGH-{n:02}-OP60"), &buffer));
        assert!(linked(&buffer, &format!("CRANK-FINISH-{n:02}-OP10")));
    }

    let definition = json!({"scenario_id":"wb-layout-check","version":1,"title":"CNC line layout",
        "model":"cnc_wear","model_parameters":{"alarm_enabled":false},
        "work_orders":["WO-1"],"materials":{},"capabilities":["get_work_order"],
        "production_flow":layout});
    let register = |candidate| {
        let result = register_definition(&db, candidate);
        (
            result.status.success(),
            String::from_utf8_lossy(&result.stderr).into_owned(),
        )
    };
    let (ok, error) = register(definition.clone());
    assert!(ok, "{error}");
    let mut updated = definition.clone();
    updated["version"] = json!(2);
    let buffer = updated["production_flow"]["buffers"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap();
    assert_eq!(buffer["id"], "CRANK-TRANSFER-02");
    buffer["capacity"] = json!(25);
    let (ok, error) = register(updated);
    assert!(ok, "{error}");

    let mut invalid = definition;
    invalid["version"] = json!(3);
    invalid["production_flow"]["buffers"]
        .as_array_mut()
        .unwrap()
        .pop();
    let (ok, error) = register(invalid);
    assert!(!ok && error.contains("CRANK-TRANSFER-02"), "{error}");

    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let (control, _control_child) = connect_options(&db, "0", true, true).await;
    let open = async |version| {
        let result = call(
            &host,
            "open_scenario",
            json!({"scenario_id":"wb-layout-check","version":version}),
        )
        .await;
        assert_eq!(result["ok"], true, "{result}");
        result
    };
    let run = open(1).await;
    assert_eq!(
        open(1).await["scenario_fingerprint"],
        run["scenario_fingerprint"]
    );
    assert_ne!(
        open(2).await["scenario_fingerprint"],
        run["scenario_fingerprint"]
    );
    let snapshot = call(&control, "inspect_run", json!({"run_id":run["run_id"]})).await;
    assert_eq!(snapshot["definition"]["production_flow"], layout);
    let public = call(&reader, "get_run", json!({"run_id":run["run_id"]})).await;
    assert_eq!(public["ok"], true);
    assert!(public.get("production_flow").is_none());
    assert!(public.get("scenario_fingerprint").is_none());
}

// Give the default W-A route its six required centers before creating a site-bound run.
async fn configure_wa_site_a(settings_db: &str) {
    let definition: Value = serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    let centers: Vec<_> = definition["production_flow"]["work_centers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|center| center["id"].as_str().unwrap())
        .collect();
    configure_site_a(settings_db, &centers).await;
}

async fn configure_site_a(settings_db: &str, centers: &[&str]) {
    configure_site_a_with_receipt_policy(settings_db, centers, None).await;
}

async fn configure_site_a_with_receipt_policy(
    settings_db: &str,
    centers: &[&str],
    inspection: Option<bool>,
) {
    let mut editor = Command::new(acceptance_binary());
    editor.args([
        "settings-stdio",
        "--site",
        "SITE-A",
        "--draft-tools",
        "--activation-actor",
        "planner",
        "--db",
        settings_db,
    ]);
    let settings =
        ().serve(rmcp::transport::TokioChildProcess::new(editor).unwrap())
            .await
            .unwrap();
    let centers: Vec<_> = centers
        .iter()
        .map(|center| json!({"work_center":center,"active":true}))
        .collect();
    let shifts: Vec<_> = centers
        .iter()
        .enumerate()
        .map(|(index, center)| {
            json!({"shift_id":format!("SHIFT-{index}"),
            "work_center":center["work_center"],"start_local":"00:00","end_local":"23:59"})
        })
        .collect();
    let mut arguments = json!({
        "draft_id":"WA-READ", "base_version":1,"idempotency_key":"wa-read",
        "work_centers":centers,"shifts":shifts
    });
    if let Some(inspection) = inspection {
        arguments["default_receipt_inspection"] = json!(inspection);
    }
    let draft = call(&settings, "create_mes_settings_draft", arguments).await;
    assert_eq!(draft["ok"], true, "{draft}");
    let preview = call(
        &settings,
        "preview_mes_settings_draft",
        json!({"draft_id":"WA-READ"}),
    )
    .await;
    let activated = call(
        &settings,
        "activate_mes_settings_draft",
        json!({
            "draft_id":"WA-READ","idempotency_key":"wa-read-activate",
            "reason":"W-A acceptance settings","candidate_fingerprint":preview["candidate_fingerprint"]
        }),
    )
    .await;
    assert_eq!(activated["ok"], true, "{activated}");
}

#[tokio::test]
async fn p25_25_read_only_trend_is_scoped_to_the_bound_run() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("runs.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings_db = settings_path.to_str().unwrap();
    configure_wa_site_a(settings_db).await;

    let (host, _host_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings_db,
        ],
    )
    .await;
    let open = json!({"scenario_id":"wa-cnc","version":1});
    let source = call(&host, "open_scenario", open.clone()).await;
    assert_eq!(source["ok"], true, "{source}");
    let run = source["run_id"].as_str().unwrap();
    let second = call(&host, "open_scenario", open).await;
    assert_eq!(second["ok"], true, "{second}");
    let (other_site, _other_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-B",
            "--production-settings-db",
            settings_db,
        ],
    )
    .await;
    let foreign = call(
        &other_site,
        "open_scenario",
        json!({"scenario_id":"cnc","version":3}),
    )
    .await;
    assert_eq!(foreign["ok"], true, "{foreign}");
    for minute in 1..=180 {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }

    let tool = "read_production_trend";
    let args = json!({"run_id":run,"after_minute":175,"limit":2});
    let (legacy, _legacy_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings_db,
        ],
    )
    .await;
    assert!(
        !legacy
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|item| item.name == tool)
    );
    assert_eq!(
        call(&legacy, tool, args.clone()).await["code"],
        "UNKNOWN_TOOL"
    );
    let legacy_search = call(&legacy, "search_tools", json!({"run_id":run,"query":tool})).await;
    assert_eq!(legacy_search["tools"], json!([]));
    let legacy_description =
        call(&legacy, "describe_tool", json!({"run_id":run,"name":tool})).await;
    assert_eq!(legacy_description["code"], "UNKNOWN_TOOL");
    let legacy_missing = business(
        &legacy,
        &json!("missing-run"),
        tool,
        json!({"after_minute":0}),
    )
    .await;
    assert_eq!(legacy_missing["code"], "RUN_NOT_FOUND");
    let (reader, _reader_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings_db,
            "--world-read-run",
            run,
        ],
    )
    .await;
    let listed = reader.list_all_tools().await.unwrap();
    let direct_spec = listed.iter().find(|item| item.name == tool).unwrap();
    for field in ["run_id", "after_minute", "limit"] {
        assert!(direct_spec.input_schema["properties"].get(field).is_some());
    }
    assert_eq!(
        direct_spec.input_schema["properties"]
            .as_object()
            .unwrap()
            .len(),
        3
    );
    assert!(!listed.iter().any(|item| item.name == "advance_to"));
    let found = call(
        &reader,
        "search_tools",
        json!({"run_id":run,"query":"产出","effect":"read"}),
    )
    .await;
    assert!(
        found["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == tool),
        "{found}"
    );
    let described = call(&reader, "describe_tool", json!({"run_id":run,"name":tool})).await;
    assert_eq!(described["tool"]["effect"], "read", "{described}");
    assert_eq!(
        described["tool"]["input"]["required"],
        json!(["after_minute"])
    );
    let before = call(&host, "get_run", json!({"run_id":run})).await;
    let result = call(&reader, tool, args.clone()).await;
    assert_eq!(result, call(&host, tool, args).await);
    assert_eq!(
        result,
        json!({"ok":true,"run_id":run,"committed_minute":180,
        "next_after_minute":177,"has_more":true,"trend":{"series":[{"key":"good_output_cum",
        "label":"累计合格产出","unit":"件","points":[[176,20],[177,20]]}]}})
    );
    assert_eq!(
        business(
            &reader,
            &json!(run),
            tool,
            json!({"after_minute":175,"limit":2})
        )
        .await,
        result
    );
    for forbidden in [&second["run_id"], &foreign["run_id"], &json!("missing-run")] {
        let direct = call(&reader, tool, json!({"run_id":forbidden,"after_minute":0})).await;
        let search = call(
            &reader,
            "search_tools",
            json!({"run_id":forbidden,"query":tool}),
        )
        .await;
        let describe = call(
            &reader,
            "describe_tool",
            json!({"run_id":forbidden,"name":tool}),
        )
        .await;
        let wrapped = business(&reader, forbidden, tool, json!({"after_minute":0})).await;
        for response in [direct, search, describe, wrapped] {
            assert_eq!(
                response,
                json!({"ok":false,"code":"RUN_NOT_FOUND","field":"run_id"})
            );
        }
    }
    let override_attempt = business(
        &reader,
        &json!(run),
        tool,
        json!({"after_minute":0,"run_id":second["run_id"]}),
    )
    .await;
    assert_eq!(override_attempt["code"], "INVALID_ARGUMENT");
    assert_eq!(
        call(
            &reader,
            "advance_to",
            json!({"run_id":run,"target_minute":181})
        )
        .await["code"],
        "UNKNOWN_TOOL"
    );
    assert_eq!(
        call(&reader, "close_run", json!({"run_id":run})).await["code"],
        "ACCESS_DENIED"
    );
    assert_eq!(
        business(&reader, &json!(run), "release_order", json!({})).await["code"],
        "ACCESS_DENIED"
    );
    assert_eq!(call(&host, "get_run", json!({"run_id":run})).await, before);

    let (unassigned_host, _unassigned_child) =
        connect_with_flags(&db, "0", &["--world-execute"]).await;
    let unassigned = call(
        &unassigned_host,
        "open_scenario",
        json!({"scenario_id":"cnc","version":3}),
    )
    .await;
    assert_eq!(unassigned["ok"], true, "{unassigned}");
    // Invalid startup bindings fail before the process advertises any tools.
    for (site, invalid_run) in [
        ("SITE-B", run),
        ("SITE-A", "missing-run"),
        ("SITE-A", unassigned["run_id"].as_str().unwrap()),
    ] {
        let invalid = Command::new(acceptance_binary())
            .args(["stdio", "--world-read-only", "--db"])
            .arg(&db)
            .args([
                "--production-site",
                site,
                "--production-settings-db",
                settings_db,
                "--world-read-run",
                invalid_run,
            ])
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(!invalid.status.success());
        assert!(String::from_utf8_lossy(&invalid.stderr).contains("Cannot bind read channel"));
    }

    let closed = call(&host, "close_run", json!({"run_id":run})).await;
    assert_eq!(closed["ok"], true, "{closed}");
    assert_eq!(
        call(&reader, "describe_tool", json!({"run_id":run,"name":tool})).await,
        described
    );
    let found = call(
        &reader,
        "search_tools",
        json!({"run_id":run,"query":"产出"}),
    )
    .await;
    assert_eq!(found["tools"].as_array().unwrap().len(), 1, "{found}");
    assert_eq!(found["tools"][0]["name"], tool);
    assert_eq!(
        call(
            &reader,
            tool,
            json!({"run_id":run,"after_minute":175,"limit":2})
        )
        .await,
        result
    );
    let legacy_closed = business(&legacy, &json!(run), tool, json!({"after_minute":0})).await;
    assert_eq!(legacy_closed["code"], "RUN_CLOSED");
}

#[tokio::test]
async fn p25_26_host_starts_two_seeded_wa_runs_with_separate_readers() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("seeded-runs.sqlite");
    let settings = directory.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let (host, _host_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let rejected = call(
        &host,
        "open_scenario",
        json!({"scenario_id":"wa-cnc","version":1,"seed":43}),
    )
    .await;
    assert_eq!(rejected["code"], "INVALID_ARGUMENT");
    let source = call(
        &host,
        "open_scenario",
        json!({"scenario_id":"wa-cnc","version":1}),
    )
    .await;
    assert_eq!(source["ok"], true, "{source}");

    // The seed is set on a new run through the trusted host, never on the read connection.
    let seeded = |key| json!({"run_id":source["run_id"],"seed":43,"idempotency_key":key});
    let left = call(&host, "open_from_base", seeded("wa-seeded-left")).await;
    let right = call(&host, "open_from_base", seeded("wa-seeded-right")).await;
    let repeated = call(&host, "open_from_base", seeded("wa-seeded-left")).await;
    assert_eq!(left, repeated);
    for opened in [&left, &right] {
        assert_eq!(opened["ok"], true, "{opened}");
        assert_eq!(opened["committed_minute"], 0);
        assert_eq!(
            opened["scenario_fingerprint"],
            source["scenario_fingerprint"]
        );
        assert!(
            opened["scenario_fingerprint"]
                .as_str()
                .unwrap()
                .starts_with("factory-v1:sha256:")
        );
    }
    let run_left = left["run_id"].as_str().unwrap();
    let run_right = right["run_id"].as_str().unwrap();
    assert_ne!(run_left, run_right);
    assert_ne!(left["run_id"], source["run_id"]);
    assert_ne!(right["run_id"], source["run_id"]);

    let db = db.as_path();
    let open_reader = |run| async move {
        connect_with_flags(
            db,
            "0",
            &[
                "--world-read-only",
                "--world-read-run",
                run,
                "--production-site",
                "SITE-A",
                "--production-settings-db",
                settings,
            ],
        )
        .await
    };
    let (control, _control_child) = connect_with_flags(
        db,
        "0",
        &[
            "--scenario-tools",
            "--control-tools",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    // Check the stored seed through the private test control channel.
    for run in [run_left, run_right] {
        let inspected = call(&control, "inspect_run", json!({"run_id":run})).await;
        assert_eq!(inspected["seed"], "43", "{inspected}");
    }

    let (left_reader, _left_child) = open_reader(run_left).await;
    let (right_reader, _right_child) = open_reader(run_right).await;

    for minute in 1..=180 {
        // Both runs are independently advanced, with the same committed horizon.
        for run in [run_left, run_right] {
            let advanced = call(
                &host,
                "advance_to",
                json!({"run_id":run,"target_minute":minute}),
            )
            .await;
            assert_eq!(advanced["committed_minute"], minute, "{advanced}");
        }
    }
    let mut left_clock = call(&left_reader, "get_run", json!({"run_id":run_left})).await;
    let mut right_clock = call(&right_reader, "get_run", json!({"run_id":run_right})).await;
    for clock in [&mut left_clock, &mut right_clock] {
        assert_eq!(clock["ok"], true, "{clock}");
        assert_eq!(clock["clock"], 180);
        assert_eq!(clock["scenario_id"], "wa-cnc");
        assert_eq!(clock["version"], 1);
        for private in ["seed", "scenario_fingerprint", "diagnosis", "fixture"] {
            assert!(clock.get(private).is_none(), "{clock}");
        }
        clock.as_object_mut().unwrap().remove("run_id");
    }
    assert_eq!(left_clock, right_clock);

    let mut left_trend = call(
        &left_reader,
        "read_production_trend",
        json!({"run_id":run_left,"after_minute":175}),
    )
    .await;
    let mut right_trend = call(
        &right_reader,
        "read_production_trend",
        json!({"run_id":run_right,"after_minute":175}),
    )
    .await;
    for trend in [&mut left_trend, &mut right_trend] {
        assert_eq!(trend["ok"], true, "{trend}");
        assert_eq!(trend["committed_minute"], 180);
        assert_eq!(trend["trend"]["series"][0]["points"][4], json!([180, 20]));
        trend.as_object_mut().unwrap().remove("run_id");
    }
    assert_eq!(left_trend, right_trend);

    for (reader, forbidden) in [(&left_reader, run_right), (&right_reader, run_left)] {
        let rejected = call(reader, "get_run", json!({"run_id":forbidden})).await;
        assert_eq!(rejected["code"], "RUN_NOT_FOUND");
        let rejected = call(
            reader,
            "read_production_trend",
            json!({"run_id":forbidden,"after_minute":0}),
        )
        .await;
        assert_eq!(rejected["code"], "RUN_NOT_FOUND");
    }
}

#[tokio::test]
async fn p25_27_wa_repair_comparison_replays_from_one_snapshot() {
    const SNAPSHOT_MINUTE: u64 = 8;
    const END_MINUTE: u64 = 10;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("wa-repair-comparison.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let scenario = "wa-repair-comparison";
    let registered = register_definition(&db, wa_device_fault_definition(scenario));
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let (host, _host_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let source = open(&host, scenario).await;
    let advance = async |run: &Value, minute: u64| {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    };
    for minute in 1..=SNAPSHOT_MINUTE {
        advance(&source, minute).await;
    }

    let state = call(&host, "get_run", json!({"run_id":source})).await;
    let snapshot = call(&host, "save_snapshot", json!({
        "run_id":source,"expected_committed_minute":state["clock"],
        "expected_event_cursor":state["event_cursor"],"expected_business_cursor":state["cursor"],
        "idempotency_key":"repair-comparison-source"
    })).await;
    assert_eq!(snapshot["ok"], true, "{snapshot}");

    let compare = async |iteration| {
        let mut runs = Vec::new();
        let mut readers = Vec::new();
        for label in ["repair", "untreated"] {
            let forked = call(&host, "open_from_snapshot", json!({
                "snapshot_id":snapshot["snapshot_id"],"idempotency_key":format!("{label}-{iteration}")
            })).await;
            assert_eq!(forked["ok"], true, "{forked}");
            for field in [
                "scenario_fingerprint",
                "committed_minute",
                "event_cursor",
                "business_cursor",
            ] {
                assert_eq!(forked[field], snapshot[field], "{field}: {forked}");
            }
            let run = forked["run_id"].as_str().expect("fork has a run ID");
            readers.push(
                connect_with_flags(
                    &db,
                    "0",
                    &[
                        "--world-read-only",
                        "--world-read-run",
                        run,
                        "--production-site",
                        "SITE-A",
                        "--production-settings-db",
                        settings,
                    ],
                )
                .await,
            );
            runs.push(forked["run_id"].clone());
        }
        assert_ne!(runs[0], runs[1]);
        let repair = call(
            &host,
            "call_tool",
            json!({
                "run_id":runs[0],"name":"request_maintenance","authorization_ref":"approved-repair",
                "arguments":{"asset":"VMC-01","expected_cursor":snapshot["business_cursor"],
                "idempotency_key":"repair-comparison-action"}
            }),
        )
        .await;
        assert_eq!(repair["status"], "maintenance_requested", "{repair}");

        let mut observations = Vec::new();
        for (index, (reader, _child)) in readers.iter().enumerate() {
            let run = &runs[index];
            for minute in SNAPSHOT_MINUTE + 1..=END_MINUTE {
                advance(run, minute).await;
            }
            // Derive downtime from the bound reader's committed events and the shared horizon.
            let page = call(reader, "read_events", json!({"run_id":run,"limit":100})).await;
            assert_eq!(page["clock"], END_MINUTE, "{page}");
            assert_eq!(page["has_more"], false, "{page}");
            let events = page["events"].as_array().expect("event page");
            let event_minute = |kind| {
                events
                    .iter()
                    .find(|event| event["kind"] == kind && event["payload"]["asset"] == "VMC-01")
                    .map(|event| event["minute"].as_u64().expect("event has a minute"))
            };
            let stop = event_minute("cnc_equipment_stopped").expect("shared fault");
            assert!(
                stop <= SNAPSHOT_MINUTE,
                "fault must predate the fork: {page}"
            );
            let completed = event_minute("cnc_repair_completed");
            assert_eq!(completed.is_some(), index == 0, "{page}");
            let blocked = business(
                reader,
                run,
                "get_operation",
                json!({"work_order":"ARRIVAL-1","operation":"machining"}),
            )
            .await;
            let independent = business(
                reader,
                run,
                "get_operation",
                json!({"work_order":"ARRIVAL-2","operation":"machining"}),
            )
            .await;
            assert_eq!(
                independent["operation"]["status"], "completed",
                "{independent}"
            );
            if index == 0 {
                assert_eq!(blocked["operation"]["status"], "completed", "{blocked}");
            } else {
                assert_eq!(
                    blocked["operation"]["blocking"], "EQUIPMENT_UNAVAILABLE",
                    "{blocked}"
                );
            }
            let wrong_run = call(reader, "read_events", json!({"run_id":runs[1 - index]})).await;
            assert_eq!(wrong_run["code"], "RUN_NOT_FOUND", "{wrong_run}");
            observations.push(json!({
                "fault_minute":stop,"repair_completed_minute":completed,
                "downtime_minutes":completed.unwrap_or(END_MINUTE) - stop,
                "target_operation_status":blocked["operation"]["status"],
                "target_operation_blocking":blocked["operation"]["blocking"],
                "other_operation_status":independent["operation"]["status"]
            }));
        }
        observations
    };
    let first = compare(1).await;
    assert_eq!(first, compare(2).await);
    assert_eq!(first[0]["fault_minute"], first[1]["fault_minute"]);
    let treated = first[0]["downtime_minutes"].as_u64().unwrap();
    let untreated = first[1]["downtime_minutes"].as_u64().unwrap();
    assert!(untreated > treated, "{first:?}");
    write_acceptance_evidence(
        "p25-27-repair-comparison.json",
        json!({
            "snapshot_minute":SNAPSHOT_MINUTE,"end_minute":END_MINUTE,"repeat_count":2,
            "repair":first[0],"untreated":first[1],"downtime_minutes_saved":untreated - treated
        }),
    );
}

#[tokio::test]
async fn p25_28_wa_replenishment_contrast() {
    const END: u64 = 20;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("replenishment-contrast.sqlite");
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["manufacturing"]["initial_stock"] = json!(0);
    definition["manufacturing"]["machining_duration_minutes"] = json!(4);
    definition["manufacturing"]["assembly_duration_minutes"] = json!(3);
    definition["manufacturing"]["automatic_inspection"]["duration_minutes"] = json!(2);
    definition["event_rules"] = json!([{
        "event":"work_order_arrival","repeat":false,
        "delay":{"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2}
    }]);
    definition["scenario_id"] = json!("wa-without-replenishment");
    assert!(
        register_definition(&db, definition.clone())
            .status
            .success()
    );
    definition["scenario_id"] = json!("wa-with-replenishment");
    definition["event_rules"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "event":"receipt_arrival","repeat":false,
            "delay":{"distribution":"uniform","min_minutes":6.1,"max_minutes":6.2}
        }));
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let observe = async |scenario, replenished| {
        let run = open(&host, scenario).await;
        let advance = async |minute| {
            let receipt = call(
                &host,
                "advance_to",
                json!({"run_id":run,"target_minute":minute}),
            )
            .await;
            assert_eq!(receipt["committed_minute"], minute, "{receipt}");
            receipt
        };
        for minute in 1..=6 {
            advance(minute).await;
        }
        let order = json!({"work_order":"ARRIVAL-1"});
        let before = business(&reader, &run, "list_operations", order.clone()).await;
        assert_eq!(
            before["operations"][0]["blocking"], "MATERIAL_SHORTAGE",
            "{before}"
        );
        let seventh = advance(7).await;
        let stock_at_receipt = business(&reader, &run, "mes_status", order.clone()).await;
        assert_eq!(advance(7).await, seventh);
        assert_eq!(
            business(&reader, &run, "mes_status", order.clone()).await,
            stock_at_receipt
        );
        let events = call(&reader, "read_events", json!({"run_id":run,"limit":100})).await;
        let receipt_minutes: Vec<_> = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "receipt_arrival")
            .map(|event| event["minute"].as_u64().unwrap())
            .collect();
        assert_eq!(
            receipt_minutes.as_slice(),
            if replenished { &[7][..] } else { &[] },
            "{events}"
        );
        for minute in 8..=END {
            advance(minute).await;
        }
        let status = business(&reader, &run, "mes_status", order).await;
        assert_eq!(status["ok"], true, "{status}");
        let ledger = status["ledger"].as_array().unwrap();
        let entries = |kind| {
            ledger
                .iter()
                .filter(|entry| entry["kind"] == kind)
                .collect::<Vec<_>>()
        };
        let expected = usize::from(replenished);
        let released = entries("work_order_release");
        let receipts = entries("receipt");
        let issues = entries("operation_material_issue");
        let output = entries("finished_output_receipt");
        assert_eq!(released.len(), expected, "{status}");
        assert_eq!(receipts.len(), expected, "{status}");
        assert_eq!(issues.len(), expected, "{status}");
        assert_eq!(output.len(), expected, "{status}");
        let sum = |rows: &[&Value], field: &str| {
            rows.iter()
                .map(|entry| entry[field].as_u64().unwrap())
                .sum::<u64>()
        };
        let received = sum(&receipts, "delta");
        let issued = sum(&issues, "quantity");
        let finished = sum(&output, "quantity");
        assert_eq!(received, (expected * 10) as u64, "{status}");
        assert_eq!(issued, received, "{status}");
        assert_eq!(finished, received, "{status}");
        assert_eq!(status["on_hand"], received - issued, "{status}");
        let trend = call(
            &host,
            "read_production_trend",
            json!({"run_id":run,"after_minute":END - 1}),
        )
        .await;
        let units = &trend["trend"]["series"][0]["points"][0][1];
        assert_eq!(units, &json!(expected * 10), "{trend}");
        json!({"blocking_before":before["operations"][0]["blocking"],"release_count":released.len(),
            "receipt_minute":receipt_minutes.first(),
            "receipt_count":receipts.len(),"issue_count":issues.len(),"output_receipt_count":output.len(),
            "received_quantity":received,"issued_quantity":issued,"finished_quantity":finished,
            "qualified_units":units,"raw_on_hand":status["on_hand"]})
    };
    let baseline = observe("wa-without-replenishment", false).await;
    let replenished = observe("wa-with-replenishment", true).await;
    write_acceptance_evidence(
        "p25-28-replenishment-contrast.json",
        json!({
            "case":"shortage_and_replenishment","origin":"mom-mcp-mock","end_minute":END,
            "baseline":baseline,"replenished":replenished
        }),
    );
}

#[tokio::test]
async fn p25_29_cnc_normal_fault_and_repair_delays_are_replayable() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("normal-faults.sqlite");
    let mut definition = wa_device_fault_definition("wa-normal-fault-timing");
    definition["model_parameters"]["alarm_delay"] = json!({
        "distribution":"truncated_normal","mean_minutes":12,
        "standard_deviation_minutes":2,"min_minutes":5
    });
    definition["model_parameters"]["repair_delay"] = json!({
        "distribution":"truncated_normal","mean_minutes":6,
        "standard_deviation_minutes":1,"min_minutes":3
    });
    assert!(
        register_definition(&db, definition.clone())
            .status
            .success()
    );
    definition["version"] = json!(2);
    definition["model_parameters"]["repair_delay"]["min_minutes"] = json!(0);
    assert!(!register_definition(&db, definition).status.success());

    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let (control, _control_child) = connect_options(&db, "0", true, true).await;
    let run = open(&host, "wa-normal-fault-timing").await;
    let (mut after, mut last_repair) = (0, 0);
    let mut outage_start = None;
    let mut delays = Vec::new();
    for minute in 1..=95 {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
        if receipt["event_cursor"] == after {
            continue;
        }
        let page = call(
            &reader,
            "read_events",
            json!({"run_id":run,"after":after,"limit":100}),
        )
        .await;
        after = receipt["event_cursor"].as_u64().unwrap();
        for event in page["events"].as_array().unwrap() {
            match event["kind"].as_str().unwrap() {
                "cnc_equipment_stopped" => {
                    assert_eq!(event["payload"]["asset"], "VMC-01");
                    assert!(minute - last_repair >= 5);
                    assert!(outage_start.replace(minute).is_none());
                    let repair = call(&host, "call_tool", json!({
                        "run_id":run,"name":"request_maintenance","authorization_ref":"approved-repair",
                        "arguments":{"asset":"VMC-01","expected_cursor":receipt["business_cursor"],
                            "idempotency_key":format!("repair-{minute}")}
                    })).await;
                    assert_eq!(repair["ok"], true, "{repair}");
                }
                "cnc_repair_completed" => {
                    let delay = minute - outage_start.take().expect("fault before restoration");
                    assert!(delay >= 3);
                    delays.push(delay);
                    last_repair = minute;
                }
                _ => {}
            }
        }
    }
    assert!(
        delays.len() >= 3 && delays.windows(2).any(|pair| pair[0] != pair[1]),
        "{delays:?}"
    );
    assert_eq!(
        call(&control, "inspect_run", json!({"run_id":run})).await["replay_verified"],
        true
    );
}

#[tokio::test]
async fn p25_30_cnc_equipment_facts_replay_across_a_shift() {
    use std::collections::{BTreeMap, BTreeSet};

    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("equipment-facts.sqlite");
    let settings = directory.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let scenario = "wa-equipment-facts";
    let mut definition = wa_device_fault_definition(scenario);
    definition["model_parameters"] = json!({"alarm_enabled":false});
    definition["manufacturing"]["initial_stock"] = json!(20);
    definition["event_rules"][0]["delay"] =
        json!({"distribution":"uniform","min_minutes":11.1,"max_minutes":11.2});
    let short_delay = json!({"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2});
    definition["equipment_facts"] = json!({"devices":{
        "VMC-01":{"component":{"id":"SPINDLE-01","wear_life_minutes":2,"repair_delay":short_delay}},
        "VMC-02":{"component":{"id":"SPINDLE-02","random_failure_delay":short_delay,"repair_delay":short_delay}},
        "VMC-03":{"changeovers":[{"from_minute":4,"to_minute":7,"from_part":"PART-A","to_part":"PART-B"}]}
    }});
    definition["analysis_plan"] =
        json!({"planned_stops":{"VMC-01":[{"from_minute":15,"to_minute":19}]}});
    let registered = register_definition(&db, definition.clone());
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    definition["version"] = json!(2);
    definition["equipment_facts"]["devices"]["MISSING"] = json!({});
    assert!(!register_definition(&db, definition).status.success());

    let host_flags = [
        "--world-execute",
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
        "--production-start",
        "2026-01-16T07:00:00Z",
    ];
    let (host, _host_child) = connect_with_flags(&db, "0", &host_flags).await;
    let base = open(&host, scenario).await;
    let seeded = async |key| {
        let opened = call(
            &host,
            "open_from_base",
            json!({
                "run_id":base,"seed":43,"idempotency_key":key
            }),
        )
        .await;
        assert_eq!(opened["ok"], true, "{opened}");
        opened["run_id"].clone()
    };
    let run = seeded("equipment-seed-a").await;
    let same_seed = seeded("equipment-seed-b").await;
    let advance = async |host: &RunningService<RoleClient, ()>, run: &Value, minute| {
        let receipt = call(
            host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
        receipt
    };
    for minute in 1..14 {
        advance(&host, &run, minute).await;
        advance(&host, &same_seed, minute).await;
    }
    let fault = advance(&host, &run, 14).await;
    advance(&host, &same_seed, 14).await;
    let (control, _control_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--scenario-tools",
            "--control-tools",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let inspect = async |id: &Value| {
        let result = call(&control, "inspect_run", json!({"run_id":id})).await;
        assert_eq!(result["replay_verified"], true, "{result}");
        result
    };
    assert_eq!(
        inspect(&run).await["replay"],
        inspect(&same_seed).await["replay"]
    );
    let repair = json!({
        "run_id":run,"name":"request_maintenance","authorization_ref":"approved-corrective-repair",
        "arguments":{"asset":"VMC-01","expected_cursor":fault["business_cursor"],"idempotency_key":"spindle-repair"}
    });
    let approved = call(&host, "call_tool", repair.clone()).await;
    assert_eq!(approved["status"], "maintenance_requested", "{approved}");
    assert_eq!(call(&host, "call_tool", repair.clone()).await, approved);
    let mut duplicate_approval = repair.clone();
    duplicate_approval["arguments"]["idempotency_key"] = json!("another-approval");
    duplicate_approval["arguments"]["expected_cursor"] = approved["cursor"].clone();
    assert_eq!(
        call(&host, "call_tool", duplicate_approval).await["code"],
        "MAINTENANCE_PENDING"
    );
    let at_fifteen = advance(&host, &run, 15).await;
    let snapshot = call(&host, "save_snapshot", json!({
        "run_id":run,"expected_committed_minute":15,"expected_event_cursor":at_fifteen["event_cursor"],
        "expected_business_cursor":at_fifteen["business_cursor"],"idempotency_key":"during-repair"
    })).await;
    assert_eq!(snapshot["ok"], true, "{snapshot}");
    host.cancel().await.unwrap();
    let (host, _host_child) = connect_with_flags(&db, "0", &host_flags).await;
    assert_eq!(call(&host, "call_tool", repair).await, approved);
    let fork = call(
        &host,
        "open_from_snapshot",
        json!({
            "snapshot_id":snapshot["snapshot_id"],"idempotency_key":"fork-during-repair"
        }),
    )
    .await;
    assert_eq!(fork["ok"], true, "{fork}");
    let fork = &fork["run_id"];

    for minute in 16..=40 {
        advance(&host, &run, minute).await;
        advance(&host, fork, minute).await;
    }
    assert_eq!(inspect(&run).await["replay"], inspect(fork).await["replay"]);

    let held = call(&host, "call_tool", json!({
        "run_id":run,"name":"hold_material","authorization_ref":"approved-material-hold",
        "arguments":{"batch":"LOT-1","reason":"quality review","idempotency_key":"hold-after-shortage"}
    })).await;
    assert_eq!(held["ok"], true, "{held}");
    for minute in 41..=480 {
        advance(&host, &run, minute).await;
    }

    let inspection = inspect(&run).await;
    let events = inspection["replay"]["timeline"]["events"]
        .as_array()
        .unwrap();
    let mut by_device = BTreeMap::<String, Vec<(u64, Value)>>::new();
    let mut states = BTreeSet::new();
    for event in events
        .iter()
        .filter(|event| event["kind"] == "equipment_state_changes")
    {
        let minute = event["minute"].as_u64().unwrap();
        for change in event["payload"]["changes"].as_array().unwrap() {
            let rows = by_device
                .entry(change["asset"].as_str().unwrap().into())
                .or_default();
            assert!(
                rows.last()
                    .is_none_or(|(start, previous)| *start < minute && previous != change)
            );
            states.insert(change["state"].as_str().unwrap());
            rows.push((minute, change.clone()));
        }
    }
    assert_eq!(
        states,
        BTreeSet::from([
            "running",
            "idle",
            "waiting_material",
            "blocked",
            "fault",
            "repair",
            "changeover",
            "planned_stop",
        ])
    );
    assert_eq!(by_device.len(), 3);
    for (device, rows) in &by_device {
        assert_eq!(rows[0].0, 0);
        let query =
            json!({"run_id":run,"equipment_id":device,"from_minute":0,"to_minute":480,"limit":100});
        let dashboard = call(&host, "read_equipment_state_intervals", query.clone()).await;
        assert_eq!(dashboard["committed_minute"], 480, "{dashboard}");
        assert!(dashboard["next_cursor"].is_null(), "{dashboard}");
        let items = dashboard["items"].as_array().unwrap();
        assert_eq!(
            items.len(),
            rows.iter().filter(|(start, _)| *start < 480).count()
        );
        let overview = call(&host, "read_equipment_overview", query).await;
        let summary = &overview["items"][0]["states"];
        let mut minutes = BTreeMap::new();
        for (index, item) in items.iter().enumerate() {
            let (start, change) = &rows[index];
            let end = rows.get(index + 1).map(|(minute, _)| *minute);
            let (state, reason) = match change["state"].as_str().unwrap() {
                "waiting_material" => ("starved", json!({"material_id":change["material"]})),
                "fault" => (
                    "fault",
                    json!({"component_id":change["component_id"],"fault_type":change["fault_type"]}),
                ),
                "changeover" => (
                    "changeover",
                    json!({"from_part":change["from_part"],"to_part":change["to_part"]}),
                ),
                state => (state, Value::Null),
            };
            assert_eq!(
                item,
                &json!({"equipment_id":device,"state":state,
                "start_minute":start,"end_minute":end,"ongoing":end.is_none(),
                "reason":reason,"reason_missing":false}),
                "{change}"
            );
            *minutes.entry(state).or_insert(0) += end.unwrap_or(480) - start;
        }
        assert_eq!(summary["unobserved_minutes"], 0, "{overview}");
        for (state, count) in summary["minutes"].as_object().unwrap() {
            assert_eq!(
                *count,
                minutes.get(state.as_str()).copied().unwrap_or(0),
                "{overview}"
            );
        }
        assert_eq!(minutes.values().sum::<u64>(), 480);
    }
    let vmc1 = &by_device["VMC-01"];
    for (minute, state) in [
        (14, "fault"),
        (15, "repair"),
        (17, "planned_stop"),
        (19, "running"),
    ] {
        assert!(
            vmc1.iter()
                .any(|(at, change)| *at == minute && change["state"] == state),
            "{vmc1:?}"
        );
    }
    let vmc3 = &by_device["VMC-03"];
    assert!(vmc3.iter().any(|(minute, change)| *minute == 4
        && change["state"] == "changeover"
        && change["from_part"] == "PART-A"
        && change["to_part"] == "PART-B"));
    assert!(vmc3.iter().any(|(_, change)| change["material"] == "LOT-1"));
    let boundaries: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "equipment_planned_stop_boundaries")
        .flat_map(|event| {
            event["payload"]["boundaries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|boundary| boundary["asset"] == "VMC-01")
                .map(move |boundary| {
                    (
                        event["minute"].as_u64().unwrap(),
                        boundary["source"].as_str().unwrap(),
                        boundary["entering"].as_bool().unwrap(),
                    )
                })
        })
        .collect();
    assert_eq!(
        boundaries,
        vec![
            (15, "planned_stop", true),
            (19, "planned_stop", false),
            (59, "off_shift", true),
            (60, "off_shift", false)
        ]
    );

    let (reader, _reader_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--world-read-run",
            run.as_str().unwrap(),
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let (legacy, _legacy_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    for connection in [&reader, &legacy] {
        let tools = connection.list_all_tools().await.unwrap();
        assert!(tools.iter().any(|tool| tool.name == "read_events"));
        assert!(
            !tools
                .iter()
                .any(|tool| matches!(tool.name.as_ref(), "inspect_run" | "intervene_run"))
        );
    }
    let read = async |reader: &RunningService<RoleClient, ()>, id: &Value| {
        call(reader, "read_events", json!({"run_id":id,"limit":100})).await
    };
    let page = read(&reader, &run).await;
    let visible = page["events"].as_array().unwrap();
    for (asset, fault_type) in [("VMC-01", "wear"), ("VMC-02", "random")] {
        let stopped = visible
            .iter()
            .find(|event| {
                event["kind"] == "cnc_equipment_stopped" && event["payload"]["asset"] == asset
            })
            .unwrap();
        assert_eq!(stopped["payload"]["fault_type"], fault_type);
        assert_eq!(stopped["payload"].as_object().unwrap().len(), 4);
    }
    let warnings: Vec<_> = visible
        .iter()
        .filter(|event| event["kind"] == "cnc_component_health_warning")
        .collect();
    // One warning per wear cycle; repair completion resets the counter (#363).
    assert_eq!(warnings.len(), 2, "{visible:?}");
    for warning in &warnings {
        assert_eq!(warning["payload"]["asset"], "VMC-01");
        assert_eq!(warning["payload"]["component_id"], "SPINDLE-01");
        assert!(
            warning["payload"]["damage_ratio"].as_f64().unwrap() > 0.70,
            "{warnings:?}"
        );
        assert_eq!(warning["payload"].as_object().unwrap().len(), 3);
    }
    assert!(
        warnings[0]["minute"].as_u64().unwrap() < warnings[1]["minute"].as_u64().unwrap(),
        "{warnings:?}"
    );
    let started = visible
        .iter()
        .find(|event| event["kind"] == "cnc_repair_started")
        .unwrap();
    let completed = visible
        .iter()
        .find(|event| event["kind"] == "cnc_repair_completed")
        .unwrap();
    assert_eq!(
        started["payload"]["repair_id"],
        completed["payload"]["repair_id"]
    );
    assert_eq!(started["payload"]["repair_type"], "corrective");
    assert!(started["payload"].get("damage_reset").is_none());
    assert_eq!(completed["payload"]["damage_reset"], true);
    assert_eq!(completed["payload"]["damage_after_ratio"], 0);
    let changeover_started = visible
        .iter()
        .find(|event| event["kind"] == "cnc_changeover_started")
        .unwrap();
    let changeover_completed = visible
        .iter()
        .find(|event| event["kind"] == "cnc_changeover_completed")
        .unwrap();
    assert_eq!(changeover_started["minute"], 4);
    assert_eq!(changeover_completed["minute"], 7);
    assert_eq!(
        changeover_started["payload"]["changeover_id"],
        changeover_completed["payload"]["changeover_id"]
    );
    assert_eq!(
        changeover_started["payload"],
        json!({
            "changeover_id":"VMC-03-CO-1",
            "equipment_id":"VMC-03",
            "from_part_number":"PART-A",
            "to_part_number":"PART-B"
        })
    );
    assert_eq!(changeover_completed["payload"]["equipment_id"], "VMC-03");
    assert!(
        visible
            .iter()
            .all(|event| !event["kind"].as_str().unwrap().starts_with("equipment_"))
    );
    let old = read(&legacy, &run).await;
    assert!(old["events"].as_array().unwrap().iter().all(|event| {
        let kind = event["kind"].as_str().unwrap();
        !kind.starts_with("equipment_")
            && event["payload"].get("component_id").is_none()
            && !matches!(
                kind,
                "cnc_changeover_started"
                    | "cnc_changeover_completed"
                    | "cnc_component_health_warning"
            )
    }));
    assert_eq!(read(&reader, fork).await["code"], "RUN_NOT_FOUND");
    assert_eq!(
        read(&reader, &json!("unknown")).await["code"],
        "RUN_NOT_FOUND"
    );
    let (wrong_site, _wrong_site_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--production-site",
            "SITE-B",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    assert_eq!(read(&wrong_site, &run).await["code"], "RUN_NOT_FOUND");
}

#[tokio::test]
async fn p25_31_equipment_dashboard_reads_committed_run_evidence() {
    const OVERVIEW: &str = "read_equipment_overview";
    const INTERVALS: &str = "read_equipment_state_intervals";
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("equipment-dashboard.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let scenario = "wa-equipment-dashboard";
    let mut definition = wa_device_fault_definition(scenario);
    definition["production_flow"]["lines"] = json!([{"id":"VMC-LINE","workshop":"W-A"}]);
    definition["production_flow"]["work_centers"][0]["line"] = json!("VMC-LINE");
    for item in definition["production_flow"]["devices"]
        .as_array_mut()
        .unwrap()
    {
        if item["work_center"] == "WA-VMC" {
            item["equipment_type"] = json!("vertical_mill");
        }
    }
    definition["analysis_plan"] = json!({
        "planned_stops":{"VMC-01":[{"from_minute":7,"to_minute":8}]},
        "preventive_tasks":{"VMC-01":[{"task_id":"SPINDLE-CHECK","due_minute":4}]},
        "standards":[{"equipment_class":"vertical_mill","operation":"machining","route_version":"route-1",
            "standard_cycle_seconds":240,"cycle_quantity":10,"quantity_unit":"件","standard_source_ref":"VMC-STD"}]
    });
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let (host, _child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let run = open(&host, scenario).await;
    let run_id = run.as_str().unwrap();
    let (bound, _bound_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--world-read-run",
            run_id,
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    for tool in [OVERVIEW, INTERVALS] {
        assert!(
            host.list_all_tools()
                .await
                .unwrap()
                .iter()
                .any(|item| item.name == tool)
        );
        assert!(
            bound
                .list_all_tools()
                .await
                .unwrap()
                .iter()
                .all(|item| item.name != tool)
        );
        assert_eq!(
            call(&bound, tool, json!({"run_id":run,"from_minute":0})).await["code"],
            "UNKNOWN_TOOL"
        );
        assert_eq!(
            call(&bound, "describe_tool", json!({"run_id":run,"name":tool})).await["code"],
            "UNKNOWN_TOOL"
        );
        assert_eq!(
            call(
                &bound,
                "call_tool",
                json!({"run_id":run,"name":tool,"arguments":{"from_minute":0}})
            )
            .await["code"],
            "UNKNOWN_TOOL"
        );
    }
    let (other_site, _other_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-B",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    assert_eq!(
        call(&other_site, OVERVIEW, json!({"run_id":run,"from_minute":0})).await["code"],
        "RUN_NOT_FOUND"
    );
    let search = json!({"run_id":run,"query":"设备"});
    let discovered = call(&host, "search_tools", search.clone()).await;
    assert!(
        discovered["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == OVERVIEW)
    );
    let hidden = call(&bound, "search_tools", search).await;
    assert!(
        hidden["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["name"] != OVERVIEW)
    );
    assert_eq!(
        call(&host, OVERVIEW, json!({"run_id":"unknown","from_minute":0})).await["code"],
        "RUN_NOT_FOUND"
    );

    let advance = async |minute| {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
        receipt
    };
    for minute in 1..=8 {
        advance(minute).await;
    }
    let before = call(&host, "get_run", json!({"run_id":run})).await;
    let filter = json!({"run_id":run,"equipment_id":"VMC-01","from_minute":0});
    let at_eight = call(&host, INTERVALS, filter.clone()).await;
    assert_eq!(at_eight["committed_minute"], 8, "{at_eight}");
    let page = call(
        &host,
        INTERVALS,
        json!({
            "run_id":run,"equipment_id":"VMC-01","from_minute":0,"limit":1
        }),
    )
    .await;
    let ongoing = at_eight["items"].as_array().unwrap().last().unwrap();
    assert_eq!(ongoing["state"], "fault", "{at_eight}");
    assert_eq!(ongoing["ongoing"], true, "{ongoing}");
    assert!(ongoing["end_minute"].is_null());
    assert_eq!(call(&host, "get_run", json!({"run_id":run})).await, before);

    let equipment_world = connect_mes_world(
        &db,
        &run,
        &[
            "--world-equipment-analysis",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let report = assert_query_sample(
        &equipment_world,
        "mes.equipment.read_overview",
        json!({"equipment_id":"VMC-01","from_minute":0}),
    )
    .await;
    assert!(
        !report["items"][0]["reliability"]["faults"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        !report["items"][0]["maintenance"]["preventive_backlog"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_query_sample(
        &equipment_world,
        "mes.equipment.read_state_intervals",
        json!({"equipment_id":"VMC-01","from_minute":0}),
    )
    .await;

    let repair = json!({"run_id":run,"name":"request_maintenance","authorization_ref":"approved",
        "arguments":{"asset":"VMC-01","expected_cursor":before["cursor"],"idempotency_key":"once"}});
    let accepted = call(&host, "call_tool", repair.clone()).await;
    assert_eq!(accepted["status"], "maintenance_requested");
    assert_eq!(call(&host, "call_tool", repair).await, accepted);
    for minute in 9..=13 {
        advance(minute).await;
    }
    let continued = call(
        &host,
        INTERVALS,
        json!({
            "run_id":run,"equipment_id":"VMC-01","from_minute":0,"cursor":page["next_cursor"]
        }),
    )
    .await;
    assert_eq!(continued["committed_minute"], 8, "{continued}");
    assert_eq!(
        continued["items"],
        json!(at_eight["items"].as_array().unwrap()[1..])
    );
    assert_eq!(
        call(
            &host,
            INTERVALS,
            json!({
                "run_id":run,"equipment_id":"VMC-02","from_minute":0,"cursor":page["next_cursor"]
            })
        )
        .await["code"],
        "INVALID_CURSOR"
    );

    let query = json!({"run_id":run,"work_center_id":"WA-VMC","from_minute":0});
    let overview = call(&host, OVERVIEW, query.clone()).await;
    assert_eq!(overview["ok"], true, "{overview}");
    let line = call(
        &host,
        OVERVIEW,
        json!({
            "run_id":run,"line_id":"VMC-LINE","from_minute":0
        }),
    )
    .await;
    assert_eq!(line["items"], overview["items"]);
    assert_eq!(line["groups"][1]["line_id"], "VMC-LINE");
    assert!(line["groups"][1]["work_center_id"].is_null());
    let nested = call(
        &host,
        "call_tool",
        json!({
            "run_id":run,"name":OVERVIEW,"arguments":{"work_center_id":"WA-VMC","from_minute":0}
        }),
    )
    .await;
    assert_eq!(nested, overview);
    let rows = overview["items"].as_array().unwrap();
    let failed = rows
        .iter()
        .find(|row| row["equipment_id"] == "VMC-01")
        .unwrap();
    let healthy = rows
        .iter()
        .find(|row| row["equipment_id"] == "VMC-02")
        .unwrap();
    let events = call(&bound, "read_events", json!({"run_id":run,"limit":100})).await;
    let event_minute = |kind| {
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == kind)
            .unwrap()["minute"]
            .as_u64()
            .unwrap()
    };
    let stop = event_minute("cnc_equipment_stopped");
    let restored = event_minute("cnc_repair_completed");
    assert_eq!(
        failed["reliability"]["fault_minutes"],
        restored - stop,
        "{failed}"
    );
    assert_eq!(
        failed["reliability"]["mttr_minutes"],
        json!((restored - stop) as f64)
    );
    assert_eq!(failed["reliability"]["planned_fault_overlap_minutes"], 1);
    assert_eq!(failed["maintenance"]["repair_starts_by_type"]["unknown"], 1);
    assert_eq!(
        failed["maintenance"]["preventive_backlog"][0]["task_id"],
        "SPINDLE-CHECK"
    );
    assert_eq!(
        failed["maintenance"]["preventive_backlog"][0]["overdue_minutes"],
        9
    );
    assert!(healthy["maintenance"]["preventive_backlog"].is_null());
    assert!(healthy["reliability"]["mtbf_minutes"].is_null());
    assert!(
        healthy["output"]["quantity_during_peer_fault"]
            .as_u64()
            .unwrap()
            > 0,
        "{healthy}"
    );
    assert!(
        healthy["efficiency"]["performance"].as_f64().unwrap() > 0.0,
        "{healthy}"
    );

    let status = call(&host, "get_run", json!({"run_id":run})).await;
    let snapshot = call(&host, "save_snapshot", json!({
        "run_id":run,"expected_committed_minute":status["clock"],"expected_event_cursor":status["event_cursor"],
        "expected_business_cursor":status["cursor"],"idempotency_key":"dashboard"
    })).await;
    let fork = call(
        &host,
        "open_from_snapshot",
        json!({
            "snapshot_id":snapshot["snapshot_id"],"idempotency_key":"dashboard-fork"
        }),
    )
    .await;
    let reloaded = call(
        &host,
        OVERVIEW,
        json!({
            "run_id":fork["run_id"],"work_center_id":"WA-VMC","from_minute":0
        }),
    )
    .await;
    for key in ["items", "groups", "event_cursor", "committed_minute"] {
        assert_eq!(reloaded[key], overview[key], "{key}: {reloaded}");
    }
}

fn wa_automatic_rework_definition(scenario: &str) -> Value {
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["scenario_id"] = json!(scenario);
    definition["manufacturing"]["machining_duration_minutes"] = json!(1);
    definition["manufacturing"]["assembly_duration_minutes"] = json!(1);
    definition["manufacturing"]["automatic_inspection"]["duration_minutes"] = json!(2);
    definition["manufacturing"]["automatic_inspection"]["reject_every"] = json!(2);
    definition["manufacturing"]["automatic_inspection"]["quality_facts"] = json!({
        "rework_minutes":3,"scrap_every":2,"failed_characteristics":["DIAMETER"]
    });
    definition["manufacturing"]["initial_stock"] = json!(50);
    definition["event_rules"][0]["delay"] =
        json!({"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2});
    definition
}

#[tokio::test]
async fn p25_32_quality_rework_replays_without_counting_scrap_as_good_output() {
    check_rework(false).await;
}

#[tokio::test]
async fn p25_66_sampled_rework_and_gauge_study_replay() {
    check_rework(true).await;
}

async fn check_rework(sampled: bool) {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("quality-facts.sqlite");
    let settings_db = directory.path().join("quality-settings.sqlite");
    let settings = settings_db.to_str().unwrap();
    configure_wa_site_a(settings).await;
    let scenario = "wa-quality-facts";
    let mut definition = wa_automatic_rework_definition(scenario);
    if sampled {
        let inspection = &mut definition["manufacturing"]["automatic_inspection"];
        inspection["reject_every"] = Value::Null;
        inspection["quality_facts"]["sampling_v1"] =
            json!({"seed":42,"disturbed_start":true,"calibrated":true,"missing_trial":false});
    }
    let registered = register_definition(&db, definition.clone());
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    definition["version"] = json!(2);
    definition["manufacturing"]["automatic_inspection"]["quality_facts"]["rework_minutes"] =
        json!(0);
    assert!(!register_definition(&db, definition).status.success());

    let scope = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _host_child) =
        connect_with_flags(&db, "0", &[&["--world-execute"][..], &scope].concat()).await;
    let (control, _control_child) = connect_with_flags(
        &db,
        "0",
        &[&["--scenario-tools", "--control-tools"][..], &scope].concat(),
    )
    .await;
    let run = open(&host, scenario).await;
    let advance = async |run: &Value, minute| {
        let result = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(result["committed_minute"], minute, "{result}");
        result
    };
    let mut rework = None;
    for minute in 1..=20 {
        let result = advance(&run, minute).await;
        let events = call(&control, "read_events", json!({"run_id":run,"limit":100})).await;
        if let Some(start) = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "quality_rework_started")
        {
            rework = Some((minute, result, start["payload"]["work_order"].clone()));
            break;
        }
    }
    let (minute, waterline, reworking_order) = rework.expect("a rejected order enters rework");
    assert_eq!(advance(&run, minute).await, waterline);
    let status = business(
        &host,
        &run,
        "mes_status",
        json!({"work_order":reworking_order}),
    )
    .await;
    assert_eq!(status["state"]["inspection"], "fail");
    assert!(
        status["state"].get("automatic_rework").is_none(),
        "{status}"
    );
    let saved = call(
        &host,
        "save_snapshot",
        json!({
            "run_id":run,"idempotency_key":"quality-snapshot",
            "expected_committed_minute":minute,"expected_event_cursor":waterline["event_cursor"],
            "expected_business_cursor":waterline["business_cursor"]
        }),
    )
    .await;
    let restored = call(
        &host,
        "open_from_snapshot",
        json!({
            "snapshot_id":saved["snapshot_id"],"idempotency_key":"quality-restore"
        }),
    )
    .await;
    assert_eq!(restored["ok"], true, "{restored}");
    let fork = &restored["run_id"];
    for minute in minute + 1..=35 {
        advance(&run, minute).await;
        advance(fork, minute).await;
    }
    let inspect = async |run: &Value| {
        let result = call(&control, "inspect_run", json!({"run_id":run})).await;
        assert_eq!(result["replay_verified"], true, "{result}");
        result["replay"]["timeline"]["events"].clone()
    };
    let events = inspect(&run).await;
    assert_eq!(inspect(fork).await, events);
    let events = events.as_array().unwrap();
    let inspections: Vec<_> = events
        .iter()
        .filter(|e| e["kind"] == "quality_inspection_completed")
        .collect();
    assert_eq!(
        inspections
            .iter()
            .filter(|e| e["payload"]["stage"] == "first")
            .count(),
        5
    );
    if sampled {
        assert_eq!(
            inspections
                .iter()
                .filter(|e| e["payload"]["gauge_study"].is_object())
                .count(),
            1
        );
        assert_eq!(
            inspections[0]["payload"]["gauge_study"]["records"]
                .as_array()
                .unwrap()
                .len(),
            60
        );
    }
    let mut rechecked = 0;
    for inspection in inspections
        .iter()
        .filter(|event| event["payload"]["stage"] == "reinspection")
    {
        rechecked += 1;
        let payload = &inspection["payload"];
        let start = events
            .iter()
            .find(|e| {
                e["kind"] == "quality_rework_started"
                    && e["payload"]["first_inspection_id"] == payload["reinspection_of"]
            })
            .unwrap();
        let first = inspections
            .iter()
            .find(|e| e["payload"]["inspection_id"] == payload["reinspection_of"])
            .unwrap();
        let end = events
            .iter()
            .find(|e| {
                e["kind"] == "quality_rework_completed"
                    && e["payload"]["inspection_id"] == payload["inspection_id"]
            })
            .unwrap();
        assert_eq!(first["payload"]["result"], "fail");
        if sampled {
            assert_eq!(
                first["payload"]["measurement"]["sample_id"],
                payload["measurement"]["sample_id"]
            );
            assert_eq!(payload["measurement"]["opportunities"], 0);
            assert_eq!(
                first["payload"]["failed_characteristics"],
                if rechecked == 1 {
                    json!(["diameter", "width"])
                } else {
                    json!(["height"])
                }
            );
        } else {
            assert_eq!(
                first["payload"]["failed_characteristics"],
                json!(["DIAMETER"])
            );
        }
        assert_eq!(first["payload"]["equipment_id"], payload["equipment_id"]);
        assert!(payload["equipment_id"].is_string());
        assert_eq!(
            end["minute"].as_u64().unwrap() - start["minute"].as_u64().unwrap(),
            5
        );
        assert_eq!(end["minute"], inspection["minute"]);
        for other in inspections
            .iter()
            .filter(|e| e["payload"]["equipment_id"] == payload["equipment_id"])
        {
            let time = other["minute"].as_u64().unwrap();
            assert!(
                !(start["minute"].as_u64().unwrap() < time
                    && time < end["minute"].as_u64().unwrap())
            );
        }
    }
    assert_eq!(rechecked, 2);
    let scrap: Vec<_> = events
        .iter()
        .filter(|e| e["kind"] == "quality_output_scrapped")
        .collect();
    assert_eq!(scrap.len(), 1);
    let scrap_order = &scrap[0]["payload"]["work_order"];
    let fg = format!("FG-{}", scrap_order.as_str().unwrap());
    let reader_flags = [
        &[
            "--world-read-only",
            "--world-read-run",
            run.as_str().unwrap(),
        ][..],
        &scope,
    ]
    .concat();
    let (reader, _reader_child) = connect_with_flags(&db, "0", &reader_flags).await;
    let unposted = business(&reader, &run, "get_lot", json!({"lot_id":fg})).await;
    assert_eq!(unposted["code"], "LOT_NOT_FOUND", "{unposted}");
    let trend = call(
        &reader,
        "read_production_trend",
        json!({"run_id":run,"after_minute":0}),
    )
    .await;
    assert_eq!(
        trend["trend"]["series"][0]["points"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        &json!([35, 40])
    );
    let visible = call(&reader, "read_events", json!({"run_id":run,"limit":100})).await;
    let visible = visible["events"].as_array().unwrap();
    assert!(
        visible
            .iter()
            .all(|e| !e["kind"].as_str().unwrap().starts_with("quality_"))
    );
    let original_completions: Vec<_> = visible
        .iter()
        .filter(|e| e["kind"] == "inspection_operations_completed")
        .flat_map(|e| e["payload"]["completions"].as_array().unwrap())
        .collect();
    assert_eq!(original_completions.len(), 5);
    assert_eq!(
        original_completions
            .iter()
            .filter(|record| record["result"] == "pass")
            .count(),
        3
    );
}

#[test]
fn p25_33_first_article_failure_replays_from_measured_evidence() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(operation_issue_scenarios_with_quality(
                    &[("cnc-quality-facts", 47, "WO-1", "machining", "MACH-01")],
                    None,
                    false,
                ));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[tokio::test]
async fn p25_34_quality_dashboard_reconciles_run_dispositions_and_read_scope() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("quality-dashboard.sqlite");
    let settings = directory.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let name = "wa-quality-dashboard";
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["scenario_id"] = json!(name);
    definition["manufacturing"]["initial_stock"] = json!(20);
    definition["manufacturing"]["machining_duration_minutes"] = json!(1);
    definition["manufacturing"]["assembly_duration_minutes"] = json!(1);
    definition["manufacturing"]["automatic_inspection"]["duration_minutes"] = json!(3);
    definition["manufacturing"]["automatic_inspection"]["reject_every"] = json!(2);
    definition["event_rules"][0]["delay"] =
        json!({"distribution":"uniform","min_minutes":119.1,"max_minutes":119.2});
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let (host, _child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--world-quality-analysis",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let run = open(&host, name).await;
    let seeded = call(
        &host,
        "open_from_base",
        json!({
            "run_id":run,"seed":43,"idempotency_key":"quality-dashboard-seed"
        }),
    )
    .await;
    let run = seeded["run_id"].clone();
    let (bound, _child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--world-read-run",
            run.as_str().unwrap(),
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let tool = "read_quality_overview";
    assert!(
        host.list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.name == tool)
    );
    assert!(
        !bound
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.name == tool)
    );
    let summary_args = json!({"run_id":run,"from_minute":0});
    assert_eq!(
        call(&bound, tool, summary_args.clone()).await["code"],
        "UNKNOWN_TOOL"
    );
    assert_eq!(
        call(
            &bound,
            tool,
            json!({"run_id":"out-of-scope","from_minute":0})
        )
        .await["code"],
        "UNKNOWN_TOOL"
    );
    let (disabled, _child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    assert_eq!(
        call(&disabled, tool, summary_args.clone()).await["code"],
        "UNKNOWN_TOOL"
    );
    let search = call(
        &host,
        "search_tools",
        json!({"run_id":run,"query":"质量","effect":"read"}),
    )
    .await;
    assert!(
        search["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == tool)
    );
    assert_eq!(
        call(&host, "describe_tool", json!({"run_id":run,"name":tool})).await["tool"]["name"],
        tool
    );

    let before = call(&host, tool, summary_args.clone()).await;
    assert!(before["quality"]["first_pass_yield"].is_null());
    assert!(before["quality"]["final_yield"].is_null());
    let horizon = if std::env::var_os("MOM_QUALITY_WEEK").is_some() {
        10080
    } else {
        480
    };
    for minute in 1..=horizon {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let from_minute = u64::from(horizon == 10080);
    let summary_args = json!({"run_id":run,"from_minute":from_minute});
    let overview = call(&host, tool, summary_args.clone()).await;
    assert_eq!(overview["ok"], true, "{overview}");
    assert_eq!(overview["quality"]["first_pass_yield"], 0.5);
    assert_eq!(overview["quality"]["first_result_coverage"], 1.0);
    assert_eq!(overview["quality"]["final_yield"], 1.0);
    assert_eq!(overview["quality"]["closed_known_quantity"], 10);
    assert_eq!(overview["quality"]["failed_without_characteristics"], 1);
    assert!(overview["rework"]["occupation_minutes"].is_null());
    assert_eq!(overview["items"][0]["equipment_id"], "QA-BENCH-01");
    assert!(overview["items"][0]["shift_id"].is_string());
    assert_eq!(overview["outstanding_orders"], 1);

    let queue_args = json!({"run_id":run});
    let queue = call(&host, "read_quality_disposition_queue", queue_args.clone()).await;
    let failed = &queue["items"][0];
    assert_eq!(failed["open_status"], "awaiting_disposition");
    assert_eq!(failed["blocks_work_order"], true);
    assert_eq!(failed["age_minutes"], horizon - 245);
    let failed_order = &failed["work_order"];
    let quality_world = connect_mes_world(
        &db,
        &run,
        &[
            "--world-quality-analysis",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let quality_card = call(&quality_world, "world.describe", json!({})).await;
    for (op, args) in [
        ("mes.quality.read_disposition_queue", json!({})),
        (
            "mes.quality.read_observation",
            json!({"work_order":failed_order}),
        ),
    ] {
        let response = call(
            &quality_world,
            "world.query",
            json!({"operation":op,"arguments":args}),
        )
        .await;
        assert_eq!(response["ok"], true, "{response}");
        assert!(
            !response["data"]["items"].as_array().unwrap().is_empty(),
            "{response}"
        );
        assert_world_query_fields(&quality_card, &response);
    }

    let disposition = json!({"run_id":run,"name":"disposition","authorization_ref":"approved-scrap",
        "arguments":{"work_order":failed_order,"result":"scrap","reason":"failed final inspection","idempotency_key":"scrap-final"}});
    let first = call(&host, "call_tool", disposition.clone()).await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(call(&host, "call_tool", disposition).await, first);
    let after = call(&host, tool, summary_args.clone()).await;
    assert_eq!(after["quality"]["first_pass_yield"], 0.5);
    assert_eq!(after["quality"]["final_yield"], 0.5);
    assert_eq!(after["quality"]["scrapped_quantity"], 10);
    assert_eq!(after["outstanding_orders"], 0);
    let drill = call(
        &host,
        "read_quality_observation",
        json!({"run_id":run,"work_order":failed_order}),
    )
    .await;
    assert_eq!(drill["items"][0]["first_result"], "fail");
    assert_eq!(drill["items"][0]["final_result"], "scrap");
    let trend = call(
        &bound,
        "read_production_trend",
        json!({"run_id":run,"after_minute":horizon-1}),
    )
    .await;
    assert_eq!(
        trend["trend"]["series"][0]["points"],
        json!([[horizon, 10]])
    );
    let snapshot = call(&host,"save_snapshot",json!({
        "run_id":run,"expected_committed_minute":after["committed_minute"],
        "expected_event_cursor":after["event_cursor"],"expected_business_cursor":after["business_cursor"],
        "idempotency_key":"after-disposition"
    })).await;
    assert_eq!(snapshot["ok"], true, "{snapshot}");
    let fork = call(
        &host,
        "open_from_snapshot",
        json!({
            "snapshot_id":snapshot["snapshot_id"],"idempotency_key":"quality-fork"
        }),
    )
    .await;
    assert_eq!(fork["ok"], true, "{fork}");
    let fork_summary = call(
        &host,
        tool,
        json!({"run_id":fork["run_id"],"from_minute":from_minute}),
    )
    .await;
    assert_eq!(after["quality"], fork_summary["quality"]);
    assert_eq!(after["event_cursor"], fork_summary["event_cursor"]);
    assert_eq!(after["business_cursor"], fork_summary["business_cursor"]);
}

#[test]
fn p25_35_quality_dashboard_tracks_first_article_gate_and_batch_scope() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(operation_issue_scenarios_with_quality(
                    &[
                        ("cnc", 47, "WO-1", "machining", "MACH-01"),
                        ("cnc-quality-facts", 47, "WO-1", "machining", "MACH-01"),
                    ],
                    None,
                    true,
                ));
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn inspect_quality_dashboard(
    db: &Path,
    settings: &str,
    client: &RunningService<RoleClient, ()>,
    run: &Value,
    order: &str,
    quality_facts: bool,
) {
    let (host, _host) = connect_with_flags(
        db,
        "0",
        &[
            "--world-execute",
            "--world-quality-analysis",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let (reader, _reader) = connect_with_flags(
        db,
        "0",
        &[
            "--world-read-only",
            "--world-read-run",
            run.as_str().unwrap(),
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    Box::pin(cnc_machining_inspections(
        client,
        run,
        order,
        false,
        quality_facts,
        Some((&host, &reader)),
    ))
    .await;
    let world = connect_mes_world(
        db,
        run,
        &[
            "--world-quality-analysis",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    Box::pin(assert_quality_batch_impact(
        client, &host, &world, run, order,
    ))
    .await;
}

async fn assert_quality_batch_impact(
    client: &RunningService<RoleClient, ()>,
    host: &RunningService<RoleClient, ()>,
    world: &RunningService<RoleClient, ()>,
    run: &Value,
    affected: &str,
) {
    let write = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] =
            call(client, "get_run", json!({"run_id":run})).await["cursor"].clone();
        args["idempotency_key"] = json!(key);
        let reply = business(client, run, name, args).await;
        assert_eq!(reply["ok"], true, "{name}: {reply}");
    };
    let mut order = json!({"work_order":"WO-2","definition_selection":{"item_id":"FRAME","inspection_plan_id":"QA"}});
    let readiness = business(client, run, "get_release_readiness", order.clone()).await;
    order["snapshot_fingerprint"] = readiness["definition_snapshot"]["fingerprint"].clone();
    write("release_work_order", "quality-other-order", order).await;
    write("create_receipt","quality-peer-receipt",json!({"receipt_id":"RC-PEER","item_id":"WIRE","revision":1,"quantity":"2","requires_inspection":false})).await;
    write("assign_receipt_tracking","quality-peer-tracking",json!({"receipt_id":"RC-PEER","lot_id":"LOT-PEER","supplier_lot":"SUP-PEER","location":"RAW-02"})).await;
    write(
        "post_receipt",
        "quality-peer-post",
        json!({"receipt_id":"RC-PEER"}),
    )
    .await;
    write(
        "hold_stock_lot",
        "quality-material-hold",
        json!({"hold_id":"QUALITY-1","lot_id":"LOT-1","reason":"segregation"}),
    )
    .await;
    write(
        "reserve_material",
        "quality-peer-allocate",
        json!({"reservation_id":"RS-PEER","work_order":"WO-2","lot_id":"LOT-PEER","quantity":"1"}),
    )
    .await;
    let lots = call(
        host,
        "read_batch_impact",
        json!({"run_id":run,"lot_id":"LOT-1"}),
    )
    .await;
    let lot = &lots["items"][0];
    assert_eq!(lot["held"], true, "{lots}");
    assert_eq!(lot["affected_work_orders"], json!([affected]));
    assert_eq!(lot["unaffected_work_orders"], json!(["WO-2"]));
    assert_eq!(lot["inventory"]["available"], "0");
    let data = assert_query_sample(
        world,
        "mes.quality.read_batch_impact",
        json!({"lot_id":"LOT-1"}),
    )
    .await;
    assert_eq!(data["items"], lots["items"]);
    write(
        "release_stock_lot_hold",
        "quality-material-release",
        json!({"hold_id":"QUALITY-1","reason":"cleared"}),
    )
    .await;
    let released = call(
        host,
        "read_batch_impact",
        json!({"run_id":run,"lot_id":"LOT-1"}),
    )
    .await;
    assert_eq!(released["items"][0]["held"], false, "{released}");
    assert!(released["items"][0]["released_cursor"].is_number());
}

#[tokio::test]
async fn p25_42_quality_dashboard_reconciles_automatic_rework() {
    let folder = tempfile::tempdir().unwrap();
    let db = folder.path().join("quality-rework.sqlite");
    let settings = folder.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;
    let scenario = "wa-rework-dashboard";
    let registered = register_definition(&db, wa_automatic_rework_definition(scenario));
    assert!(registered.status.success(), "{:?}", registered.stderr);
    let scope = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _child) = connect_with_flags(
        &db,
        "0",
        &[&["--world-execute", "--world-quality-analysis"][..], &scope].concat(),
    )
    .await;
    let (control, _child) = connect_with_flags(
        &db,
        "0",
        &[&["--scenario-tools", "--control-tools"][..], &scope].concat(),
    )
    .await;
    let run = open(&host, scenario).await;
    let overview = async |run: &Value| {
        call(
            &host,
            "read_quality_overview",
            json!({"run_id":run,"from_minute":0}),
        )
        .await
    };
    assert_eq!(
        overview(&run).await["rework"],
        json!({
            "occupation_minutes":0,"quantity":0,"attempts":0,"coverage":"AUTOMATIC_FINAL_INSPECTION",
            "outcomes":{"passed":0,"failed":0,"scrapped":0,"pending":0}
        })
    );
    let advance = async |run: &Value, minute| {
        let response = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(response["committed_minute"], minute, "{response}");
        response
    };
    let mut pending = None;
    for minute in 1..=20 {
        advance(&run, minute).await;
        let result = overview(&run).await;
        if result["rework"]["outcomes"]["pending"] == 1 {
            assert_eq!(result["rework"]["occupation_minutes"], 0);
            assert_eq!(result["rework"]["quantity"], 10);
            assert_eq!(result["rework"]["attempts"], 1);
            assert_eq!(result["outstanding_orders"], 1);
            pending = Some(minute);
            break;
        }
    }
    let first_start = pending.expect("first rework starts");
    advance(&run, first_start + 1).await;
    let waterline = advance(&run, first_start + 2).await;
    let in_progress = overview(&run).await;
    assert_eq!(in_progress["rework"]["occupation_minutes"], 2);
    let queue = call(
        &host,
        "read_quality_disposition_queue",
        json!({"run_id":run}),
    )
    .await;
    assert_eq!(queue["items"][0]["open_status"], "awaiting_reinspection");
    let snapshot = call(&host, "save_snapshot", json!({
        "run_id":run,"idempotency_key":"rework-during-occupation",
        "expected_committed_minute":first_start + 2,"expected_event_cursor":waterline["event_cursor"],
        "expected_business_cursor":waterline["business_cursor"]
    })).await;
    let fork = call(
        &host,
        "open_from_snapshot",
        json!({
            "snapshot_id":snapshot["snapshot_id"],"idempotency_key":"rework-dashboard-fork"
        }),
    )
    .await["run_id"]
        .clone();
    assert_eq!(overview(&fork).await["rework"], in_progress["rework"]);
    for minute in first_start + 3..=35 {
        advance(&run, minute).await;
        advance(&fork, minute).await;
    }
    let waterline = call(&host, "get_run", json!({"run_id":run})).await;
    let report = overview(&run).await;
    let world = connect_mes_world(
        &db,
        &run,
        &[&["--world-quality-analysis"][..], &scope].concat(),
    )
    .await;
    let data = assert_query_sample(
        &world,
        "mes.quality.read_overview",
        json!({"from_minute":0}),
    )
    .await;
    assert_eq!(data["rework"], report["rework"]);
    assert_eq!(
        report["rework"],
        json!({
            "occupation_minutes":10,"quantity":20,"attempts":2,"coverage":"AUTOMATIC_FINAL_INSPECTION",
            "outcomes":{"passed":1,"failed":1,"scrapped":1,"pending":0}
        })
    );
    assert_eq!(report["quality"]["first_pass_yield"], 0.6);
    assert_eq!(report["quality"]["final_yield"], 0.8);
    assert_eq!(report["quality"]["scrapped_quantity"], 10);
    assert_eq!(
        report["quality"]["failed_characteristics"],
        json!({"DIAMETER":2})
    );
    assert_eq!(report["outstanding_orders"], 0);
    let restored = overview(&fork).await;
    for field in [
        "rework",
        "quality",
        "items",
        "event_cursor",
        "business_cursor",
    ] {
        assert_eq!(restored[field], report[field], "{field}");
    }
    let grouped: u64 = report["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["rework"]["occupation_minutes"].as_u64())
        .sum();
    assert_eq!(grouped, 10);
    let evidence = call(&control, "inspect_run", json!({"run_id":run})).await;
    assert_eq!(evidence["replay_verified"], true);
    let events = evidence["replay"]["timeline"]["events"].as_array().unwrap();
    let first_end = events
        .iter()
        .find(|e| e["kind"] == "quality_rework_completed")
        .unwrap();
    let end_minute = first_end["minute"].as_u64().unwrap();
    let equipment = &first_end["payload"]["equipment_id"];
    let filtered = call(
        &host,
        "read_quality_cohort",
        json!({
            "run_id":run,"from_minute":first_start + 2,"to_minute":end_minute,
            "operation":"inspection","equipment_id":equipment
        }),
    )
    .await;
    assert_eq!(filtered["rework"]["occupation_minutes"], 3, "{filtered}");
    assert_eq!(filtered["rework"]["attempts"], 0);
    assert_eq!(filtered["rework"]["quantity"], 0);
    assert_eq!(filtered["rework"]["outcomes"]["passed"], 0);
    let completed = call(
        &host,
        "read_quality_cohort",
        json!({
            "run_id":run,"from_minute":end_minute,"to_minute":end_minute + 1,
            "operation":"inspection","equipment_id":equipment
        }),
    )
    .await;
    assert_eq!(completed["rework"]["occupation_minutes"], 0);
    assert_eq!(completed["rework"]["outcomes"]["passed"], 1);
    let scrap = events
        .iter()
        .find(|e| e["kind"] == "quality_output_scrapped")
        .unwrap();
    let drill = call(
        &host,
        "read_quality_observation",
        json!({
            "run_id":run,"work_order":scrap["payload"]["work_order"]
        }),
    )
    .await;
    assert_eq!(drill["items"][0]["first_result"], "fail");
    assert_eq!(drill["items"][0]["final_result"], "scrap");
    assert_eq!(drill["items"][0]["reinspections"][0]["status"], "failed");
    assert_eq!(
        drill["items"][0]["reinspections"][0]["minute"],
        scrap["minute"]
    );
    assert_eq!(
        call(&host, "get_run", json!({"run_id":run})).await,
        waterline
    );
}

#[tokio::test]
async fn p25_36_shift_capacity_snapshot_uses_registered_and_committed_facts() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("runs.sqlite3");
    let settings = temp.path().join("settings.sqlite3");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let scenario = "wa-shift-capacity";
    let mut definition = wa_device_fault_definition(scenario);
    // Cover an explicitly enabled definition; P25-56 covers the CNC capacity default.
    definition["work_order_stages"] = json!(true);
    definition["production_flow"]["lines"] = json!([{"id":"LINE-A","workshop":"W-A"}]);
    for center in definition["production_flow"]["work_centers"]
        .as_array_mut()
        .unwrap()
    {
        if matches!(center["id"].as_str(), Some("WA-VMC" | "WA-ASM")) {
            center["line"] = json!("LINE-A");
        }
    }
    definition["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("create_item"));
    let baseline = json!({
        "line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08",
        "product":"FRAME","routing_version":"route-1","demand_quantity":115,
        "plan_version":"DEMAND-1","work_order":"WO-1",
        "processes":[
            {"id":"machining","mode":{"kind":"machine","equipment_class":"vertical_mill","devices":["VMC-01"],
                "enabled_devices":1,"devices_per_person":{"value":2,"evidence":"ATTEND-1"}},"headcount":1},
            {"id":"assembly","mode":{"kind":"labor","labor_minutes_per_unit":2,"standard_source_ref":"LABOR-1"},"headcount":1}
        ],
        "personnel_pools":[{"id":"TEAM-A","headcount":2,"skills":["machining","assembly"],
            "available":[{"start":0,"end":480}]}],"qualification_source":"SKILLS-1"
    });
    let mut partial = baseline.clone();
    partial["local_date"] = json!("2026-03-09");
    partial["routing_version"] = json!("route-2");
    partial.as_object_mut().unwrap().remove("personnel_pools");
    partial["processes"][1]["mode"] = json!({"kind":"labor"});
    definition["analysis_plan"] = json!({
        "due":{"WO-1":[{"effective_minute":0,"due_minute":60}]},
        "standards":[{"equipment_class":"vertical_mill","operation":"machining","route_version":"route-1",
            "standard_cycle_seconds":180,"cycle_quantity":2,"quantity_unit":"each","standard_source_ref":"CYCLE-1"}],
        "planned_stops":{"VMC-01":[{"from_minute":12,"to_minute":24}]},
        "shift_capacity":[baseline,partial]
    });
    let registered = register_definition(&db, definition.clone());
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let mut bad = definition.clone();
    bad["version"] = json!(2);
    bad["analysis_plan"]["shift_capacity"][0]["personnel_pools"][0]["headcount"] = json!(501);
    assert!(!register_definition(&db, bad).status.success());
    let mut bad = definition;
    bad["version"] = json!(2);
    bad["analysis_plan"]["shift_capacity"][0]["personnel_pools"][0]["personal_name"] =
        json!("person");
    assert!(!register_definition(&db, bad).status.success());

    let (host, _host) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
            "--production-start",
            "2026-03-08T08:00:00Z",
        ],
    )
    .await;
    let run = open(&host, scenario).await;
    let args = [
        "--world-protocol",
        "--world-run",
        run.as_str().unwrap(),
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (legacy, _legacy) = connect_with_flags(&db, "0", &args).await;
    let names = legacy.peer().list_tools(None).await.unwrap().tools;
    assert!(!names.iter().any(|tool| tool.name == "world.query"));
    let client = connect_mes_world(&db, &run, &args[3..]).await;
    let card = call(&client, "world.describe", json!({})).await;
    let operation = "mes.production.read_shift_capacity_snapshot";
    let ops = card["capabilities"]["operations"].as_array().unwrap();
    let declaration = ops.iter().find(|entry| entry["id"] == operation).unwrap();
    assert_eq!(declaration["produces"], "shift_capacity_snapshot@1");
    assert_eq!(declaration["kind"], "query");
    assert_eq!(declaration["status"], "enabled");
    let query = async |arguments| {
        call(
            &client,
            "world.query",
            json!({"operation":operation,"arguments":arguments}),
        )
        .await
    };
    let selection = json!({"line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08"});
    assert_eq!(query(selection.clone()).await["code"], "WORLD_UNAVAILABLE");

    let item = call(&host,"call_tool",json!({"run_id":run,"name":"create_item","authorization_ref":"approve-product",
        "arguments":{"item_id":"FRAME","base_unit":"each","expected_cursor":0,"idempotency_key":"product"}})).await;
    assert_eq!(item["ok"], true, "{item}");
    for minute in 1..=10 {
        let accepted = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(accepted["committed_minute"], minute, "{accepted}");
    }
    let waterline = call(&host, "get_run", json!({"run_id":run})).await;
    let output = query(selection.clone()).await;
    assert_eq!(output["ok"], true, "{output}");
    assert_world_query_fields(&card, &output);
    assert_eq!(output["as_of"], "2026-03-08T00:10:00-08:00");
    let snapshot = &output["data"];
    assert_eq!(output["time_base"], "run_virtual_minute");
    assert_eq!(snapshot["time_base"], "run_virtual_minute");
    assert_eq!(snapshot["asOf"], output["as_of"]);
    assert_eq!(
        output["time_context"]["business_as_of"],
        "2026-03-08T00:10:00-08:00"
    );
    assert_eq!(
        snapshot["shift"],
        json!({
            "id":"SHIFT-0",
            "start":"2026-03-08T00:00:00-08:00",
            "end":"2026-03-08T23:59:00-07:00",
            "scheduledMinutes":1379,
            "intervals":[{
                "start":"2026-03-08T00:00:00-08:00",
                "end":"2026-03-08T23:59:00-07:00"
            }],
            "timezone":"America/Vancouver"
        })
    );
    assert_eq!(
        snapshot["product"],
        json!({"id":"FRAME","routingVersion":"route-1","unit":"each"})
    );
    assert_eq!(
        snapshot["demand"],
        json!({"quantity":115.0,"unit":"each","planVersion":"DEMAND-1","dueAt":"2026-03-08T01:00:00-08:00"})
    );
    assert_eq!(
        snapshot["processes"][0]["cycleTime"],
        json!({"value":90.0,"unit":"sec/unit"})
    );
    assert_eq!(snapshot["processes"][0]["standardTimeSource"], "CYCLE-1");
    assert_eq!(
        snapshot["processes"][0]["devicesPerPerson"],
        json!({"value":2,"evidence":"ATTEND-1"})
    );
    assert_eq!(
        snapshot["processes"][1]["laborTime"],
        json!({"value":2.0,"unit":"person-min/unit"})
    );
    assert_eq!(
        snapshot["currentAllocation"]["processes"]["machining"],
        json!({"headcount":1,"enabledDevices":1})
    );
    assert_eq!(snapshot["personnel"]["pools"][0]["headcount"], 2);
    assert!(snapshot["personnel"].get("roster").is_none());
    let deductions = snapshot["devices"][0]["calendar"]["deductions"]
        .as_array()
        .unwrap();
    assert!(
        deductions
            .iter()
            .any(|row| row["kind"] == "planned_downtime"
                && row["end"] == "2026-03-08T00:24:00-08:00"),
        "{deductions:?}"
    );
    assert!(
        deductions
            .iter()
            .any(|row| row["kind"] == "breakdown" && row["end"] == output["as_of"]),
        "{deductions:?}"
    );

    let events = call(
        &client,
        "world.subscribe",
        json!({"cursor":snapshot["shiftEventCursor"]}),
    )
    .await;
    assert!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["kind"] == "cnc_equipment_stopped")
    );
    assert_eq!(
        without_capture(query(selection.clone()).await),
        without_capture(output.clone())
    );
    let partial = query(json!({"line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-09"})).await;
    assert_eq!(partial["ok"], true, "{partial}");
    assert_world_query_fields(&card, &partial);
    assert!(partial["data"].get("personnel").is_none());
    assert!(partial["data"].get("shiftEventCursor").is_none());
    assert!(partial["data"]["processes"][0].get("cycleTime").is_none());
    assert!(partial["data"]["processes"][1].get("laborTime").is_none());
    let mut crossed = selection;
    crossed["run_id"] = json!("other-run");
    assert_eq!(query(crossed).await["code"], "INVALID_ARGUMENT");
    assert_eq!(
        query(json!({"line":"LINE-B","shift":"SHIFT-0","local_date":"2026-03-08"})).await["code"],
        "NOT_VISIBLE"
    );
    // Read lean evidence from the same run used by the capacity snapshot.
    let mut lean_flags = args[3..].to_vec();
    lean_flags.push("--world-lean-analysis");
    let lean = connect_mes_world(&db, &run, &lean_flags).await;
    let card = call(&lean, "world.describe", json!({})).await;
    let ops = card["capabilities"]["operations"].as_array().unwrap();
    for id in ["mes.lean.read_overview", "mes.lean.read_work_order_flow"] {
        let entry = ops.iter().find(|op| op["id"] == id).unwrap();
        assert_eq!(entry["status"], "enabled", "{id}: {entry}");
    }
    let overview = call(
        &lean,
        "world.query",
        json!({"operation":"mes.lean.read_overview","arguments":{}}),
    )
    .await;
    assert_eq!(overview["ok"], true, "{overview}");
    assert_eq!(
        overview["data"]["time_base"], "run_virtual_minute",
        "{overview}"
    );
    let flow = call(
        &lean,
        "world.query",
        json!({"operation":"mes.lean.read_work_order_flow",
            "arguments":{"work_order":"ARRIVAL-1"}}),
    )
    .await;
    assert_eq!(flow["ok"], true, "{flow}");
    assert_eq!(flow["data"]["time_base"], "run_virtual_minute", "{flow}");
    let segments = flow["data"]["flow"]["segments"].as_array().unwrap();
    assert!(!segments.is_empty(), "{flow}");
    assert_eq!(flow["data"]["to_minute"], 11, "{flow}");
    assert!(
        segments.iter().all(|segment| {
            matches!(
                (segment["from_minute"].as_u64(), segment["until_minute"].as_u64()),
                (Some(from), Some(until)) if from < until && until <= 11
            ) && segment["stage"].is_string()
        }),
        "{flow}"
    );
    assert_eq!(
        call(
            &lean,
            "world.query",
            json!({"operation":"mes.lean.read_work_order_flow",
                "arguments":{"work_order":"WO-1"}})
        )
        .await["code"],
        "WORK_ORDER_NOT_FOUND"
    );
    assert_eq!(
        call(&host, "get_run", json!({"run_id":run})).await,
        waterline
    );
    if let Ok(folder) = std::env::var("MOM_ACCEPTANCE_RESULTS") {
        let path = std::path::Path::new(&folder).join("p25-36-shift-capacity.json");
        std::fs::write(
            path,
            serde_json::to_vec(&json!({"complete":output,"missing":partial})).unwrap(),
        )
        .unwrap();
    }
}

#[tokio::test]
async fn p25_37_bound_archive_reads_actual_grains_at_a_fixed_watermark() {
    let folder = tempfile::tempdir().unwrap();
    let original = folder.path().join("archive.sqlite3");
    let branch = folder.path().join("restored.sqlite3");
    let settings_db = folder.path().join("settings.sqlite3");
    let settings = settings_db.to_str().unwrap();
    configure_wa_site_a(settings).await;
    let scenario = "wa-archive-reads";
    let registered = register_definition(&original, wa_device_fault_definition(scenario));
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let checkpoint = |db: &std::path::Path, from: u64, until: u64| {
        let result = std::process::Command::new(acceptance_binary())
            .args([
                "offline-preheat",
                "--db",
                db.to_str().unwrap(),
                "--scenario",
                scenario,
                "--seed",
                "43",
                "--end",
                "180",
                "--fine-after",
                "60",
                "--from",
                &from.to_string(),
                "--until",
                &until.to_string(),
                "--production-site",
                "SITE-A",
                "--production-settings-db",
                settings,
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let response: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(response["committed_minute"], until);
    };
    checkpoint(&original, 0, 65);
    std::fs::copy(&original, &branch).unwrap();
    checkpoint(&original, 65, 125);
    checkpoint(&branch, 65, 100);
    checkpoint(&branch, 100, 125);

    let committed_hour: i64 = rusqlite::Connection::open(&original)
        .unwrap()
        .query_row(
            "SELECT json_extract(p.value,'$.cumulative_good_parts')
         FROM offline_preheat_segments s JOIN json_each(s.points) p
         WHERE json_extract(p.value,'$.minute')=60",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let run: String = rusqlite::Connection::open(&original)
        .unwrap()
        .query_row(
            "SELECT json_extract(state, '$.run') FROM offline_preheat_checkpoint",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let flags = [
        "--world-protocol",
        "--world-run",
        run.as_str(),
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (old, _old) = connect_with_flags(&original, "0", &flags).await;
    assert!(
        old.peer()
            .list_tools(None)
            .await
            .unwrap()
            .tools
            .iter()
            .all(|tool| !matches!(
                tool.name.as_ref(),
                "world.query" | "read_production_archive"
            ))
    );
    let archive_flags = [&flags[..], &["--world-archive-reads"]].concat();
    let (reader, _reader) = connect_with_flags(&original, "0", &archive_flags).await;
    let (restored, _restored) = connect_with_flags(&branch, "0", &archive_flags).await;
    let card = call(&reader, "world.describe", json!({})).await;
    assert_eq!(card["capabilities"]["access_mode"], "read_only");
    assert_eq!(
        card["capabilities"]["operations"][1]["tool"],
        "read_production_archive"
    );
    let archive_limit = card["capabilities"]["operations"][1]["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|parameter| parameter["name"] == "limit")
        .expect("archive query declares limit");
    assert_eq!(archive_limit["type"], "integer");
    assert_eq!(archive_limit["min_value"], 1);
    assert_eq!(archive_limit["max_value"], 1000);
    let tools = reader.peer().list_tools(None).await.unwrap().tools;
    assert_eq!(tools.len(), 4);
    assert!(
        tools
            .iter()
            .all(|tool| tool.annotations.as_ref().unwrap().read_only_hint == Some(true))
    );

    let read = async |client: &RunningService<RoleClient, ()>, arguments| {
        call(
            client,
            "world.query",
            json!({"operation":"mes.production.read_archive_trend",
            "arguments":arguments}),
        )
        .await
    };
    let args = json!({"from_minute":0,"to_minute":140,"limit":3});
    let first = read(&reader, args.clone()).await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["data"]["committed_minute"], 125);
    assert_eq!(first["data"]["series"]["key"], "good_output_cum");
    let first_segments = first["data"]["series"]["segments"].as_array().unwrap();
    assert_eq!(
        first_segments[0],
        json!({"granularity":"hour","from_minute":0,"to_minute":61,"points":[[60,committed_hour]]})
    );
    assert_eq!(first_segments[1]["granularity"], "minute");
    assert_eq!(
        first_segments[1]["points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|point| point[0].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [61, 62]
    );
    assert_eq!(
        without_capture(read(&restored, args.clone()).await),
        without_capture(first.clone())
    );
    assert_eq!(
        call(&reader, "read_production_archive", args.clone()).await,
        first["data"]
    );

    let cursor = first["data"]["next_cursor"].clone();
    let page = json!({"from_minute":0,"to_minute":140,"limit":1000,"cursor":cursor});
    let expected = read(&restored, page.clone()).await;
    assert_eq!(expected["data"]["to_minute"], 126);
    let minutes: Vec<_> = expected["data"]["series"]["segments"][0]["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|point| point[0].as_u64().unwrap())
        .collect();
    assert_eq!(minutes, (63..=125).collect::<Vec<_>>());
    assert_eq!(expected["data"]["has_more"], false);

    checkpoint(&original, 125, 145);
    assert_eq!(
        without_capture(read(&reader, page).await),
        without_capture(expected.clone())
    );
    let latest = read(&reader, json!({"from_minute":139,"to_minute":143})).await;
    assert_eq!(latest["data"]["committed_minute"], 145);
    assert_eq!(
        latest["data"]["series"]["segments"][0]["points"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let changed = read(
        &reader,
        json!({"from_minute":0,"to_minute":141,"cursor":cursor}),
    )
    .await;
    assert_eq!(changed["code"], "INVALID_ARGUMENT");
    let over_limit = read(
        &reader,
        json!({"from_minute":0,"to_minute":140,"limit":1001}),
    )
    .await;
    assert_eq!(over_limit["code"], "INVALID_ARGUMENT", "{over_limit}");
    let under_limit = read(&reader, json!({"from_minute":0,"to_minute":140,"limit":0})).await;
    assert_eq!(under_limit["code"], "INVALID_ARGUMENT", "{under_limit}");
    let crossed = read(
        &reader,
        json!({"from_minute":0,"to_minute":140,"run_id":"foreign"}),
    )
    .await;
    assert_eq!(crossed["code"], "INVALID_ARGUMENT");
    let foreign = call(
        &reader,
        "world.observe",
        json!({"selection":{"type":"production_archive","id":"foreign"}}),
    )
    .await;
    assert_eq!(foreign["objects"], json!([]));
    assert_eq!(
        call(&reader, "advance_to", json!({"target_minute":146})).await["code"],
        "UNSUPPORTED_CAPABILITY"
    );

    let reject_start = |site: &str, other: &str| {
        std::process::Command::new(acceptance_binary())
            .args([
                "stdio",
                "--db",
                original.to_str().unwrap(),
                "--world-protocol",
                "--world-archive-reads",
                "--world-run",
                other,
                "--production-site",
                site,
                "--production-settings-db",
                settings,
            ])
            .output()
            .unwrap()
    };
    for failure in [
        reject_start("SITE-B", &run),
        reject_start("SITE-A", "unknown-run"),
    ] {
        assert!(!failure.status.success());
        assert!(
            String::from_utf8_lossy(&failure.stderr)
                .contains("Cannot bind to the requested production archive")
        );
    }
    let missing = std::process::Command::new(acceptance_binary())
        .args([
            "stdio",
            "--db",
            original.to_str().unwrap(),
            "--world-archive-reads",
        ])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(!first.to_string().contains("seed"));
    assert!(!first.to_string().contains("equipment_wear"));
    if let Ok(folder) = std::env::var("MOM_ACCEPTANCE_RESULTS") {
        std::fs::write(
            std::path::Path::new(&folder).join("p25-37-archive-trend.json"),
            serde_json::to_vec(&json!({"first":first,"resumed_page":expected,"latest":latest}))
                .unwrap(),
        )
        .unwrap();
    }
}

#[tokio::test]
async fn p25_68_shift_attainment_keeps_frozen_plan_and_read_only_scope() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("shift-attainment.sqlite");
    let settings = temp.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let mut definition = wa_device_fault_definition("wa-shift-attainment");
    definition["production_flow"]["lines"] = json!([{"id":"LINE-A","workshop":"W-A"}]);
    definition["production_flow"]["work_centers"][0]["line"] = json!("LINE-A");
    definition["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("create_item"));
    definition["analysis_plan"] = json!({
        "due":{"WO-1":[
            {"effective_minute":0,"due_minute":8},
            {"effective_minute":5,"due_minute":30}
        ]},
        "shift_capacity":[{
            "line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08",
            "product":"FRAME","routing_version":"route-1","demand_quantity":100,
            "plan_version":"PLAN-100",
            "processes":[{"id":"machining","mode":{"kind":"machine","equipment_class":"vertical_mill","devices":["VMC-01"]}}]
        }]
    });
    let mut zero = definition.clone();
    zero["scenario_id"] = json!("wa-shift-attainment-zero");
    zero["analysis_plan"]["shift_capacity"][0]["demand_quantity"] = json!(0);
    let mut bare = definition.clone();
    bare["scenario_id"] = json!("wa-shift-attainment-bare");
    bare["analysis_plan"]
        .as_object_mut()
        .unwrap()
        .remove("shift_capacity");
    for item in [&definition, &zero, &bare] {
        let registered = register_definition(&db, item.clone());
        assert!(
            registered.status.success(),
            "{}",
            String::from_utf8_lossy(&registered.stderr)
        );
    }

    let site = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _host) = connect_with_flags(
        &db,
        "0",
        &[
            &[
                "--world-execute",
                "--production-start",
                "2026-03-08T08:00:00Z",
            ][..],
            &site,
        ]
        .concat(),
    )
    .await;
    let run = open(&host, "wa-shift-attainment").await;
    let zero_run = open(&host, "wa-shift-attainment-zero").await;
    let bare_run = open(&host, "wa-shift-attainment-bare").await;
    let item = call(
        &host,
        "call_tool",
        json!({"run_id":run,"name":"create_item",
        "authorization_ref":"approve-product","arguments":{"item_id":"FRAME","base_unit":"each",
            "expected_cursor":0,"idempotency_key":"product"}}),
    )
    .await;
    assert_eq!(item["ok"], true, "{item}");
    for other in [&zero_run, &bare_run] {
        let item = call(
            &host,
            "call_tool",
            json!({"run_id":other,"name":"create_item",
            "authorization_ref":"approve-product","arguments":{"item_id":"FRAME","base_unit":"each",
                "expected_cursor":0,"idempotency_key":"product"}}),
        )
        .await;
        assert_eq!(item["ok"], true, "{item}");
    }

    let operation = "mes.production.read_shift_attainment";
    let selection = json!({"line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08"});
    let closed = connect_mes_world(&db, &run, &site).await;
    let closed_card = call(&closed, "world.describe", json!({})).await;
    let closed_ops = closed_card["capabilities"]["operations"]
        .as_array()
        .unwrap();
    assert_eq!(closed_ops.len(), 28);
    assert!(closed_ops.iter().all(|op| op["id"] != operation));
    assert_eq!(
        call(
            &closed,
            "world.query",
            json!({"operation":operation,"arguments":selection}),
        )
        .await["code"],
        "UNSUPPORTED_CAPABILITY"
    );

    let flags = [site.as_slice(), &["--world-shift-attainment"]].concat();
    let reader = connect_mes_world(&db, &run, &flags).await;
    let card = call(&reader, "world.describe", json!({})).await;
    let ops = card["capabilities"]["operations"].as_array().unwrap();
    assert_eq!(ops.len(), 29);
    let declared = ops.iter().find(|op| op["id"] == operation).unwrap();
    assert_eq!(declared["status"], "enabled", "{declared}");
    assert_eq!(declared["produces"], "shift_attainment@1");
    assert_eq!(declared["analysis"]["contract"], "analysis_read@1");
    assert_eq!(declared["analysis"]["complete_analysis"], false);

    let before = call(&host, "get_run", json!({"run_id":run})).await;
    let first = call(
        &reader,
        "world.query",
        json!({"operation":operation,"arguments":selection}),
    )
    .await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["data"]["plan_quantity"], 100.0);
    assert_eq!(first["data"]["qualified_quantity"], 0.0);
    assert_eq!(first["data"]["pending_inspection_quantity"], 0.0);
    assert_eq!(first["data"]["attainment_rate"], 0.0);
    assert_eq!(first["data"]["gap_quantity"], 100.0);
    assert_eq!(first["data"]["hourly_plan_basis"], "shift_total_only");
    assert!(first["data"]["buckets"][0]["planned_quantity"].is_null());
    assert!(first["data"]["otif"].is_null());
    assert_eq!(first["data"]["otif_status"], "unavailable");
    assert_eq!(first["data"]["plan_version"], "PLAN-100");
    let again = call(
        &reader,
        "world.query",
        json!({"operation":operation,"arguments":selection}),
    )
    .await;
    assert_eq!(
        again["data"]["qualified_quantity"],
        first["data"]["qualified_quantity"]
    );
    assert_eq!(
        again["data"]["plan_quantity"],
        first["data"]["plan_quantity"]
    );
    let after = call(&host, "get_run", json!({"run_id":run})).await;
    assert_eq!(after["clock"], before["clock"], "{after}");
    assert_eq!(after["event_cursor"], before["event_cursor"], "{after}");

    let missing_shift = call(
        &reader,
        "world.query",
        json!({"operation":operation,"arguments":{
            "line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-09"
        }}),
    )
    .await;
    assert_eq!(missing_shift["code"], "NOT_VISIBLE", "{missing_shift}");

    for minute in 1..=6 {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let original = call(
        &reader,
        "world.query",
        json!({"operation":operation,"arguments":{
            "line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08","plan_as_of_minute":0
        }}),
    )
    .await;
    let current = call(
        &reader,
        "world.query",
        json!({"operation":operation,"arguments":{
            "line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08","plan_as_of_minute":6,
            "limit":1,"offset":0
        }}),
    )
    .await;
    assert_eq!(original["ok"], true, "{original}");
    assert_eq!(current["ok"], true, "{current}");
    assert_eq!(original["data"]["plan_quantity"], 100.0);
    assert_eq!(current["data"]["plan_quantity"], 100.0);
    assert_eq!(original["data"]["plan_as_of_minute"], 0);
    assert_eq!(current["data"]["plan_as_of_minute"], 6);
    if current["data"]["orders"].as_array().unwrap().len() == 1
        && current["data"]["next_offset"].is_number()
    {
        let page = call(
            &reader,
            "world.query",
            json!({"operation":operation,"arguments":{
                "line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08",
                "limit":1,"offset":1
            }}),
        )
        .await;
        assert_ne!(
            page["data"]["orders"][0]["work_order"],
            current["data"]["orders"][0]["work_order"]
        );
    }

    let zero_reader = connect_mes_world(&db, &zero_run, &flags).await;
    let zero_read = call(
        &zero_reader,
        "world.query",
        json!({"operation":operation,"arguments":selection}),
    )
    .await;
    assert_eq!(zero_read["ok"], true, "{zero_read}");
    assert_eq!(zero_read["data"]["plan_quantity"], 0.0);
    assert!(zero_read["data"]["attainment_rate"].is_null());

    let bare_reader = connect_mes_world(&db, &bare_run, &flags).await;
    let bare_card = call(&bare_reader, "world.describe", json!({})).await;
    let bare_op = bare_card["capabilities"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["id"] == operation)
        .unwrap();
    assert_eq!(bare_op["status"], "not_connected");
    assert_eq!(bare_op["reason"], "source_lacks_capability");
    assert_eq!(
        call(
            &bare_reader,
            "world.query",
            json!({"operation":operation,"arguments":selection}),
        )
        .await["code"],
        "UNSUPPORTED_CAPABILITY"
    );
}

#[tokio::test]
async fn p25_38_warehouse_calendar_replays_receipts_and_due_replenishment() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("warehouse-calendar.sqlite");
    let settings = directory.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["scenario_id"] = json!("wa-warehouse-calendar");
    definition["manufacturing"]["initial_stock"] = json!(0);
    definition["manufacturing"]["arrival_lot_sizes"] = json!([4, 6]);
    definition["event_rules"] = json!([
        {"event":"receipt_arrival","repeat":false,
            "delay":{"distribution":"uniform","min_minutes":6.1,"max_minutes":6.2}},
        {"event":"work_order_arrival","delay":{"distribution":"uniform","min_minutes":600.1,"max_minutes":600.2}},
    ]);
    definition["warehouse_calendar"] = json!({
        "receipts":{
            "STEEL":{"item_id":"STEEL","quantity":"6","unit":"each","location":"RAW-01",
                "first_day":0,"last_day":6,"minute_of_day":30,
                "exceptions":{"2":{"action":"cancel"},"3":{"action":"delay","delay_minutes":1455}}},
            "COOLANT":{"item_id":"COOLANT","quantity":"2.5","unit":"liter","location":"RAW-02",
                "first_day":1,"last_day":5,"every_days":2,"minute_of_day":60}
        },
        "replenishments":{
            "LINE-FILL-0":{"item_id":"STEEL","lot_id":"IN-STEEL-D0","quantity":"2","unit":"each",
                "from_location":"RAW-01","to_location":"LINE-01","day":0,"minute_of_day":30},
            "LINE-FILL-3":{"item_id":"STEEL","lot_id":"IN-STEEL-D3","quantity":"4","unit":"each",
                "from_location":"RAW-01","to_location":"LINE-01","day":3,"minute_of_day":30}
        }
    });
    for (field, value) in [
        ("minute_of_day", json!(1440)),
        ("every_days", json!(0)),
        ("quantity", json!("0.5")),
        (
            "exceptions",
            json!({"2":{"action":"delay","delay_minutes":0}}),
        ),
        ("exceptions", json!({"7":{"action":"cancel"}})),
    ] {
        let mut invalid = definition.clone();
        invalid["warehouse_calendar"]["receipts"]["STEEL"][field] = value;
        assert!(
            !register_definition(&db, invalid).status.success(),
            "{field}"
        );
    }
    let mut invalid = definition.clone();
    invalid["warehouse_calendar"]["replenishments"]["LINE-FILL-0"]["to_location"] = json!("RAW-01");
    assert!(!register_definition(&db, invalid).status.success());
    invalid = definition.clone();
    invalid["event_rules"][0]["event"] = json!("warehouse_calendar_tick");
    assert!(!register_definition(&db, invalid).status.success());

    let calendar = definition["warehouse_calendar"].clone();
    let rules = definition["event_rules"].clone();
    let result = register_definition(&db, definition.clone());
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    definition["version"] = json!(2);
    definition["warehouse_calendar"]["receipts"]["STEEL"]["exceptions"] = json!({});
    let result = register_definition(&db, definition);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let (host, _host) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let (control, _control) = connect_with_flags(
        &db,
        "0",
        &[
            "--scenario-tools",
            "--control-tools",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let start = async |version, key| {
        let base = call(
            &host,
            "open_scenario",
            json!({"scenario_id":"wa-warehouse-calendar","version":version}),
        )
        .await;
        assert_eq!(base["ok"], true, "{base}");
        let seeded = call(
            &host,
            "open_from_base",
            json!({"run_id":base["run_id"],"seed":43,"idempotency_key":key}),
        )
        .await;
        assert_eq!(seeded["ok"], true, "{seeded}");
        seeded["run_id"].clone()
    };
    let changed = start(1, "calendar-adjusted").await;
    let normal = start(2, "calendar-normal").await;

    for run in [&changed, &normal] {
        for minute in 1..=30 {
            let moved = call(
                &host,
                "advance_to",
                json!({"run_id":run,"target_minute":minute}),
            )
            .await;
            assert_eq!(moved["committed_minute"], minute, "{moved}");
        }
        let inventory = business(&host, run, "mes_status", json!({"work_order":"WO-1"})).await;
        assert_eq!(inventory["on_hand"], 10, "{inventory}");
    }

    let advance_window = async |run: &Value, from: u64, to: u64| {
        let result = call(
            &control,
            "advance_run",
            json!({"run_id":run,"max_minutes":to-from,"max_events":100}),
        )
        .await;
        assert_eq!(result["clock"], to, "{result}");
    };
    let checkpoint = 3 * 1440 + 30;
    for run in [&changed, &normal] {
        advance_window(run, 30, checkpoint).await;
    }
    let inspect = async |run: &Value| {
        let info = call(&control, "inspect_run", json!({"run_id":run})).await;
        assert_eq!(info["replay_verified"], true, "{info}");
        info
    };
    let before = inspect(&changed).await;
    let baseline = inspect(&normal).await;
    let events = |result: &Value| {
        result["replay"]["timeline"]["events"]
            .as_array()
            .unwrap()
            .clone()
    };
    let arrived_steel = |events: &[Value]| {
        events
            .iter()
            .filter_map(|event| event["payload"]["receipts"].as_array())
            .flatten()
            .filter(|receipt| receipt["item_id"] == "STEEL")
            .map(|receipt| {
                receipt["quantity"]
                    .as_str()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap()
            })
            .sum::<u64>()
    };
    // The downstream projection can reconcile a 12-piece gap at the deadline.
    // Only actual receipts contribute. The delay notice and due transfer add no stock.
    assert_eq!(arrived_steel(&events(&before)), 12);
    assert_eq!(arrived_steel(&events(&baseline)), 24);

    let state = call(&host, "get_run", json!({"run_id":changed})).await;
    let snapshot = call(
        &host,
        "save_snapshot",
        json!({"run_id":changed,
        "expected_committed_minute":checkpoint,"expected_event_cursor":state["event_cursor"],
        "expected_business_cursor":state["cursor"],"idempotency_key":"pending-delayed-receipt"}),
    )
    .await;
    assert_eq!(snapshot["ok"], true, "{snapshot}");
    let fork = call(
        &host,
        "open_from_snapshot",
        json!({
            "snapshot_id":snapshot["snapshot_id"],"idempotency_key":"calendar-fork"
        }),
    )
    .await;
    assert_eq!(fork["ok"], true, "{fork}");
    let fork = &fork["run_id"];
    for run in [&changed, &normal, fork] {
        advance_window(run, checkpoint, 10080).await;
    }
    let actual = inspect(&changed).await;
    assert_eq!(actual["replay"], inspect(fork).await["replay"]);
    let actual = events(&actual);
    let baseline = events(&inspect(&normal).await);
    assert_eq!(arrived_steel(&actual), 36);
    assert_eq!(arrived_steel(&baseline), 42);
    let older_rules = |events: &[Value]| {
        events
            .iter()
            .filter(|event| {
                matches!(
                    event["kind"].as_str(),
                    Some("receipt_arrival" | "work_order_arrival")
                )
            })
            .map(|event| json!([event["kind"], event["minute"], event["payload"]]))
            .collect::<Vec<_>>()
    };
    assert_eq!(older_rules(&actual), older_rules(&baseline));
    assert_eq!(older_rules(&actual)[0], json!(["receipt_arrival", 7, null]));
    let tick = |at| {
        actual
            .iter()
            .find(|event| event["minute"] == at && event["kind"] == "warehouse_calendar_tick")
            .unwrap()
    };
    assert_eq!(tick(30)["payload"]["receipts"][0]["lot_id"], "IN-STEEL-D0");
    assert_eq!(
        tick(30)["payload"]["replenishments"][0],
        json!({
            "transfer_id":"LINE-FILL-0","item_id":"STEEL","lot_id":"IN-STEEL-D0","quantity":"2",
            "unit":"each","from_location":"RAW-01","to_location":"LINE-01"
        })
    );
    assert_eq!(
        tick(1500)["payload"]["receipts"][0],
        json!({
            "schedule_id":"COOLANT","item_id":"COOLANT","lot_id":"IN-COOLANT-D1","quantity":"2.5",
            "unit":"liter","location":"RAW-02","planned_minute":1500
        })
    );
    let cancelled = &tick(2910)["payload"]["receipt_adjustments"][0];
    assert_eq!(cancelled["action"], "cancelled");
    assert!(cancelled["revised_minute"].is_null());
    assert!(tick(2910)["payload"].get("receipts").is_none());
    let delayed = &tick(checkpoint)["payload"]["receipt_adjustments"][0];
    assert_eq!(delayed["action"], "delayed");
    assert_eq!(delayed["revised_minute"], 5805);
    assert_eq!(
        tick(checkpoint)["payload"]["replenishments"][0]["lot_id"],
        "IN-STEEL-D3"
    );
    assert_eq!(
        tick(5805)["payload"]["receipts"][0]["lot_id"],
        "IN-STEEL-D3"
    );
    assert_eq!(
        tick(5805)["payload"]["receipts"][0]["planned_minute"],
        checkpoint
    );

    let (reader, _reader) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--world-read-run",
            changed.as_str().unwrap(),
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    assert!(
        !reader
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == "inspect_run")
    );
    assert_eq!(
        call(&reader, "inspect_run", json!({"run_id":changed})).await["code"],
        "UNKNOWN_TOOL"
    );
    for connection in [&host, &reader] {
        let visible = call(
            connection,
            "read_events",
            json!({"run_id":changed,"limit":100}),
        )
        .await;
        let visible = visible["events"].as_array().unwrap();
        assert!(
            visible
                .iter()
                .any(|event| event["kind"] == "receipt_arrival")
        );
        assert!(
            visible
                .iter()
                .all(|event| event["kind"] != "warehouse_calendar_tick")
        );
    }
    assert_eq!(
        call(&reader, "read_events", json!({"run_id":normal})).await["code"],
        "RUN_NOT_FOUND"
    );
    Box::pin(check_offline_warehouse_calendar(
        &directory.path().join("offline-warehouse.sqlite"),
        settings,
        calendar,
        rules,
        &actual,
    ))
    .await;
}

async fn check_offline_warehouse_calendar(
    db: &Path,
    settings: &str,
    calendar: Value,
    rules: Value,
    online_events: &[Value],
) {
    let mut definition = wa_device_fault_definition("wa-warehouse-offline");
    definition["model_parameters"]["alarm_enabled"] = json!(false);
    definition["manufacturing"]["initial_stock"] = json!(0);
    definition["warehouse_calendar"] = calendar;
    definition["event_rules"] = rules;
    let result = register_definition(db, definition);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    for (from, until) in [("0", "4350"), ("4350", "10080")] {
        let result = Command::new(acceptance_binary())
            .args(["offline-preheat", "--db"])
            .arg(db)
            .args([
                "--scenario",
                "wa-warehouse-offline",
                "--seed",
                "43",
                "--end",
                "10080",
                "--fine-after",
                "8640",
                "--from",
                from,
                "--until",
                until,
                "--production-site",
                "SITE-A",
                "--production-settings-db",
                settings,
            ])
            .output()
            .await
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let db = rusqlite::Connection::open(db).unwrap();
    let mut query = db
        .prepare("SELECT events FROM offline_preheat_segments ORDER BY start")
        .unwrap();
    let segments = query.query_map([], |row| row.get::<_, String>(0)).unwrap();
    let warehouse_facts = |events: &[Value]| {
        events
            .iter()
            .filter(|event| event["kind"] == "warehouse_calendar_tick")
            .map(|event| json!([event["minute"], event["payload"]]))
            .collect::<Vec<_>>()
    };
    let mut offline_facts = Vec::new();
    for segment in segments {
        let events: Vec<Value> = serde_json::from_str(&segment.unwrap()).unwrap();
        offline_facts.extend(warehouse_facts(&events));
    }
    assert_eq!(offline_facts, warehouse_facts(online_events));
}

#[tokio::test]
async fn p25_39_warehouse_reconciles_replenishment_with_committed_output() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("warehouse.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["manufacturing"]["initial_stock"] = json!(0);
    definition["manufacturing"]["machining_duration_minutes"] = json!(4);
    definition["manufacturing"]["assembly_duration_minutes"] = json!(3);
    definition["manufacturing"]["automatic_inspection"]["duration_minutes"] = json!(2);
    definition["warehouse_plan"] = json!({
        "legacy_raw":{"item_id":"WA-RAW","revision":1,"location":"RAW-01","unit":"each"},
        "cycle_counts":[{"count_id":"RAW-COUNT","key":{"item_id":"WA-RAW","revision":1,"location":"RAW-01","unit":"each"},
            "minute":8,"counted":"9"}]
    });
    definition["event_rules"] = json!([{"event":"work_order_arrival","repeat":false,
        "delay":{"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2}}]);
    definition["scenario_id"] = json!("wa-warehouse-no-arrival");
    let result = register_definition(&db, definition.clone());
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    definition["scenario_id"] = json!("wa-warehouse-arrival");
    definition["event_rules"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "event":"receipt_arrival","repeat":false,
            "delay":{"distribution":"uniform","min_minutes":6.1,"max_minutes":6.2}
        }));
    let result = register_definition(&db, definition);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let scope = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _child) =
        connect_with_flags(&db, "0", &[&["--world-execute"][..], &scope].concat()).await;
    let advance = async |run: &Value, minute| {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
        receipt
    };
    let run = open(&host, "wa-warehouse-arrival").await;
    let baseline = open(&host, "wa-warehouse-no-arrival").await;
    for minute in 1..=8 {
        advance(&run, minute).await;
        advance(&baseline, minute).await;
    }
    let read = async |run: &Value, tool: &str, fields: Value| {
        let mut arguments = fields;
        arguments["run_id"] = run.clone();
        let receipt = call(&host, tool, arguments).await;
        assert_eq!(receipt["ok"], true, "{receipt}");
        receipt
    };
    let shortage = read(
        &baseline,
        "read_material_readiness",
        json!({"blocked_only":true}),
    )
    .await;
    assert_eq!(
        shortage["items"][0]["requirements"][0]["shortage"], "10",
        "{shortage}"
    );
    let pending = read(&run, "read_stock_position", json!({"item_id":"WA-RAW"})).await;
    assert_eq!(pending["items"][0]["on_hand"], "10");
    assert_eq!(pending["items"][0]["reserved"], "10");
    assert_eq!(pending["items"][0]["available"], "0");
    assert_eq!(pending["items"][0]["age"]["unknown"], "10");
    let ready = read(
        &run,
        "read_material_readiness",
        json!({"work_order":"ARRIVAL-1"}),
    )
    .await;
    assert_eq!(ready["items"][0]["requirements"][0]["shortage"], "0");
    let counts = read(&run, "read_inventory_cycle_count", json!({"from_minute":0})).await;
    assert_eq!(counts["items"][0]["book"], "10");
    assert_eq!(counts["items"][0]["physical_variance"], "-1");
    assert_eq!(counts["items"][0]["book_variance"], "0");

    for minute in 9..=20 {
        let receipt = advance(&run, minute).await;
        if minute == 20 {
            assert_eq!(advance(&run, minute).await, receipt);
        }
    }
    let normal = read(&run, "read_warehouse_overview", json!({"from_minute":0})).await;
    let rows = normal["items"].as_array().unwrap();
    let raw = rows
        .iter()
        .find(|row| row["position"]["item_id"] == "WA-RAW")
        .unwrap();
    let finished = rows
        .iter()
        .find(|row| row["position"]["item_id"] == "WA-PART")
        .unwrap();
    assert_eq!(raw["position"]["location"], "RAW-01");
    assert_eq!(raw["window"]["received"], "10");
    assert_eq!(raw["window"]["issued"], "10");
    assert_eq!(raw["window"]["book_variance"], "0");
    assert_eq!(raw["coverage_days"], 0.0);
    assert_eq!(finished["position"]["location"], "RAW-02");
    assert_eq!(finished["window"]["received"], "10");
    assert_eq!(finished["window"]["closing"], "10");
    assert_eq!(finished["window"]["book_variance"], "0");
    assert!(finished["batches"][0]["arrival_minute"].is_number());
    let second_page = read(&run,"read_warehouse_overview",json!({
        "offset":1,"at_committed_minute":normal["committed_minute"],"at_business_cursor":normal["business_cursor"]
    })).await;
    assert_eq!(second_page["items"], json!([&rows[1]]));
    assert_eq!(
        call(
            &host,
            "read_warehouse_overview",
            json!({"run_id":run,"offset":1})
        )
        .await["code"],
        "INVALID_CURSOR"
    );
    let listed = call(&host, "search_tools", json!({"run_id":run,"query":"仓库"})).await;
    assert!(
        listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "read_warehouse_overview")
    );
    let nested = call(
        &host,
        "call_tool",
        json!({"run_id":run,"name":"read_warehouse_overview","arguments":{"from_minute":0}}),
    )
    .await;
    assert_eq!(nested, normal);
    let status = call(&host, "get_run", json!({"run_id":run})).await;
    let saved = call(
        &host,
        "save_snapshot",
        json!({"run_id":run,"expected_committed_minute":20,
        "expected_event_cursor":status["event_cursor"],"expected_business_cursor":status["cursor"],
        "idempotency_key":"warehouse-save"}),
    )
    .await;
    assert_eq!(saved["ok"], true, "{saved}");
    let fork = call(
        &host,
        "open_from_snapshot",
        json!({"snapshot_id":saved["snapshot_id"],"idempotency_key":"warehouse-fork"}),
    )
    .await;
    assert_eq!(fork["ok"], true, "{fork}");
    let restored = read(
        &fork["run_id"],
        "read_warehouse_overview",
        json!({"from_minute":0}),
    )
    .await;
    assert_eq!(restored["items"], normal["items"]);
    let (bound, _child) = connect_with_flags(
        &db,
        "0",
        &[
            &[
                "--world-read-only",
                "--world-read-run",
                run.as_str().unwrap(),
            ][..],
            &scope,
        ]
        .concat(),
    )
    .await;
    assert_eq!(
        call(&bound, "read_warehouse_overview", json!({"run_id":run})).await["code"],
        "UNKNOWN_TOOL"
    );
    assert_eq!(
        call(
            &bound,
            "describe_tool",
            json!({"run_id":run,"name":"read_warehouse_overview"})
        )
        .await["code"],
        "UNKNOWN_TOOL"
    );
    let (other, _child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-B",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    assert_eq!(
        call(&other, "read_warehouse_overview", json!({"run_id":run})).await["code"],
        "RUN_NOT_FOUND"
    );
}

#[tokio::test]
async fn p25_40_warehouse_calendar_posts_and_issues_only_released_stock() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("warehouse-joint.sqlite");
    let settings_file = directory.path().join("settings.sqlite");
    let settings = settings_file.to_str().unwrap();
    configure_site_a_with_receipt_policy(settings, &["SMT-1"], Some(false)).await;
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/smt-lot-holds.json")).unwrap();
    definition["scenario_id"] = json!("smt-warehouse-joint");
    definition["version"] = json!(1);
    definition["warehouse_plan"] = json!({});
    definition["warehouse_calendar"] = json!({
        "receipts":{
            "COMP":{"item_id":"COMPONENT","quantity":"6","unit":"each","location":"RAW-01",
                "first_day":0,"last_day":0,"minute_of_day":2},
            "WIRE":{"item_id":"WIRE","quantity":"2.5","unit":"m","location":"RAW-02",
                "first_day":0,"last_day":0,"minute_of_day":2},
            "DELAYED":{"item_id":"WIRE","quantity":"1","unit":"m","location":"RAW-02",
                "first_day":0,"last_day":0,"minute_of_day":2,"exceptions":{"0":{"action":"delay","delay_minutes":4}}},
            "CANCELLED":{"item_id":"COMPONENT","quantity":"9","unit":"each","location":"RAW-01",
                "first_day":0,"last_day":0,"minute_of_day":2,"exceptions":{"0":{"action":"cancel"}}}
        },
        "replenishments":{
            "FILL":{"item_id":"COMPONENT","lot_id":"IN-COMP-D0","quantity":"3","unit":"each",
                "from_location":"RAW-01","to_location":"RAW-02","day":0,"minute_of_day":2},
            "HELD":{"item_id":"COMPONENT","lot_id":"REEL-C","quantity":"3","unit":"each",
                "from_location":"RAW-01","to_location":"RAW-02","day":0,"minute_of_day":2}
        }
    });
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let scope = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _host) =
        connect_with_flags(&db, "0", &[&["--world-execute"][..], &scope].concat()).await;
    let (control, _control) = connect_with_flags(
        &db,
        "0",
        &[&["--scenario-tools", "--control-tools"][..], &scope].concat(),
    )
    .await;
    let run = open(&host, "smt-warehouse-joint").await;
    prepare_smt_shared_material(&host, &run, true).await;
    let write = async |run: &Value, name: &str, key: &str, mut args: Value| {
        args["idempotency_key"] = json!(key);
        args["expected_cursor"] =
            call(&host, "get_run", json!({"run_id":run})).await["cursor"].clone();
        call(&host, "call_tool", json!({
            "run_id":run,"name":name,"authorization_ref":format!("warehouse-{key}"),"arguments":args
        })).await
    };
    let apply = async |run: &Value, name: &str, key: &str, args: Value| {
        let result = write(run, name, key, args).await;
        assert_eq!(result["ok"], true, "{name}: {result}");
        result
    };
    for (name, key, args) in [
        (
            "create_item",
            "wire",
            json!({"item_id":"WIRE","base_unit":"m"}),
        ),
        (
            "create_item_revision",
            "wire-rev",
            json!({"item_id":"WIRE","revision":1,"name":"Wire"}),
        ),
        (
            "activate_revision",
            "wire-active",
            json!({"revision_type":"item","item_id":"WIRE","revision":1}),
        ),
        (
            "hold_stock_lot",
            "hold",
            json!({"lot_id":"REEL-C","hold_id":"H-1","reason":"Incoming inspection"}),
        ),
    ] {
        apply(&run, name, key, args).await;
    }
    let readiness = async |run: &Value| {
        let result = call(
            &host,
            "read_material_readiness",
            json!({"run_id":run,"work_order":"WO-A"}),
        )
        .await;
        assert_eq!(result["ok"], true, "{result}");
        result["items"][0]["requirements"][0].clone()
    };
    let held_only = readiness(&run).await;
    assert_eq!(held_only["required"], "2");
    assert_eq!(held_only["available"], "0");
    assert_eq!(held_only["shortage"], "2");
    let advance = async |run: &Value, minute| {
        let result = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(result["committed_minute"], minute, "{result}");
        result
    };
    advance(&run, 1).await;
    let status = call(&host, "get_run", json!({"run_id":run})).await;
    let checkpoint = call(&host, "save_snapshot", json!({
        "run_id":run,"expected_committed_minute":1,"expected_event_cursor":status["event_cursor"],
        "expected_business_cursor":status["cursor"],"idempotency_key":"before-calendar"
    })).await;
    assert_eq!(checkpoint["ok"], true, "{checkpoint}");
    let fork = call(
        &host,
        "open_from_snapshot",
        json!({
            "snapshot_id":checkpoint["snapshot_id"],"idempotency_key":"calendar-replay"
        }),
    )
    .await;
    assert_eq!(fork["ok"], true, "{fork}");

    let overview = async |run: &Value| {
        let result = call(
            &host,
            "read_warehouse_overview",
            json!({"run_id":run,"from_minute":0}),
        )
        .await;
        assert_eq!(result["ok"], true, "{result}");
        result["items"].clone()
    };
    let position = |items: &Value, item: &str, location: &str| -> Value {
        items
            .as_array()
            .unwrap()
            .iter()
            .find(|row| {
                row["position"]["item_id"] == item && row["position"]["location"] == location
            })
            .unwrap()
            .clone()
    };
    for candidate in [&run, &fork["run_id"]] {
        let tick = advance(candidate, 2).await;
        assert_eq!(advance(candidate, 2).await, tick);
        let arrived = overview(candidate).await;
        let raw = position(&arrived, "COMPONENT", "RAW-01");
        assert_eq!(raw["on_hand"], "6");
        assert_eq!(raw["quality_held"], "3");
        assert_eq!(raw["available"], "3");
        assert_eq!(raw["window"]["received"], "6");
        assert_eq!(raw["window"]["transferred_out"], "3");
        let line = position(&arrived, "COMPONENT", "RAW-02");
        assert_eq!(line["on_hand"], "3");
        assert_eq!(readiness(candidate).await["shortage"], "0");
        assert_eq!(line["batches"][0]["arrival_minute"], 2);
        let ready_lot = &line["batches"][0]["lot_id"];
        assert_eq!(position(&arrived, "WIRE", "RAW-02")["on_hand"], "2.5");
        let held = write(
            candidate,
            "reserve_material",
            "held",
            json!({
                "reservation_id":"RS-HELD","work_order":"WO-A","lot_id":"REEL-C","quantity":"2"
            }),
        )
        .await;
        assert_eq!(held["code"], "MATERIAL_HELD", "{held}");
        apply(
            candidate,
            "reserve_material",
            "reserve",
            json!({
                "reservation_id":"RS-READY","work_order":"WO-A","lot_id":ready_lot,"quantity":"2"
            }),
        )
        .await;
        assert_eq!(
            position(&overview(candidate).await, "COMPONENT", "RAW-02")["available"],
            "1"
        );
        let reserved = position(&overview(candidate).await, "COMPONENT", "RAW-02");
        assert_eq!(
            reserved["batches"][0]["affected_work_orders"],
            json!(["WO-A"])
        );
        apply(
            candidate,
            "pick_material",
            "pick",
            json!({"reservation_id":"RS-READY"}),
        )
        .await;
        apply(
            candidate,
            "issue_material_to_operation",
            "issue",
            json!({
                "reservation_id":"RS-READY","operation":"placement"
            }),
        )
        .await;
        for minute in 3..=6 {
            advance(candidate, minute).await;
        }
        let after = overview(candidate).await;
        let booked = readiness(candidate).await;
        assert_eq!(booked["issued"], "2");
        assert_eq!(booked["shortage"], "0");
        let summary = call(
            &host,
            "read_warehouse_overview",
            json!({"run_id":candidate,"from_minute":0}),
        )
        .await;
        assert_eq!(
            summary["calendar_postings"],
            json!({"posted":4,"rejected":1})
        );
        let source = position(&after, "COMPONENT", "RAW-01");
        let destination = position(&after, "COMPONENT", "RAW-02");
        let wire = position(&after, "WIRE", "RAW-02");
        assert_eq!(source["quality_held"], "3");
        assert_eq!(destination["window"]["transferred_in"], "3");
        assert_eq!(destination["window"]["issued"], "2");
        assert_eq!(destination["window"]["closing"], "1");
        assert_eq!(wire["on_hand"], "3.5");
        assert!(
            wire["batches"].as_array().unwrap().iter().any(|batch| {
                batch["lot_id"] == "IN-DELAYED-D0" && batch["arrival_minute"] == 6
            })
        );
        assert!(
            after
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["window"]["book_variance"] == "0")
        );
        let inspected = call(&control, "inspect_run", json!({"run_id":candidate})).await;
        assert_eq!(inspected["replay_verified"], true, "{inspected}");
    }
    assert_eq!(overview(&run).await, overview(&fork["run_id"]).await);
    let unfinished: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM warehouse_advancing", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(unfinished, 0);
}

#[tokio::test]
async fn p25_41_planning_interventions_preserve_history_and_queue_ranks() {
    let folder = tempfile::tempdir().unwrap();
    let db = folder.path().join("planning.sqlite");
    let settings = folder.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["scenario_id"] = json!("wa-planning-interventions");
    definition["planning_interventions"] = json!(true);
    definition["manufacturing"]["machining_duration_minutes"] = json!(24);
    definition["production_flow"]["devices"]
        .as_array_mut()
        .unwrap()
        .retain(|device| device["work_center"] != "WA-VMC" || device["id"] == "VMC-01");
    definition["event_rules"][0]["delay"] =
        json!({"distribution":"uniform","min_minutes":5.1,"max_minutes":5.2});
    definition["analysis_plan"] = json!({"due":{"WO-1":[
        {"effective_minute":0,"due_minute":80},
        {"effective_minute":20,"due_minute":100}
    ]}});
    let mut forged = definition.clone();
    forged["event_rules"].as_array_mut().unwrap().push(json!({
        "event":"urgent_work_order_inserted","delay":{"distribution":"uniform","min_minutes":1,"max_minutes":2}
    }));
    assert!(!register_definition(&db, forged).status.success());
    let mut event_only = definition.clone();
    event_only["scenario_id"] = json!("wa-planning-interventions-only");
    event_only.as_object_mut().unwrap().remove("analysis_plan");
    let registered = register_definition(&db, event_only);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    let site = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _host) =
        connect_with_flags(&db, "0", &[&["--world-execute"][..], &site].concat()).await;
    let (control, _control) = connect_with_flags(
        &db,
        "0",
        &[&["--scenario-tools", "--control-tools"][..], &site].concat(),
    )
    .await;
    let tool = "apply_planning_intervention";
    assert!(
        control
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|spec| spec.name == tool)
    );
    assert!(
        !host
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|spec| spec.name == tool)
    );
    let base = call(
        &host,
        "open_scenario",
        json!({"scenario_id":"wa-planning-interventions","version":1}),
    )
    .await;
    let seeded = call(
        &host,
        "open_from_base",
        json!({"run_id":base["run_id"],"seed":43,"idempotency_key":"plan-base"}),
    )
    .await;
    assert_eq!(seeded["ok"], true, "{seeded}");
    let run = &seeded["run_id"];
    let advance = async |run: &Value, from, to| {
        for minute in from..=to {
            let receipt = call(
                &host,
                "advance_to",
                json!({"run_id":run,"target_minute":minute}),
            )
            .await;
            assert_eq!(receipt["committed_minute"], minute, "{receipt}");
        }
    };
    advance(run, 1, 18).await;
    let get_run = async || call(&host, "get_run", json!({"run_id":run})).await;
    let before = get_run().await;
    let initial = call(&control, "read_events", json!({"run_id":run})).await;
    let arrivals: Vec<_> = initial["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["kind"] == "work_order_arrival")
        .map(|event| format!("ARRIVAL-{}", event["cursor"]))
        .collect();
    assert_eq!(arrivals.len(), 3, "{initial}");
    assert_eq!(
        business(
            &host,
            run,
            "get_work_order",
            json!({"work_order":arrivals[0]})
        )
        .await["status"],
        "running"
    );
    for order in &arrivals[1..] {
        assert_eq!(
            business(&host, run, "get_work_order", json!({"work_order":order})).await["status"],
            "planned"
        );
    }

    let write = json!({"run_id":run,"idempotency_key":"plan-urgent","expected_cursor":before["cursor"],
        "intervention":{"action":"insert_urgent","priority":8,"due_minute":40}});
    assert_eq!(
        call(&host, tool, write.clone()).await["code"],
        "UNKNOWN_TOOL"
    );
    let mut stale = write.clone();
    stale["expected_cursor"] = json!(0);
    assert_eq!(
        call(&control, tool, stale).await["code"],
        "VERSION_CONFLICT"
    );
    let (inserted, retry) = tokio::join!(
        call(&control, tool, write.clone()),
        call(&control, tool, write.clone())
    );
    assert_eq!(inserted["ok"], true, "{inserted}");
    assert_eq!(retry, inserted);
    let urgent = &inserted["work_order"];
    let mut conflict = write;
    conflict["intervention"]["due_minute"] = json!(41);
    assert_eq!(
        call(&control, tool, conflict).await["code"],
        "IDEMPOTENCY_CONFLICT"
    );

    let mut cursor = inserted["cursor"].clone();
    for (key, order, due) in [
        ("plan-due", urgent.clone(), 56),
        ("plan-baseline-due", json!("WO-1"), 90),
        ("plan-unknown-due", json!(arrivals[1]), 24),
    ] {
        let changed = call(
            &control,
            tool,
            json!({"run_id":run,"idempotency_key":key,"expected_cursor":cursor,
            "intervention":{"action":"change_due","work_order":order,"due_minute":due}}),
        )
        .await;
        assert_eq!(changed["effective_minute"], 18, "{changed}");
        cursor = changed["cursor"].clone();
    }
    let changed_priority = json!({"run_id":run,"name":"set_dispatch_priority","authorization_ref":"planning-priority",
        "arguments":{"work_order":arrivals[2],"priority":7,"expected_cursor":cursor,"idempotency_key":"plan-priority"}});
    let raised = call(&host, "call_tool", changed_priority.clone()).await;
    assert_eq!(raised["priority"], 7, "{raised}");
    assert_eq!(call(&host, "call_tool", changed_priority).await, raised);

    let inspect = async |target: &Value| {
        let result = call(&control, "inspect_run", json!({"run_id":target})).await;
        assert_eq!(result["replay_verified"], true, "{result}");
        result["replay"].clone()
    };
    let evidence = inspect(run).await;
    let events = evidence["timeline"]["events"].as_array().unwrap();
    let planning: Vec<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event["kind"].as_str().unwrap(),
                "urgent_work_order_inserted"
                    | "work_order_due_changed"
                    | "work_order_priority_changed"
            )
        })
        .collect();
    assert_eq!(planning.len(), 5, "{planning:?}");
    assert_eq!(
        planning[0]["payload"],
        json!({
            "work_order":urgent,"priority":8,"due_minute":40,"affected_work_orders":[
                {"work_order":arrivals[1],"previous_rank":1,"new_rank":2},
                {"work_order":arrivals[2],"previous_rank":2,"new_rank":3}
            ]
        })
    );
    assert_eq!(
        planning[1]["payload"],
        json!({
            "work_order":urgent,"priority":8,"previous_due_minute":40,"due_minute":56,"effective_minute":18
        })
    );
    assert_eq!(planning[2]["payload"]["previous_due_minute"], 80);
    assert!(planning[3]["payload"]["previous_due_minute"].is_null());
    assert_eq!(
        planning[4]["payload"]["affected_work_orders"],
        json!([
            {"work_order":arrivals[2],"previous_rank":3,"new_rank":2},
            {"work_order":arrivals[1],"previous_rank":2,"new_rank":3}
        ])
    );

    let read_changes = async |target: &Value, order: &Value, at| {
        call(
            &host,
            "read_planning_changes",
            json!({"run_id":target,"work_order":order,"at_minute":at}),
        )
        .await
    };
    let read_overview = async |target: &Value| {
        call(&host, "read_planning_overview", json!({"run_id":target})).await
    };
    let urgent_list = call(
        &host,
        "read_planning_orders",
        json!({"run_id":run,"view":"urgent"}),
    )
    .await;
    let urgent_rows = urgent_list["items"].as_array().unwrap();
    assert_eq!(urgent_rows.len(), 1, "{urgent_list}");
    assert_eq!(urgent_rows[0]["work_order"], *urgent);
    assert_eq!(urgent_rows[0]["priority"], 8);
    assert_eq!(urgent_rows[0]["arrived_minute"], 18);
    assert_eq!(urgent_rows[0]["due_minute"], 56);
    assert_eq!(urgent_rows[0]["urgency_source"], "urgent_inserted");
    let overview = read_overview(run).await;
    assert_eq!(overview["backlog"]["urgent_open"], 1, "{overview}");
    assert_eq!(overview["buckets"][0]["arrivals"], 4, "{overview}");

    let urgent_history = read_changes(run, urgent, 18).await;
    assert_eq!(urgent_history["current_due"], 56);
    assert_eq!(urgent_history["due_at_minute"], 56);
    let history = urgent_history["items"].as_array().unwrap();
    assert_eq!(history.len(), 2, "{urgent_history}");
    assert_eq!(history[0]["kind"], "urgent_inserted");
    assert_eq!(history[0]["due_minute"], 40);
    assert_eq!(history[0]["event_cursor"], planning[0]["cursor"]);
    assert_eq!(
        history[0]["impact"]["affected_orders"],
        json!([
            {"work_order":arrivals[1],"before_rank":1,"after_rank":2},
            {"work_order":arrivals[2],"before_rank":2,"after_rank":3}
        ])
    );
    assert!(history[0]["impact"]["before_rank"].is_null());
    assert_eq!(history[1]["previous_due_minute"], 40);
    assert_eq!(history[1]["due_minute"], 56);
    assert_eq!(history[1]["effective_minute"], 18);
    assert_eq!(history[1]["event_cursor"], planning[1]["cursor"]);
    let before_urgent = read_changes(run, urgent, 17).await;
    assert!(before_urgent["due_at_minute"].is_null(), "{before_urgent}");
    assert_eq!(before_urgent["items"], json!([]));
    let neighbor = read_changes(run, &json!(arrivals[1]), 18).await;
    assert_eq!(neighbor["current_due"], 24);
    let changes = neighbor["items"].as_array().unwrap();
    assert_eq!(changes.len(), 3, "{neighbor}");
    assert_eq!(changes[0], history[0]);
    assert_eq!(changes[1]["kind"], "due_revision");
    assert_eq!(changes[2]["kind"], "priority_change");
    assert_eq!(changes[2]["event_cursor"], planning[4]["cursor"]);
    assert_eq!(changes[2]["impact"]["before_rank"], 3);
    assert_eq!(changes[2]["impact"]["after_rank"], 2);
    assert_eq!(
        changes[2]["impact"]["affected_orders"],
        json!([
            {"work_order":arrivals[1],"before_rank":2,"after_rank":3}
        ])
    );

    let binding = [
        &["--world-protocol", "--world-run", run.as_str().unwrap()][..],
        &site,
    ]
    .concat();
    let (legacy, _legacy) = connect_with_flags(&db, "0", &binding).await;
    let reader = connect_mes_world(&db, run, &site).await;
    for (connection, target) in [(&legacy, run), (&reader, run)] {
        assert!(
            !connection
                .list_all_tools()
                .await
                .unwrap()
                .iter()
                .any(|spec| spec.name == "read_planning_changes"
                    || spec.name == "read_planning_overview")
        );
        assert!(
            connection
                .peer()
                .call_tool(
                    CallToolRequestParams::new("read_planning_changes".to_owned()).with_arguments(
                        json!({"run_id":target,"work_order":urgent})
                            .as_object()
                            .unwrap()
                            .clone()
                    ),
                )
                .await
                .is_err()
        );
    }
    let denied = reader
        .peer()
        .call_tool(
            CallToolRequestParams::new(tool.to_owned()).with_arguments(serde_json::Map::new()),
        )
        .await;
    assert!(denied.is_err());
    for (site, target) in [("SITE-B", run.as_str().unwrap()), ("SITE-A", "absent-run")] {
        let invalid = Command::new(acceptance_binary())
            .args(["mes-world", "--db"])
            .arg(&db)
            .args([
                "--world-run",
                target,
                "--production-site",
                site,
                "--production-settings-db",
                settings,
            ])
            .output()
            .await
            .unwrap();
        assert!(!invalid.status.success());
        assert!(String::from_utf8_lossy(&invalid.stderr).contains("Cannot bind the world"));
    }
    let card = call(&reader, "world.describe", json!({})).await;
    let scope = card["capabilities"]["source"]["instance"].as_str().unwrap();
    let start = format!("{scope}-{}", before["event_cursor"]);
    assert!(
        card["capabilities"]["event_kinds"]
            .as_array()
            .unwrap()
            .contains(&json!("urgent_work_order_inserted"))
    );
    assert!(
        !reader
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|spec| spec.name == tool)
    );
    let legacy_card = call(&legacy, "world.describe", json!({})).await;
    let legacy_scope = legacy_card["capabilities"]["source"]["instance"]
        .as_str()
        .unwrap();
    let legacy_start = format!("{legacy_scope}-{}", before["event_cursor"]);
    assert!(
        call(&legacy, "world.subscribe", json!({"cursor":legacy_start})).await["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        call(
            &host,
            "read_events",
            json!({"run_id":run,"after":before["event_cursor"]})
        )
        .await["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let page = call(
        &reader,
        "world.subscribe",
        json!({"cursor":start,"limit":1}),
    )
    .await;
    assert_eq!(page["events"][0]["payload"], planning[0]["payload"]);
    let next = call(
        &reader,
        "world.subscribe",
        json!({"cursor":page["next_cursor"]}),
    )
    .await;
    for (public, fact) in next["events"]
        .as_array()
        .unwrap()
        .iter()
        .zip(&planning[1..])
    {
        assert_eq!(public["payload"], fact["payload"]);
    }
    assert_eq!(next["events"].as_array().unwrap().len(), 4);
    let query = async |arguments: Value| {
        call(
            &reader,
            "world.query",
            json!({"operation":"mes.work_order.read_plan","arguments":arguments}),
        )
        .await
    };
    let waterline = get_run().await;
    assert_eq!(
        query(json!({"work_order":urgent,"at_minute":17})).await["code"],
        "NOT_VISIBLE"
    );
    assert_eq!(
        query(json!({"work_order":urgent,"at_minute":18})).await["data"]["due_minute"],
        56
    );
    assert_eq!(
        query(json!({"work_order":"WO-1","at_minute":17})).await["data"]["due_minute"],
        80
    );
    assert_eq!(
        query(json!({"work_order":"WO-1","at_minute":18})).await["data"]["due_minute"],
        90
    );
    assert_eq!(
        query(json!({"work_order":urgent,"at_minute":19})).await["code"],
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        query(json!({"work_order":urgent,"run_id":"another-run"})).await["code"],
        "INVALID_ARGUMENT"
    );
    assert_eq!(get_run().await, waterline);

    let checkpoint = call(&host, "save_snapshot", json!({"run_id":run,"expected_committed_minute":18,
        "expected_event_cursor":waterline["event_cursor"],"expected_business_cursor":waterline["cursor"],
        "idempotency_key":"planning-checkpoint"})).await;
    assert_eq!(checkpoint["ok"], true, "{checkpoint}");
    let resumed = call(
        &host,
        "open_from_snapshot",
        json!({"snapshot_id":checkpoint["snapshot_id"],
        "idempotency_key":"planning-resume"}),
    )
    .await;
    assert_eq!(resumed["ok"], true, "{resumed}");
    let fork = &resumed["run_id"];
    for target in [run, fork] {
        advance(target, 19, 32).await;
        assert_eq!(
            business(
                &host,
                target,
                "get_work_order",
                json!({"work_order":urgent})
            )
            .await["status"],
            "running"
        );
    }
    assert_eq!(inspect(run).await, inspect(fork).await);
    assert_eq!(
        query(json!({"work_order":"WO-1","at_minute":20})).await["data"]["due_minute"],
        100
    );

    let order = json!("WO-1");
    assert_eq!(read_changes(run, &order, 17).await["due_at_minute"], 80);
    assert_eq!(read_changes(run, &order, 18).await["due_at_minute"], 90);
    let later = read_changes(run, &order, 20).await;
    assert_eq!(later["due_at_minute"], 100);
    assert_eq!(later["items"][2]["previous_due_minute"], 90);
    assert_eq!(later["items"][2]["due_minute"], 100);
    for target in [run, fork] {
        let summary = read_overview(target).await;
        assert_eq!(summary["delivery"]["due_orders"], 1, "{summary}");
        assert_eq!(summary["delivery"]["due_open"], 1, "{summary}");
        assert_eq!(summary["delivery"]["on_time_orders"], 0, "{summary}");
        assert_eq!(summary["backlog"]["overdue_open"], 1, "{summary}");
        let overdue = call(
            &host,
            "read_planning_orders",
            json!({"run_id":target,"view":"overdue"}),
        )
        .await;
        assert_eq!(overdue["items"].as_array().unwrap().len(), 1, "{overdue}");
        assert_eq!(overdue["items"][0]["work_order"], arrivals[1]);
        assert_eq!(overdue["items"][0]["delay_minutes"], 8);
        assert_eq!(
            read_changes(target, urgent, 18).await["items"],
            urgent_history["items"]
        );
        assert_eq!(
            read_changes(target, &json!(arrivals[1]), 18).await["items"],
            neighbor["items"]
        );
    }

    let event_only = open(&host, "wa-planning-interventions-only").await;
    let inserted = call(&control, tool, json!({"run_id":event_only,"idempotency_key":"event-only",
        "expected_cursor":0,"intervention":{"action":"insert_urgent","priority":8,"due_minute":40}})).await;
    assert_eq!(inserted["ok"], true, "{inserted}");
    let discovered = call(
        &host,
        "search_tools",
        json!({"run_id":event_only,"query":"planning"}),
    )
    .await;
    assert!(
        discovered["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "read_planning_changes"),
        "{discovered}"
    );
    let described = call(
        &host,
        "describe_tool",
        json!({"run_id":event_only,"name":"read_planning_changes"}),
    )
    .await;
    assert_eq!(
        described["tool"]["name"], "read_planning_changes",
        "{described}"
    );
    let nested = call(
        &host,
        "call_tool",
        json!({"run_id":event_only,
        "name":"read_planning_changes","arguments":{"work_order":inserted["work_order"]}}),
    )
    .await;
    assert_eq!(nested["due_at_minute"], 40, "{nested}");
    assert_eq!(nested["items"].as_array().unwrap().len(), 1, "{nested}");
    assert_eq!(nested["items"][0]["kind"], "urgent_inserted");

    let disabled = call(
        &host,
        "open_scenario",
        json!({"scenario_id":"wa-cnc","version":1}),
    )
    .await;
    let off = call(&control, tool, json!({"run_id":disabled["run_id"],"idempotency_key":"disabled",
        "expected_cursor":0,"intervention":{"action":"insert_urgent","priority":8,"due_minute":40}})).await;
    assert_eq!(off["code"], "PLANNING_INTERVENTION_UNAVAILABLE", "{off}");
}

#[tokio::test]
async fn p25_44_planning_reconciles_due_orders_and_confirmed_queue_impact() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("planning.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["scenario_id"] = json!("wa-planning-acceptance");
    definition["work_orders"] = json!(["WO-1", "WO-2", "WO-CANCEL"]);
    definition["manufacturing"]["initial_stock"] = json!(10);
    definition["manufacturing"]["machining_duration_minutes"] = json!(4);
    definition["manufacturing"]["assembly_duration_minutes"] = json!(3);
    definition["manufacturing"]["automatic_inspection"]["duration_minutes"] = json!(2);
    definition["capabilities"].as_array_mut().unwrap().extend([
        json!("create_work_order"),
        json!("update_draft_order"),
        json!("cancel_work_order"),
    ]);
    definition["event_rules"] = json!([{"event":"work_order_arrival","repeat":false,
        "delay":{"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2}}]);
    definition["analysis_plan"] = json!({
        "urgent_orders":["ZZ-URGENT"],
        "due":{
            "WO-CANCEL":[{"effective_minute":0,"due_minute":1}],
            "WO-1":[{"effective_minute":0,"due_minute":6},{"effective_minute":10,"due_minute":4}],
            "ARRIVAL-1":[{"effective_minute":0,"due_minute":19}],
            "ZZ-URGENT":[{"effective_minute":0,"due_minute":5}]
        }
    });
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let scope = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _child) =
        connect_with_flags(&db, "0", &[&["--world-execute"][..], &scope].concat()).await;
    let run = open(&host, "wa-planning-acceptance").await;
    let request = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] =
            call(&host, "get_run", json!({"run_id":run})).await["cursor"].clone();
        args["idempotency_key"] = json!(key);
        json!({"run_id":run,"name":name,"arguments":args,"authorization_ref":key})
    };
    let apply = async |name: &str, key: &str, args: Value| {
        let accepted = call(&host, "call_tool", request(name, key, args).await).await;
        assert_eq!(accepted["ok"], true, "{name}: {accepted}");
    };
    let advance = async |minute| {
        let ack = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(ack["committed_minute"], minute, "{ack}");
    };
    let read = async |name: &str, mut args: Value| {
        args["run_id"] = run.clone();
        let result = call(&host, name, args).await;
        assert_eq!(result["ok"], true, "{result}");
        result
    };
    advance(1).await;
    apply(
        "cancel_work_order",
        "cancel-sample",
        json!({"work_order":"WO-CANCEL","reason":"Customer withdrew"}),
    )
    .await;
    apply("create_work_order","register-urgent",json!({
        "work_order":"ZZ-URGENT","template_work_order":"WO-1","source_demand":"CUSTOMER-PRIORITY"
    })).await;
    apply(
        "release_work_order",
        "release-old",
        json!({"work_order":"WO-1"}),
    )
    .await;
    apply(
        "release_work_order",
        "release-urgent",
        json!({"work_order":"ZZ-URGENT"}),
    )
    .await;
    let priority = request(
        "set_dispatch_priority",
        "priority",
        json!({"work_order":"ZZ-URGENT","priority":9}),
    )
    .await;
    let picked = call(&host, "call_tool", priority.clone()).await;
    assert_eq!(picked["ok"], true, "{picked}");
    assert_eq!(call(&host, "call_tool", priority).await, picked);

    for minute in 2..=20 {
        advance(minute).await;
    }
    let summary = read(
        "read_planning_overview",
        json!({"from_minute":0,"bucket_minutes":60}),
    )
    .await;
    assert_eq!(
        summary["delivery"],
        json!({
            "due_orders":3,"on_time_orders":1,"on_time_rate":1.0/3.0,"due_open":2,
            "missing_due":1,"completion_time_unknown":0
        }),
        "{summary}"
    );
    assert_eq!(summary["backlog"]["awaiting_release"], 1);
    assert_eq!(summary["backlog"]["overdue_open"], 2);
    assert_eq!(summary["buckets"][0]["arrivals"], 2);
    assert_eq!(summary["buckets"][0]["qualified_completions"], 1);
    let due = read("read_planning_orders", json!({"view":"due","limit":1})).await;
    assert_eq!(due["items"][0]["work_order"], "ZZ-URGENT");
    assert_eq!(due["items"][0]["deviation_minutes"], 15);
    let page = read(
        "read_planning_orders",
        json!({"view":"due","offset":1,
        "at_business_cursor":due["business_cursor"],"at_committed_minute":due["committed_minute"]}),
    )
    .await;
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        call(
            &host,
            "read_planning_orders",
            json!({"run_id":run,"offset":1})
        )
        .await["code"],
        "INVALID_CURSOR"
    );

    let urgent = read("read_planning_orders", json!({"view":"urgent"})).await;
    assert_eq!(urgent["items"].as_array().unwrap().len(), 1);
    assert_eq!(urgent["items"][0]["arrived_minute"], 1);
    let impact = read("read_planning_changes", json!({"work_order":"ZZ-URGENT"})).await;
    assert_eq!(impact["items"].as_array().unwrap().len(), 2);
    assert_eq!(impact["items"][1]["impact"]["before_rank"], 2);
    assert_eq!(impact["items"][1]["impact"]["after_rank"], 1);
    assert_eq!(
        impact["items"][1]["impact"]["affected_orders"],
        json!([{"work_order":"WO-1","before_rank":1,"after_rank":2}])
    );
    let world = connect_mes_world(
        &db,
        &run,
        &[&["--world-planning-analysis"][..], &scope].concat(),
    )
    .await;
    let data = assert_query_sample(
        &world,
        "mes.planning.read_changes",
        json!({"work_order":"ZZ-URGENT"}),
    )
    .await;
    assert_eq!(data["items"], impact["items"]);
    let historical = read(
        "read_planning_changes",
        json!({"work_order":"WO-1","at_minute":9}),
    )
    .await;
    assert_eq!(historical["due_at_minute"], 6);
    assert_eq!(historical["current_due"], 4);
    let revised = read("read_planning_changes", json!({"work_order":"WO-1"})).await;
    assert!(
        revised["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |change| change["kind"] == "priority_change" && change["work_order"] == "ZZ-URGENT"
            )
    );
    let last_due = revised["items"].as_array().unwrap().last().unwrap();
    assert_eq!(last_due["effective_minute"], 10);
    assert_eq!(last_due["previous_due_minute"], 6);

    let tools = call(&host, "search_tools", json!({"run_id":run,"query":"准交"})).await;
    assert!(
        tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "read_planning_overview")
    );
    let described = call(
        &host,
        "describe_tool",
        json!({"run_id":run,"name":"read_planning_overview"}),
    )
    .await;
    assert_eq!(described["tool"]["name"], "read_planning_overview");
    assert_eq!(
        call(
            &host,
            "call_tool",
            json!({"run_id":run,"name":"read_planning_overview",
        "arguments":{"from_minute":0,"bucket_minutes":60}})
        )
        .await,
        summary
    );

    let status = call(&host, "get_run", json!({"run_id":run})).await;
    let snapshot = call(
        &host,
        "save_snapshot",
        json!({"run_id":run,"expected_committed_minute":20,
        "expected_business_cursor":status["cursor"],"expected_event_cursor":status["event_cursor"],
        "idempotency_key":"planning-snapshot"}),
    )
    .await;
    assert_eq!(snapshot["ok"], true, "{snapshot}");
    let fork = call(
        &host,
        "open_from_snapshot",
        json!({"snapshot_id":snapshot["snapshot_id"],"idempotency_key":"planning-fork"}),
    )
    .await;
    assert_eq!(fork["ok"], true, "{fork}");
    let restored = call(
        &host,
        "read_planning_changes",
        json!({"run_id":fork["run_id"],"work_order":"ZZ-URGENT"}),
    )
    .await;
    assert_eq!(restored["items"], impact["items"]);
    assert_eq!(call(&host, "get_run", json!({"run_id":run})).await, status);

    let (reader, _reader) = connect_with_flags(
        &db,
        "0",
        &[
            &[
                "--world-read-only",
                "--world-read-run",
                run.as_str().unwrap(),
            ][..],
            &scope,
        ]
        .concat(),
    )
    .await;
    assert_eq!(
        call(&reader, "read_planning_overview", json!({"run_id":run})).await["code"],
        "UNKNOWN_TOOL"
    );
    let tools = call(
        &reader,
        "search_tools",
        json!({"run_id":run,"query":"准交"}),
    )
    .await;
    assert!(tools["tools"].as_array().unwrap().is_empty());
    let (other, _other) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-B",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    assert_eq!(
        call(&other, "read_planning_overview", json!({"run_id":run})).await["code"],
        "RUN_NOT_FOUND"
    );
}

#[tokio::test]
async fn p25_45_planning_distinguishes_missing_evidence_from_material_shortage() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("planning-stock.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_site_a(settings, &["MACH-01", "MACH-02", "ASM-01", "QA-01"]).await;
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-partial-lot-transfers.json")).unwrap();
    definition["scenario_id"] = json!("cnc-planning-stock");
    definition["version"] = json!(1);
    definition["analysis_plan"] = json!({"due":{"WO-1":[{"effective_minute":0,"due_minute":0}]}});
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let (host, _child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let run = open(&host, "cnc-planning-stock").await;
    let apply = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] =
            call(&host, "get_run", json!({"run_id":run})).await["cursor"].clone();
        args["idempotency_key"] = json!(key);
        let ack = call(
            &host,
            "call_tool",
            json!({"run_id":run,"name":name,"arguments":args,"authorization_ref":key}),
        )
        .await;
        assert_eq!(ack["ok"], true, "{name}: {ack}");
    };
    for (index,(name,args)) in [
        ("create_item",json!({"item_id":"FRAME","base_unit":"each"})),
        ("create_item",json!({"item_id":"WIRE","base_unit":"m"})),
        ("create_item_revision",json!({"item_id":"FRAME","revision":1,"name":"Frame"})),
        ("create_item_revision",json!({"item_id":"WIRE","revision":1,"name":"Wire"})),
        ("activate_revision",json!({"revision_type":"item","item_id":"FRAME","revision":1})),
        ("activate_revision",json!({"revision_type":"item","item_id":"WIRE","revision":1})),
        ("create_bom_revision",json!({"item_id":"FRAME","revision":1})),
        ("set_bom_components",json!({"item_id":"FRAME","revision":1,"components":{"WIRE":{"revision":1,"quantity":2,"unit":"m"}}})),
        ("activate_revision",json!({"revision_type":"bom","item_id":"FRAME","revision":1})),
        ("create_route_revision",json!({"item_id":"FRAME","revision":1})),
        ("set_route_operations",json!({"item_id":"FRAME","revision":1,"operations":{"machining":{"work_center":"MACH-01","predecessors":[]}}})),
        ("activate_revision",json!({"revision_type":"route","item_id":"FRAME","revision":1})),
        ("create_inspection_plan_revision",json!({"plan_id":"QA","revision":1,"characteristics":{"width":{"unit":"mm","lower_limit":1,"upper_limit":2}}})),
        ("activate_inspection_plan_revision",json!({"plan_id":"QA","revision":1})),
    ].into_iter().enumerate() {
        apply(name,&format!("plan-input-{index}"),args).await;
    }
    let mut args = json!({"work_order":"WO-1","definition_selection":{"item_id":"FRAME","inspection_plan_id":"QA"}});
    let ready = business(&host, &run, "get_release_readiness", args.clone()).await;
    assert_eq!(ready["ready"], true, "{ready}");
    args["snapshot_fingerprint"] = ready["definition_snapshot"]["fingerprint"].clone();
    apply("release_work_order", "release-frame", args).await;
    let advance = call(&host, "advance_to", json!({"run_id":run,"target_minute":1})).await;
    assert_eq!(advance["committed_minute"], 1, "{advance}");
    let read = async |view| {
        call(
            &host,
            "read_planning_orders",
            json!({"run_id":run,"view":view,"work_order":"WO-1"}),
        )
        .await
    };
    let missing = read("overdue").await;
    assert!(
        missing["items"][0]["material_requirements"][0]["available"].is_null(),
        "{missing}"
    );
    assert!(missing["items"][0]["start_blocked"].is_null(), "{missing}");
    apply("create_receipt","receive-wire",json!({"receipt_id":"RC-PLAN","item_id":"WIRE","revision":1,"quantity":"3","requires_inspection":false})).await;
    apply(
        "assign_receipt_tracking",
        "track-wire",
        json!({"receipt_id":"RC-PLAN","lot_id":"WIRE-A","supplier_lot":"SUP","location":"RAW-01"}),
    )
    .await;
    apply("post_receipt", "post-wire", json!({"receipt_id":"RC-PLAN"})).await;
    let shortage = read("start_blocked").await;
    assert_eq!(
        shortage["items"][0]["material_requirements"][0]["available"], "3",
        "{shortage}"
    );
    assert_eq!(
        shortage["items"][0]["material_requirements"][0]["shortage"],
        "17"
    );
    assert_eq!(
        read("overdue").await["items"][0]["cause"],
        "material_shortage"
    );
}

#[tokio::test]
async fn p25_46_bound_trend_exposes_wip_and_overdue_series() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("trend-wip.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["scenario_id"] = json!("wa-trend-wip");
    definition["work_orders"] = json!(["WO-1", "WO-DUE", "WO-GAP"]);
    definition["order_arrival_template"] = json!("WO-1");
    definition["manufacturing"]["initial_stock"] = json!(20);
    definition["manufacturing"]["machining_duration_minutes"] = json!(30);
    definition["manufacturing"]["assembly_duration_minutes"] = json!(30);
    definition["manufacturing"]["automatic_inspection"]["duration_minutes"] = json!(30);
    definition["event_rules"] = json!([{"event":"work_order_arrival","repeat":false,
        "delay":{"distribution":"uniform","min_minutes":100.1,"max_minutes":100.2}}]);
    definition["analysis_plan"] = json!({
        "due":{"WO-DUE":[{"effective_minute":0,"due_minute":5}]}
    });
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let scope = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _host_child) =
        connect_with_flags(&db, "0", &[&["--world-execute"][..], &scope].concat()).await;
    let run = open(&host, "wa-trend-wip").await;
    let apply = async |name: &str, key: &str, mut args: Value| {
        args["expected_cursor"] =
            call(&host, "get_run", json!({"run_id":run})).await["cursor"].clone();
        args["idempotency_key"] = json!(key);
        let accepted = call(
            &host,
            "call_tool",
            json!({"run_id":run,"name":name,"arguments":args,"authorization_ref":key}),
        )
        .await;
        assert_eq!(accepted["ok"], true, "{name}: {accepted}");
    };
    apply(
        "release_work_order",
        "release-due",
        json!({"work_order":"WO-DUE"}),
    )
    .await;
    apply(
        "release_work_order",
        "release-gap",
        json!({"work_order":"WO-GAP"}),
    )
    .await;
    for minute in 1..=20 {
        let ack = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(ack["committed_minute"], minute, "{ack}");
    }
    let (reader, _reader_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
            "--world-read-run",
            run.as_str().unwrap(),
        ],
    )
    .await;
    let tool = "read_production_trend";
    let args = json!({"run_id":run,"after_minute":18,"limit":2});
    let result = call(&reader, tool, args.clone()).await;
    assert_eq!(result, call(&host, tool, args).await, "{result}");
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["committed_minute"], 20);
    assert_eq!(result["next_after_minute"], 20);
    assert_eq!(result["has_more"], false);
    let series = result["trend"]["series"].as_array().unwrap();
    assert_eq!(series.len(), 4, "{result}");
    assert_eq!(series[0]["key"], "good_output_cum");
    assert_eq!(series[1]["key"], "wip_order_count");
    assert_eq!(series[2]["key"], "overdue_open_order_count");
    assert_eq!(series[3]["key"], "missing_due_order_count");
    assert_eq!(series[1]["unit"], "单");
    assert_eq!(series[1]["points"], json!([[19, 2], [20, 2]]), "{result}");
    assert_eq!(series[2]["points"], json!([[19, 1], [20, 1]]), "{result}");
    assert_eq!(series[3]["points"], json!([[19, 1], [20, 1]]), "{result}");
    for forbidden in [json!("missing-run")] {
        assert_eq!(
            call(&reader, tool, json!({"run_id":forbidden,"after_minute":0})).await,
            json!({"ok":false,"code":"RUN_NOT_FOUND","field":"run_id"})
        );
    }
}

#[tokio::test]
async fn p25_47_work_order_stage_changeover_and_blockage_facts() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("lean-stages.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let mut definition = wa_device_fault_definition("wa-lean-stages");
    definition["model_parameters"] = json!({"alarm_enabled":false});
    definition["work_order_stages"] = json!(true);
    definition["manufacturing"]["initial_stock"] = json!(0);
    definition["manufacturing"]["machining_duration_minutes"] = json!(4);
    definition["event_rules"][0]["delay"] =
        json!({"distribution":"uniform","min_minutes":2.1,"max_minutes":2.2});
    definition["equipment_facts"] = json!({"devices":{
        "VMC-01":{},
        "VMC-02":{},
        "VMC-03":{"changeovers":[{"from_minute":3,"to_minute":5,"from_part":"PART-A","to_part":"PART-B"}]}
    }});
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    let host_flags = [
        "--world-execute",
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
        "--production-start",
        "2026-01-16T07:00:00Z",
    ];
    let (host, _host_child) = connect_with_flags(&db, "0", &host_flags).await;
    let base = open(&host, "wa-lean-stages").await;
    let opened = call(
        &host,
        "open_from_base",
        json!({"run_id":base,"seed":43,"idempotency_key":"lean-stages-seed"}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = opened["run_id"].clone();
    for minute in 1..=8 {
        let ack = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(ack["committed_minute"], minute, "{ack}");
    }

    let (control, _control_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--scenario-tools",
            "--control-tools",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let inspect = call(&control, "inspect_run", json!({"run_id":run})).await;
    assert_eq!(inspect["replay_verified"], true, "{inspect}");
    let events = inspect["replay"]["timeline"]["events"].as_array().unwrap();
    let stages: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "work_order_stage_changed")
        .collect();
    assert!(
        stages.iter().any(|event| {
            event["payload"]["stage"] == "waiting_material"
                && event["payload"]["work_order"]
                    .as_str()
                    .unwrap()
                    .starts_with("ARRIVAL-")
        }),
        "{stages:?}"
    );
    assert!(
        stages.iter().all(|event| {
            let stage = event["payload"]["stage"].as_str();
            stage.is_none()
                || matches!(
                    stage.unwrap(),
                    "waiting_material"
                        | "waiting_equipment"
                        | "processing"
                        | "waiting_quality"
                        | "rework"
                )
        }),
        "{stages:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event["kind"] == "cnc_changeover_started"),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event["kind"] == "cnc_changeover_completed"),
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| {
            event["kind"] == "equipment_state_changes"
                && event["payload"]["changes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|change| {
                        change["state"] == "waiting_material" || change["state"] == "blocked"
                    })
        }),
        "{events:?}"
    );

    let control_page = call(&control, "read_events", json!({"run_id":run,"limit":100})).await;
    assert!(
        control_page["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["kind"] == "work_order_stage_changed"),
        "{control_page}"
    );

    let (reader, _reader_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
            "--world-read-run",
            run.as_str().unwrap(),
        ],
    )
    .await;
    let bound = call(&reader, "read_events", json!({"run_id":run,"limit":100})).await;
    assert!(
        bound["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["kind"] != "work_order_stage_changed"),
        "{bound}"
    );
}

#[tokio::test]
async fn p25_48_lean_flow_and_overview_reads() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("lean-flow.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let mut definition = wa_device_fault_definition("wa-lean-flow");
    definition["model_parameters"] = json!({"alarm_enabled":false});
    definition["work_order_stages"] = json!(true);
    definition["manufacturing"]["initial_stock"] = json!(0);
    definition["manufacturing"]["machining_duration_minutes"] = json!(4);
    definition["event_rules"][0]["delay"] =
        json!({"distribution":"uniform","min_minutes":2.1,"max_minutes":2.2});
    definition["equipment_facts"] = json!({"devices":{
        "VMC-01":{},
        "VMC-02":{},
        "VMC-03":{"changeovers":[{"from_minute":3,"to_minute":5,"from_part":"PART-A","to_part":"PART-B"}]}
    }});
    definition["analysis_plan"] = json!({"due":{"WO-1":[{"effective_minute":0,"due_minute":1}]}});
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    let host_flags = [
        "--world-execute",
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
        "--production-start",
        "2026-01-16T07:00:00Z",
    ];
    let (host, _host_child) = connect_with_flags(&db, "0", &host_flags).await;
    let base = open(&host, "wa-lean-flow").await;
    let opened = call(
        &host,
        "open_from_base",
        json!({"run_id":base,"seed":43,"idempotency_key":"lean-flow-seed"}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = opened["run_id"].clone();
    for minute in 1..=8 {
        let ack = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(ack["committed_minute"], minute, "{ack}");
    }
    let (control, _control_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--scenario-tools",
            "--control-tools",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;

    let tools = call(&host, "search_tools", json!({"run_id":run,"query":"lean"})).await;
    let names: Vec<_> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"read_work_order_flow"), "{tools}");
    assert!(names.contains(&"read_lean_overview"), "{tools}");

    let overview = call(
        &host,
        "read_lean_overview",
        json!({"run_id":run,"from_minute":0,"to_minute":8}),
    )
    .await;
    assert_eq!(overview["ok"], true, "{overview}");
    assert!(
        overview["waiting"]["by_activity_minutes"]["waiting_material"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "{overview}"
    );
    assert!(
        overview["waiting"]["changeover_minutes"].as_u64().unwrap() >= 2,
        "{overview}"
    );
    assert!(overview["oee"].is_object(), "{overview}");
    assert!(overview["gaps"]["oee"].is_null(), "{overview}");
    assert_eq!(
        overview["gaps"]["available"], "warehouse_overview_not_assembled",
        "{overview}"
    );
    assert_eq!(
        overview["gaps"]["fpy"], "quality_overview_not_assembled",
        "{overview}"
    );
    assert!(overview["gaps"]["delivery"].is_null(), "{overview}");
    assert!(overview["gaps"]["wip"].is_null(), "{overview}");
    assert!(
        overview["wip"]["overdue_open_order_count"].is_number(),
        "{overview}"
    );
    assert!(
        overview["bottleneck"]["waiting_material_minutes"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "{overview}"
    );
    assert!(
        overview["bottleneck"]["equipment_waiting_material_minutes"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "{overview}"
    );
    assert!(overview["delivery"]["due_orders"].is_number(), "{overview}");
    assert!(
        overview["delivery"]["missing_due"].as_u64().unwrap() >= 1,
        "{overview}"
    );

    let order = overview["waiting"]["work_order_count"].as_u64().unwrap() > 0;
    assert!(order, "{overview}");
    let sample = call(&control, "inspect_run", json!({"run_id":run})).await;
    let work_order = sample["replay"]["timeline"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "work_order_stage_changed")
        .unwrap()["payload"]["work_order"]
        .as_str()
        .unwrap()
        .to_owned();
    let flow = call(
        &host,
        "read_work_order_flow",
        json!({"run_id":run,"work_order":work_order,"from_minute":0,"to_minute":8}),
    )
    .await;
    assert_eq!(flow["ok"], true, "{flow}");
    assert!(
        flow["flow"]["by_activity_minutes"]["waiting_material"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "{flow}"
    );
    assert!(
        flow["flow"]["unclassified_minutes"].as_u64().is_some(),
        "{flow}"
    );

    let (reader, _reader_child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-read-only",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
            "--world-read-run",
            run.as_str().unwrap(),
        ],
    )
    .await;
    let denied = call(
        &reader,
        "read_lean_overview",
        json!({"run_id":run,"from_minute":0}),
    )
    .await;
    assert_eq!(denied["code"], "UNKNOWN_TOOL", "{denied}");
}

#[tokio::test]
async fn p25_49_planning_stage_attribution_on_open_orders() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("lean-stage-cause.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let mut definition = wa_device_fault_definition("wa-lean-stage-cause");
    definition["model_parameters"] = json!({"alarm_enabled":false});
    definition["work_order_stages"] = json!(true);
    definition["manufacturing"]["initial_stock"] = json!(0);
    definition["manufacturing"]["machining_duration_minutes"] = json!(4);
    definition["event_rules"][0]["delay"] =
        json!({"distribution":"uniform","min_minutes":2.1,"max_minutes":2.2});
    definition["equipment_facts"] = json!({"devices":{"VMC-01":{},"VMC-02":{},"VMC-03":{}}});
    definition["analysis_plan"] = json!({"due":{"WO-1":[{"effective_minute":0,"due_minute":1}]}});
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    let host_flags = [
        "--world-execute",
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
        "--production-start",
        "2026-01-16T07:00:00Z",
    ];
    let (host, _host_child) = connect_with_flags(&db, "0", &host_flags).await;
    let base = open(&host, "wa-lean-stage-cause").await;
    let opened = call(
        &host,
        "open_from_base",
        json!({"run_id":base,"seed":43,"idempotency_key":"lean-stage-cause"}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = opened["run_id"].clone();
    for minute in 1..=6 {
        let ack = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(ack["committed_minute"], minute, "{ack}");
    }

    let orders = call(
        &host,
        "read_planning_orders",
        json!({"run_id":run,"view":"all"}),
    )
    .await;
    assert_eq!(orders["ok"], true, "{orders}");
    let items = orders["items"].as_array().unwrap();
    let staged: Vec<_> = items
        .iter()
        .filter(|row| row["current_stage"].as_str() == Some("waiting_material"))
        .collect();
    assert!(!staged.is_empty(), "{orders}");
    assert!(
        staged.iter().any(|row| row["cause"] == "material_shortage"),
        "{orders}"
    );
}

#[tokio::test]
async fn p25_51_planning_lists_flow_drillable_instances() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("planning-flow-ids.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let mut definition = wa_device_fault_definition("wa-planning-flow-ids");
    definition["model_parameters"] = json!({"alarm_enabled": false});
    definition["work_order_stages"] = json!(true);
    definition["manufacturing"]["initial_stock"] = json!(40);
    definition["manufacturing"]["machining_duration_minutes"] = json!(4);
    definition["event_rules"][0]["delay"] =
        json!({"distribution": "uniform", "min_minutes": 2.1, "max_minutes": 2.2});
    definition["equipment_facts"] = json!({"devices": {"VMC-01": {}, "VMC-02": {}, "VMC-03": {}}});
    definition["analysis_plan"] =
        json!({"due": {"WO-1": [{"effective_minute": 0, "due_minute": 1}]}});
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    let host_flags = [
        "--world-execute",
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
        "--production-start",
        "2026-01-16T07:00:00Z",
    ];
    let (host, _host_child) = connect_with_flags(&db, "0", &host_flags).await;
    let base = open(&host, "wa-planning-flow-ids").await;
    let opened = call(
        &host,
        "open_from_base",
        json!({"run_id": base, "seed": 43, "idempotency_key": "planning-flow-ids"}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = opened["run_id"].clone();
    for minute in 1..=8 {
        let ack = call(
            &host,
            "advance_to",
            json!({"run_id": run, "target_minute": minute}),
        )
        .await;
        assert_eq!(ack["committed_minute"], minute, "{ack}");
    }

    let overview = call(
        &host,
        "read_planning_overview",
        json!({"run_id": run, "from_minute": 0, "bucket_minutes": 480}),
    )
    .await;
    assert_eq!(overview["ok"], true, "{overview}");
    let wip_count = overview["backlog"]["work_in_process"].as_u64().unwrap();
    assert!(wip_count >= 1, "{overview}");

    for view in ["due", "overdue"] {
        let listed = call(
            &host,
            "read_planning_orders",
            json!({"run_id": run, "view": view, "limit": 100}),
        )
        .await;
        assert_eq!(listed["ok"], true, "{view}: {listed}");
        let items = listed["items"].as_array().unwrap();
        assert!(
            items.iter().all(|row| row["work_order"] != "WO-1"),
            "{view} must exclude arrival-template shell: {listed}"
        );
    }

    let mut wip_ids = Vec::new();
    let mut offset = 0_u64;
    let cursor = overview["business_cursor"].clone();
    let clock = overview["committed_minute"].clone();
    loop {
        let page = call(
            &host,
            "read_planning_orders",
            json!({
                "run_id": run,
                "view": "work_in_process",
                "limit": 25,
                "offset": offset,
                "at_business_cursor": cursor,
                "at_committed_minute": clock
            }),
        )
        .await;
        assert_eq!(page["ok"], true, "{page}");
        for row in page["items"].as_array().unwrap() {
            let id = row["work_order"].as_str().unwrap().to_owned();
            assert_ne!(id, "WO-1", "{page}");
            assert!(
                id.starts_with("ARRIVAL-"),
                "expected arrival instance, got {id}"
            );
            wip_ids.push(id);
        }
        match page["next_offset"].as_u64() {
            Some(next) => offset = next,
            None => break,
        }
    }
    assert_eq!(wip_ids.len() as u64, wip_count, "{overview} vs {wip_ids:?}");

    let sample = &wip_ids[0];
    let flow = call(
        &host,
        "read_work_order_flow",
        json!({"run_id": run, "work_order": sample, "from_minute": 0, "to_minute": 8}),
    )
    .await;
    assert_eq!(flow["ok"], true, "{sample}: {flow}");
    assert!(flow["flow"]["segments"].as_array().is_some(), "{flow}");

    let template_flow = call(
        &host,
        "read_work_order_flow",
        json!({"run_id": run, "work_order": "WO-1", "from_minute": 0, "to_minute": 8}),
    )
    .await;
    assert_eq!(
        template_flow["code"], "WORK_ORDER_NOT_FOUND",
        "{template_flow}"
    );

    let bucket_wip = overview["buckets"].as_array().unwrap().last().unwrap()["work_in_process"]
        .as_u64()
        .unwrap();
    assert_eq!(bucket_wip, wip_count, "{overview}");
}

#[test]
fn world_catalog_json_lists_mutex_site_and_reason_codes() {
    let output = std::process::Command::new(acceptance_binary())
        .args(["world-catalog", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let catalog: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(catalog["ok"], true);
    assert_eq!(catalog["reason_code"], "not_enabled");
    assert_eq!(catalog["catalog_version"], "1");

    let entries = catalog["entries"].as_array().unwrap();
    assert!(!entries.is_empty());

    let archive = entries
        .iter()
        .find(|row| row["id"] == "mes.production.read_archive_trend")
        .unwrap();
    assert_eq!(archive["enable_flags"], json!(["--world-archive-reads"]));
    assert_eq!(archive["separate_connection"], true);
    assert_eq!(
        archive["conflicts_with_flags"],
        json!(["--world-equipment-list"])
    );
    assert!(
        archive["requires"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "production_site_binding")
    );

    let capacity = entries
        .iter()
        .find(|row| row["id"] == "mes.production.read_shift_capacity_snapshot")
        .unwrap();
    assert_eq!(capacity["enable_flags"], json!([]));
    assert_eq!(capacity["accepted_by"], "mom-mcp mes-world");
    assert!(
        capacity["requires"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "analysis_plan.shift_capacity")
    );

    for row in entries {
        assert_eq!(row["reason_code"], "not_enabled");
        assert_eq!(row["maturity"], "prototype");
        assert!(row.get("id").and_then(Value::as_str).is_some());
        assert!(row.get("label").and_then(Value::as_str).is_some());
        assert!(
            row["enable_flags"]
                .as_array()
                .unwrap()
                .iter()
                .all(|flag| flag.as_str().unwrap().starts_with("--"))
        );
    }

    let text = String::from_utf8(output.stdout.clone()).unwrap();
    for leak in ["token", "MOM_ODOO", "/srv/", "password", "secret"] {
        assert!(
            !text
                .to_ascii_lowercase()
                .contains(&leak.to_ascii_lowercase()),
            "catalog leaked {leak}"
        );
    }

    let help = String::from_utf8(
        std::process::Command::new(acceptance_binary())
            .args(["stdio", "--help"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    for flag in catalog["stdio_enable_flags"].as_array().unwrap() {
        let name = flag.as_str().unwrap();
        assert!(
            help.contains(name),
            "stdio --help missing catalog switch {name}"
        );
    }
    assert!(!help.contains("--world-card-v1-2"));

    let rejected = std::process::Command::new(acceptance_binary())
        .args(["stdio", "--db", "probe.sqlite3", "--world-card-v1-2"])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        stderr.contains("--world-card-v1-2")
            || stderr.contains("unexpected argument")
            || stderr.contains("unexpected"),
        "{stderr}"
    );
}

#[tokio::test]
async fn p25_52_execute_manager_reads_carry_world_protocol_envelope() {
    const OVERVIEW: &str = "read_equipment_overview";
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("execute-envelope.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let scenario = "wa-execute-envelope";
    let mut definition = wa_device_fault_definition(scenario);
    definition["production_flow"]["lines"] = json!([{"id":"VMC-LINE","workshop":"W-A"}]);
    definition["production_flow"]["work_centers"][0]["line"] = json!("VMC-LINE");
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    let (host, _child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
            "--production-start",
            "2026-01-15T16:00:00Z",
        ],
    )
    .await;
    let tools = host.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|tool| tool.name == OVERVIEW));
    assert!(tools.iter().all(|tool| !tool.name.starts_with("world.")));
    assert!(tools.iter().any(|tool| tool.name == "advance_to"));

    let run = open(&host, scenario).await;
    for minute in 1..=2 {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
        assert!(receipt.get("protocol_version").is_none(), "{receipt}");
    }

    let success = call_raw(
        &host,
        OVERVIEW,
        json!({"run_id":run,"from_minute":0,"to_minute":2}),
    )
    .await;
    assert_eq!(success["ok"], true, "{success}");
    assert_eq!(success["protocol_version"], 1, "{success}");
    assert_eq!(success["operation"], OVERVIEW, "{success}");
    assert_eq!(success["truncated"], false, "{success}");
    assert_eq!(success["data"]["committed_minute"], 2, "{success}");
    assert_eq!(success["as_of"], "2026-01-15T16:02:00+00:00", "{success}");
    assert!(
        success["as_of"].as_str().is_some(),
        "envelope as_of must be an RFC3339 string, got {success}"
    );
    assert_eq!(success["data"]["ok"], true, "{success}");
    assert!(success["data"].get("items").is_some(), "{success}");

    let failure = call_raw(&host, OVERVIEW, json!({"run_id":"unknown","from_minute":0})).await;
    assert_eq!(failure["ok"], false, "{failure}");
    assert_eq!(failure["protocol_version"], 1, "{failure}");
    assert_eq!(failure["code"], "RUN_NOT_FOUND", "{failure}");
    assert!(
        failure["message"].as_str().is_some_and(|m| !m.is_empty()),
        "{failure}"
    );
    assert!(failure.get("data").is_none(), "{failure}");
}

#[tokio::test]
async fn p25_53_manager_and_archive_limit_bounds_are_declared_and_enforced() {
    fn limit_bounds(schema: &Value) -> (u64, u64) {
        let limit = &schema["properties"]["limit"];
        (
            limit["minimum"].as_u64().expect("limit minimum"),
            limit["maximum"].as_u64().expect("limit maximum"),
        )
    }

    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("limit-bounds.sqlite");
    let settings_path = directory.path().join("settings.sqlite");
    let settings = settings_path.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let scenario = "wa-limit-bounds";
    let mut definition = wa_device_fault_definition(scenario);
    definition["production_flow"]["lines"] = json!([{"id":"VMC-LINE","workshop":"W-A"}]);
    definition["production_flow"]["work_centers"][0]["line"] = json!("VMC-LINE");
    let registered = register_definition(&db, definition);
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );

    let (host, _child) = connect_with_flags(
        &db,
        "0",
        &[
            "--world-execute",
            "--world-quality-analysis",
            "--production-site",
            "SITE-A",
            "--production-settings-db",
            settings,
        ],
    )
    .await;
    let tools = host.list_all_tools().await.unwrap();
    for name in [
        "read_equipment_overview",
        "read_quality_disposition_queue",
        "read_quality_cohort",
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("{name} must be listed"));
        let schema = Value::Object((*tool.input_schema).clone());
        assert_eq!(limit_bounds(&schema), (1, 100), "{name} schema {schema}");
    }

    let run = open(&host, scenario).await;
    let receipt = call(&host, "advance_to", json!({"run_id":run,"target_minute":1})).await;
    assert_eq!(receipt["committed_minute"], 1, "{receipt}");

    let over = call_raw(
        &host,
        "read_equipment_overview",
        json!({"run_id":run,"from_minute":0,"limit":101}),
    )
    .await;
    assert_eq!(over["ok"], false, "{over}");
    assert_eq!(over["code"], "INVALID_ARGUMENT", "{over}");

    let quality_over = call_raw(
        &host,
        "read_quality_disposition_queue",
        json!({"run_id":run,"limit":101}),
    )
    .await;
    assert_eq!(quality_over["ok"], false, "{quality_over}");
    assert_eq!(quality_over["code"], "INVALID_ARGUMENT", "{quality_over}");

    let cohort_over = call_raw(
        &host,
        "read_quality_cohort",
        json!({"run_id":run,"from_minute":0,"limit":500}),
    )
    .await;
    assert_eq!(cohort_over["ok"], false, "{cohort_over}");
    assert_eq!(cohort_over["code"], "INVALID_ARGUMENT", "{cohort_over}");

    // Manager desktop reads stay on --world-execute (no world.describe). Confirm the
    // protocol surface has no projected card for these tool names.
    assert!(tools.iter().all(|tool| !tool.name.starts_with("world.")));
}

#[tokio::test]
async fn p25_54_empty_production_windows_preserve_visibility() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("window-runs.sqlite");
    let settings = directory.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["production_flow"]["lines"] = json!([{"id":"LINE-A","workshop":"W-A"}]);
    definition["production_flow"]["work_centers"][0]["line"] = json!("LINE-A");
    definition["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("create_item"));
    let shift = json!({"line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08",
        "product":"FRAME","routing_version":"route-1","demand_quantity":10,"processes":[
        {"id":"machining","mode":{"kind":"machine","equipment_class":"vertical_mill","devices":["VMC-01"]}}
    ]});
    let mut future = shift.clone();
    future["local_date"] = json!("2026-03-09");
    definition["analysis_plan"] = json!({
        "planned_stops":{"VMC-01":[{"from_minute":10,"to_minute":25}]},
        "shift_capacity":[shift,future]
    });
    for (scenario, delay) in [("wa-window-quiet", 1390.1), ("wa-window-active", 1.1)] {
        definition["scenario_id"] = json!(scenario);
        definition["event_rules"] = json!([{"event":"work_order_arrival","repeat":false,
            "delay":{"distribution":"uniform","min_minutes":delay,"max_minutes":delay+0.1}}]);
        let registered = register_definition(&db, definition.clone());
        assert!(registered.status.success(), "{registered:?}");
    }
    let site = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let flags = [&["--production-start", "2026-03-08T08:00:00Z"][..], &site].concat();
    let (host, _host) =
        connect_with_flags(&db, "0", &[&["--world-execute"][..], &flags].concat()).await;
    let (control, _control) = connect_with_flags(
        &db,
        "0",
        &[&["--scenario-tools", "--control-tools"][..], &flags].concat(),
    )
    .await;
    let empty = open(&host, "wa-window-quiet").await;
    let active = open(&host, "wa-window-active").await;
    let reader = connect_mes_world(&db, &empty, &site).await;
    let active_reader = connect_mes_world(&db, &active, &site).await;
    let shift_op = "mes.production.read_shift_capacity_snapshot";
    let calendar_op = "mes.equipment.read_calendar";
    let shift_args = json!({"line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08"});
    let calendar_args = json!({"equipment_id":"VMC-01","local_date":"2026-03-08"});
    let query = async |client: &RunningService<RoleClient, ()>, operation, arguments| {
        call(
            client,
            "world.query",
            json!({"operation":operation,"arguments":arguments}),
        )
        .await
    };
    let opt_in = |mut args: Value| {
        args["report_empty_window"] = json!(true);
        args
    };
    let card = call(&reader, "world.describe", json!({})).await;
    for op in [shift_op, calendar_op] {
        let declaration = card["capabilities"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == op)
            .unwrap();
        assert!(
            declaration["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|param| param["name"] == "report_empty_window"
                    && param["type"] == "boolean"
                    && param["required"] == false)
        );
    }
    let advance_by = async |run: &Value, minutes, expected| {
        let receipt = call(
            &control,
            "advance_run",
            json!({"run_id":run,"max_minutes":minutes,"max_events":16}),
        )
        .await;
        assert_eq!(receipt["clock"], expected, "{receipt}");
    };
    advance_by(&empty, 1379, 1379).await;
    let almost = query(&reader, calendar_op, opt_in(calendar_args.clone())).await;
    assert_eq!(almost["ok"], true, "{almost}");
    advance_by(&empty, 1, 1380).await;
    let missing_unit = query(&reader, shift_op, opt_in(shift_args.clone())).await;
    assert_eq!(missing_unit["code"], "WORLD_UNAVAILABLE", "{missing_unit}");
    for run in [&empty, &active] {
        let cursor = call(&host, "get_run", json!({"run_id":run})).await["cursor"].clone();
        let created = call(
            &host,
            "call_tool",
            json!({"run_id":run,"name":"create_item",
            "authorization_ref":"approve-window-product","arguments":{"item_id":"FRAME",
            "base_unit":"each","expected_cursor":cursor,"idempotency_key":"window-product"}}),
        )
        .await;
        assert_eq!(created["ok"], true, "{created}");
    }
    advance_by(&active, 1380, 1380).await;
    let waterline = call(&host, "get_run", json!({"run_id":empty})).await;
    let mut empty_response = Value::Null;
    for (op, args) in [
        (shift_op, shift_args.clone()),
        (calendar_op, calendar_args.clone()),
    ] {
        let baseline = query(&reader, op, args.clone()).await;
        assert_eq!(baseline["ok"], true, "{baseline}");
        let no_activity = query(&reader, op, opt_in(args.clone())).await;
        assert_eq!(
            no_activity,
            json!({"ok":false,"protocol_version":1,
            "code":"NO_DATA_IN_WINDOW","message":"No committed production activity recorded in the requested window"})
        );
        empty_response = no_activity;
        let with_events = query(&active_reader, op, opt_in(args.clone())).await;
        assert_eq!(with_events["ok"], true, "{with_events}");
        let mut future = opt_in(args);
        future["local_date"] = json!("2026-03-09");
        let future = query(&reader, op, future).await;
        assert_eq!(future["ok"], true, "{future}");
    }
    assert_eq!(
        call(&host, "get_run", json!({"run_id":empty})).await,
        waterline
    );
    advance_by(&empty, 12, 1392).await;
    assert_eq!(
        query(&reader, shift_op, opt_in(shift_args.clone())).await,
        empty_response
    );
    assert_eq!(
        query(&reader, calendar_op, opt_in(calendar_args.clone())).await,
        empty_response
    );
    let waterline = call(&host, "get_run", json!({"run_id":empty})).await;
    let unknown_device = query(
        &reader,
        calendar_op,
        opt_in(json!({"equipment_id":"UNKNOWN","local_date":"2026-03-08"})),
    )
    .await;
    let unknown_shift = query(
        &reader,
        shift_op,
        opt_in(json!({"line":"LINE-A","shift":"MISSING","local_date":"2026-03-08"})),
    )
    .await;
    let missing_work_order = query(
        &reader,
        "mes.work_order.find",
        json!({"order_number":"missing"}),
    )
    .await;
    assert_eq!(unknown_device, unknown_shift);
    assert_eq!(unknown_shift, missing_work_order);
    assert_eq!(unknown_device["code"], "NOT_VISIBLE");
    assert_eq!(
        query(
            &reader,
            "mes.work_order.find",
            opt_in(json!({"order_number":"WO-1"}))
        )
        .await["code"],
        "INVALID_ARGUMENT"
    );
    for target in [&active, &json!("missing-run")] {
        let mut args = opt_in(shift_args.clone());
        args["run_id"] = target.clone();
        assert_eq!(
            query(&reader, shift_op, args).await["code"],
            "INVALID_ARGUMENT"
        );
    }
    assert_eq!(
        call(&host, "get_run", json!({"run_id":empty})).await,
        waterline
    );
    assert_eq!(
        call(&host, "close_run", json!({"run_id":empty})).await["closed"],
        true
    );
    assert_eq!(
        query(&reader, shift_op, opt_in(shift_args)).await,
        unknown_device
    );
    assert_eq!(
        query(&reader, calendar_op, opt_in(calendar_args)).await,
        unknown_device
    );
    if let Ok(folder) = std::env::var("MOM_ACCEPTANCE_RESULTS") {
        let path = std::path::Path::new(&folder).join("p25-54-empty-production-window.json");
        std::fs::write(
            path,
            serde_json::to_vec(&json!({"empty":empty_response,
            "unavailable":missing_unit,"not_visible":unknown_device}))
            .unwrap(),
        )
        .unwrap();
    }
}

#[tokio::test]
async fn p25_55_mes_world_requires_a_run_and_scopes_references() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("runs.sqlite");
    let settings = directory.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["scenario_id"] = json!("wa-unified-world");
    definition["work_orders"] = json!(["WO-1", "WO-123"]);
    definition["analysis_plan"] =
        json!({"due":{"WO-123":[{"effective_minute":0,"due_minute":20}]}});
    let registered = register_definition(&db, definition);
    assert!(registered.status.success(), "{registered:?}");
    let site = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _host) =
        connect_with_flags(&db, "0", &[&["--world-execute"][..], &site].concat()).await;
    let run = open(&host, "wa-unified-world").await;
    let runtime = connect_mes_world(&db, &run, &site).await;
    let names: std::collections::BTreeSet<_> = runtime
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    assert_eq!(
        names,
        [
            "world.describe",
            "world.observe",
            "world.query",
            "world.subscribe"
        ]
        .map(Into::into)
        .into_iter()
        .collect()
    );
    let card = call(&runtime, "world.describe", json!({})).await;
    assert_eq!(card["capabilities"]["domain"]["id"], "mes");
    let operations = card["capabilities"]["operations"].as_array().unwrap();
    assert_eq!(operations.len(), 28);
    let shift_capacity = "mes.production.read_shift_capacity_snapshot";
    for op in operations {
        if op["id"] == shift_capacity
            || mom_mcp::mes_world::DESKTOP_OPERATIONS
                .iter()
                .any(|entry| op["id"] == entry.id)
        {
            assert_eq!(op["status"], "not_connected");
            assert_eq!(op["reason"], "source_lacks_capability");
        } else {
            assert_eq!(op["status"], "enabled", "{op}");
        }
    }
    let query = async |client: &RunningService<RoleClient, ()>, operation: &str, arguments| {
        call(
            client,
            "world.query",
            json!({"operation":operation,"arguments":arguments}),
        )
        .await
    };
    let find = "mes.work_order.find";
    let delay = "mes.work_order.read_delay";
    let found = query(&runtime, find, json!({"order_number":"WO-123"})).await;
    assert_eq!(found["ok"], true, "{found}");
    assert_eq!(found["time_base"], "run_virtual_minute");
    assert_eq!(found["data"]["work_order"], "WO-123");
    let reference = &found["data"]["reference"];
    let delayed = query(&runtime, delay, json!({"reference":reference})).await;
    assert_eq!(delayed["ok"], true, "{delayed}");
    assert_eq!(delayed["time_base"], "run_virtual_minute");
    assert_eq!(delayed["data"]["time_base"], "run_virtual_minute");
    assert_eq!(delayed["data"]["reference"], *reference);
    let due = &delayed["data"]["evidence"]["due"]["production"];
    assert_eq!(due["deadline_minute"], 20);
    assert!(due["deadline"].is_null());
    assert_eq!(
        query(&runtime, find, json!({"order_number":"WO-124"})).await["code"],
        "NOT_VISIBLE"
    );
    assert_eq!(
        query(
            &runtime,
            shift_capacity,
            json!({"line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08"})
        )
        .await["code"],
        "UNSUPPORTED_CAPABILITY"
    );
    let observation = call(
        &runtime,
        "world.observe",
        json!({"selection":{"type":"work_order"}}),
    )
    .await;
    let events = call(
        &runtime,
        "world.subscribe",
        json!({"cursor":observation["cursor"]}),
    )
    .await;
    assert_eq!(events["time_base"], "run_virtual_minute");

    let second_run = open(&host, "wa-unified-world").await;
    let second = connect_mes_world(&db, &second_run, &site).await;
    assert_eq!(
        query(&second, delay, json!({"reference":reference})).await["code"],
        "INVALID_ARGUMENT"
    );
    assert_eq!(
        query(&second, find, json!({"order_number":"WO-123"})).await["ok"],
        true
    );

    for (mode, removed) in [
        ("mes-world", "--snapshot"),
        ("stdio", "--world-analysis-reads"),
    ] {
        let rejected = Command::new(acceptance_binary())
            .args([mode, removed])
            .output()
            .await
            .unwrap();
        assert!(!rejected.status.success(), "{rejected:?}");
        let stderr = String::from_utf8_lossy(&rejected.stderr);
        assert!(
            stderr.contains("unexpected argument") && stderr.contains(removed),
            "{stderr}"
        );
    }
}

async fn assert_query_sample(
    client: &RunningService<RoleClient, ()>,
    operation: &str,
    arguments: Value,
) -> Value {
    let card = call(client, "world.describe", json!({})).await;
    let response = call(
        client,
        "world.query",
        json!({"operation":operation, "arguments":arguments}),
    )
    .await;
    assert_eq!(response["ok"], true, "{response}");
    assert_world_query_fields(&card, &response);
    response["data"].clone()
}

fn assert_world_query_fields(card: &Value, response: &Value) {
    let operation = response["operation"].as_str().unwrap();
    let entry = card["capabilities"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == operation && entry["status"] == "enabled")
        .unwrap_or_else(|| panic!("{operation} is absent from discovery"));
    let fields = entry["fields"].as_array().unwrap();
    assert!(fields.len() <= 100, "{operation}: {} fields", fields.len());
    assert_eq!(fields[0]["name"], "time_base", "{operation}");
    if response["data"].get("committed_minute").is_some() {
        assert_eq!(fields[1]["name"], "committed_minute", "{operation}");
    }
    let paths: std::collections::BTreeMap<_, _> = fields
        .iter()
        .map(|field| (field["name"].as_str().unwrap(), field))
        .collect();
    assert_eq!(paths.len(), fields.len(), "{operation}: duplicate paths");
    for (path, field) in &paths {
        if field["nullable"] == true {
            assert!(
                field["null_means"].as_str().is_some_and(|s| !s.is_empty()),
                "{operation}.{path} lacks a null explanation"
            );
        }
        if let Some((parent, _)) = path.rsplit_once('.') {
            assert!(
                paths.get(parent).is_some_and(|field| {
                    matches!(field["type"].as_str(), Some("array" | "object"))
                }),
                "{operation}.{path} lacks a container declaration"
            );
        }
    }

    fn visit(
        operation: &str,
        prefix: &str,
        object: &serde_json::Map<String, Value>,
        paths: &std::collections::BTreeMap<&str, &Value>,
    ) {
        for (key, value) in object {
            if prefix.is_empty() && matches!(key.as_str(), "ok" | "run_id") {
                continue;
            }
            let path = format!("{prefix}{key}");
            let field = paths.get(path.as_str()).unwrap_or_else(|| {
                panic!("{operation}.{path} is present in data but absent from fields[]")
            });
            let valid = match field["type"].as_str() {
                _ if value.is_null() => field["nullable"] == true,
                Some("array") => value.is_array(),
                Some("object") => value.is_object(),
                Some("string") => value.is_string(),
                Some("boolean") => value.is_boolean(),
                Some("integer") => value.is_i64() || value.is_u64(),
                Some("number") => value.is_number(),
                _ => false,
            };
            assert!(
                valid,
                "{operation}.{path}: value {value}, declaration {field}"
            );
            if path == "trend.series.points" {
                for tuple in value.as_array().unwrap() {
                    let point = tuple.as_array().unwrap();
                    assert_eq!(point.len(), 2, "{operation}.{path}: {point:?}");
                    assert!(point[0].is_u64());
                    assert!(point[1].is_u64() || point[1].is_null());
                }
            }
            // The keys of these maps are business identifiers, not fixed field names.
            if matches!(path.as_str(), "by_stage" | "currentAllocation.processes")
                || path.ends_with(".failed_characteristics")
            {
                continue;
            }
            let child_prefix = format!("{path}.");
            if let Some(object) = value.as_object() {
                visit(operation, &child_prefix, object, paths);
            } else if let Some(rows) = value.as_array() {
                for row in rows.iter().filter_map(Value::as_object) {
                    visit(operation, &child_prefix, row, paths);
                }
            }
        }
        for (path, field) in paths {
            if let Some(key) = path.strip_prefix(prefix)
                && !key.contains('.')
                && field["nullable"] != true
            {
                assert!(
                    object.contains_key(key),
                    "{operation}.{path} is declared but absent from data"
                );
            }
        }
    }

    visit(operation, "", response["data"].as_object().unwrap(), &paths);
}

fn without_capture(mut response: Value) -> Value {
    response["time_context"]
        .as_object_mut()
        .unwrap()
        .remove("captured_at");
    response
}

async fn assert_world_time_reads<F, Fut>(mut call_world: F, business_time: &str)
where
    F: FnMut(&'static str, Value) -> Fut,
    Fut: std::future::Future<Output = Value>,
{
    let selection = json!({"selection":{"type":"work_order"},"limit":1});
    let first = call_world("world.observe", selection.clone()).await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(
        first["time_context"]["business_as_of"], business_time,
        "{first}"
    );
    assert_eq!(first["time_context"]["committed_minute"], 20);
    let watermark = &first["time_context"]["watermark"];
    assert_eq!(watermark["kind"], "run_commit");
    let timeline = &first["time_context"]["timeline_version"];
    let events = call_world("world.subscribe", json!({"cursor":first["cursor"]})).await;
    assert_eq!(events["events"], json!([]));
    assert_eq!(events["next_cursor"], first["cursor"]);
    assert_eq!(events["time_context"]["watermark"], *watermark);
    assert_eq!(events["time_context"]["coverage"]["kind"], "event_page");
    let same_commit = &events["time_context"]["coverage"]["consistency_token"];
    assert!(same_commit.is_string(), "{events}");
    for (domain, args) in [
        ("equipment", json!({"from_minute":0,"limit":3})),
        ("quality", json!({"from_minute":0,"limit":3})),
        ("planning", json!({})),
        ("warehouse", json!({})),
        ("lean", json!({})),
    ] {
        let response = call_world(
            "world.query",
            json!({
                "operation":format!("mes.{domain}.read_overview"),"arguments":args,
            }),
        )
        .await;
        assert_eq!(response["ok"], true, "{domain}: {response}");
        assert_eq!(response["time_context"]["watermark"], *watermark);
        assert_eq!(response["time_context"]["timeline_version"], *timeline);
        assert_eq!(response["time_context"]["business_as_of"], business_time);
        let coverage = &response["time_context"]["coverage"];
        assert_eq!(
            &coverage["consistency_token"], same_commit,
            "{domain}: {coverage}"
        );
        match domain {
            "equipment" | "quality" | "lean" => {
                assert_eq!(response["data"]["to_minute"], 21, "{domain}: {response}");
                assert_eq!(
                    coverage["endpoint_policy"], "half_open_exclusive_end",
                    "{domain}: {coverage}"
                );
            }
            "warehouse" => {
                assert_eq!(response["data"]["to_minute"], 20, "{domain}: {response}");
                assert_eq!(
                    coverage["endpoint_policy"], "inclusive_end",
                    "{domain}: {coverage}"
                );
            }
            _ => {}
        }
    }
    let historical = call_world(
        "world.query",
        json!({
            "operation":"mes.lean.read_overview","arguments":{"from_minute":1,"to_minute":6},
        }),
    )
    .await;
    let coverage = &historical["time_context"]["coverage"];
    assert_eq!(coverage["requested_to_minute"], 6, "{historical}");
    assert_eq!(coverage["covered_to_minute"], 6, "{historical}");
    assert_eq!(historical["time_context"]["watermark"], *watermark);

    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let later = call_world("world.observe", selection).await;
    assert_eq!(later["time_context"]["watermark"], *watermark);
    assert_eq!(later["time_context"]["business_as_of"], business_time);
    assert_ne!(
        later["time_context"]["captured_at"],
        first["time_context"]["captured_at"]
    );
}

async fn start_mes_world_http(
    db: &Path,
    run: &Value,
    flags: &[&str],
    scratch: &Path,
) -> (
    tokio::process::Child,
    tokio::io::BufReader<tokio::process::ChildStderr>,
    String,
    String,
) {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let token_file = scratch.join("http-token");
    let token = "ac".repeat(32);
    std::fs::write(&token_file, &token).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut process = Command::new(acceptance_binary())
        .args(["mes-world", "--db"])
        .arg(db)
        .args(["--world-run", run.as_str().unwrap()])
        .args(flags)
        .args(["--http-listen", "127.0.0.1:0", "--http-host", "mes.example"])
        .arg("--http-token-file")
        .arg(token_file)
        .env("TZ", "Pacific/Honolulu")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(process.stderr.take().unwrap());
    let mut line = String::new();
    timeout(WAIT, stderr.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert!(
        !line.contains(&token),
        "HTTP server logged the integration token"
    );
    let address = line
        .trim()
        .strip_prefix("MCP listening on ")
        .unwrap()
        .strip_suffix("/MCP")
        .unwrap();
    (process, stderr, address.to_owned(), token)
}

async fn assert_mes_world_http(
    db: &Path,
    run: &Value,
    flags: &[&str],
    expected_card: &Value,
    expected_capacity: &Value,
    selection: &Value,
) {
    use tokio::io::AsyncReadExt;

    let scratch = tempfile::tempdir().unwrap();
    let (mut process, mut stderr, address, token) =
        start_mes_world_http(db, run, flags, scratch.path()).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(WAIT)
        .build()
        .unwrap();
    let request = |client: &reqwest::Client, path: &str| {
        client
            .post(format!("http://{address}{path}"))
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .header("mcp-protocol-version", "2025-11-25")
            .header("host", "mes.example")
    };
    let payload = |method: &str, params: Value| json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    let init = payload(
        "initialize",
        json!({
            "protocolVersion":"2025-11-25","capabilities":{},
            "clientInfo":{"name":"mes-http-acceptance","version":"1"}
        }),
    );
    for path in ["/mcp", "/MCP"] {
        let missing = request(&client, path).json(&init).send().await.unwrap();
        let wrong = request(&client, path)
            .bearer_auth("0".repeat(64))
            .json(&init)
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 401);
        assert_eq!(wrong.status(), missing.status());
        for key in ["cache-control", "www-authenticate", "content-type"] {
            assert_eq!(missing.headers().get(key), wrong.headers().get(key));
        }
        assert_eq!(missing.bytes().await.unwrap(), wrong.bytes().await.unwrap());
    }
    for path in ["/", "/about", "/mcp/", "/api/preheat/jobs"] {
        let denied = request(&client, path)
            .bearer_auth(&token)
            .json(&init)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 404);
        assert_eq!(denied.headers()["cache-control"], "no-store");
    }
    let wrong_host = client
        .post(format!("http://{address}/mcp"))
        .header("host", "untrusted.example")
        .header("accept", "application/json, text/event-stream")
        .bearer_auth(&token)
        .json(&init)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_host.status(), 403);
    let origin = request(&client, "/mcp")
        .header("origin", "https://mes.example")
        .bearer_auth(&token)
        .json(&init)
        .send()
        .await
        .unwrap();
    assert_eq!(origin.status(), 403);

    let another_client = reqwest::Client::builder()
        .no_proxy()
        .timeout(WAIT)
        .build()
        .unwrap();
    for caller in [&client, &another_client] {
        let response = request(caller, "/MCP")
            .bearer_auth(&token)
            .json(&init)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(!response.headers().contains_key("mcp-session-id"));
    }
    let call_http = async |caller: &reqwest::Client, tool: &str, args: Value| {
        let response = request(caller, "/mcp")
            .bearer_auth(&token)
            .json(&payload(
                "tools/call",
                json!({"name":tool,"arguments":args}),
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body = response.text().await.unwrap();
        assert!(
            !body.contains(&token),
            "HTTP response exposed the integration token"
        );
        serde_json::from_str::<Value>(&body).unwrap()["result"]["structuredContent"].clone()
    };
    assert_eq!(
        call_http(&client, "world.describe", json!({})).await,
        *expected_card
    );
    let shift_args =
        json!({"operation":"mes.production.read_shift_capacity_snapshot","arguments":selection});
    assert_eq!(
        without_capture(call_http(&client, "world.query", shift_args.clone()).await),
        without_capture(expected_capacity.clone())
    );
    assert_world_time_reads(
        |tool, args| call_http(&client, tool, args),
        "2026-03-08T00:20:00-08:00",
    )
    .await;
    let lean = call_http(
        &client,
        "world.query",
        json!({"operation":"mes.lean.read_overview","arguments":{}}),
    )
    .await;
    assert_eq!(lean["ok"], true, "{lean}");
    assert_eq!(lean["data"]["time_base"], "run_virtual_minute");
    for stage in ["processing", "waiting_quality"] {
        assert!(
            lean["data"]["waiting"]["by_activity_minutes"][stage]
                .as_u64()
                .is_some_and(|minutes| minutes > 0),
            "{lean}"
        );
    }
    let orders = call_http(
        &client,
        "world.query",
        json!({"operation":"mes.planning.read_orders","arguments":{"view":"all"}}),
    )
    .await;
    let completed = orders["data"]["items"]
        .as_array()
        .expect("planning listed manufacturing orders")
        .iter()
        .find(|order| order["qualified_minute"].is_u64())
        .unwrap_or_else(|| panic!("No inspected order in {orders}"));
    let flow = call_http(
        &client,
        "world.query",
        json!({"operation":"mes.lean.read_work_order_flow","arguments":{"work_order":completed["work_order"]}}),
    )
    .await;
    assert_eq!(flow["ok"], true, "{flow}");
    assert_eq!(flow["data"]["time_base"], "run_virtual_minute");
    let segments = flow["data"]["flow"]["segments"].as_array().unwrap();
    assert!(
        segments.iter().any(|segment| {
            segment["stage"] == "waiting_quality"
                && segment["from_minute"].as_u64().unwrap()
                    < segment["until_minute"].as_u64().unwrap()
        }),
        "{flow}"
    );
    let mut cross_run = shift_args.clone();
    cross_run["arguments"]["run_id"] = json!("other");
    assert_eq!(
        call_http(&client, "world.query", cross_run).await["code"],
        "INVALID_ARGUMENT"
    );
    let calendar = call_http(&client, "world.query", json!({"operation":"mes.equipment.read_calendar",
        "arguments":{"equipment_id":"VMC-01","local_date":"2026-03-08","report_empty_window":true}})).await;
    assert_eq!(calendar["data"]["time_base"], "run_virtual_minute");
    let found = call_http(
        &client,
        "world.query",
        json!({"operation":"mes.work_order.find",
        "arguments":{"order_number":"WO-1"}}),
    )
    .await;
    assert_eq!(found["ok"], true, "{found}");
    let delay = call_http(
        &another_client,
        "world.query",
        json!({"operation":"mes.work_order.read_delay",
        "arguments":{"reference":found["data"]["reference"]}}),
    )
    .await;
    assert_eq!(delay["ok"], true, "{delay}");
    assert_eq!(delay["data"]["time_base"], "run_virtual_minute");

    let mut body = payload(
        "tools/call",
        json!({"name":"world.query","arguments":shift_args}),
    )
    .to_string();
    body.extend(std::iter::repeat_n(' ', 8192 - body.len()));
    assert_eq!(
        request(&client, "/MCP")
            .bearer_auth(&token)
            .body(body.clone())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    body.push(' ');
    assert_eq!(
        request(&client, "/MCP")
            .bearer_auth(&token)
            .body(body)
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    process.kill().await.unwrap();
    let mut remaining_logs = String::new();
    stderr.read_to_string(&mut remaining_logs).await.unwrap();
    assert!(
        !remaining_logs.contains(&token),
        "HTTP server logged the integration token"
    );
}

#[tokio::test]
async fn p25_56_mes_world_scopes_all_five_manager_desktops() {
    use mom_mcp::mes_world::DESKTOP_OPERATIONS;

    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("desktop.sqlite");
    let settings = temp.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let mut definition = wa_device_fault_definition("wa-shift-capacity-world-desktops");
    definition["model_parameters"] = json!({"alarm_enabled":false});
    definition["manufacturing"]["initial_stock"] = json!(80);
    definition["manufacturing"]["machining_duration_minutes"] = json!(4);
    definition["manufacturing"]["assembly_duration_minutes"] = json!(3);
    definition["manufacturing"]["automatic_inspection"]["duration_minutes"] = json!(2);
    definition["warehouse_plan"] = json!({
        "legacy_raw":{"item_id":"WA-RAW","revision":1,"location":"RAW-01","unit":"each"},
        "cycle_counts":[{"count_id":"RAW-COUNT","key":{"item_id":"WA-RAW","revision":1,"location":"RAW-01","unit":"each"},
            "minute":8,"counted":"70"}]
    });
    definition["analysis_plan"] = json!({"due":{"WO-1":[{"effective_minute":0,"due_minute":8}]}});
    definition["equipment_facts"] = json!({"devices":{"VMC-01":{},"VMC-02":{},"VMC-03":{}}});
    definition["production_flow"]["lines"] = json!([{"id":"LINE-A","workshop":"W-A"}]);
    definition["production_flow"]["work_centers"][0]["line"] = json!("LINE-A");
    definition["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("create_item"));
    definition["analysis_plan"]["shift_capacity"] = json!([{
        "line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08",
        "product":"FRAME","routing_version":"route-1","demand_quantity":10,
        "processes":[{"id":"machining","mode":{"kind":"machine","equipment_class":"vertical_mill","devices":["VMC-01"]}}]
    }]);
    let mut disabled = definition.clone();
    disabled["scenario_id"] = json!("wa-shift-capacity-lean-disabled");
    disabled["work_order_stages"] = json!(false);
    let registered = register_definition(&db, disabled);
    assert!(registered.status.success(), "{registered:?}");
    let registered = register_definition(&db, definition);
    assert!(registered.status.success(), "{registered:?}");

    let site = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _host) = connect_with_flags(
        &db,
        "0",
        &[
            &[
                "--world-execute",
                "--production-start",
                "2026-03-08T08:00:00Z",
            ][..],
            &site,
        ]
        .concat(),
    )
    .await;
    let run = open(&host, "wa-shift-capacity-world-desktops").await;
    let disabled = open(&host, "wa-shift-capacity-lean-disabled").await;
    let sparse = open(&host, "wa-cnc").await;
    let item = call(
        &host,
        "call_tool",
        json!({"run_id":run,"name":"create_item",
        "authorization_ref":"approve-product","arguments":{"item_id":"FRAME","base_unit":"each",
            "expected_cursor":0,"idempotency_key":"product"}}),
    )
    .await;
    assert_eq!(item["ok"], true, "{item}");
    for minute in 1..=20 {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let flags = [
        "--world-equipment-analysis",
        "--world-quality-analysis",
        "--world-warehouse-analysis",
        "--world-planning-analysis",
        "--world-lean-analysis",
    ];
    let bind = async |run: &Value, flags: &[&str]| {
        connect_mes_world(&db, run, &[site.as_slice(), flags].concat()).await
    };
    let query = async |client: &RunningService<RoleClient, ()>, operation: &str, arguments| {
        call(
            client,
            "world.query",
            json!({"operation":operation,"arguments":arguments}),
        )
        .await
    };
    let (lean_only, full, sparse, disabled) = tokio::join!(
        bind(&run, &["--world-lean-analysis"]),
        bind(&run, &flags),
        bind(&sparse, &flags),
        bind(&disabled, &["--world-lean-analysis"]),
    );
    for (client, enabled) in [(&lean_only, 2), (&full, 18), (&sparse, 7), (&disabled, 0)] {
        let tools = client.list_all_tools().await.unwrap();
        assert_eq!(tools.len(), 4);
        assert!(tools.iter().all(|tool| tool.name.starts_with("world.")));
        let card = call(client, "world.describe", json!({})).await;
        let ops = card["capabilities"]["operations"].as_array().unwrap();
        assert_eq!(ops.len(), 28);
        let mut available = 0;
        for entry in DESKTOP_OPERATIONS {
            let op = ops.iter().find(|op| op["id"] == entry.id).unwrap();
            if op["status"] == "enabled" {
                available += 1;
                assert!(
                    op["parameters"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|p| p["name"] != "run_id")
                );
            } else {
                assert_eq!(op["status"], "not_connected", "{op}");
                assert_eq!(op["reason"], "source_lacks_capability", "{op}");
                assert_eq!(
                    query(client, entry.id, json!({})).await["code"],
                    "UNSUPPORTED_CAPABILITY"
                );
            }
        }
        assert_eq!(available, enabled, "{card}");
    }
    assert_world_time_reads(
        |tool, args| call(&full, tool, args),
        "2026-03-08T00:20:00-08:00",
    )
    .await;
    let capacity = mom_mcp::mes_world::SHIFT_CAPACITY;
    let selection = json!({"line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08"});
    let snapshot = query(&full, capacity, selection.clone()).await;
    assert_eq!(snapshot["ok"], true, "{snapshot}");
    assert_eq!(snapshot["data"]["time_base"], "run_virtual_minute");
    assert_eq!(snapshot["data"]["product"]["unit"], "each");
    assert_eq!(
        without_capture(query(&lean_only, capacity, selection.clone()).await),
        without_capture(snapshot.clone())
    );
    let full_card = call(&full, "world.describe", json!({})).await;
    let card_len = full_card["capabilities"].to_string().len();
    assert!(card_len < 150_000, "card is {card_len} bytes");
    if let Ok(folder) = std::env::var("MOM_ACCEPTANCE_RESULTS") {
        let path = Path::new(&folder).join("p25-56-mes-world-card.json");
        std::fs::write(path, serde_json::to_vec(&full_card).unwrap()).unwrap();
    }

    assert_world_query_fields(&full_card, &snapshot);
    for (op, args) in [
        ("mes.equipment.list", json!({})),
        (
            "mes.equipment.read_calendar",
            json!({"equipment_id":"VMC-01","local_date":"2026-03-08"}),
        ),
        (
            "mes.production.read_cycle_standard",
            json!({"equipment_class":"vertical_mill","operation":"machining","route_version":"route-1"}),
        ),
        ("mes.work_order.read_plan", json!({"work_order":"WO-1"})),
    ] {
        let response = query(&full, op, args).await;
        assert_eq!(response["ok"], true, "{op}: {response}");
        assert_world_query_fields(&full_card, &response);
    }
    let found = query(&full, "mes.work_order.find", json!({"order_number":"WO-1"})).await;
    assert_eq!(found["ok"], true, "{found}");
    assert_world_query_fields(&full_card, &found);
    let delay = query(
        &full,
        "mes.work_order.read_delay",
        json!({"reference":found["data"]["reference"]}),
    )
    .await;
    assert_eq!(delay["ok"], true, "{delay}");
    assert_world_query_fields(&full_card, &delay);

    assert_mes_world_http(
        &db,
        &run,
        &[site.as_slice(), &flags].concat(),
        &full_card,
        &snapshot,
        &selection,
    )
    .await;

    let lean = query(&lean_only, "mes.lean.read_overview", json!({})).await;
    let lean_card = call(&lean_only, "world.describe", json!({})).await;
    assert_world_query_fields(&lean_card, &lean);

    assert_eq!(lean["ok"], true, "{lean}");
    assert!(lean["data"]["delivery"].is_null());
    assert!(lean["data"]["oee"].is_null());
    assert!(lean["data"]["available"].is_null());
    assert!(lean["data"]["fpy"].is_null());

    let waterline = call(&host, "get_run", json!({"run_id":run})).await;
    let wip = query(
        &full,
        "mes.planning.read_orders",
        json!({"view":"work_in_process"}),
    )
    .await;
    let instances = wip["data"]["items"].as_array().unwrap();
    assert!(!instances.is_empty(), "{wip}");
    assert!(
        instances
            .iter()
            .all(|row| row["work_order"].as_str().unwrap().starts_with("ARRIVAL-"))
    );
    let order = &instances[0]["work_order"];
    let cases = [
        (
            "mes.equipment.read_overview",
            json!({"from_minute":0}),
            "groups",
        ),
        (
            "mes.equipment.read_state_intervals",
            json!({"from_minute":0}),
            "items",
        ),
        (
            "mes.quality.read_overview",
            json!({"from_minute":0}),
            "outstanding_orders",
        ),
        (
            "mes.quality.read_cohort",
            json!({"from_minute":0}),
            "committed_minute",
        ),
        ("mes.quality.read_disposition_queue", json!({}), "items"),
        (
            "mes.quality.read_observation",
            json!({"work_order":order}),
            "items",
        ),
        ("mes.quality.read_batch_impact", json!({}), "items"),
        ("mes.warehouse.read_overview", json!({}), "summary_by_unit"),
        ("mes.warehouse.read_stock_position", json!({}), "items"),
        ("mes.warehouse.read_inventory_window", json!({}), "items"),
        (
            "mes.warehouse.read_material_readiness",
            json!({"work_order":order}),
            "items",
        ),
        (
            "mes.warehouse.read_inventory_cycle_count",
            json!({}),
            "items",
        ),
        ("mes.planning.read_overview", json!({}), "delivery"),
        (
            "mes.planning.read_orders",
            json!({"view":"backlog"}),
            "items",
        ),
        (
            "mes.planning.read_changes",
            json!({"work_order":order}),
            "items",
        ),
        (
            "mes.production.read_trend",
            json!({"after_minute":0}),
            "trend",
        ),
        ("mes.lean.read_overview", json!({}), "waiting"),
        (
            "mes.lean.read_work_order_flow",
            json!({"work_order":order}),
            "flow",
        ),
    ];
    for (op, args, field) in cases {
        let response = query(&full, op, args).await;
        assert_eq!(response["ok"], true, "{op}: {response}");
        assert_world_query_fields(&full_card, &response);
        assert_eq!(response["operation"], op);
        assert_eq!(response["protocol_version"], 1);
        assert!(
            response["as_of"]
                .as_str()
                .is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok())
        );
        assert_eq!(response["data"]["time_base"], "run_virtual_minute");
        assert_eq!(response["data"]["committed_minute"], 20);
        assert!(response["data"].get(field).is_some(), "{op}: {response}");
    }
    assert_eq!(
        query(
            &full,
            "mes.lean.read_work_order_flow",
            json!({"work_order":"WO-1"})
        )
        .await["code"],
        "WORK_ORDER_NOT_FOUND"
    );
    for (op, args) in [
        (
            "mes.equipment.read_overview",
            json!({"from_minute":0,"limit":101}),
        ),
        ("mes.warehouse.read_overview", json!({"run_id":"other"})),
        (
            "mes.warehouse.read_overview",
            json!({"site_id":"elsewhere"}),
        ),
        ("advance_to", json!({"target_minute":21})),
        (
            "mes.production.read_trend",
            json!({"after_minute":9007199254740992_u64}),
        ),
    ] {
        assert_eq!(query(&full, op, args).await["code"], "INVALID_ARGUMENT");
    }
    assert_eq!(
        call(&host, "get_run", json!({"run_id":run})).await,
        waterline
    );
    assert_eq!(
        call(&host, "close_run", json!({"run_id":run})).await["closed"],
        true
    );
    assert_eq!(
        query(
            &full,
            "mes.production.read_trend",
            json!({"after_minute":0})
        )
        .await["code"],
        "NOT_VISIBLE"
    );
}

#[tokio::test]
async fn p25_57_frozen_vancouver_rules_survive_restart_and_transport_changes() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite");
    let settings = dir.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/timezones/2026e");
    let site = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let launch = [
        "--world-execute",
        "--production-start",
        "2026-11-01T10:00:00Z",
    ];
    let mut parent: Option<String> = None;
    for (release, mut extra, expected) in [
        ("2025b", vec![], "2026-11-01T02:00:00-08:00"),
        (
            "2026e",
            vec![
                "--production-tzdb-dir",
                fixture.to_str().unwrap(),
                "--production-tzdb-version",
                "2026e",
            ],
            "2026-11-01T03:00:00-07:00",
        ),
    ] {
        if let Some(parent) = &parent {
            extra.extend(["--production-derived-from", parent.as_str()]);
        }
        let (host, mut host_process) = connect_with_flags(
            &db,
            "0",
            &[site.as_slice(), launch.as_slice(), extra.as_slice()].concat(),
        )
        .await;
        let receipt = call(
            &host,
            "open_scenario",
            json!({"scenario_id":"wa-cnc","version":1}),
        )
        .await;
        assert_eq!(receipt["ok"], true, "{receipt}");
        assert_eq!(
            receipt.get("derived_from"),
            parent.as_ref().map(|id| json!(id)).as_ref()
        );
        let run = receipt["run_id"].clone();
        if parent.is_none() {
            parent = run.as_str().map(str::to_owned);
        }
        host_process.kill().await.unwrap();
        drop(host);

        let arguments = json!({"selection":{"type":"work_order"},"limit":1});
        let stdio = connect_mes_world(&db, &run, &site).await;
        let first = call(&stdio, "world.observe", arguments.clone()).await;
        let context = &first["time_context"];
        assert_eq!(context["business_as_of"], expected, "{first}");
        assert_eq!(context["anchor"]["timezone_rules_version"], release);
        assert_eq!(context["anchor"]["anchor_source"], "configured");

        let http_dir = tempfile::tempdir().unwrap();
        let (_process, _stderr, address, token) =
            start_mes_world_http(&db, &run, &site, http_dir.path()).await;
        let result: Value = reqwest::Client::builder()
            .no_proxy()
            .timeout(WAIT)
            .build()
            .unwrap()
            .post(format!("http://{address}/mcp"))
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-11-25")
            .header("host", "mes.example")
            .bearer_auth(token)
            .json(
                &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                    "name":"world.observe","arguments":arguments,
                }}),
            )
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let response = result["result"]["structuredContent"].clone();
        // Only the legacy request time and the current capture may differ on a restarted listener.
        for key in [
            "anchor",
            "business_as_of",
            "committed_minute",
            "timeline_version",
            "watermark",
        ] {
            assert_eq!(response["time_context"][key], context[key], "{response}");
        }
    }

    let result = std::process::Command::new(acceptance_binary())
        .args(["audit-run-time", "--db"])
        .arg(&db)
        .args(["--production-tzdb-dir"])
        .arg(fixture)
        .args(["--production-tzdb-version", "2026e"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    let runs = report["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    for run in runs {
        match run["anchor"]["timezone_rules_version"].as_str().unwrap() {
            "2025b" => assert_eq!(
                run["changed_intervals"],
                json!([{
                    "from_minute":0,"until_minute":1,"old_offset_seconds":-28800,"candidate_offset_seconds":-25200,
                }])
            ),
            "2026e" => {
                assert_eq!(run["changed_intervals"], json!([]));
                assert_eq!(run["derived_from"], json!(parent));
            }
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn p25_59_pace_and_follow_control() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("pace-follow.sqlite3");
    let (host, mut host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    timeout(Duration::from_secs(60), async {
        let run = open(&host, "cnc").await;
        let tools = host
            .list_all_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect::<Vec<_>>();
        for name in [
            "set_run_pace",
            "set_run_follow",
            "tick_run_control",
            "read_run_control_status",
        ] {
            assert!(tools.iter().any(|tool| tool == name), "{name}");
        }
        let reader_tools = reader
            .list_all_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect::<Vec<_>>();
        assert!(
            reader_tools
                .iter()
                .any(|tool| tool == "read_run_control_status")
        );
        for name in ["set_run_pace", "set_run_follow", "tick_run_control"] {
            assert!(!reader_tools.iter().any(|tool| tool == name), "{name}");
            assert_eq!(
                call(&reader, name, json!({"run_id":run,"mono_now_ms":0})).await["code"],
                "UNKNOWN_TOOL"
            );
        }

        let paced = call(
            &host,
            "set_run_pace",
            json!({"run_id":run,"mono_now_ms":0,"rate":10.0,"paused":false}),
        )
        .await;
        assert_eq!(paced["ok"], true, "{paced}");
        assert_eq!(paced["mode"], "pace");

        // Budget below target: readers see target vs committed, never uncommitted facts.
        let partial = call(
            &host,
            "tick_run_control",
            json!({"run_id":run,"mono_now_ms":120_000,"max_minutes":5}),
        )
        .await;
        assert_eq!(partial["ok"], true, "{partial}");
        assert_eq!(partial["target_minute"], 20);
        assert_eq!(partial["committed_minute"], 5);
        let early = call(&reader, "read_run_control_status", json!({"run_id":run})).await;
        assert_eq!(early["protocol_version"], 1);
        assert_eq!(early["target_minute"], 20);
        assert_eq!(early["committed_minute"], 5);
        assert_eq!(
            call(&reader, "get_run", json!({"run_id":run})).await["clock"],
            5
        );

        let paused_with_backlog = call(
            &host,
            "set_run_pace",
            json!({"run_id":run,"mono_now_ms":120_000,"rate":10.0,"paused":true}),
        )
        .await;
        assert_eq!(paused_with_backlog["target_minute"], 20);
        let held_with_backlog = call(
            &host,
            "tick_run_control",
            json!({"run_id":run,"mono_now_ms":120_000,"max_minutes":20}),
        )
        .await;
        assert_eq!(
            held_with_backlog["committed_minute"], 5,
            "{held_with_backlog}"
        );
        let resumed = call(
            &host,
            "set_run_pace",
            json!({"run_id":run,"mono_now_ms":120_000,"rate":10.0,"paused":false}),
        )
        .await;
        assert_eq!(resumed["control"]["pace"]["minute_base"], 20, "{resumed}");

        let catch_up = call(
            &host,
            "tick_run_control",
            json!({"run_id":run,"mono_now_ms":120_000,"max_minutes":20}),
        )
        .await;
        assert_eq!(catch_up["target_minute"], 20);
        assert_eq!(catch_up["committed_minute"], 20);

        let paused = call(
            &host,
            "set_run_pace",
            json!({"run_id":run,"mono_now_ms":120_000,"rate":10.0,"paused":true}),
        )
        .await;
        assert_eq!(paused["control"]["pace"]["paused"], true, "{paused}");
        let held = call(
            &host,
            "tick_run_control",
            json!({"run_id":run,"mono_now_ms":240_000,"max_minutes":20}),
        )
        .await;
        assert_eq!(held["target_minute"], 20, "{held}");
        assert_eq!(held["committed_minute"], 20);

        let faster = call(
            &host,
            "set_run_pace",
            json!({"run_id":run,"mono_now_ms":240_000,"rate":5.0,"paused":false}),
        )
        .await;
        assert_eq!(faster["control"]["pace"]["minute_base"], 20, "{faster}");
        let continuous = call(
            &host,
            "tick_run_control",
            json!({"run_id":run,"mono_now_ms":300_000,"max_minutes":10}),
        )
        .await;
        assert_eq!(continuous["target_minute"], 25, "{continuous}");
        assert_eq!(continuous["committed_minute"], 25);

        let skew = call(
            &host,
            "tick_run_control",
            json!({"run_id":run,"mono_now_ms":1_000,"max_minutes":10}),
        )
        .await;
        assert_eq!(skew["target_minute"], 25, "{skew}");
        assert_eq!(skew["connection_health"], "restart_guard");
        assert_eq!(skew["committed_minute"], 25);

        host_child.kill().await.unwrap();
        let (restarted, _restarted_child) =
            connect_with_flags(&db, "0", &["--world-execute"]).await;
        let after_restart = call(
            &restarted,
            "tick_run_control",
            json!({"run_id":run,"mono_now_ms":900_000,"max_minutes":10}),
        )
        .await;
        assert_eq!(after_restart["target_minute"], 25, "{after_restart}");
        assert_eq!(after_restart["committed_minute"], 25);

        let follow = call(
            &restarted,
            "set_run_follow",
            json!({
                "run_id":run,
                "mono_now_ms":1_000,
                "utc_anchor":"2026-01-01T11:00:00Z",
                "safety_margin_seconds":60,
                "required_sources":["mes","odoo"],
                "watermarks":{"mes":"2026-01-01T11:50:00Z"},
                "host_utc":"2026-01-01T12:00:00Z"
            }),
        )
        .await;
        assert_eq!(follow["mode"], "follow", "{follow}");
        assert_eq!(
            follow["control"]["follow"]["wait_reason"],
            "missing_watermark"
        );
        let waiting = call(
            &restarted,
            "tick_run_control",
            json!({
                "run_id":run,
                "mono_now_ms":1_100,
                "max_minutes":10,
                "host_utc":"2026-01-01T12:00:00Z"
            }),
        )
        .await;
        assert_eq!(
            waiting["control"]["follow"]["wait_reason"], "missing_watermark",
            "{waiting}"
        );
        assert_eq!(waiting["committed_minute"], 25);

        let ready = call(
            &restarted,
            "set_run_follow",
            json!({
                "run_id":run,
                "mono_now_ms":1_200,
                "utc_anchor":"2026-01-01T11:00:00Z",
                "safety_margin_seconds":60,
                "required_sources":["mes","odoo"],
                "watermarks":{
                    "mes":"2026-01-01T11:50:00Z",
                    "odoo":"2026-01-01T11:40:00Z"
                },
                "host_utc":"2026-01-01T12:00:00Z"
            }),
        )
        .await;
        // Floor is odoo 11:40 → 40 minutes from 11:00; high-water stays at least 25.
        assert_eq!(ready["target_minute"], 40, "{ready}");
        let audited = call(
            &restarted,
            "set_run_follow",
            json!({
                "run_id":run,
                "mono_now_ms":1_300,
                "utc_anchor":"2026-01-01T11:00:00Z",
                "safety_margin_seconds":60,
                "required_sources":["mes","odoo"],
                "watermarks":{
                    "mes":"2026-01-01T11:50:00Z",
                    "odoo":"2026-01-01T11:40:00Z"
                },
                "host_utc":"2026-01-01T12:00:00Z",
                "late_correction":{
                    "action":"correction",
                    "source":"odoo",
                    "previous":"2026-01-01T11:40:00Z",
                    "observed":"2026-01-01T11:42:00Z"
                }
            }),
        )
        .await;
        assert_eq!(audited["ok"], true, "{audited}");
        let host_behind = call(
            &restarted,
            "tick_run_control",
            json!({"run_id":run,"mono_now_ms":1_400,"max_minutes":20,
                   "host_utc":"2026-01-01T11:31:00Z"}),
        )
        .await;
        assert_eq!(host_behind["committed_minute"], 30, "{host_behind}");
        assert_eq!(host_behind["target_minute"], 40);

        let rewound = call(
            &restarted,
            "set_run_follow",
            json!({"run_id":run,"mono_now_ms":1_500,
                   "utc_anchor":"2026-01-01T11:00:00Z","safety_margin_seconds":60,
                   "required_sources":["mes","odoo"],
                   "watermarks":{"mes":"2026-01-01T11:50:00Z","odoo":"2026-01-01T11:35:00Z"},
                   "host_utc":"2026-01-01T12:00:00Z"}),
        )
        .await;
        assert_eq!(
            rewound["control"]["follow"]["wait_reason"], "watermark_rewound",
            "{rewound}"
        );
        let blocked = call(
            &restarted,
            "tick_run_control",
            json!({"run_id":run,"mono_now_ms":1_600,"max_minutes":20,
                   "host_utc":"2026-01-01T12:00:00Z"}),
        )
        .await;
        assert_eq!(
            blocked["control"]["follow"]["wait_reason"], "watermark_rewound",
            "{blocked}"
        );
        assert_eq!(blocked["committed_minute"], 30);
        assert!(blocked["business_freshness"].is_null(), "{blocked}");

        let with_audit = call(
            &reader,
            "read_run_control_status",
            json!({"run_id":run,"include_audit":true}),
        )
        .await;
        assert!(
            with_audit["audit"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["kind"] == "late_data"),
            "{with_audit}"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn p25_60_five_domain_template_covers_desktop_reads() {
    use mom_mcp::mes_world::DESKTOP_OPERATIONS;

    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("five-domain.sqlite");
    let settings = temp.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-five-domain.json")).unwrap();
    let registered = register_definition(&db, definition.clone());
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let mut without_stages = definition.clone();
    without_stages["scenario_id"] = json!("wa-five-domain-no-stages");
    without_stages["work_order_stages"] = json!(false);
    let registered = register_definition(&db, without_stages);
    assert!(registered.status.success(), "{registered:?}");

    let site = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _host) = connect_with_flags(
        &db,
        "0",
        &[
            &[
                "--world-execute",
                "--production-start",
                "2026-03-08T08:00:00Z",
            ][..],
            &site,
        ]
        .concat(),
    )
    .await;
    let run = open(&host, "wa-five-domain").await;
    let sparse = open(&host, "wa-five-domain-no-stages").await;
    let item = call(
        &host,
        "call_tool",
        json!({"run_id":run,"name":"create_item",
        "authorization_ref":"approve-product","arguments":{"item_id":"FRAME","base_unit":"each",
            "expected_cursor":0,"idempotency_key":"product"}}),
    )
    .await;
    assert_eq!(item["ok"], true, "{item}");
    for minute in 1..=36 {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let flags = [
        "--world-equipment-analysis",
        "--world-quality-analysis",
        "--world-warehouse-analysis",
        "--world-planning-analysis",
        "--world-lean-analysis",
    ];
    let full = connect_mes_world(&db, &run, &[site.as_slice(), &flags].concat()).await;
    let card = call(&full, "world.describe", json!({})).await;
    let ops = card["capabilities"]["operations"].as_array().unwrap();
    for entry in DESKTOP_OPERATIONS {
        let op = ops.iter().find(|op| op["id"] == entry.id).unwrap();
        assert_eq!(op["status"], "enabled", "{op}");
    }
    let wip = call(
        &full,
        "world.query",
        json!({"operation":"mes.planning.read_orders","arguments":{"view":"work_in_process"}}),
    )
    .await;
    let order = wip["data"]["items"][0]["work_order"].clone();
    assert!(order.as_str().is_some(), "{wip}");
    for (operation, arguments) in [
        ("mes.equipment.read_overview", json!({"from_minute":0})),
        (
            "mes.equipment.read_state_intervals",
            json!({"from_minute":0}),
        ),
        ("mes.quality.read_overview", json!({"from_minute":0})),
        ("mes.quality.read_cohort", json!({"from_minute":0})),
        ("mes.quality.read_disposition_queue", json!({})),
        ("mes.quality.read_observation", json!({"work_order":order})),
        ("mes.quality.read_batch_impact", json!({})),
        ("mes.warehouse.read_overview", json!({})),
        ("mes.warehouse.read_stock_position", json!({})),
        (
            "mes.warehouse.read_inventory_window",
            json!({"from_minute":0}),
        ),
        (
            "mes.warehouse.read_material_readiness",
            json!({"work_order":order}),
        ),
        ("mes.warehouse.read_inventory_cycle_count", json!({})),
        ("mes.planning.read_overview", json!({})),
        (
            "mes.planning.read_orders",
            json!({"view":"work_in_process"}),
        ),
        ("mes.planning.read_changes", json!({"work_order":order})),
        ("mes.production.read_trend", json!({"after_minute":0})),
        ("mes.lean.read_overview", json!({})),
        ("mes.lean.read_work_order_flow", json!({"work_order":order})),
    ] {
        let response = call(
            &full,
            "world.query",
            json!({"operation":operation,"arguments":arguments}),
        )
        .await;
        assert_eq!(response["ok"], true, "{operation}: {response}");
        assert_eq!(response["data"]["time_base"], "run_virtual_minute");
    }
    let quality = call(
        &full,
        "world.query",
        json!({"operation":"mes.quality.read_overview","arguments":{"from_minute":0}}),
    )
    .await;
    assert_eq!(
        quality["data"]["rework"]["coverage"],
        "AUTOMATIC_FINAL_INSPECTION"
    );
    assert!(quality["data"]["rework"]["attempts"].as_u64().unwrap() > 0);
    let counts = call(
        &full,
        "world.query",
        json!({"operation":"mes.warehouse.read_inventory_cycle_count","arguments":{}}),
    )
    .await;
    assert_eq!(counts["data"]["items"][0]["count_id"], "RAW-COUNT");
    let window = call(
        &full,
        "world.query",
        json!({"operation":"mes.warehouse.read_inventory_window","arguments":{"from_minute":0}}),
    )
    .await;
    let rows = window["data"]["items"].as_array().unwrap();
    assert!(!rows.is_empty(), "{window}");
    assert!(
        rows.iter().all(|row| row["window"]["book_variance"] == "0"),
        "{window}"
    );
    let flow = call(
        &full,
        "world.query",
        json!({"operation":"mes.lean.read_work_order_flow","arguments":{"work_order":order}}),
    )
    .await;
    assert!(
        flow["data"]["flow"]["segments"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        "{flow}"
    );
    assert!(
        flow["data"]["flow"]["by_activity_minutes"].is_object(),
        "{flow}"
    );
    let capacity = call(
        &full,
        "world.query",
        json!({"operation":"mes.production.read_shift_capacity_snapshot",
            "arguments":{"line":"LINE-A","shift":"SHIFT-0","local_date":"2026-03-08"}}),
    )
    .await;
    assert_eq!(capacity["ok"], true, "{capacity}");
    let listed = call(
        &host,
        "call_tool",
        json!({"run_id":run,"name":"list_work_orders","arguments":{}}),
    )
    .await;
    assert!(
        listed["orders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|order| order["status"] == "complete"),
        "{listed}"
    );

    let status = call(&host, "get_run", json!({"run_id":run})).await;
    let saved = call(
        &host,
        "save_snapshot",
        json!({"run_id":run,"expected_committed_minute":36,
            "expected_event_cursor":status["event_cursor"],
            "expected_business_cursor":status["cursor"],
            "idempotency_key":"five-domain-save"}),
    )
    .await;
    assert_eq!(saved["ok"], true, "{saved}");
    let fork = call(
        &host,
        "open_from_snapshot",
        json!({"snapshot_id":saved["snapshot_id"],"idempotency_key":"five-domain-fork"}),
    )
    .await;
    assert_eq!(fork["ok"], true, "{fork}");
    let restored =
        connect_mes_world(&db, &fork["run_id"], &[site.as_slice(), &flags].concat()).await;
    let restored_quality = call(
        &restored,
        "world.query",
        json!({"operation":"mes.quality.read_overview","arguments":{"from_minute":0}}),
    )
    .await;
    assert_eq!(
        restored_quality["data"]["rework"]["attempts"],
        quality["data"]["rework"]["attempts"]
    );
    let restored_counts = call(
        &restored,
        "world.query",
        json!({"operation":"mes.warehouse.read_inventory_cycle_count","arguments":{}}),
    )
    .await;
    assert_eq!(restored_counts["data"]["items"], counts["data"]["items"]);

    let mut without_warehouse = definition.clone();
    without_warehouse["scenario_id"] = json!("wa-five-domain-no-warehouse");
    without_warehouse
        .as_object_mut()
        .unwrap()
        .remove("warehouse_plan");
    assert!(register_definition(&db, without_warehouse).status.success());
    let mut without_rework = definition.clone();
    without_rework["scenario_id"] = json!("wa-five-domain-no-rework");
    without_rework["manufacturing"]["automatic_inspection"]
        .as_object_mut()
        .unwrap()
        .remove("quality_facts");
    assert!(register_definition(&db, without_rework).status.success());

    let warehouse_run = open(&host, "wa-five-domain-no-warehouse").await;
    let warehouse_world =
        connect_mes_world(&db, &warehouse_run, &[site.as_slice(), &flags].concat()).await;
    let warehouse_card = call(&warehouse_world, "world.describe", json!({})).await;
    let warehouse_op = warehouse_card["capabilities"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["id"] == "mes.warehouse.read_overview")
        .unwrap();
    assert_eq!(warehouse_op["status"], "not_connected", "{warehouse_op}");
    let warehouse_denied = call(
        &warehouse_world,
        "world.query",
        json!({"operation":"mes.warehouse.read_overview","arguments":{}}),
    )
    .await;
    assert_eq!(
        warehouse_denied["code"], "UNSUPPORTED_CAPABILITY",
        "{warehouse_denied}"
    );

    let rework_run = open(&host, "wa-five-domain-no-rework").await;
    let created = call(
        &host,
        "call_tool",
        json!({"run_id":rework_run,"name":"create_item",
            "authorization_ref":"approve-product","arguments":{"item_id":"FRAME","base_unit":"each",
                "expected_cursor":0,"idempotency_key":"rework-product"}}),
    )
    .await;
    assert_eq!(created["ok"], true, "{created}");
    for minute in 1..=36 {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":rework_run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let rework_world =
        connect_mes_world(&db, &rework_run, &[site.as_slice(), &flags].concat()).await;
    let missing_rework = call(
        &rework_world,
        "world.query",
        json!({"operation":"mes.quality.read_overview","arguments":{"from_minute":0}}),
    )
    .await;
    assert_eq!(
        missing_rework["data"]["rework"]["coverage"], "REWORK_FACTS_UNAVAILABLE",
        "{missing_rework}"
    );
    assert!(missing_rework["data"]["rework"]["quantity"].is_null());
    assert!(missing_rework["data"]["rework"]["attempts"].is_null());

    let lean_only = connect_mes_world(
        &db,
        &sparse,
        &[site.as_slice(), &["--world-lean-analysis"]].concat(),
    )
    .await;
    let lean_card = call(&lean_only, "world.describe", json!({})).await;
    let lean_op = lean_card["capabilities"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["id"] == "mes.lean.read_overview")
        .unwrap();
    assert_eq!(lean_op["status"], "not_connected", "{lean_op}");
    let denied = call(
        &lean_only,
        "world.query",
        json!({"operation":"mes.lean.read_overview","arguments":{}}),
    )
    .await;
    assert_eq!(denied["code"], "UNSUPPORTED_CAPABILITY", "{denied}");

    let unauthorized = connect_mes_world(
        &db,
        &run,
        &[
            site.as_slice(),
            &[
                "--world-equipment-analysis",
                "--world-quality-analysis",
                "--world-warehouse-analysis",
                "--world-planning-analysis",
            ],
        ]
        .concat(),
    )
    .await;
    let auth_card = call(&unauthorized, "world.describe", json!({})).await;
    let auth_op = auth_card["capabilities"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["id"] == "mes.lean.read_overview")
        .unwrap();
    assert_eq!(auth_op["status"], "not_connected", "{auth_op}");
    let auth_denied = call(
        &unauthorized,
        "world.query",
        json!({"operation":"mes.lean.read_overview","arguments":{}}),
    )
    .await;
    assert_eq!(
        auth_denied["code"], "UNSUPPORTED_CAPABILITY",
        "{auth_denied}"
    );
}

#[tokio::test]
async fn p25_61_registered_model_version_keeps_prior_runs() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("modeling.sqlite");
    let settings = temp.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;

    let mut first: Value =
        serde_json::from_str(include_str!("../fixtures/wa-five-domain.json")).unwrap();
    first["scenario_id"] = json!("wa-five-domain-edit");
    assert!(register_definition(&db, first.clone()).status.success());
    let mut second = first.clone();
    second["version"] = json!(2);
    second["manufacturing"]["automatic_inspection"]
        .as_object_mut()
        .unwrap()
        .remove("quality_facts");
    assert!(register_definition(&db, second).status.success());

    let site = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _host) = connect_with_flags(
        &db,
        "0",
        &[
            &[
                "--world-execute",
                "--production-start",
                "2026-03-08T08:00:00Z",
            ][..],
            &site,
        ]
        .concat(),
    )
    .await;
    let opened = call(
        &host,
        "open_scenario",
        json!({"scenario_id":"wa-five-domain-edit","version":1}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = opened["run_id"].clone();
    let item = call(
        &host,
        "call_tool",
        json!({"run_id":run,"name":"create_item",
            "authorization_ref":"approve-product","arguments":{"item_id":"FRAME","base_unit":"each",
                "expected_cursor":0,"idempotency_key":"product"}}),
    )
    .await;
    assert_eq!(item["ok"], true, "{item}");
    for minute in 1..=36 {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let flags = [
        "--world-equipment-analysis",
        "--world-quality-analysis",
        "--world-warehouse-analysis",
        "--world-planning-analysis",
        "--world-lean-analysis",
    ];
    let world = connect_mes_world(&db, &run, &[site.as_slice(), &flags].concat()).await;
    let quality = call(
        &world,
        "world.query",
        json!({"operation":"mes.quality.read_overview","arguments":{"from_minute":0}}),
    )
    .await;
    assert_eq!(
        quality["data"]["rework"]["coverage"],
        "AUTOMATIC_FINAL_INSPECTION"
    );
    assert!(quality["data"]["rework"]["attempts"].as_u64().unwrap() > 0);

    let later = call(
        &host,
        "open_scenario",
        json!({"scenario_id":"wa-five-domain-edit","version":2}),
    )
    .await;
    assert_eq!(later["ok"], true, "{later}");
    let later_run = later["run_id"].clone();
    let created = call(
        &host,
        "call_tool",
        json!({"run_id":later_run,"name":"create_item",
            "authorization_ref":"approve-product","arguments":{"item_id":"FRAME","base_unit":"each",
                "expected_cursor":0,"idempotency_key":"later-product"}}),
    )
    .await;
    assert_eq!(created["ok"], true, "{created}");
    for minute in 1..=36 {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":later_run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let later_world = connect_mes_world(&db, &later_run, &[site.as_slice(), &flags].concat()).await;
    let missing = call(
        &later_world,
        "world.query",
        json!({"operation":"mes.quality.read_overview","arguments":{"from_minute":0}}),
    )
    .await;
    assert_eq!(
        missing["data"]["rework"]["coverage"], "REWORK_FACTS_UNAVAILABLE",
        "{missing}"
    );
    let replay = call(
        &world,
        "world.query",
        json!({"operation":"mes.quality.read_overview","arguments":{"from_minute":0}}),
    )
    .await;
    assert_eq!(
        replay["data"]["rework"]["attempts"],
        quality["data"]["rework"]["attempts"]
    );
    let status = call(&host, "get_run", json!({"run_id":run})).await;
    assert_eq!(status["version"], 1, "{status}");

    let (agent, _agent) = connect_mode(&db, "0", true).await;
    let tools = agent.peer().list_tools(None).await.unwrap().tools;
    assert!(tools.iter().all(|tool| {
        let name = tool.name.as_ref();
        !name.contains("modeling") && name != "register_scenario" && name != "publish_model"
    }));
}

#[tokio::test]
async fn p25_62_analysis_read_contract_keeps_legacy_card_fields() {
    use mom_mcp::mes_world::{DESKTOP_OPERATIONS, SHIFT_CAPACITY};

    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("analysis-contract.sqlite");
    let settings = temp.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    configure_wa_site_a(settings).await;
    let definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-five-domain.json")).unwrap();
    assert!(register_definition(&db, definition).status.success());
    let site = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (host, _host) = connect_with_flags(
        &db,
        "0",
        &[
            &[
                "--world-execute",
                "--production-start",
                "2026-03-08T08:00:00Z",
            ][..],
            &site,
        ]
        .concat(),
    )
    .await;
    let run = open(&host, "wa-five-domain").await;
    let flags = [
        "--world-equipment-analysis",
        "--world-quality-analysis",
        "--world-warehouse-analysis",
        "--world-planning-analysis",
        "--world-lean-analysis",
    ];
    let world = connect_mes_world(&db, &run, &[site.as_slice(), &flags].concat()).await;
    let card = call(&world, "world.describe", json!({})).await;
    assert_eq!(card["capabilities"]["card_version"], "1.2");
    let operations = card["capabilities"]["operations"].as_array().unwrap();
    let mut checked = 0;
    for operation in operations {
        let id = operation["id"].as_str().unwrap();
        let desktop = DESKTOP_OPERATIONS.iter().any(|entry| entry.id == id);
        if !desktop && id != SHIFT_CAPACITY {
            assert!(operation.get("analysis").is_none(), "{operation}");
            continue;
        }
        let analysis = &operation["analysis"];
        assert_eq!(analysis["contract"], "analysis_read@1", "{operation}");
        assert_eq!(analysis["complete_analysis"], false, "{analysis}");
        let required: Vec<_> = operation["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|parameter| parameter["required"] == true)
            .map(|parameter| parameter["name"].clone())
            .collect();
        assert_eq!(
            analysis["required_parameters"],
            json!(required),
            "{analysis}"
        );
        let mut legacy = operation.clone();
        legacy.as_object_mut().unwrap().remove("analysis");
        for key in ["id", "label", "parameters", "fields", "scope", "status"] {
            assert!(legacy.get(key).is_some(), "{legacy}");
        }
        checked += 1;
    }
    assert_eq!(checked, 19);
    let quality = operations
        .iter()
        .find(|operation| operation["id"] == "mes.quality.read_overview")
        .unwrap();
    assert!(
        quality["analysis"]["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["path"] == "rework.quantity"
                && rule["unavailable"] == "REWORK_FACTS_UNAVAILABLE"
                && rule["missing"].is_null())
    );

    let denied = connect_mes_world(
        &db,
        &run,
        &[
            site.as_slice(),
            &[
                "--world-equipment-analysis",
                "--world-warehouse-analysis",
                "--world-planning-analysis",
                "--world-lean-analysis",
            ],
        ]
        .concat(),
    )
    .await;
    let denied_card = call(&denied, "world.describe", json!({})).await;
    let overview = denied_card["capabilities"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["id"] == "mes.quality.read_overview")
        .unwrap();
    assert_eq!(overview["status"], "not_connected");
    assert_eq!(overview["reason"], "source_lacks_capability");
    assert_eq!(overview["analysis"]["contract"], "analysis_read@1");
    let rejected = call(
        &denied,
        "world.query",
        json!({"operation":"mes.quality.read_overview","arguments":{"from_minute":0}}),
    )
    .await;
    assert_eq!(rejected["code"], "UNSUPPORTED_CAPABILITY", "{rejected}");
}

#[tokio::test]
async fn p25_63_shared_minute_commit_keeps_replay_and_rolls_back() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("minute-commit.sqlite");
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/cnc-route-revisions.json")).unwrap();
    definition["scenario_id"] = json!("minute-commit");
    definition["version"] = json!(1);
    definition["model_parameters"]["alarm_enabled"] = json!(false);
    definition["production_flow"] = json!({
        "workshops":["W-A"],"work_centers":[{"id":"MACH-01","workshop":"W-A"}],
        "devices":[{"id":"MILL-1","work_center":"MACH-01"}]
    });
    definition["order_arrival_template"] = json!("WO-1");
    definition["event_rules"] = json!([{
        "event":"work_order_arrival",
        "delay":{"distribution":"uniform","min_minutes":1.1,"max_minutes":1.2}
    }]);
    assert!(
        register_definition(&db, definition.clone())
            .status
            .success(),
        "register minute-commit"
    );
    let mut revised = definition.clone();
    revised["version"] = json!(2);
    revised["title"] = json!("Revised minute commit");
    assert!(register_definition(&db, revised).status.success());
    assert!(!register_definition(&db, definition).status.success());

    let (host, mut host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    let open_frozen = json!({"scenario_id":"minute-commit","version":1});
    let opened = call(&host, "open_scenario", open_frozen.clone()).await;
    assert_eq!(opened["ok"], true, "{opened}");
    let continuous = opened["run_id"].clone();
    let observed = call(&host, "open_scenario", open_frozen.clone()).await["run_id"].clone();
    let segmented = call(&host, "open_scenario", open_frozen.clone()).await["run_id"].clone();
    let facts = |events: &Value, orders: &Value| {
        json!({
            "events": events["events"].as_array().unwrap().iter().map(|event| {
                json!([event["kind"], event["minute"], event["cursor"]])
            }).collect::<Vec<_>>(),
            "orders": orders["orders"].as_array().unwrap().iter().map(|order| {
                json!([order["work_order"], order["status"]])
            }).collect::<Vec<_>>(),
        })
    };
    let read_facts = async |run: &Value| {
        let events = call(&reader, "read_events", json!({"run_id":run,"limit":100})).await;
        let orders = business(&reader, run, "list_work_orders", json!({})).await;
        facts(&events, &orders)
    };
    let advance = async |run: &Value, minute: i64| {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":run,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["ok"], true, "{receipt}");
        receipt
    };

    let mut arrival_minute = None;
    for minute in 1..=6 {
        advance(&continuous, minute).await;
        let _seen = business(&reader, &observed, "list_work_orders", json!({})).await;
        assert_eq!(
            call(&reader, "get_run", json!({"run_id":observed})).await["clock"],
            minute - 1
        );
        advance(&observed, minute).await;
        if arrival_minute.is_none()
            && business(
                &reader,
                &continuous,
                "get_work_order",
                json!({"work_order":"ARRIVAL-1"}),
            )
            .await["ok"]
                == true
        {
            arrival_minute = Some(minute);
            let events = call(
                &reader,
                "read_events",
                json!({"run_id":continuous,"limit":100}),
            )
            .await;
            assert!(
                events["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|event| event["kind"] == "work_order_arrival"
                        && event["minute"] == minute),
                "{events}"
            );
        }
    }
    let arrival_minute = arrival_minute.expect("seeded arrival");
    assert_eq!(read_facts(&continuous).await, read_facts(&observed).await);

    for minute in 1..=3 {
        advance(&segmented, minute).await;
    }
    host_child.kill().await.unwrap();
    let (host, _host_child) = connect_with_flags(&db, "0", &["--world-execute"]).await;
    let (reader, _reader_child) = connect_with_flags(&db, "0", &["--world-read-only"]).await;
    for minute in 4..=6 {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id":segmented,"target_minute":minute}),
        )
        .await;
        assert_eq!(receipt["committed_minute"], minute, "{receipt}");
    }
    let continuous_events = call(
        &reader,
        "read_events",
        json!({"run_id":continuous,"limit":100}),
    )
    .await;
    let segmented_events = call(
        &reader,
        "read_events",
        json!({"run_id":segmented,"limit":100}),
    )
    .await;
    let continuous_orders = business(&reader, &continuous, "list_work_orders", json!({})).await;
    let segmented_orders = business(&reader, &segmented, "list_work_orders", json!({})).await;
    assert_eq!(
        facts(&continuous_events, &continuous_orders),
        facts(&segmented_events, &segmented_orders)
    );

    let before = call(&host, "get_run", json!({"run_id":continuous})).await;
    let saved = call(
        &host,
        "save_snapshot",
        json!({
            "run_id": continuous,
            "expected_committed_minute": before["clock"],
            "expected_event_cursor": before["event_cursor"],
            "expected_business_cursor": before["cursor"],
            "idempotency_key": "minute-commit-preheat"
        }),
    )
    .await;
    assert_eq!(saved["ok"], true, "{saved}");
    let restored = call(
        &host,
        "open_from_snapshot",
        json!({"snapshot_id": saved["snapshot_id"], "idempotency_key": "minute-commit-restore"}),
    )
    .await;
    assert_eq!(restored["ok"], true, "{restored}");
    let fork = restored["run_id"].clone();
    for minute in 7..=8 {
        for run in [&continuous, &fork] {
            let receipt = call(
                &host,
                "advance_to",
                json!({"run_id": run, "target_minute": minute}),
            )
            .await;
            assert_eq!(receipt["committed_minute"], minute, "{receipt}");
        }
    }
    let continued = call(
        &reader,
        "read_events",
        json!({"run_id":continuous,"after":before["event_cursor"],"limit":100}),
    )
    .await;
    let resumed = call(
        &reader,
        "read_events",
        json!({"run_id":fork,"after":before["event_cursor"],"limit":100}),
    )
    .await;
    let strip = |page: &Value| {
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| json!([event["kind"], event["minute"]]))
            .collect::<Vec<_>>()
    };
    assert_eq!(strip(&continued), strip(&resumed));
    assert_eq!(
        business(
            &reader,
            &continuous,
            "get_work_order",
            json!({"work_order":"ARRIVAL-1"})
        )
        .await["status"],
        business(
            &reader,
            &fork,
            "get_work_order",
            json!({"work_order":"ARRIVAL-1"})
        )
        .await["status"]
    );

    let frozen = call(&reader, "get_run", json!({"run_id":continuous})).await;
    assert_eq!(frozen["version"], 1, "{frozen}");
    let store = rusqlite::Connection::open(&db).unwrap();
    let original: String = store
        .query_row(
            "SELECT definition FROM scenario_definitions WHERE id='minute-commit' AND version=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    store
        .execute(
            "UPDATE scenario_definitions SET definition=?1 WHERE id='minute-commit' AND version=1",
            [original.replace("Revised", "Changed")],
        )
        .unwrap();
    // The registered text must differ from the snapshot's frozen definition.
    let mut changed: Value = serde_json::from_str(&original).unwrap();
    changed["title"] = json!("Changed after freeze");
    store
        .execute(
            "UPDATE scenario_definitions SET definition=?1 WHERE id='minute-commit' AND version=1",
            [changed.to_string()],
        )
        .unwrap();
    assert_eq!(
        call(
            &host,
            "open_from_snapshot",
            json!({"snapshot_id": saved["snapshot_id"], "idempotency_key": "minute-commit-tamper"}),
        )
        .await["code"],
        "SNAPSHOT_INCOMPATIBLE"
    );
    store
        .execute(
            "UPDATE scenario_definitions SET definition=?1 WHERE id='minute-commit' AND version=1",
            [&original],
        )
        .unwrap();

    let blocked = call(&host, "open_scenario", open_frozen).await["run_id"].clone();
    for minute in 1..arrival_minute {
        let receipt = call(
            &host,
            "advance_to",
            json!({"run_id": blocked, "target_minute": minute}),
        )
        .await;
        assert_eq!(receipt["ok"], true, "{receipt}");
    }
    let held = call(&host, "get_run", json!({"run_id": blocked})).await;
    store
        .execute_batch(
            "CREATE TRIGGER fail_minute_projection
             BEFORE INSERT ON scenario_created_orders
             BEGIN
               SELECT RAISE(ABORT, 'injected projection failure');
             END;",
        )
        .unwrap();
    let request = CallToolRequestParams::new("advance_to".to_owned()).with_arguments(
        json!({"run_id": blocked, "target_minute": arrival_minute})
            .as_object()
            .unwrap()
            .clone(),
    );
    let failed = timeout(WAIT, host.peer().call_tool(request)).await;
    assert!(
        failed.is_err()
            || failed
                .as_ref()
                .unwrap()
                .as_ref()
                .map(|response| response.is_error == Some(true)
                    || response
                        .structured_content
                        .as_ref()
                        .is_some_and(|body| { body["ok"] == false }))
                .unwrap_or(true),
        "projection failure must not commit: {failed:?}"
    );
    let after_failure = call(&reader, "get_run", json!({"run_id": blocked})).await;
    assert_eq!(after_failure["clock"], held["clock"], "{after_failure}");
    assert_eq!(
        after_failure["event_cursor"], held["event_cursor"],
        "{after_failure}"
    );
    assert_eq!(after_failure["cursor"], held["cursor"], "{after_failure}");
    assert_eq!(
        business(
            &reader,
            &blocked,
            "get_work_order",
            json!({"work_order":"ARRIVAL-1"})
        )
        .await["code"],
        "WORK_ORDER_NOT_FOUND"
    );
    store
        .execute_batch("DROP TRIGGER fail_minute_projection")
        .unwrap();
    let committed = call(
        &host,
        "advance_to",
        json!({"run_id": blocked, "target_minute": arrival_minute}),
    )
    .await;
    assert_eq!(committed["ok"], true, "{committed}");
    let replayed = call(
        &host,
        "advance_to",
        json!({"run_id": blocked, "target_minute": arrival_minute}),
    )
    .await;
    assert_eq!(replayed, committed);
    let orders = business(&reader, &blocked, "list_work_orders", json!({})).await;
    assert_eq!(
        orders["orders"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|order| order["work_order"] == "ARRIVAL-1")
            .count(),
        1,
        "{orders}"
    );
}
