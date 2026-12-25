//! World Protocol v1 服务端（`--world-protocol --world-run <run>`）的验收测试。
//!
//! 协议规范见 AgentPod 仓库 `docs/WORLD_PROTOCOL.md`，本仓说明见 `docs/WORLD_PROTOCOL.md`。
//! 这里只测本服务端的行为：工具面、观测、续读、错误码、运行绑定与只读边界。
//! 用旧的受信测试通道（`--scenario-tools --control-tools`）造出运行，再用协议模式读取。

use std::{path::Path, process::Stdio, time::Duration};

use rmcp::{RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService};
use serde_json::{Value, json};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(10);

type Client = RunningService<RoleClient, ()>;

async fn spawn(args: &[&str]) -> (Client, Child) {
    spawn_mode("stdio", args).await
}

async fn spawn_mode(mode: &str, args: &[&str]) -> (Client, Child) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
        .arg(mode)
        .args(args)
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

/// 受信测试通道：开运行、推进（仅测试用，协议模式不暴露这些）。
async fn controller(db: &Path) -> (Client, Child) {
    spawn(&[
        "--db",
        db.to_str().unwrap(),
        "--scenario-tools",
        "--control-tools",
    ])
    .await
}

async fn world(db: &Path, run: &str) -> (Client, Child) {
    spawn(&[
        "--db",
        db.to_str().unwrap(),
        "--world-protocol",
        "--world-run",
        run,
    ])
    .await
}

async fn call(client: &Client, name: &str, args: Value) -> Value {
    let request = CallToolRequestParams::new(name.to_owned())
        .with_arguments(args.as_object().unwrap().clone());
    let response = timeout(WAIT, client.peer().call_tool(request))
        .await
        .unwrap()
        .unwrap();
    assert_ne!(response.is_error, Some(true), "{name}");
    response.structured_content.unwrap()
}

/// 开一个运行并推进，使其产生事件。
async fn make_run(controller: &Client, budget: u64) -> String {
    let opened = call(
        controller,
        "open_scenario",
        json!({"scenario_id":"cnc","version":3}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = opened["run_id"].as_str().unwrap().to_owned();
    let advanced = call(
        controller,
        "advance_run",
        json!({"run_id":run,"max_events":budget}),
    )
    .await;
    assert_eq!(advanced["ok"], true, "{advanced}");
    run
}

async fn event_cursor(controller: &Client, run: &str) -> u64 {
    call(controller, "get_run", json!({"run_id":run})).await["event_cursor"]
        .as_u64()
        .unwrap()
}

fn code(v: &Value) -> &str {
    assert_eq!(v["ok"], false, "{v}");
    v["code"].as_str().unwrap()
}

/// WORLD-01：工具面只有三个只读协议工具，没有任何写、推进、干预或旧网关工具。
#[tokio::test]
async fn world_01_tool_surface_is_three_read_only_tools() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (ctl, _a) = controller(&db).await;
    let run = make_run(&ctl, 6).await;
    let (w, _b) = world(&db, &run).await;
    let tools = timeout(WAIT, w.peer().list_tools(None))
        .await
        .unwrap()
        .unwrap()
        .tools;
    let mut names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    names.sort();
    assert_eq!(
        names,
        ["world.describe", "world.observe", "world.subscribe"]
    );
    for tool in &tools {
        assert_eq!(
            tool.annotations.as_ref().and_then(|a| a.read_only_hint),
            Some(true),
            "{}",
            tool.name
        );
    }
    // 直接调用旧网关、写、推进、协议预留的写工具：一律是未知工具
    for name in [
        "get_run",
        "call_tool",
        "advance_run",
        "advance_to",
        "world.execute",
        "world.query",
        "world.propose",
        "world.confirm",
    ] {
        let request = CallToolRequestParams::new(name.to_owned())
            .with_arguments(json!({}).as_object().unwrap().clone());
        assert!(
            timeout(WAIT, w.peer().call_tool(request))
                .await
                .unwrap()
                .is_err(),
            "{name} 不应可调用"
        );
    }
}

/// WORLD-02：describe 声明只读世界通道的能力。
#[tokio::test]
async fn world_02_describe() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (ctl, _a) = controller(&db).await;
    let run = make_run(&ctl, 6).await;
    let (w, _b) = world(&db, &run).await;
    let d = call(&w, "world.describe", json!({})).await;
    assert_eq!(d["ok"], true);
    assert_eq!(d["protocol_version"], 1);
    assert_eq!(d["capabilities"]["access_mode"], "evented");
    assert_eq!(d["capabilities"]["object_types"], json!(["work_order"]));
    assert_eq!(d["capabilities"]["actions"], json!([]));
    // Default describe stays a basic card: no opt-in ops or admin catalog fields.
    let caps = d["capabilities"].as_object().unwrap();
    let keys: std::collections::BTreeSet<_> = caps.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "access_mode",
            "actions",
            "event_kinds",
            "object_types",
            "snapshot_consistency",
            "source",
            "time_context_version"
        ]
        .into_iter()
        .collect()
    );
    let instance = caps["source"]["instance"].as_str().unwrap();
    assert_eq!(instance.len(), 12);
    assert!(instance.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert!(caps.get("operations").is_none());
    assert!(caps.get("card_version").is_none());
    assert!(d.get("entries").is_none());
    assert!(d.get("reason_code").is_none());
    assert_eq!(
        code(&call(&w, "world.describe", json!({"x":1})).await),
        "INVALID_ARGUMENT"
    );
}

/// WORLD-03：observe 的形状、游标、limit、单个读取、查无此单、拒绝类错误。
#[tokio::test]
async fn world_03_observe() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (ctl, _a) = controller(&db).await;
    let run = make_run(&ctl, 6).await;
    let (w, _b) = world(&db, &run).await;

    let all = call(
        &w,
        "world.observe",
        json!({"selection":{"type":"work_order"}}),
    )
    .await;
    assert_eq!(all["ok"], true, "{all}");
    assert_eq!(all["protocol_version"], 1);
    assert_eq!(all["consistency"], "per_source");
    assert_eq!(all["time_context"]["committed_minute"], all["clock"]);
    assert!(all["time_context"]["business_as_of"].is_null());
    assert!(all["time_context"]["anchor"].is_null());
    let objects = all["objects"].as_array().unwrap();
    assert!(objects.len() >= 2, "{all}");
    for o in objects {
        assert_eq!(o["ref"]["type"], "work_order");
        assert!(o["ref"]["id"].is_string());
        assert!(o["state"]["status"].is_string());
        assert!(
            o["state"].get("ok").is_none(),
            "网关的 ok 标记不应进入 state"
        );
        assert!(o["observed_at"].as_str().unwrap().ends_with('Z'));
    }
    // 游标 = 当前事件游标（先取游标再取数据）
    let described = call(&w, "world.describe", json!({})).await;
    let scope = described["capabilities"]["source"]["instance"]
        .as_str()
        .unwrap();
    assert_eq!(
        all["cursor"],
        format!("{scope}-{}", event_cursor(&ctl, &run).await)
    );
    assert!(all["clock"].is_u64());

    let one = call(
        &w,
        "world.observe",
        json!({"selection":{"type":"work_order"},"limit":1}),
    )
    .await;
    assert_eq!(one["objects"].as_array().unwrap().len(), 1);

    let id = objects[0]["ref"]["id"].as_str().unwrap();
    let single = call(
        &w,
        "world.observe",
        json!({"selection":{"type":"work_order","id":id}}),
    )
    .await;
    assert_eq!(single["objects"].as_array().unwrap().len(), 1);
    assert_eq!(single["objects"][0]["ref"]["id"], id);
    // 不存在与不可见不区分：返回空，不报错
    let miss = call(
        &w,
        "world.observe",
        json!({"selection":{"type":"work_order","id":"WO-NOPE"}}),
    )
    .await;
    assert_eq!(miss["ok"], true);
    assert_eq!(miss["objects"], json!([]));

    assert_eq!(
        code(&call(&w, "world.observe", json!({"selection":{"type":"run"}})).await),
        "UNSUPPORTED_CAPABILITY"
    );
    assert_eq!(
        code(
            &call(
                &w,
                "world.observe",
                json!({"selection":{"type":"work_order"},"limit":0})
            )
            .await
        ),
        "INVALID_ARGUMENT"
    );
    // 协议里没有 run 选择：偷塞 run_id 也不行
    assert_eq!(
        code(
            &call(
                &w,
                "world.observe",
                json!({"selection":{"type":"work_order"},"run_id":run})
            )
            .await
        ),
        "INVALID_ARGUMENT"
    );
}

/// WORLD-04：subscribe 分页、稳定唯一的事件 id、空页游标不回退、无效游标被拒。
#[tokio::test]
async fn world_04_subscribe() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (ctl, _a) = controller(&db).await;
    let run = make_run(&ctl, 6).await;
    let total = event_cursor(&ctl, &run).await;
    assert!(
        total >= 2,
        "测试需要至少 2 个事件才能验证分页，实际 {total}"
    );
    let (w, _b) = world(&db, &run).await;

    let mut ids = Vec::new();
    let described = call(&w, "world.describe", json!({})).await;
    let scope = described["capabilities"]["source"]["instance"]
        .as_str()
        .unwrap();
    let start = format!("{scope}-0");
    let mut cursor = start.clone();
    for _ in 0..100 {
        let page = call(&w, "world.subscribe", json!({"cursor":cursor,"limit":1})).await;
        assert_eq!(page["ok"], true, "{page}");
        assert!(page["events"].as_array().unwrap().len() <= 1);
        for e in page["events"].as_array().unwrap() {
            assert!(e["kind"].is_string() && e["payload"].is_object());
            assert!(
                e.get("occurred_at").is_none(),
                "来源只有虚拟分钟，不应伪造 UTC 时间"
            );
            assert!(e["clock"].is_u64());
            ids.push(e["id"].as_str().unwrap().to_owned());
        }
        let next = page["next_cursor"].as_str().unwrap().to_owned();
        if page["events"].as_array().unwrap().is_empty() {
            assert_eq!(next, cursor, "空页游标不回退");
            break;
        }
        cursor = next;
    }
    assert_eq!(ids.len() as u64, total);
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "事件 id 必须唯一");
    assert!(ids.iter().all(|id| id.starts_with(&format!("{run}:"))));

    // 重放：同一游标再读，id 与顺序不变
    let again = call(&w, "world.subscribe", json!({"cursor":start,"limit":2})).await;
    let first: Vec<_> = again["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(first, ids[..first.len()]);

    // 无效游标：超过总数、非数字、空串内容，都不得当作成功
    for bad in [
        format!("{scope}-{}", total + 1),
        "abc".to_owned(),
        "-1".to_owned(),
        "1.5".to_owned(),
    ] {
        assert_eq!(
            code(&call(&w, "world.subscribe", json!({"cursor":bad})).await),
            "CURSOR_EXPIRED",
            "{bad}"
        );
    }
    // 公开网关对 `after` 有 10000 的上限，协议续读不受其限制：超大游标是"过期"而不是"参数非法"
    assert_eq!(
        code(
            &call(
                &w,
                "world.subscribe",
                json!({"cursor":format!("{scope}-99999")})
            )
            .await
        ),
        "CURSOR_EXPIRED"
    );
    assert_eq!(
        code(&call(&w, "world.subscribe", json!({"cursor":start,"limit":0})).await),
        "INVALID_ARGUMENT"
    );
}

/// WORLD-05：一个连接只绑定一个运行；另一个运行的数据不可见；绑定不存在的运行启动即失败。
#[tokio::test]
async fn world_05_run_binding() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let (ctl, _a) = controller(&db).await;
    let a = make_run(&ctl, 6).await;
    let b = make_run(&ctl, 12).await;
    let (wa, _x) = world(&db, &a).await;
    let described = call(&wa, "world.describe", json!({})).await;
    let scope = described["capabilities"]["source"]["instance"]
        .as_str()
        .unwrap();
    let page = call(
        &wa,
        "world.subscribe",
        json!({"cursor":format!("{scope}-0"),"limit":1000}),
    )
    .await;
    let (wb, _y) = world(&db, &b).await;
    let foreign = call(
        &wb,
        "world.subscribe",
        json!({"cursor":page["next_cursor"]}),
    )
    .await;
    assert_eq!(code(&foreign), "CURSOR_EXPIRED");
    let total_a = event_cursor(&ctl, &a).await as usize;
    assert_eq!(page["events"].as_array().unwrap().len(), total_a);
    assert!(
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["id"].as_str().unwrap().starts_with(&a))
    );
    assert!(
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| !e["id"].as_str().unwrap().starts_with(&b))
    );

    // 不存在的运行：进程启动即失败，不静默降级
    let status = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
        .args(["stdio", "--db"])
        .arg(&db)
        .args(["--world-protocol", "--world-run", "no-such-run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .unwrap();
    assert!(!status.success());
    // 缺少 --world-run：参数错误
    let status = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
        .args(["stdio", "--db"])
        .arg(&db)
        .arg("--world-protocol")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .unwrap();
    assert!(!status.success());
}

#[tokio::test]
async fn world_binding_stderr_distinguishes_missing_run_and_site_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite");
    let settings = dir.path().join("settings.sqlite");
    let settings_path = settings.to_str().unwrap();
    // Provision the settings database the same way as the operator.
    let created = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
        .args(["settings-stdio", "--site", "SITE-A", "--db", settings_path])
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(settings.is_file(), "{created:?}");
    let (ctl, _child) = spawn(&[
        "--db",
        db.to_str().unwrap(),
        "--scenario-tools",
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings_path,
    ])
    .await;
    let opened = call(
        &ctl,
        "open_scenario",
        json!({"scenario_id":"cnc","version":3}),
    )
    .await;
    assert_eq!(opened["site_id"], "SITE-A", "{opened}");
    let run = opened["run_id"].as_str().unwrap();
    for (id, flags, message) in [
        ("no-such-run", vec![], "run ID not found"),
        (
            run,
            vec![],
            "supply --production-site and --production-settings-db",
        ),
        (
            run,
            vec![
                "--production-site",
                "SITE-B",
                "--production-settings-db",
                settings_path,
            ],
            "--production-site does not match the frozen site",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
            .args(["stdio", "--db"])
            .arg(&db)
            .args(["--world-protocol", "--world-run", id])
            .args(flags)
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(message),
            "{output:?}"
        );
    }
}

async fn wa_settings(settings: &str) {
    let (svc, _child) = spawn_mode(
        "settings-stdio",
        &[
            "--db",
            settings,
            "--site",
            "SITE-A",
            "--draft-tools",
            "--activation-actor",
            "planner",
        ],
    )
    .await;
    let centers = ["WA-VMC", "WA-HMC", "WA-TURN", "WA-5AX", "WA-ASM", "WA-QA"];
    let work_centers: Vec<_> = centers
        .iter()
        .map(|center| json!({"work_center":center,"active":true}))
        .collect();
    let shifts: Vec<_> = centers
        .iter()
        .map(|center| {
            json!({
                "shift_id":format!("{center}-NIGHT"),"work_center":center,
                "start_local":"22:00","end_local":"06:00"
            })
        })
        .collect();
    assert_eq!(
        call(
            &svc,
            "create_mes_settings_draft",
            json!({
                "draft_id":"WA", "base_version":1, "idempotency_key":"draft",
                "work_centers":work_centers,"shifts":shifts
            })
        )
        .await["ok"],
        true
    );
    let preview = call(&svc, "preview_mes_settings_draft", json!({"draft_id":"WA"})).await;
    assert_eq!(preview["ok"], true, "{preview}");
    assert_eq!(
        call(
            &svc,
            "activate_mes_settings_draft",
            json!({
                "draft_id":"WA","candidate_fingerprint":preview["candidate_fingerprint"],
                "idempotency_key":"activate","reason":"Production calendar validation"
            })
        )
        .await["ok"],
        true
    );
}

async fn named_query(client: &Client, operation: &str, arguments: Value) -> Value {
    call(
        client,
        "world.query",
        json!({"operation":operation,"arguments":arguments}),
    )
    .await
}

#[tokio::test]
async fn world_analysis_card_keeps_queries_scoped_to_a_frozen_production_run() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite");
    let settings = dir.path().join("settings.sqlite");
    let settings = settings.to_str().unwrap();
    wa_settings(settings).await;
    let mut definition: Value =
        serde_json::from_str(include_str!("../fixtures/wa-cnc.json")).unwrap();
    definition["scenario_id"] = json!("wa-approved-plan");
    definition["analysis_plan"] = json!({
        "due":{"WO-1":[{"effective_minute":0,"due_minute":0},{"effective_minute":1,"due_minute":60}]},
        "standards":[{"equipment_class":"vertical_mill","operation":"machining","route_version":"A",
            "standard_cycle_seconds":45,"cycle_quantity":2,"quantity_unit":"件","standard_source_ref":"STD-A"}],
        "planned_stops":{"VMC-01":[{"from_minute":10,"to_minute":25}],"VMC-02":[]}
    });
    let file = dir.path().join("scenario.json");
    std::fs::write(&file, definition.to_string()).unwrap();
    let registered = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
        .args(["register-scenario", "--db"])
        .arg(&db)
        .arg("--file")
        .arg(&file)
        .output()
        .await
        .unwrap();
    assert!(registered.status.success(), "{registered:?}");
    let db = db.to_str().unwrap();
    let production = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
        "--production-start",
        "2026-03-08T08:00:00Z",
    ];
    let (operator, _child) =
        spawn(&[&["--db", db, "--world-execute"][..], &production].concat()).await;
    let opened = call(
        &operator,
        "open_scenario",
        json!({"scenario_id":"wa-approved-plan","version":1}),
    )
    .await;
    assert_eq!(opened["ok"], true, "{opened}");
    let run = opened["run_id"].as_str().unwrap();
    let flags = [
        "--db",
        db,
        "--world-protocol",
        "--world-run",
        run,
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (legacy, _child) = spawn(&flags).await;
    assert!(
        call(&legacy, "world.describe", json!({})).await["capabilities"]
            .get("card_version")
            .is_none()
    );
    let enabled = [&["--db", db, "--world-run", run][..], &production].concat();
    let (world, _child) = spawn_mode("mes-world", &enabled).await;
    let card = call(&world, "world.describe", json!({})).await["capabilities"].clone();
    assert_eq!(card["card_version"], "1.2");
    let ops = card["operations"].as_array().unwrap();
    assert_eq!(
        ops.iter()
            .filter(|op| op["kind"] == "query" && op["status"] == "enabled")
            .count(),
        6
    );
    let query_ids: Vec<&str> = ops
        .iter()
        .filter(|op| op["kind"] == "query" && op["status"] == "enabled")
        .map(|op| op["id"].as_str().unwrap())
        .collect();
    assert!(query_ids.contains(&"mes.work_order.find"));
    assert!(query_ids.contains(&"mes.work_order.read_delay"));
    assert!(query_ids.contains(&"mes.work_order.read_plan"));
    assert!(
        world
            .peer()
            .list_tools(None)
            .await
            .unwrap()
            .tools
            .iter()
            .any(|t| t.name == "world.query")
    );

    let found = named_query(
        &world,
        "mes.work_order.find",
        json!({"order_number":"wo-1"}),
    )
    .await;
    assert_eq!(found["ok"], true, "{found}");
    assert_ne!(found["data"]["reference"], "WO-1");
    assert_eq!(found["data"]["work_order"], "WO-1");
    assert!(found["data"]["line"].is_null());
    let delay = named_query(
        &world,
        "mes.work_order.read_delay",
        json!({"reference":found["data"]["reference"]}),
    )
    .await;
    assert_eq!(delay["ok"], true, "{delay}");
    assert_eq!(delay["time_base"], "rfc3339");
    assert!(delay["data"].get("time_base").is_none());
    assert_eq!(
        delay["data"]["evidence"]["due"]["production"]["deadline"],
        "2026-03-08T00:00:00-08:00"
    );
    assert_eq!(
        delay["data"]["evidence"]["stop_evidence_status"],
        "unavailable"
    );
    assert!(delay["data"]["evidence"]["stops"].is_null());
    assert!(
        delay["data"]["evidence"]["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "work_order_stop_history")
    );
    assert_eq!(
        code(
            &named_query(
                &world,
                "mes.work_order.find",
                json!({"order_number":"missing"})
            )
            .await
        ),
        "NOT_VISIBLE"
    );
    assert_eq!(
        code(
            &named_query(
                &world,
                "mes.work_order.read_delay",
                json!({"reference":"missing"})
            )
            .await
        ),
        "INVALID_ARGUMENT"
    );

    let order = "mes.work_order.read_plan";
    assert_eq!(
        named_query(&world, order, json!({"work_order":"WO-1"})).await["data"]["due_at"],
        "2026-03-08T00:00:00-08:00"
    );
    let advanced = call(
        &operator,
        "advance_to",
        json!({"run_id":run,"target_minute":1}),
    )
    .await;
    assert_eq!(advanced["ok"], true, "{advanced}");
    let commit = call(&operator, "get_run", json!({"run_id":run})).await;
    let plan = named_query(&world, order, json!({"work_order":"WO-1"})).await;
    assert_eq!(
        plan["data"],
        json!({"work_order":"WO-1","planned_quantity":10,"priority":0,
        "quantity_unit":"件","due_at":"2026-03-08T01:00:00-08:00"})
    );
    let delay_after = named_query(
        &world,
        "mes.work_order.read_delay",
        json!({"reference":found["data"]["reference"]}),
    )
    .await;
    assert_eq!(delay_after["time_context"]["committed_minute"], 1);
    assert_eq!(
        delay_after["data"]["evidence"]["due"]["production"]["deadline"],
        "2026-03-08T01:00:00-08:00"
    );
    assert_eq!(delay_after["data"]["evidence"]["due"]["outcome"], "open");
    assert_eq!(delay_after["data"]["evidence"]["late_seconds"], 0);
    assert_eq!(
        delay_after["data"]["snapshot_time"],
        "2026-03-08T00:01:00-08:00"
    );
    assert_eq!(
        named_query(
            &world,
            order,
            json!({"work_order":"WO-1","at":"2026-03-08T08:00:00Z"})
        )
        .await["data"]["due_at"],
        "2026-03-08T00:00:00-08:00"
    );
    for args in [
        json!({"work_order":"WO-1","at":"2026-03-08T08:02:00Z"}),
        json!({"work_order":"WO-1","at_minute":0}),
        json!({"work_order":"WO-1","run_id":"another-run"}),
        json!({"work_order":"WO-1","site":"SITE-B"}),
    ] {
        assert_eq!(
            code(&named_query(&world, order, args).await),
            "INVALID_ARGUMENT"
        );
    }
    assert_eq!(
        code(&named_query(&world, order, json!({"work_order":"missing"})).await),
        "NOT_VISIBLE"
    );
    let standard = named_query(
        &world,
        "mes.production.read_cycle_standard",
        json!({
            "equipment_class":"vertical_mill","operation":"machining","route_version":"A"
        }),
    )
    .await;
    assert_eq!(standard["data"]["standard_source_ref"], "STD-A");
    let no_standard = named_query(
        &world,
        "mes.production.read_cycle_standard",
        json!({
            "equipment_class":"vertical_mill","operation":"machining","route_version":"B"
        }),
    )
    .await;
    assert!(no_standard["data"]["standard_cycle_seconds"].is_null());
    let calendar = named_query(
        &world,
        "mes.equipment.read_calendar",
        json!({
            "equipment_id":"VMC-01","local_date":"2026-03-08"
        }),
    )
    .await;
    assert_eq!(calendar["data"]["timezone"], "America/Vancouver");
    // Spring-forward night: midnight to 06:00 local spans 300 elapsed minutes.
    assert_eq!(
        calendar["data"]["shift_windows"][0]["end_at"],
        "2026-03-08T06:00:00-07:00"
    );
    assert_eq!(
        calendar["data"]["planned_stop_windows"],
        json!([{"start_at":"2026-03-08T00:10:00-08:00","end_at":"2026-03-08T00:25:00-08:00"}])
    );
    let empty_stops = named_query(
        &world,
        "mes.equipment.read_calendar",
        json!({
            "equipment_id":"VMC-02","local_date":"2026-03-08"
        }),
    )
    .await;
    assert_eq!(empty_stops["data"]["planned_stop_windows"], json!([]));
    let unknown_stops = named_query(
        &world,
        "mes.equipment.read_calendar",
        json!({
            "equipment_id":"VMC-03","local_date":"2026-03-08"
        }),
    )
    .await;
    assert!(unknown_stops["data"]["planned_stop_windows"].is_null());
    assert_eq!(
        call(&operator, "get_run", json!({"run_id":run})).await,
        commit
    );
    let rejected = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
        .arg("mes-world")
        .args(
            enabled
                .iter()
                .map(|arg| if *arg == "SITE-A" { "SITE-B" } else { *arg }),
        )
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(!rejected.status.success());
}

#[tokio::test]
async fn world_equipment_list_is_independently_enabled_and_versioned() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("runs.sqlite");
    let settings = dir.path().join("settings.sqlite");
    let db = database.to_str().unwrap();
    let settings = settings.to_str().unwrap();
    wa_settings(settings).await;
    let scope = [
        "--production-site",
        "SITE-A",
        "--production-settings-db",
        settings,
    ];
    let (operator, _child) = spawn(&[&["--db", db, "--world-execute"][..], &scope].concat()).await;
    for version in [1, 2] {
        let opened = call(
            &operator,
            "open_scenario",
            json!({"scenario_id":"wa-cnc","version":version}),
        )
        .await;
        let run = opened["run_id"].as_str().unwrap();
        let before = call(&operator, "get_run", json!({"run_id":run})).await;
        let flags = [
            &[
                "--db",
                db,
                "--world-protocol",
                "--world-run",
                run,
                "--world-equipment-list",
            ][..],
            &scope,
        ]
        .concat();
        let (client, _child) = spawn(&flags).await;
        let described = call(&client, "world.describe", json!({})).await;
        let queries: Vec<&str> = described["capabilities"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|op| op["kind"] == "query" && op["status"] == "enabled")
            .map(|op| op["id"].as_str().unwrap())
            .collect();
        assert_eq!(queries, ["mes.equipment.list"]);
        assert_eq!(
            code(
                &named_query(
                    &client,
                    "mes.work_order.read_plan",
                    json!({"work_order":"WO-1"})
                )
                .await
            ),
            "INVALID_ARGUMENT"
        );
        for argument in [json!({"run_id":"other"}), json!({"site":"SITE-B"})] {
            assert_eq!(
                code(&named_query(&client, "mes.equipment.list", argument).await),
                "INVALID_ARGUMENT"
            );
        }
        let list = named_query(&client, "mes.equipment.list", json!({})).await;
        let data = list["data"].as_object().unwrap();
        assert_eq!(data.len(), 2);
        assert_eq!(data["run_id"], run);
        let equipment = data["equipment"].as_array().unwrap();
        assert_eq!(equipment.len(), 26);
        assert!(
            equipment
                .windows(2)
                .all(|p| p[0]["equipment_id"].as_str() < p[1]["equipment_id"].as_str())
        );
        assert!(
            equipment
                .iter()
                .all(|row| row.as_object().unwrap().len() == 3)
        );
        let vmc = equipment
            .iter()
            .find(|row| row["equipment_id"] == "VMC-01")
            .unwrap();
        assert_eq!(vmc["work_center_id"], "WA-VMC");
        if version == 1 {
            assert!(equipment.iter().all(|row| row["equipment_type"].is_null()));
        } else {
            for (kind, count) in [
                ("vertical_mill", 10),
                ("horizontal_mill", 6),
                ("lathe", 6),
                ("five_axis_mill", 2),
                ("assembly_fixture", 1),
                ("inspection_bench", 1),
            ] {
                assert_eq!(
                    equipment
                        .iter()
                        .filter(|row| row["equipment_type"] == kind)
                        .count(),
                    count,
                    "{kind}"
                );
            }
        }
        assert_eq!(
            call(&operator, "get_run", json!({"run_id":run})).await,
            before
        );
        let wrong_site = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
            .arg("stdio")
            .args(
                flags
                    .iter()
                    .map(|arg| if *arg == "SITE-A" { "SITE-B" } else { *arg }),
            )
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(!wrong_site.status.success());
        let args = [&["--db", db, "--world-run", run][..], &scope].concat();
        let (with_analysis, _child) = spawn_mode("mes-world", &args).await;
        let schema = call(&with_analysis, "world.describe", json!({})).await;
        assert_eq!(
            schema["capabilities"]["operations"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|op| op["kind"] == "query" && op["status"] == "enabled")
                .count(),
            6
        );
    }
}

#[tokio::test]
async fn odoo_world_discovery_and_bound_work_order_reads() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::post,
    };

    async fn orders(headers: HeaderMap, Json(query): Json<Value>) -> (StatusCode, Json<Value>) {
        assert_eq!(headers["x-odoo-database"], "isolated-test");
        assert_eq!(headers["authorization"], "Bearer fixture-read-token");
        assert_eq!(query["domain"][0], json!(["company_id", "=", 7]));
        assert_eq!(
            query["fields"],
            json!(["name", "state", "product_id", "company_id"])
        );
        assert_eq!(query["order"], "name asc, id asc");

        let order = |name: &str, company: u64| {
            json!({
                "id": 17, "name": name, "company_id": [company, "Internal company"],
                "product_id": [24, "Sample Bracket"], "state": "confirmed",
                "private_field": "never public"
            })
        };
        let rows = match query["domain"][1][2].as_str() {
            Some("WH/MO/00001") => vec![order("WH/MO/00001", 7)],
            Some("WRONG-COMPANY") => vec![order("WRONG-COMPANY", 9)],
            Some("AMBIGUOUS") => vec![order("AMBIGUOUS", 7), order("AMBIGUOUS", 7)],
            Some("MISMATCHED") => vec![order("WH/MO/00001", 7)],
            Some("DENIED") => return (StatusCode::FORBIDDEN, Json(json!({"message":"private"}))),
            Some("OFFLINE") => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"message":"private"})),
                );
            }
            Some(_) => Vec::new(),
            None => {
                assert_eq!(query["limit"], 1);
                vec![order("WH/MO/00001", 7)]
            }
        };
        (StatusCode::OK, Json(json!(rows)))
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/json/2/mrp.production/search_read", post(orders)),
        )
        .await
        .unwrap();
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
        .args([
            "odoo-world-stdio",
            "--url",
            &base_url,
            "--database",
            "isolated-test",
            "--company-id",
            "7",
        ])
        .env("MOM_ODOO_TOKEN", "fixture-read-token")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let transport = rmcp::transport::async_rw::AsyncRwTransport::new(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
    );
    let client = timeout(WAIT, ().serve(transport)).await.unwrap().unwrap();
    let tools = client.peer().list_all_tools().await.unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>(),
        ["world.describe", "world.observe"]
    );
    assert!(
        tools
            .iter()
            .all(|tool| tool.annotations.as_ref().unwrap().read_only_hint == Some(true))
    );

    let card = call(&client, "world.describe", json!({})).await;
    assert_eq!(card["capabilities"]["access_mode"], "read_only");
    assert_eq!(card["capabilities"]["object_types"], json!(["work_order"]));
    assert!(card["capabilities"].get("card_version").is_none());
    assert!(card["capabilities"].get("domain").is_none());
    assert!(card["capabilities"].get("operations").is_none());
    let list = call(
        &client,
        "world.observe",
        json!({"selection":{"type":"work_order"},"limit":1}),
    )
    .await;
    assert_eq!(list["ok"], true, "{list}");
    assert_eq!(list["protocol_version"], 1);
    assert!(list.get("cursor").unwrap().is_null());
    assert_eq!(list["consistency"], "per_source");
    assert_eq!(card["capabilities"]["time_context_version"], 1);
    assert_eq!(list["time_context"]["kind"], "live_source");
    assert_eq!(list["time_context"]["captured_at"], list["as_of"]);
    assert!(list["time_context"].get("committed_minute").is_none());
    assert!(list["time_context"].get("watermark").is_none());
    assert_eq!(list["objects"].as_array().unwrap().len(), 1);
    let order = &list["objects"][0];
    assert_eq!(
        order["ref"],
        json!({"type":"work_order","id":"WH/MO/00001"})
    );
    assert_eq!(
        order["state"],
        json!({"work_order":"WH/MO/00001","status":"confirmed","product_name":"Sample Bracket"})
    );
    for (id, code) in [
        ("WRONG-COMPANY", "INVALID_SOURCE_RESPONSE"),
        ("AMBIGUOUS", "INVALID_SOURCE_RESPONSE"),
        ("MISMATCHED", "INVALID_SOURCE_RESPONSE"),
        ("DENIED", "ACCESS_DENIED"),
        ("OFFLINE", "WORLD_UNAVAILABLE"),
    ] {
        let result = call(
            &client,
            "world.observe",
            json!({"selection":{"type":"work_order","id":id}}),
        )
        .await;
        assert_eq!(result["code"], code, "{result}");
        assert!(!result.to_string().contains("private"));
    }
    let detail = call(
        &client,
        "world.observe",
        json!({"selection":{"type":"work_order","id":"WH/MO/00001"}}),
    )
    .await;
    assert_eq!(detail["objects"][0]["state"], order["state"]);
    let missing = call(
        &client,
        "world.observe",
        json!({"selection":{"type":"work_order","id":"MISSING"}}),
    )
    .await;
    assert_eq!(missing["ok"], true);
    assert_eq!(missing["objects"], json!([]));

    for (selection, code) in [
        (
            json!({"type":"work_order","company_id":9}),
            "INVALID_ARGUMENT",
        ),
        (json!({"type":"equipment"}), "UNSUPPORTED_CAPABILITY"),
    ] {
        let result = call(&client, "world.observe", json!({"selection":selection})).await;
        assert_eq!(result["code"], code);
    }
    let subscribe = call(&client, "world.subscribe", json!({"cursor":"x"})).await;
    assert_eq!(subscribe["code"], "UNSUPPORTED_CAPABILITY");
    upstream.abort();
}

#[tokio::test]
async fn odoo_world_erp_domain_named_reads_and_visibility() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::post,
    };

    async fn production(headers: HeaderMap, Json(query): Json<Value>) -> (StatusCode, Json<Value>) {
        assert_eq!(headers["x-odoo-database"], "isolated-erp");
        assert_eq!(headers["authorization"], "Bearer erp-read-token");
        assert_eq!(query["domain"][1], json!(["company_id", "=", 7]));
        match query["domain"][0][2].as_str() {
            Some("WH/MO/00001") => (
                StatusCode::OK,
                Json(json!([{
                    "id": 41, "name": "WH/MO/00001",
                    "company_id": [7, "Internal company"]
                }])),
            ),
            Some("DENIED") => (StatusCode::FORBIDDEN, Json(json!({"message": "private"}))),
            Some(_) => (StatusCode::OK, Json(json!([]))),
            None => (StatusCode::OK, Json(json!([]))),
        }
    }

    async fn quant(headers: HeaderMap, Json(query): Json<Value>) -> (StatusCode, Json<Value>) {
        assert_eq!(headers["x-odoo-database"], "isolated-erp");
        assert_eq!(headers["authorization"], "Bearer erp-read-token");
        assert_eq!(query["context"]["allowed_company_ids"], json!([7]));
        assert_eq!(query["domain"][1], json!(["company_id", "=", 7]));
        match query["domain"][0][2].as_u64() {
            Some(18) => (
                StatusCode::OK,
                Json(json!([{
                    "id": 18,
                    "company_id": [7, "Internal company"],
                    "product_id": [24, "Bracket Blank"],
                    "location_id": [9, "WH/Stock"],
                    "product_uom_id": [1, "Units"],
                    "quantity": 20,
                    "reserved_quantity": 6,
                    "private_field": "never public"
                }])),
            ),
            Some(19) => (
                StatusCode::OK,
                Json(json!([{
                    "id": 19,
                    "company_id": [9, "Other company"],
                    "product_id": [24, "Bracket Blank"],
                    "location_id": [9, "WH/Stock"],
                    "product_uom_id": [1, "Units"],
                    "quantity": 4,
                    "reserved_quantity": 0
                }])),
            ),
            Some(20) => (StatusCode::FORBIDDEN, Json(json!({"message": "private"}))),
            Some(21) => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"message": "private"})),
            ),
            _ => (StatusCode::OK, Json(json!([]))),
        }
    }

    async fn moves(headers: HeaderMap, Json(query): Json<Value>) -> (StatusCode, Json<Value>) {
        assert_eq!(headers["x-odoo-database"], "isolated-erp");
        assert_eq!(headers["authorization"], "Bearer erp-read-token");
        assert_eq!(query["domain"][1], json!(["company_id", "=", 7]));
        assert_eq!(
            query["domain"][2],
            json!(["raw_material_production_id", "=", 41])
        );
        match query["domain"][0][2].as_u64() {
            Some(55) => (
                StatusCode::OK,
                Json(json!([{
                    "id": 55,
                    "company_id": [7, "Internal company"],
                    "raw_material_production_id": [41, "WH/MO/00001"],
                    "product_id": [30, "Steel Plate"],
                    "location_id": [9, "WH/Stock"],
                    "product_uom": [1, "Units"],
                    "product_uom_qty": 10,
                    "state": "confirmed",
                    "private_field": "never public"
                }])),
            ),
            Some(56) => (StatusCode::FORBIDDEN, Json(json!({"message": "private"}))),
            _ => (StatusCode::OK, Json(json!([]))),
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new()
                .route("/json/2/mrp.production/search_read", post(production))
                .route("/json/2/stock.quant/search_read", post(quant))
                .route("/json/2/stock.move/search_read", post(moves)),
        )
        .await
        .unwrap();
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
        .args([
            "odoo-world-stdio",
            "--url",
            &base_url,
            "--database",
            "isolated-erp",
            "--company-id",
            "7",
            "--world-domain",
            "erp",
            "--token-env",
            "MOM_ODOO_ERP_TOKEN",
        ])
        .env("MOM_ODOO_ERP_TOKEN", "erp-read-token")
        .env_remove("MOM_ODOO_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let transport = rmcp::transport::async_rw::AsyncRwTransport::new(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
    );
    let client = timeout(WAIT, ().serve(transport)).await.unwrap().unwrap();
    let tools = client.peer().list_all_tools().await.unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>(),
        ["world.describe", "world.observe", "world.query"]
    );

    let card = call(&client, "world.describe", json!({})).await;
    assert_eq!(card["ok"], true, "{card}");
    assert_eq!(card["capabilities"]["card_version"], "1.2");
    assert_eq!(card["capabilities"]["domain"]["id"], "erp");
    assert_eq!(card["capabilities"]["domain"]["label"], "企业资源");
    let operations = card["capabilities"]["operations"].as_array().unwrap();
    let ids: Vec<_> = operations
        .iter()
        .map(|operation| operation["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"read_stock_position"));
    assert!(ids.contains(&"material_requirements"));
    assert!(!ids.contains(&"fulfills_sales_order"));
    assert!(operations.iter().all(|operation| {
        operation["maturity"] == "prototype"
            && operation["scope"]["limits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|limit| limit["dimension"] == "company" && limit["value"] == "7")
    }));

    let stock = call(
        &client,
        "world.query",
        json!({"operation":"read_stock_position","arguments":{"quant_id":18}}),
    )
    .await;
    assert_eq!(stock["ok"], true, "{stock}");
    assert_eq!(stock["operation"], "read_stock_position");
    assert_eq!(
        stock["data"],
        json!({
            "quant_id": 18,
            "item": "Bracket Blank",
            "location": "WH/Stock",
            "unit": "Units",
            "on_hand": 20,
            "reserved": 6,
            "unreserved_on_hand": "14"
        })
    );
    assert!(!stock.to_string().contains("private"));

    let material = call(
        &client,
        "world.query",
        json!({
            "operation":"material_requirements",
            "arguments":{"work_order":"WH/MO/00001","move_id":55}
        }),
    )
    .await;
    assert_eq!(material["ok"], true, "{material}");
    assert_eq!(
        material["data"],
        json!({
            "work_order": "WH/MO/00001",
            "move_id": 55,
            "material": "Steel Plate",
            "location": "WH/Stock",
            "unit": "Units",
            "required": 10,
            "available": null
        })
    );
    assert!(!material.to_string().contains("private"));

    for (arguments, code) in [
        (
            json!({"operation":"read_stock_position","arguments":{"quant_id":19}}),
            "INVALID_SOURCE_RESPONSE",
        ),
        (
            json!({"operation":"read_stock_position","arguments":{"quant_id":20}}),
            "NOT_VISIBLE",
        ),
        (
            json!({"operation":"read_stock_position","arguments":{"quant_id":99}}),
            "NOT_VISIBLE",
        ),
        (
            json!({"operation":"read_stock_position","arguments":{"quant_id":21}}),
            "WORLD_UNAVAILABLE",
        ),
        (
            json!({
                "operation":"material_requirements",
                "arguments":{"work_order":"MISSING","move_id":55}
            }),
            "NOT_VISIBLE",
        ),
        (
            json!({
                "operation":"material_requirements",
                "arguments":{"work_order":"DENIED","move_id":55}
            }),
            "NOT_VISIBLE",
        ),
        (
            json!({
                "operation":"material_requirements",
                "arguments":{"work_order":"WH/MO/00001","move_id":56}
            }),
            "NOT_VISIBLE",
        ),
        (
            json!({
                "operation":"material_requirements",
                "arguments":{"work_order":"WH/MO/00001","move_id":99}
            }),
            "NOT_VISIBLE",
        ),
        (
            json!({"operation":"fulfills_sales_order","arguments":{"work_order":"WH/MO/00001"}}),
            "INVALID_ARGUMENT",
        ),
    ] {
        let result = call(&client, "world.query", arguments).await;
        assert_eq!(result["code"], code, "{result}");
        assert!(!result.to_string().contains("private"));
    }

    let mut mes = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
        .args([
            "odoo-world-stdio",
            "--url",
            &base_url,
            "--database",
            "isolated-erp",
            "--company-id",
            "7",
            "--world-domain",
            "mes",
        ])
        .env("MOM_ODOO_TOKEN", "erp-read-token")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mes_transport = rmcp::transport::async_rw::AsyncRwTransport::new(
        mes.stdout.take().unwrap(),
        mes.stdin.take().unwrap(),
    );
    let mes_client = timeout(WAIT, ().serve(mes_transport))
        .await
        .unwrap()
        .unwrap();
    let mes_tools = mes_client.peer().list_all_tools().await.unwrap();
    assert_eq!(
        mes_tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>(),
        ["world.describe", "world.observe"]
    );
    let mes_card = call(&mes_client, "world.describe", json!({})).await;
    assert_eq!(mes_card["capabilities"]["domain"]["id"], "mes");
    assert!(
        mes_card["capabilities"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|operation| operation["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("mes.work_order.")))
    );
    upstream.abort();
}
