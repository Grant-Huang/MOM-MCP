// One real browser and local worker, with a temporary site settings database.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { chromium } from "playwright";

const root = await mkdtemp(join(tmpdir(), "mom-lab-"));
const binary = resolve("target/debug/mom-mcp");
const scenario = JSON.parse(await readFile("fixtures/wa-weekly-analysis.json", "utf8"));
const centers = scenario.production_flow.work_centers.map(({id}) => ({work_center:id, active:true}));
let server;
let browser;
let base;

async function start() {
  const child = spawn(binary, ["web", "--db", join(root, "acceptance.sqlite"), "--port", "0",
    "--settings-site", "SITE-A", "--settings-drafts", "--settings-db", join(root, "settings.sqlite"),
    "--settings-activation-actor", "acceptance", "--preheat-dir", join(root, "jobs")],
  {stdio:["ignore", "pipe", "inherit"]});
  const exit = once(child, "exit");
  server = {child, exit};
  const lines = createInterface({input:child.stdout});
  const [line] = await Promise.race([
    once(lines, "line", {signal:AbortSignal.timeout(10_000)}),
    exit.then(() => assert.fail("Laboratory server exited at startup")),
  ]);
  base = line.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
  assert.ok(base, line);
  lines.close();
}

async function stop() {
  server.child.kill();
  await server.exit;
  server = undefined;
}

function api(path, body, headers = {}) {
  return fetch(base + path, body === undefined ? {} : {
    method:"POST", headers:{"content-type":"application/json", "x-mom-workbench":"1", ...headers},
    body:JSON.stringify(body),
  });
}

async function result(path, body) {
  const response = await api(path, body);
  const data = await response.json();
  assert.ok(response.ok, JSON.stringify(data));
  return data;
}

async function siteTool(name, args) {
  const response = await result("/api/settings", {name, arguments:args});
  assert.equal(response.ok, true, JSON.stringify(response));
  return response;
}

async function publishVersion(baseVersion, shiftStart) {
  const draft = "LAB-" + baseVersion;
  await siteTool("create_mes_settings_draft", {
    draft_id:draft, base_version:baseVersion, idempotency_key:draft,
    work_centers:centers,
    shifts:centers.map(({work_center}) => ({shift_id:work_center + "-A", work_center,
      start_local:shiftStart, end_local:"22:00"})),
  });
  const preview = await siteTool("preview_mes_settings_draft", {draft_id:draft});
  return siteTool("activate_mes_settings_draft", {draft_id:draft, candidate_fingerprint:preview.candidate_fingerprint,
    idempotency_key:"ACTIVATE-" + draft, reason:"Laboratory acceptance"});
}

async function waitRun(path, jobId, predicate) {
  for (let remaining = 450; remaining > 0; remaining--) {
    const state = await result(path);
    const row = state.jobs.find(({job}) => jobId ? job.plan.id === jobId : predicate(job));
    if (row && predicate(row.job)) return row;
    if (row?.job.phase === "failed") {
      throw new Error(await readFile(join(root, "jobs", row.job.plan.id, "error.log"), "utf8"));
    }
    await delay(100);
  }
  assert.fail("Timed out waiting for laboratory job " + (jobId ?? ""));
}

const experiments = "/api/experiments";
const key = char => char.repeat(32);
const definition = {id:key("a"), name:"恢复校验", scenario:"wa-weekly-analysis", minutes:650, seed:43, initial_stock:0,
  factory:{kind:"site", site:"SITE-A", version:2}};

try {
  await start();
  assert.equal((await publishVersion(1, "06:00")).active_version, 2);
  async function rejected(payload, code) {
    const response = await api(experiments + "/preview", payload);
    assert.equal(response.status, 422);
    assert.deepEqual(await response.json(), {error:code});
  }
  await rejected({...definition, scenario:"unknown"}, "SCENARIO_NOT_AVAILABLE");
  await rejected({...definition, factory:{kind:"site", site:"SITE-B", version:2}}, "SITE_NOT_AUTHORIZED");
  await rejected({...definition, factory:{kind:"site", site:"SITE-A", version:8}}, "SETTINGS_VERSION_NOT_FOUND");
  await rejected({...definition, factory:{kind:"site", site:"SITE-A", version:1}}, "SCENARIO_SETTINGS_INCOMPATIBLE");
  assert.equal((await api(experiments, definition, {origin:"https://invalid.example"})).status, 403);
  const sample = await result(experiments + "/preview", {...definition, factory:{kind:"sample"}});
  const versionA = await result(experiments + "/preview", definition);
  assert.equal(sample.baseline.factory.kind, "sample");
  assert.notEqual(sample.baseline.fingerprint, versionA.baseline.fingerprint);
  assert.equal(versionA.baseline.settings.shifts[0].start_local, "06:00");
  assert.deepEqual(await result(experiments, definition), {id:definition.id});
  assert.deepEqual(await result(experiments, definition), {id:definition.id});
  assert.equal((await publishVersion(2, "08:00")).active_version, 3);
  const versionB = await result(experiments + "/preview", {...definition, factory:{...definition.factory, version:3}});
  assert.notEqual(versionA.baseline.fingerprint, versionB.baseline.fingerprint);
  assert.equal(versionB.baseline.settings.shifts[0].start_local, "08:00");
  assert.deepEqual(await result(experiments + "/versions"), {site:"SITE-A", versions:[3,2,1]});

  const recovery = experiments + "/" + definition.id;
  const replayPath = recovery + "/runs";
  const runId = key("b");
  await result(replayPath, {id:runId, group:"baseline"});
  await waitRun(recovery, runId, job => job.phase === "advancing" && job.minute >= 300);
  const baseIdFile = join(root, "jobs", runId, "run", "base.json");
  const baseId = await readFile(baseIdFile, "utf8");
  const committedRun = execFileSync("python3", ["-B", "-c", [
    "from pathlib import Path",
    "import json, sqlite3, sys",
    "with sqlite3.connect(Path(sys.argv[1]).as_uri() + '?mode=ro', uri=True) as connection:",
    "    receipt, = connection.execute('SELECT receipt FROM scenario_base_restores').fetchone()",
    "    print(json.loads(receipt)['run_id'])",
  ].join("\n"), join(root, "jobs", runId, "run", "runs.sqlite")], {encoding:"utf8"}).trim();
  await stop();
  await start();
  assert.equal((await result(recovery)).jobs[0].job.phase, "interrupted");
  assert.equal((await result(recovery)).jobs[0].evidence, null);
  await result(replayPath + "/" + runId + "/resume", {});
  const recovered = await waitRun(recovery, runId, job => job.phase === "accepted");
  assert.equal(await readFile(baseIdFile, "utf8"), baseId);
  assert.equal(recovered.evidence.input_fingerprint, versionA.baseline.fingerprint);
  assert.equal(recovered.evidence.run_id, committedRun);
  const replayId = key("c");
  await result(replayPath, {id:replayId, group:"baseline", reproduced_from:runId});
  const replay = await waitRun(recovery, replayId, job => job.phase === "accepted");
  assert.notEqual(recovered.evidence.run_id, replay.evidence.run_id);
  assert.notEqual(recovered.evidence.snapshot, replay.evidence.snapshot);
  assert.deepEqual(recovered.evidence.totals, replay.evidence.totals);
  assert.equal(recovered.evidence.input_fingerprint, replay.evidence.input_fingerprint);

  browser = await chromium.launch({executablePath:process.env.MOM_CHROMIUM || undefined});
  const page = await browser.newPage({viewport:{width:1200,height:900}});
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(base);
  const publication = await result("/api/preheat/publication");
  await page.getByRole("link", {name:"模拟实验室"}).click();
  await page.getByRole("heading", {name:"模拟实验室"}).waitFor();
  await page.getByLabel("实验名称").fill("库存对照验收");
  await page.getByLabel("工厂与设置版本").selectOption("sample");
  await page.getByLabel("场景", {exact:true}).selectOption("wa-weekly-analysis");
  await page.getByLabel("仿真分钟").fill("650");
  await page.getByLabel("干预组期初库存").fill("0");
  await page.getByRole("button", {name:"预览生效配置"}).click();
  await page.getByText("默认 2550，干预覆盖为 0").waitFor();
  await page.getByRole("button", {name:"冻结输入并创建"}).click();
  await page.getByRole("heading", {name:"库存对照验收"}).waitFor();
  const selected = await page.locator("#lab-selection").inputValue();
  const lab = experiments + "/" + selected;
  await page.getByRole("button", {name:"运行基准组"}).click();
  await page.getByRole("button", {name:"按冻结输入复现基准组"}).waitFor({timeout:45_000});
  await page.getByRole("button", {name:"运行干预组"}).click();
  await page.getByRole("table", {name:"基准组和干预组对照"}).waitFor({timeout:45_000});
  const [baseline, intervention] = (await result(lab)).jobs;
  assert.equal(baseline.evidence.totals.stockOpening, 2550);
  assert.equal(intervention.evidence.totals.stockOpening, 0);
  assert.notEqual(baseline.evidence.run_id, intervention.evidence.run_id);
  assert.notEqual(baseline.evidence.input_fingerprint, intervention.evidence.input_fingerprint);
  await page.getByRole("button", {name:"按冻结输入复现基准组"}).click();
  await page.getByText("复现的业务摘要一致").waitFor({timeout:45_000});
  await page.getByRole("button", {name:"归档实验"}).click();
  await page.getByText("已归档", {exact:true}).waitFor();
  await page.goto(base + "/lab?id=" + selected);
  await page.getByRole("table", {name:"基准组和干预组对照"}).waitFor();
  await page.getByText("已归档", {exact:true}).waitFor();
  await page.setViewportSize({width:390,height:850});
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 390);
  assert.equal((await api(lab + "/runs", {id:key("d"),group:"baseline",reproduced_from:baseline.job.plan.id})).status, 422);
  assert.deepEqual(await result("/api/preheat/publication"), publication);
  assert.deepEqual(await result("/api/preheat/jobs"), []);
  assert.equal((await api("/api/preheat/snapshots/" + baseline.job.plan.id)).status, 404);
  assert.deepEqual(errors, []);
  console.log("PASS: laboratory browser flow, frozen site versions, interrupted run recovery, deterministic replay and publication isolation");
} finally {
  if (browser) await browser.close();
  if (server) await stop();
  await rm(root, {recursive:true, force:true});
}
