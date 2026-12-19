// Diagnose disconnected desktop reads and missing rework evidence on the trusted page.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { chromium } from "playwright";

const scratch = await mkdtemp(join(tmpdir(), "mom-diagnosis-"));
const binary = resolve(process.argv[2] ?? "target/debug/mom-mcp");
const five = JSON.parse(await readFile("fixtures/wa-five-domain.json", "utf8"));
const children = [];
let browser;

function prepare(name, definition, minutes) {
  const output = join(scratch, name);
  const script = `
import json, sys
from pathlib import Path
sys.path.insert(0, "scripts")
import run_five_domain_template as template
binary = Path(${JSON.stringify(binary)})
output = Path(${JSON.stringify(output)})
definition = json.loads(${JSON.stringify(JSON.stringify(definition))})
database, settings = template.prepare(binary, output, definition)
run, _ = template.advance(binary, database, settings, definition["scenario_id"], ${minutes})
binding = output / "binding.json"
template.write_binding(binding, database, settings, run, template.ALL_DESKTOPS)
print(json.dumps({"database": str(database), "settings": str(settings), "run": run, "binding": str(binding)}))
`;
  return JSON.parse(execFileSync("python3", ["-B", "-c", script], {encoding: "utf8"}));
}

function cursor(database, run) {
  const db = new DatabaseSync(database, {readOnly: true});
  const row = db.prepare("SELECT cursor FROM scenario_runs WHERE id=?").get(run);
  db.close();
  return row.cursor;
}

async function startWeb(binding, report, policy) {
  const env = {...process.env, MOM_WORLD_BINDING: binding, MOM_WORLD_REPORT: report};
  if (policy) env.MOM_AGENTPOD_POLICY = policy;
  else delete env.MOM_AGENTPOD_POLICY;
  const child = spawn(binary, ["web", "--db", join(scratch, `web-${children.length}.sqlite`), "--port", "0"], {
    stdio: ["ignore", "pipe", "inherit"],
    env,
  });
  const exit = once(child, "exit");
  children.push({child, exit});
  const lines = createInterface({input: child.stdout});
  const [line] = await Promise.race([
    once(lines, "line", {signal: AbortSignal.timeout(10_000)}),
    exit.then(() => assert.fail("Workbench failed to start")),
  ]);
  lines.close();
  const origin = line.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
  assert.ok(origin, line);
  return origin;
}

async function diagnosis(origin, query = "") {
  const response = await fetch(origin + "/api/worlds/diagnosis" + query);
  assert.equal(response.status, 200);
  return response.json();
}

function item(report, id, field = null) {
  const found = report.items.find(entry => entry.id === id && (entry.field ?? null) === field);
  assert.ok(found, `${id} ${field}`);
  return found;
}

function assertPrivate(payload, secrets) {
  const text = JSON.stringify(payload);
  for (const secret of secrets) assert.ok(!text.includes(secret), secret);
}

try {
  const positive = prepare("positive", five, 36);
  const fresh = prepare("fresh", {...five, scenario_id: "wa-five-domain-fresh"}, 0);
  const noStagesDef = structuredClone(five);
  noStagesDef.scenario_id = "wa-five-domain-no-stages";
  noStagesDef.work_order_stages = false;
  const noStages = prepare("no-stages", noStagesDef, 36);
  const noWarehouseDef = structuredClone(five);
  noWarehouseDef.scenario_id = "wa-five-domain-no-warehouse";
  delete noWarehouseDef.warehouse_plan;
  const noWarehouse = prepare("no-warehouse", noWarehouseDef, 36);
  const noReworkDef = structuredClone(five);
  noReworkDef.scenario_id = "wa-five-domain-no-rework";
  delete noReworkDef.manufacturing.automatic_inspection.quality_facts;
  const noRework = prepare("no-rework", noReworkDef, 36);
  const zeroDef = structuredClone(five);
  zeroDef.scenario_id = "wa-five-domain-zero-rework";
  delete zeroDef.manufacturing.automatic_inspection.reject_every;
  const zero = prepare("zero-rework", zeroDef, 36);

  const readyReport = join(scratch, "ready.json");
  await writeFile(readyReport, JSON.stringify({mes: {status: "ready", operations: [], audit: []}}));
  const offlineReport = join(scratch, "offline.json");
  await writeFile(offlineReport, JSON.stringify({mes: {status: "offline"}}));
  const policy = join(scratch, "agentpod-policy.json");
  await writeFile(policy, JSON.stringify({operations: ["mes.quality.read_overview"]}));

  const secrets = [scratch, positive.run, positive.database, positive.settings, "seed"];
  const before = cursor(positive.database, positive.run);
  const origin = await startWeb(positive.binding, readyReport);
  const publication = await (await fetch(origin + "/api/preheat/publication")).json();
  const positiveReport = await diagnosis(origin, "?from_minute=0");
  assert.equal(item(positiveReport, "mes.lean.read_overview").cause, "available");
  assert.equal(item(positiveReport, "mes.quality.read_overview").public_status, "enabled");
  assert.equal(item(positiveReport, "mes.quality.read_overview", "rework.attempts").cause, "available");
  assert.equal(positiveReport.client_policy, "unverified");
  assert.match(positiveReport.client_note, /AgentPod/);
  assert.equal(positiveReport.deployment_verified, false);
  assertPrivate(positiveReport, secrets);
  assert.equal(cursor(positive.database, positive.run), before);
  assert.deepEqual(await (await fetch(origin + "/api/preheat/publication")).json(), publication);

  const filtered = await diagnosis(origin, "?operation=mes.quality.read_overview&from_minute=0&quality_operation=machining");
  assert.equal(item(filtered, "mes.quality.read_overview", "rework.quantity").cause, "scope_filter");
  const empty = await diagnosis(origin, "?operation=mes.quality.read_overview&from_minute=36&to_minute=37");
  assert.equal(item(empty, "mes.quality.read_overview", "rework.attempts").cause, "window_empty");

  const freshOrigin = await startWeb(fresh.binding, readyReport);
  const freshReport = await diagnosis(freshOrigin, "?from_minute=0");
  assert.equal(item(freshReport, "mes.lean.read_overview").cause, "facts_not_generated");
  assert.equal(item(freshReport, "mes.quality.read_overview", "rework.attempts").cause, "facts_not_generated");

  const stageOrigin = await startWeb(noStages.binding, readyReport);
  const stageReport = await diagnosis(stageOrigin);
  assert.equal(item(stageReport, "mes.lean.read_overview").cause, "missing_config");
  assert.equal(item(stageReport, "mes.lean.read_overview").public_status, "not_connected");
  assert.equal(item(stageReport, "mes.warehouse.read_overview").cause, "available");

  const warehouseOrigin = await startWeb(noWarehouse.binding, readyReport);
  assert.equal(item(await diagnosis(warehouseOrigin), "mes.warehouse.read_overview").cause, "missing_config");

  const reworkOrigin = await startWeb(noRework.binding, readyReport);
  const reworkReport = await diagnosis(reworkOrigin, "?from_minute=0");
  assert.equal(item(reworkReport, "mes.quality.read_overview").cause, "available");
  assert.equal(item(reworkReport, "mes.quality.read_overview", "rework.attempts").cause, "missing_config");
  assert.match(item(reworkReport, "mes.quality.read_overview", "rework.attempts").evidence, /不能填零/);

  const zeroOrigin = await startWeb(zero.binding, readyReport);
  const zeroReport = await diagnosis(zeroOrigin, "?from_minute=0");
  assert.equal(item(zeroReport, "mes.quality.read_overview", "rework.attempts").cause, "measured_zero");

  const authBinding = join(scratch, "no-lean.json");
  const auth = JSON.parse(await readFile(positive.binding, "utf8"));
  auth.mes.desktops.lean = false;
  await writeFile(authBinding, JSON.stringify(auth));
  const authOrigin = await startWeb(authBinding, readyReport);
  const authReport = await diagnosis(authOrigin);
  assert.equal(item(authReport, "mes.lean.read_overview").cause, "deployment_unauthorized");
  assert.equal(item(authReport, "mes.quality.read_overview").cause, "available");

  const offlineOrigin = await startWeb(positive.binding, offlineReport);
  assert.equal(item(await diagnosis(offlineOrigin), "mes.lean.read_overview").cause, "source_offline");

  const policyOrigin = await startWeb(positive.binding, readyReport, policy);
  const policyReport = await diagnosis(policyOrigin);
  assert.equal(policyReport.client_policy, "recorded");
  assert.equal(item(policyReport, "mes.lean.read_overview").cause, "client_disabled");
  assert.equal(item(policyReport, "mes.quality.read_overview").cause, "available");

  const adapter = spawn(binary, ["world-adapter", "--binding", authBinding], {stdio: ["pipe", "pipe", "inherit"]});
  const adapterExit = once(adapter, "exit");
  children.push({child: adapter, exit: adapterExit});
  const call = async (method, params) => {
    adapter.stdin.write(JSON.stringify({jsonrpc: "2.0", id: 1, method, params}) + "\n");
    const lines = createInterface({input: adapter.stdout});
    const [line] = await once(lines, "line", {signal: AbortSignal.timeout(10_000)});
    lines.close();
    return JSON.parse(line);
  };
  await call("initialize", {protocolVersion: "2025-11-25", capabilities: {}, clientInfo: {name: "diagnosis", version: "1"}});
  adapter.stdin.write(JSON.stringify({jsonrpc: "2.0", method: "notifications/initialized"}) + "\n");
  const described = await call("tools/call", {name: "world.describe", arguments: {}});
  const card = described.result.structuredContent.capabilities;
  const lean = card.operations.find(operation => operation.id === "mes.lean.read_overview");
  assert.equal(lean.status, "not_connected");
  assert.equal(lean.reason, "source_lacks_capability");
  assertPrivate(card, [...secrets, "deployment_unauthorized", "missing_config", "facts_not_generated"]);
  const denied = await call("tools/call", {name: "world.query", arguments: {operation: "mes.lean.read_overview", arguments: {}}});
  assert.equal(denied.result.structuredContent.code, "UNSUPPORTED_CAPABILITY");
  assertPrivate(denied, secrets);

  browser = await chromium.launch({executablePath: process.env.MOM_CHROMIUM || undefined});
  const page = await browser.newPage({viewport: {width: 1280, height: 900}});
  await page.goto(origin + "/world?domain=mes&view=diagnostics&operation=mes.quality.read_overview");
  await page.getByRole("heading", {name: "操作诊断"}).waitFor();
  await page.getByText("返工次数").waitFor();
  await page.getByText("可读取").first().waitFor();
  const body = await page.locator("#main").innerText();
  for (const secret of secrets) assert.ok(!body.includes(secret), secret);
  await page.goto(authOrigin + "/world?domain=mes&view=diagnostics&operation=mes.lean.read_overview");
  await page.getByText("部署未授权").waitFor();
  await page.getByText("申请该业务域的部署授权。").waitFor();
  console.log("PASS: trusted diagnosis separates authorization, configuration, missing facts, filters, empty windows and measured zero");
} finally {
  await browser?.close();
  for (const {child} of children) child.kill();
  await Promise.all(children.map(({exit}) => exit));
  await rm(scratch, {recursive: true, force: true});
}
