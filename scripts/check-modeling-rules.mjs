// Configure five-domain generation rules in the modeling workspace without editing JSON.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { chromium } from "playwright";

const scratch = await mkdtemp(join(tmpdir(), "mom-modeling-"));
const binary = resolve(process.argv[2] ?? "target/debug/mom-mcp");
const child = spawn(binary, ["web", "--db", join(scratch, "modeling.sqlite"), "--port", "0"],
  {stdio:["ignore", "pipe", "inherit"]});
const exit = once(child, "exit");
const lines = createInterface({input: child.stdout});
let browser;

try {
  const [line] = await Promise.race([
    once(lines, "line", {signal: AbortSignal.timeout(10_000)}),
    exit.then(() => assert.fail("Workbench failed to start")),
  ]);
  const origin = line.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
  assert.ok(origin, line);
  const publication = await (await fetch(origin + "/api/preheat/publication")).json();
  assert.equal(publication, null);

  const refused = await fetch(origin + "/api/modeling/validate", {
    method: "POST",
    headers: {"content-type": "application/json"},
    body: JSON.stringify({}),
  });
  assert.equal(refused.status, 403);

  browser = await chromium.launch({executablePath: process.env.MOM_CHROMIUM || undefined});
  const page = await browser.newPage({viewport: {width: 1280, height: 900}});
  await page.goto(origin + "/modeling?view=versions");
  await page.getByRole("heading", {name: "五域生成规则"}).waitFor();
  await page.getByLabel("基线版本").selectOption("wa-cnc");
  await page.getByLabel("仓库盘点").check();
  await page.getByLabel("库位").fill("");
  await page.getByRole("button", {name: "校验生成规则"}).click();
  await page.getByText(/location · 库位未登记/).waitFor();

  await page.getByLabel("基线版本").selectOption("wa-five-domain");
  await page.getByLabel("新场景编号").fill("wa-five-domain-edit");
  await page.getByLabel("新场景版本").fill("1");
  await page.getByLabel("返工时长分钟").fill("3");
  await page.getByLabel("草稿编号").fill("draft-a");
  await page.getByRole("button", {name: "校验生成规则"}).click();
  await page.getByText("校验通过。可以保存草稿或注册新版本。").waitFor();
  await page.getByRole("button", {name: "保存草稿"}).click();
  await page.getByText("已保存草稿 draft-a").waitFor();

  await page.getByLabel("报废间隔").fill("4");
  await page.getByLabel("草稿编号").fill("draft-b");
  await page.getByRole("button", {name: "保存草稿"}).click();
  await page.getByText("已保存草稿 draft-b").waitFor();
  await page.getByRole("button", {name: "对比草稿 A/B"}).click();
  await page.getByText(/scrap_every/).waitFor();

  await page.getByLabel("草稿编号").fill("draft-a");
  await page.getByRole("button", {name: "注册新版本"}).click();
  await page.getByText("已注册 wa-five-domain-edit 版本 1。发布来源未改变。").waitFor();

  await page.reload();
  await page.getByLabel("已保存草稿").selectOption("draft-a");
  await page.getByText("已重新打开草稿 draft-a").waitFor();
  assert.equal(await page.getByLabel("返工时长分钟").inputValue(), "3");
  assert.equal(await page.getByLabel("新场景编号").inputValue(), "wa-five-domain-edit");

  const invalid = await fetch(origin + "/api/modeling/validate", {
    method: "POST",
    headers: {"content-type": "application/json", "x-mom-workbench": "1"},
    body: JSON.stringify({
      baseline: "wa-five-domain",
      scenario_id: "wa-five-domain-edit",
      version: 2,
      title: "invalid",
      equipment: true,
      quality: true,
      warehouse: true,
      planning: true,
      lean: true,
      work_order_stages: false,
      equipment_events: true,
      arrival_min_minutes: 1.1,
      arrival_max_minutes: 1.2,
      due_minute: 24,
      machining_duration_minutes: 2,
      reject_every: 2,
      rework_minutes: 2,
      scrap_every: 3,
      item_id: "WA-RAW",
      location: "RAW-01",
      count_minute: 12,
      counted: "70",
    }),
  });
  const invalidBody = await invalid.json();
  assert.equal(invalidBody.ok, false);
  assert.equal(invalidBody.errors.some(error => error.field === "work_order_stages"), true);

  const catalog = await (await fetch(origin + "/api/modeling")).json();
  assert.equal(catalog.versions.some(item => item.scenario_id === "wa-five-domain-edit" && item.version === 1), true);
  assert.equal(await (await fetch(origin + "/api/preheat/publication")).json(), null);
  console.log("PASS: modeling rules validation, draft compare, version registration and publication isolation");
} finally {
  await browser?.close();
  lines.close();
  child.kill();
  await exit;
  await rm(scratch, {recursive: true, force: true});
}
