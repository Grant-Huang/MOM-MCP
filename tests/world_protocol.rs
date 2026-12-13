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
    let mut child = Command::new(env!("CARGO_BIN_EXE_mom-mcp"))
        .arg("stdio")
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
    assert_eq!(all["cursor"], event_cursor(&ctl, &run).await.to_string());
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
    let mut cursor = "0".to_owned();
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
    let again = call(&w, "world.subscribe", json!({"cursor":"0","limit":2})).await;
    let first: Vec<_> = again["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(first, ids[..first.len()]);

    // 无效游标：超过总数、非数字、空串内容，都不得当作成功
    for bad in [
        (total + 1).to_string(),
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
        code(&call(&w, "world.subscribe", json!({"cursor":"99999"})).await),
        "CURSOR_EXPIRED"
    );
    assert_eq!(
        code(&call(&w, "world.subscribe", json!({"cursor":"0","limit":0})).await),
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
    let page = call(&wa, "world.subscribe", json!({"cursor":"0","limit":1000})).await;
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
