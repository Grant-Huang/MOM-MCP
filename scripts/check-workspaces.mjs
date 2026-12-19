import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { get } from "node:http";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { chromium } from "playwright";

const scratch = await mkdtemp(join(tmpdir(), "mom-workspaces-"));
const binary = resolve(process.argv[2] ?? "target/debug/mom-mcp");
const child = spawn(binary, ["web", "--db", join(scratch, "acceptance.sqlite"), "--port", "0"],
  {stdio:["ignore", "pipe", "inherit"]});
const exit = once(child, "exit");
const lines = createInterface({input:child.stdout});
let browser;

try {
  const [line] = await Promise.race([
    once(lines, "line", {signal:AbortSignal.timeout(10_000)}),
    exit.then(() => assert.fail("Workbench failed to start")),
  ]);
  const origin = line.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
  assert.ok(origin, line);
  const read = (path, options) => fetch(origin + path, options);
  const capabilities = await (await read("/api/workspaces")).json();
  assert.equal(capabilities.settings, false);
  assert.equal(capabilities.model.scenario_id, "wa-cnc");
  const template = await read("/modeling/template.json");
  assert.equal(template.status, 200);
  assert.match(template.headers.get("content-disposition"), /^attachment/);
  assert.equal((await template.json()).scenario_id, capabilities.model.scenario_id);
  const fiveDomain = await read("/modeling/templates/wa-five-domain.json");
  assert.equal(fiveDomain.status, 200);
  assert.equal((await fiveDomain.json()).scenario_id, "wa-five-domain");
  assert.equal(capabilities.templates.some(item => item.scenario_id === "wa-five-domain" && item.version === 1), true);
  const remoteHost = await new Promise((resolveStatus, reject) => {
    get(origin + "/api/workspaces", {headers:{Host:"remote.invalid"}}, response => {
      response.resume();
      resolveStatus(response.statusCode);
    }).on("error", reject);
  });
  assert.equal(remoteHost, 403);
  assert.equal((await read("/settings")).status, 404);
  assert.equal((await read("/api/settings", {method:"POST", headers:{"content-type":"application/json"},
    body:JSON.stringify({name:"get_mes_settings",arguments:{}})})).status, 404);
  browser = await chromium.launch({executablePath:process.env.MOM_CHROMIUM || undefined});

  for (const [index, viewport] of [{width:1280,height:900},{width:390,height:844}].entries()) {
    const page = await browser.newPage({viewport});
    const errors = [];
    const writes = [];
    page.on("pageerror", error => errors.push(error.message));
    page.on("request", request => {
      if (request.method() !== "GET") writes.push(request.url());
    });
    await page.goto(origin);
    await page.getByRole("heading", {name:"系统概览", exact:true}).waitFor();
    await page.getByText(index ? "最近对象" : "暂无实验和预热记录。", {exact:true}).waitFor();
    await page.keyboard.press("Tab");
    assert.equal(await page.evaluate(() => document.activeElement.textContent), "跳到主要内容");
    await page.keyboard.press("Enter");
    assert.equal(await page.evaluate(() => document.activeElement.id), "main");
    await page.getByRole("link", {name:"接入外部系统", exact:true}).click();
    await page.getByRole("heading", {name:"业务域与来源", exact:true}).waitFor();
    await page.getByRole("heading", {name:"业务域来源未核实", exact:true}).waitFor();
    assert.equal(await page.locator("#crumb").textContent(), "世界接入 / 业务域与来源");
    assert.equal(await page.locator('[data-space="world"]').getAttribute("aria-current"), "true");
    assert.equal(await page.locator('[data-nav="domains"]').getAttribute("aria-current"), "page");
    assert.equal(await page.getByRole("navigation", {name:"仿真建模任务"}).count(), 0);
    await page.route("**/api/worlds", route => route.fulfill({status:503}));
    await page.goto(origin + "/world?view=diagnostics");
    await page.getByText(/来源状态暂不可查/).waitFor();
    await page.unroute("**/api/worlds");
    await page.getByRole("button", {name:"刷新核验"}).click();
    await page.getByRole("heading", {name:"业务域来源未核实", exact:true}).waitFor();
    await page.goBack();
    await page.getByRole("heading", {name:"业务域与来源", exact:true}).waitFor();
    await page.goBack();
    await page.getByRole("link", {name:"继续世界接入", exact:true}).waitFor();
    await page.getByRole("link", {name:"创建工厂模型", exact:true}).click();
    await page.getByText(/登记设备/).waitFor();
    const modelContext = page.getByRole("complementary",{name:"当前上下文"});
    await modelContext.getByText("内置模拟",{exact:true}).waitFor();
    await modelContext.getByText("来源与证据",{exact:true}).click();
    await modelContext.getByText(/尚无运行时钟/).waitFor();
    await page.getByText(/本站点设置未启用/).waitFor();
    await page.getByRole("link", {name:"使用场景模板"}).click();
    await page.getByRole("heading", {name:"内置场景模板"}).waitFor();
    await page.getByLabel("场景模板").selectOption("wa-five-domain");
    await page.getByText("W-A · 五域制造模板 · wa-five-domain · 版本 1", {exact:true}).waitFor();
    assert.equal(await page.getByRole("link", {name:"下载所选模板"}).getAttribute("href"),
      "/modeling/templates/wa-five-domain.json");
    await page.reload();
    await page.getByRole("heading", {name:"场景模板", exact:true}).waitFor();
    assert.equal(await page.locator('[data-nav="templates"]').getAttribute("aria-current"), "page");
    if (viewport.width === 390) {
      const menu = page.getByRole("button", {name:"展开导航"});
      await menu.focus();
      await page.keyboard.press("Enter");
      await page.getByRole("navigation", {name:"工作空间"}).waitFor();
      assert.equal(await page.getByRole("link", {name:"模拟实验室", exact:true}).locator(".caption").isVisible(), true);
      await page.keyboard.press("Escape");
      assert.equal(await menu.getAttribute("aria-expanded"), "false");
      await menu.click();
    }
    await page.getByRole("link", {name:"系统概览", exact:true}).click();
    await page.getByRole("link", {name:"开始模拟实验", exact:true}).click();
    await page.getByRole("heading", {name:"创建实验", exact:true}).waitFor();
    assert.deepEqual(writes, [], "workspace reads and navigation cannot write");
    assert.deepEqual(await (await read("/api/preheat/jobs")).json(), []);
    assert.equal(await (await read("/api/preheat/publication")).json(), null);

    const name = "导航验收 " + viewport.width;
    await page.getByLabel("实验名称").fill(name);
    await page.getByLabel("工厂与设置版本").selectOption("sample");
    await page.getByLabel("场景", {exact:true}).selectOption("wa-weekly-analysis");
    await page.getByLabel("干预组期初库存").fill("100");
    await page.getByRole("button", {name:"预览生效配置"}).click();
    await page.getByRole("button", {name:"冻结输入并创建"}).click();
    await page.getByRole("heading", {name, exact:true}).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), viewport.width);
    await page.goto(origin);
    await page.getByRole("link", {name, exact:true}).waitFor();
    await page.getByRole("link", {name:"继续模拟实验室", exact:true}).waitFor();
    await page.goto(origin + "/#verify");
    const groupRow = page.getByRole("row").filter({hasText:name});
    await groupRow.getByRole("link", {name:"查看分组进度"}).click();
    await page.getByRole("heading", {name, exact:true}).waitFor();
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log("PASS: desktop and 390 × 844 workspace journeys, deployment refusal, read-only navigation and recent experiment recovery");
} finally {
  await browser?.close();
  lines.close();
  child.kill();
  await exit;
  await rm(scratch, {recursive:true, force:true});
}
