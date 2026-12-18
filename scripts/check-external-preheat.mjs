// Deployment check. The optional test worker exercises the browser contract against a local fixture.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";

const root = fileURLToPath(new URL("../", import.meta.url));
const source = process.argv[2];
const names = {odoo: "Odoo", openmes: "OpenMES"};
assert.ok(Object.hasOwn(names, source), "Expected odoo or openmes");
const name = names[source];
const output = resolve(process.argv[3] || `target/${source}-preheat-evidence`);
await mkdir(output, {recursive: true});
const run = await mkdtemp(join(output, "workbench-"));
const jobs = join(run, "jobs");
const worker = process.env.MOM_EXTERNAL_PREHEAT_TEST_WORKER;
const app = spawn(join(root, "target/debug/mom-mcp"), ["web", "--db", join(run, "web.sqlite"),
  "--preheat-dir", jobs, "--port", "0", ...(worker ? ["--preheat-worker", resolve(worker)] : [])],
  {cwd: root, stdio: ["ignore", "pipe", "inherit"]});
const closed = once(app, "close").catch(() => {});
const spawned = once(app, "spawn");
const lines = createInterface({input: app.stdout});
let browser;
let phase = "starting the workbench";

async function listeningOrigin() {
  for await (const line of lines) {
    const origin = /Serving acceptance environment at (http:\/\/127\.0\.0\.1:\d+)/.exec(line)?.[1];
    if (origin) return origin;
  }
  throw Error("Workbench exited without announcing its listener");
}

async function postFromPage(page, path, action) {
  const [response] = await Promise.all([
    page.waitForResponse(response =>
      new URL(response.url()).pathname === path && response.request().method() === "POST",
      {timeout: 45_000}),
    action(),
  ]);
  const body = await response.json().catch(() => ({}));
  const code = /^[A-Z_]+$/.test(body?.error) ? ` ${body.error}` : "";
  assert.ok(response.ok(), `${path} returned HTTP ${response.status()}${code}`);
  return body;
}

async function verifySnapshotContext(page) {
  const context = page.getByRole("complementary", {name: "当前上下文"}).locator(".scope-line");
  await context.locator(".scope-env.isolated").getByText("隔离测试").waitFor();
  await context.getByText(`${name} · W-A · 第 1440 模拟分钟`, {exact: true}).waitFor();
  await context.getByText("历史快照 · 只读", {exact: true}).waitFor();
}

try {
  const abort = AbortSignal.timeout(15_000);
  const origin = await Promise.race([
    spawned.then(listeningOrigin),
    once(abort, "abort").then(() => assert.fail("Timed out waiting for the workbench listener")),
  ]);
  lines.close();
  app.stdout.resume();
  phase = "checking target configuration";
  const targets = await fetch(`${origin}/api/preheat/targets`).then(response => response.json());
  assert.equal(targets[source], true, `${name} is not configured`);
  for (const [target, minutes] of [["carbon", 10], [source, 10081]]) {
    const response = await fetch(`${origin}/api/preheat/preview`, {
      method: "POST", headers: {"x-mom-workbench":"1", "content-type":"application/json"},
      body: JSON.stringify({id: "0".repeat(32), minutes, seed: 43, target}),
    });
    assert.equal(response.status, 422);
  }
  phase = "opening the browser and choosing the isolation target";
  browser = await chromium.launch({executablePath: process.env.MOM_CHROMIUM || undefined});
  const page = await browser.newPage({viewport: {width: 1440, height: 1000}});
  await page.goto(`${origin}/#des`);
  await page.locator(`input[value="${source}"]`).check();
  await page.locator('[name="days"]').fill("1");

  phase = "verifying the configured isolation target";
  const preview = await postFromPage(page, "/api/preheat/preview",
    () => page.getByRole("button", {name: "核对写入计划"}).click());
  assert.equal(preview.target, source);
  assert.equal(preview.environment, "isolated");
  assert.equal(preview.minutes, 1440);
  await page.locator("#plan-summary").getByText(`已核验写入 ${name}`, {exact:false}).waitFor();

  phase = "submitting the verified plan";
  const {id:job} = await postFromPage(page, "/api/preheat/jobs",
    () => page.getByRole("button", {name: `开始预热 · ${name}`}).click());
  assert.match(job, /^[a-f0-9]{32}$/);
  await page.waitForURL(url => new URLSearchParams(url.hash.split("?")[1]).get("job") === job);

  phase = "waiting for writes and readback to complete";
  const deadline = Date.now() + 240_000;
  let status;
  let captured = false;
  do {
    status = await fetch(`${origin}/api/preheat/jobs/${job}`).then(response => response.json());
    assert.ok(!["failed", "interrupted"].includes(status.phase),
      `Job ${status.phase}; check its local error.log`);
    if (status.phase === "accepted") break;
    if (!captured && status.audited_minute > 0) {
      const snapshot = await fetch(`${origin}/api/preheat/snapshots/${job}`);
      if (snapshot.status === 404) {
        await page.screenshot({path: join(run, `01-${source}-writing-and-audit.png`), fullPage: true});
        captured = true;
      } else {
        assert.equal(snapshot.status, 200);
        const completed = await fetch(`${origin}/api/preheat/jobs/${job}`).then(response => response.json());
        assert.equal(completed.phase, "accepted", "A snapshot was served before acceptance");
      }
    }
    await delay(500);
  } while (Date.now() < deadline);
  assert.equal(status.phase, "accepted");
  await page.locator("#job-progress").getByText("对账通过，快照已可用").waitFor();
  assert.equal(status.plan.target, source);
  assert.equal(status.minute, 1440);
  assert.equal(status.written_minute, 1440);
  assert.equal(status.audited_minute, 1440);

  phase = "verifying source readback and snapshot context";
  const evidence = JSON.parse(await readFile(join(jobs, job, `${source}-evidence.json`), "utf8"));
  const context = {
    environment: "isolated", source: name, site: "W-A", historical: true,
    clock: {kind: "virtual_minute", minute: 1440},
  };
  assert.deepEqual(evidence.context, context);
  const snapshot = await fetch(`${origin}/api/preheat/snapshots/${job}`);
  assert.equal(snapshot.status, 200);
  assert.deepEqual((await snapshot.json()).context, context);
  const sample = evidence[source];
  assert.deepEqual([sample.orders, sample.finished, sample.raw], [1, 10, 0]);
  if (source === "odoo") assert.deepEqual([sample.posted_moves, sample.lots], [1, 1]);
  if (source === "openmes") assert.equal(sample.completed_batches, 1);
  assert.equal(sample.stops, 31);
  assert.equal(sample.repairs, 31);
  await page.screenshot({path: join(run, `02-${source}-accepted-24-hours.png`), fullPage: true});
  await page.getByRole("link", {name: "在首页查看此快照"}).click();
  await verifySnapshotContext(page);
  await page.screenshot({path: join(run, `03-${source}-snapshot.png`), fullPage: true});
  await page.getByRole("link", {name: /设备停机/}).first().click();
  await page.getByRole("heading", {name: /设备停机记录/}).waitFor();
  await verifySnapshotContext(page);
  await page.screenshot({path: join(run, `04-${source}-downtime-detail.png`), fullPage: true});
  console.log(JSON.stringify({run, job, mode: worker ? "fixture" : "deployment", ...evidence}, null, 2));
} catch (error) {
  throw Error(`${name} failed while ${phase}. Local evidence: ${run}`, {cause: error});
} finally {
  await browser?.close();
  lines.close();
  app.kill();
  await closed;
}
