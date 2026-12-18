// Optional integration gate: requires the configured local simulation database.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { chromium } from "playwright";

const source = process.argv[2];
const names = {odoo: "Odoo", openmes: "OpenMES"};
assert.ok(Object.hasOwn(names, source), "Expected odoo or openmes");
const output = resolve(process.argv[3] || `target/${source}-preheat-evidence`);
await mkdir(output, {recursive: true});
const run = await mkdtemp(join(output, "workbench-"));
const jobs = join(run, "jobs");
const app = spawn(resolve("target/debug/mom-mcp"), ["web", "--db", join(run, "web.sqlite"),
  "--preheat-dir", jobs, "--port", "0"], {stdio: ["ignore", "pipe", "inherit"]});
const exit = once(app, "exit");
const lines = createInterface({input: app.stdout});
let browser;
try {
  const [line] = await Promise.race([
    once(lines, "line", {signal: AbortSignal.timeout(15_000)}),
    exit.then(() => assert.fail("Workbench exited before startup")),
  ]);
  const origin = /http:\/\/127\.0\.0\.1:\d+/.exec(line)?.[0];
  assert.ok(origin, line);
  const targets = await fetch(`${origin}/api/preheat/targets`).then(response => response.json());
  assert.equal(targets[source], true);
  const submit = body => fetch(`${origin}/api/preheat/preview`, {
    method: "POST", headers: {"x-mom-workbench":"1", "content-type":"application/json"},
    body: JSON.stringify(body),
  });
  for (const [target, minutes] of [["carbon", 10], [source, 10081]]) {
    assert.equal((await submit({id: "0".repeat(32), minutes, seed: 43, target})).status, 422);
  }
  browser = await chromium.launch({executablePath: process.env.MOM_CHROMIUM || undefined});
  const page = await browser.newPage({viewport: {width: 1440, height: 1000}});
  await page.goto(`${origin}/#des`);
  await page.locator(`input[value="${source}"]`).check();
  await page.locator('[name="days"]').fill("1");
  await page.getByRole("button", {name: "核对写入计划"}).click();
  await page.getByRole("button", {name: `开始预热 · ${names[source]}`}).click();
  await page.waitForURL(/#des\?job=/);
  const job = new URLSearchParams(new URL(page.url()).hash.split("?")[1]).get("job");
  await page.waitForFunction(() => {
    const progress = document.querySelector("#audited");
    return progress && progress.value >= 180 && progress.value < progress.max;
  }, undefined, {timeout: 30_000});
  assert.equal((await fetch(`${origin}/api/preheat/snapshots/${job}`)).status, 404);
  await page.screenshot({path: join(run, `01-${source}-writing-and-audit.png`), fullPage: true});
  await page.locator("#job-progress").getByText("对账通过，快照已可用").waitFor({timeout: 240_000});
  const status = await fetch(`${origin}/api/preheat/jobs/${job}`).then(response => response.json());
  assert.equal(status.minute, 1440);
  assert.equal(status.written_minute, 1440);
  assert.equal(status.audited_minute, 1440);
  const evidence = JSON.parse(await readFile(join(jobs, job, `${source}-evidence.json`), "utf8"));
  const sample = evidence[source];
  assert.deepEqual([sample.orders, sample.finished, sample.raw], [1, 10, 0]);
  if (source === "odoo") assert.deepEqual([sample.posted_moves, sample.lots], [1, 1]);
  if (source === "openmes") assert.equal(sample.completed_batches, 1);
  assert.equal(sample.stops, 31);
  assert.equal(sample.repairs, 31);
  await page.screenshot({path: join(run, `02-${source}-accepted-24-hours.png`), fullPage: true});
  await page.getByRole("link", {name: "在首页查看此快照"}).click();
  await page.getByRole("complementary",{name:"当前上下文"}).getByText(`${names[source]} · 隔离模拟`,{exact:false}).waitFor();
  await page.screenshot({path: join(run, `03-${source}-snapshot.png`), fullPage: true});
  await page.getByRole("link", {name: /设备停机/}).first().click();
  await page.getByRole("heading", {name: /设备停机记录/}).waitFor();
  await page.screenshot({path: join(run, `04-${source}-downtime-detail.png`), fullPage: true});
  console.log(JSON.stringify({run, job, ...evidence}, null, 2));
} finally {
  await browser?.close();
  lines.close();
  app.kill();
  await exit;
}
