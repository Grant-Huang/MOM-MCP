// Preview five-domain readiness before freezing a laboratory experiment.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { chromium } from "playwright";

const scratch = await mkdtemp(join(tmpdir(), "mom-preflight-"));
const binary = resolve(process.argv[2] ?? "target/debug/mom-mcp");
const db = join(scratch, "lab.sqlite");
const five = JSON.parse(await readFile("fixtures/wa-five-domain.json", "utf8"));

async function register(definition) {
  const file = join(scratch, `${definition.scenario_id}.json`);
  await writeFile(file, JSON.stringify(definition));
  execFileSync(binary, ["register-scenario", "--db", db, "--file", file]);
}

const noStages = structuredClone(five);
noStages.scenario_id = "wa-no-stages";
noStages.work_order_stages = false;
const noWarehouse = structuredClone(five);
noWarehouse.scenario_id = "wa-no-warehouse";
delete noWarehouse.warehouse_plan;
const balanceOnly = structuredClone(five);
balanceOnly.scenario_id = "wa-balance-only";
balanceOnly.warehouse_plan.cycle_counts = [];
const noRework = structuredClone(five);
noRework.scenario_id = "wa-no-rework";
delete noRework.manufacturing.automatic_inspection.quality_facts;
for (const definition of [noStages, noWarehouse, balanceOnly, noRework]) await register(definition);

const child = spawn(binary, ["web", "--db", db, "--port", "0", "--preheat-dir", join(scratch, "jobs")],
  {stdio: ["ignore", "pipe", "inherit"]});
const exit = once(child, "exit");
const lines = createInterface({input: child.stdout});
let browser;

function api(origin, path, body) {
  return fetch(origin + path, body === undefined ? {} : {
    method: "POST",
    headers: {"content-type": "application/json", "x-mom-workbench": "1"},
    body: JSON.stringify(body),
  });
}

const targets = [
  "mes.equipment.read_overview", "mes.equipment.read_state_intervals",
  "mes.quality.read_overview", "mes.quality.read_cohort", "mes.quality.read_disposition_queue",
  "mes.quality.read_observation", "mes.quality.read_batch_impact",
  "mes.warehouse.read_overview", "mes.warehouse.read_stock_position", "mes.warehouse.read_inventory_window",
  "mes.warehouse.read_material_readiness", "mes.warehouse.read_inventory_cycle_count",
  "mes.planning.read_overview", "mes.planning.read_orders", "mes.planning.read_changes",
  "mes.production.read_trend", "mes.lean.read_overview", "mes.lean.read_work_order_flow",
];

function definition(scenario, minutes = 36) {
  return {
    id: "a".repeat(32),
    name: "五域预检",
    factory: {kind: "sample"},
    scenario,
    minutes,
    seed: 7,
    initial_stock: 100,
    targets,
    coverage: "complete",
  };
}

function statusOf(preflight, id) {
  return preflight.items.find(item => item.id === id);
}

function outcomeOf(reconciliation, id) {
  return reconciliation.items.find(item => item.id === id);
}

async function waitAccepted(origin, experimentId, jobId) {
  for (let remaining = 600; remaining > 0; remaining--) {
    const state = await (await fetch(origin + "/api/experiments/" + experimentId)).json();
    const row = state.jobs.find(({job}) => job.plan.id === jobId);
    if (row?.job.phase === "accepted") return row;
    if (row?.job.phase === "failed") {
      throw new Error(await readFile(join(scratch, "jobs", jobId, "error.log"), "utf8"));
    }
    await delay(200);
  }
  assert.fail("Timed out waiting for laboratory job " + jobId);
}

async function freezeAndRun(origin, payload, jobId) {
  const preview = await (await api(origin, "/api/experiments/preview", payload)).json();
  const created = await api(origin, "/api/experiments", {...payload, preview_fingerprint: preview.preview_fingerprint});
  assert.equal(created.status, 200);
  const started = await api(origin, "/api/experiments/" + payload.id + "/runs", {id: jobId, group: "baseline"});
  assert.equal(started.status, 200);
  return waitAccepted(origin, payload.id, jobId);
}

try {
  const [line] = await Promise.race([
    once(lines, "line", {signal: AbortSignal.timeout(10_000)}),
    exit.then(() => assert.fail("Workbench failed to start")),
  ]);
  const origin = line.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
  assert.ok(origin, line);

  const positive = await (await api(origin, "/api/experiments/preview", definition("wa-five-domain"))).json();
  assert.equal(positive.preflight.items.filter(item => targets.includes(item.id)).length, 18);
  assert.equal(statusOf(positive.preflight, "quality.rework.attempts").status, "after_run");
  assert.equal(statusOf(positive.preflight, "mes.warehouse.read_inventory_cycle_count").status, "after_run");
  assert.match(positive.preflight.note, /不代表已经授权/);

  const stages = await (await api(origin, "/api/experiments/preview", definition("wa-no-stages@1"))).json();
  assert.equal(statusOf(stages.preflight, "mes.lean.read_overview").status, "missing_config");
  const blocked = await api(origin, "/api/experiments", definition("wa-no-stages@1"));
  assert.equal(blocked.status, 422);
  assert.equal((await blocked.json()).error, "PREFLIGHT_BLOCKED");

  const warehouse = await (await api(origin, "/api/experiments/preview", definition("wa-no-warehouse@1"))).json();
  assert.equal(statusOf(warehouse.preflight, "mes.warehouse.read_overview").status, "missing_config");

  const balance = await (await api(origin, "/api/experiments/preview", definition("wa-balance-only@1"))).json();
  assert.equal(statusOf(balance.preflight, "mes.warehouse.read_stock_position").status, "ready");
  assert.equal(statusOf(balance.preflight, "mes.warehouse.read_inventory_cycle_count").status, "partial");

  const outside = await (await api(origin, "/api/experiments/preview", definition("wa-five-domain", 5))).json();
  assert.equal(statusOf(outside.preflight, "mes.warehouse.read_inventory_cycle_count").status, "partial");
  assert.match(statusOf(outside.preflight, "mes.warehouse.read_inventory_cycle_count").reason, /超出模拟周期/);

  const rework = await (await api(origin, "/api/experiments/preview", definition("wa-no-rework@1"))).json();
  assert.equal(statusOf(rework.preflight, "mes.quality.read_overview").status, "after_run");
  assert.equal(statusOf(rework.preflight, "quality.rework.quantity").status, "partial");

  const zero = await (await api(origin, "/api/experiments/preview", definition("wa-five-domain", 2))).json();
  assert.equal(statusOf(zero.preflight, "quality.first_pass_yield").status, "partial");
  assert.match(statusOf(zero.preflight, "quality.first_pass_yield").reason, /分母将为 0/);

  const partial = {...definition("wa-no-stages@1"), coverage: "partial", id: "b".repeat(32)};
  const partialPreview = await (await api(origin, "/api/experiments/preview", partial)).json();
  const created = await api(origin, "/api/experiments", {...partial, preview_fingerprint: partialPreview.preview_fingerprint});
  assert.equal(created.status, 200);
  const stale = await api(origin, "/api/experiments", {
    ...definition("wa-five-domain"),
    id: "c".repeat(32),
    preview_fingerprint: partialPreview.preview_fingerprint,
  });
  assert.equal(stale.status, 422);
  assert.equal((await stale.json()).error, "STALE_PREVIEW");

  const frozen = await (await fetch(origin + "/api/experiments/" + "b".repeat(32))).json();
  assert.equal(frozen.experiment.input.preflight.items.length > 0, true);
  assert.equal(frozen.experiment.input.preview_fingerprint, partialPreview.preview_fingerprint);
  assert.equal(frozen.jobs.length, 0);

  const positiveRun = await freezeAndRun(origin, {
    ...definition("wa-five-domain", 500),
    id: "d".repeat(32),
    name: "五域正例对账",
  }, "e".repeat(32));
  assert.equal(outcomeOf(positiveRun.reconciliation, "mes.quality.read_overview").outcome, "matched");
  assert.equal(outcomeOf(positiveRun.reconciliation, "quality.rework.attempts").outcome, "matched");
  assert.equal(outcomeOf(positiveRun.reconciliation, "mes.lean.read_overview").outcome, "matched");
  assert.equal(outcomeOf(positiveRun.reconciliation, "mes.warehouse.read_inventory_cycle_count").outcome, "matched");
  const publication = await (await fetch(origin + "/api/preheat/publication")).json();
  const again = await (await fetch(origin + "/api/experiments/" + "d".repeat(32))).json();
  assert.equal(again.jobs[0].job.minute, 500);
  assert.deepEqual(again.jobs[0].reconciliation, positiveRun.reconciliation);
  assert.deepEqual(await (await fetch(origin + "/api/preheat/publication")).json(), publication);

  const empty = await freezeAndRun(origin, {
    ...definition("wa-five-domain", 2),
    id: "f".repeat(32),
    name: "短窗无事件",
  }, "1".repeat(32));
  assert.equal(outcomeOf(empty.reconciliation, "mes.quality.read_overview").outcome, "no_events");
  assert.equal(outcomeOf(empty.reconciliation, "quality.first_pass_yield").outcome, "no_events");
  assert.equal(outcomeOf(empty.reconciliation, "mes.warehouse.read_inventory_cycle_count").outcome, "no_events");
  assert.match(outcomeOf(empty.reconciliation, "quality.first_pass_yield").reason, /未知/);

  const missingRun = await freezeAndRun(origin, {
    ...definition("wa-no-stages@1", 36),
    coverage: "partial",
    id: "2".repeat(32),
    name: "缺阶段对账",
  }, "3".repeat(32));
  assert.equal(outcomeOf(missingRun.reconciliation, "mes.lean.read_overview").outcome, "missing_facts");
  assert.equal(outcomeOf(missingRun.reconciliation, "mes.quality.read_overview").outcome, "no_events");

  browser = await chromium.launch({executablePath: process.env.MOM_CHROMIUM || undefined});
  const page = await browser.newPage({viewport: {width: 1280, height: 900}});
  await page.goto(origin + "/lab");
  await page.getByLabel("实验名称").fill("五域预检界面");
  await page.getByLabel("工厂与设置版本").selectOption("sample");
  await page.getByLabel("场景", {exact: true}).selectOption("wa-five-domain");
  await page.getByLabel("干预组期初库存").fill("100");
  await page.getByRole("button", {name: "预览生效配置"}).click();
  await page.locator("#lab-preflight").getByText(/mes.lean.read_work_order_flow/).waitFor();
  await page.getByRole("button", {name: "冻结输入并创建"}).click();
  await page.getByRole("heading", {name: "五域预检界面", exact: true}).waitFor();
  await page.locator("#lab-frozen-preflight").getByText(/冻结预检版本/).waitFor();
  await page.locator("#lab-selection").selectOption("d".repeat(32));
  await page.locator("#lab-frozen-preflight").getByText(/mes.quality.read_overview · 匹配/).waitFor();
  await page.locator("#lab-frozen-preflight").getByText(/quality.rework.attempts · 匹配/).waitFor();
  assert.equal(await (await fetch(origin + "/api/preheat/publication")).json(), null);
  console.log("PASS: laboratory preflight covers readiness, post-run reconciliation, partial coverage and stale preview rejection");
} finally {
  await browser?.close();
  lines.close();
  child.kill();
  await exit;
  await rm(scratch, {recursive: true, force: true});
}
