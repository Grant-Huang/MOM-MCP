import assert from "node:assert/strict";
import { mkdir, readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join, resolve } from "node:path";
import { chromium } from "playwright";

const folder = resolve("docs/prototypes/analysis-workbench");
const evidence = JSON.parse(await readFile(process.argv[2], "utf8"));
const artifacts = resolve(process.argv[3] ?? "test-results/weekly-workbench");
const comparison = process.argv[4] ? JSON.parse(await readFile(process.argv[4], "utf8")) : null;
const assetTypes = new Map([
  ["/", ["index.html", "text/html"]],
  ["/workbench.css", ["workbench.css", "text/css"]],
  ...["workbench.js", "workbench-operations.js", "weekly-view.js", "weekly-evidence.js", "kpi-comparison.js", "kpi-evidence.js"]
    .map(file => [`/${file}`, [file, "text/javascript"]]),
]);
const server = createServer(async (request, response) => {
  const asset = assetTypes.get(request.url);
  if (!asset) {
    response.writeHead(404).end();
    return;
  }
  const [file, type] = asset;
  try {
    response.writeHead(200, { "Content-Type": `${type}; charset=utf-8` })
      .end(await readFile(join(folder, file)));
  } catch (error) {
    response.destroy(error);
  }
});
await new Promise(done => server.listen(0, "127.0.0.1", done));
const browser = await chromium.launch({
  executablePath: process.env.MOM_CHROMIUM || undefined, headless: true, args: ["--no-sandbox"],
});
const errors = [];
try {
  assert.equal(evidence.minutes, 10080);
  assert.equal(evidence.days.length, 7);
  await mkdir(artifacts, { recursive: true });
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  page.on("pageerror", error => errors.push(error.message));
  const url = `http://127.0.0.1:${server.address().port}/`;
  await page.goto(url);
  await page.getByRole("heading", { name: "七天运营分析" }).waitFor();
  assert.deepEqual(await page.evaluate(() => weeklyEvidence), evidence);
  for (const [topic, filename, value] of [
    ["精益生产", "01-lean", evidence.totals.medianPrestart],
    ["制造运营", "02-manufacturing", evidence.totals.good],
    ["设备运维", "03-equipment", evidence.totals.stopMinutes],
    ["库存分析", "04-inventory", evidence.totals.stockClosing],
    ["质量分析", "05-quality", evidence.totals.firstPass],
  ]) {
    const button = page.getByRole("button", { name: topic, exact: true });
    await button.click();
    assert.equal(await button.getAttribute("aria-pressed"), "true");
    assert.equal(await page.locator(".weekly-bar-row").count(), 7);
    const shown = new Intl.NumberFormat("zh-CN").format(value);
    assert.ok((await page.locator(".weekly-metrics").innerText()).includes(shown));
    await page.screenshot({ path: join(artifacts, `${filename}.png`), fullPage: true });
  }
  await page.getByRole("button", { name: "折叠侧栏" }).click();
  assert.equal(await page.getByRole("button", { name: "展开侧栏" }).getAttribute("aria-expanded"), "false");
  await page.getByRole("link", { name: "MOM-MCP 提供者", exact: true }).click();
  await page.getByRole("heading", { name: "能力映射清单" }).waitFor();
  await page.getByRole("link", { name: "模拟工厂", exact: true }).click();
  await page.getByRole("heading", { name: "七天运营分析" }).waitFor();
  await page.getByRole("link", { name: "仿真与预热", exact: true }).click();
  await page.getByLabel("车间方案").selectOption("weekly");
  assert.match(await page.locator("#preheat-plan").innerText(), /已验收.*7 个日历日/s);
  assert.equal(await page.getByLabel("推进分钟").inputValue(), String(evidence.minutes));
  const deploymentRequests = [];
  const recordRequest = request => {
    if (request.method() !== "GET" || !request.url().startsWith(url)) {
      deploymentRequests.push(request.method());
    }
  };
  await page.goto(`${url}#factory-tools`);
  const role = page.getByLabel("样本角色");
  await role.selectOption("operator");
  assert.equal(await role.inputValue(),"operator");
  page.on("request",recordRequest);
  await role.selectOption("inventory");
  assert.equal(await role.inputValue(),"inventory");
  await page.reload();
  assert.equal(await role.inputValue(),"analyst");
  page.off("request",recordRequest);
  assert.deepEqual(deploymentRequests,[]);
  if (comparison) {
    await page.getByRole("button", { name: "展开侧栏" }).click();
    await page.getByRole("link", { name: "异常影响对照", exact: true }).click();
    await page.getByRole("heading", { name: "异常影响对照" }).waitFor();
    assert.deepEqual(await page.evaluate(() => kpiEvidence), comparison);
    const labels = ["正常", "仅缺料", "仅设备故障", "仅质量返工", "综合异常"];
    for (const [index, group] of comparison.groups.entries()) {
      const button = page.getByRole("button", { name: labels[index], exact: true });
      await button.click();
      assert.equal(await button.getAttribute("aria-pressed"), "true");
      const metrics = await page.locator("#kpi-detail .metric strong").allTextContents();
      assert.deepEqual(metrics, [
        `${(group.oee * 100).toFixed(2)}%`,
        `${(group.onTimeRate * 100).toFixed(2)}%`,
        `${group.coverageDays.toFixed(2)}天`,
      ]);
      await page.screenshot({ path: join(artifacts, `kpi-${group.name}.png`), fullPage: true });
    }
  }
  const mobile = await browser.newPage({ viewport: { width: 390, height: 844 }, isMobile: true });
  mobile.on("pageerror", error => errors.push(error.message));
  await mobile.goto(url);
  await mobile.getByRole("button", { name: "设备运维", exact: true }).click();
  assert.ok(await mobile.evaluate(() => document.body.scrollWidth === document.documentElement.clientWidth));
  await mobile.screenshot({ path: join(artifacts, "06-mobile.png"), fullPage: true });
  if (comparison) {
    await mobile.goto(`${url}#kpi-comparison`);
    await mobile.getByRole("button", { name: "仅质量返工", exact: true }).click();
    assert.ok(await mobile.evaluate(() => document.body.scrollWidth === document.documentElement.clientWidth));
    await mobile.screenshot({ path: join(artifacts, "kpi-mobile.png"), fullPage: true });
  }
  assert.deepEqual(errors, []);
  console.log("PASS: five weekly sections, seven data points each, source snapshot equality, navigation and mobile.");
  if (comparison) console.log("PASS: five matched KPI scenarios, metrics against verified output, desktop and mobile.");
} finally {
  await browser.close();
  server.close();
}
