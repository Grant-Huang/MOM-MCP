import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { chromium } from "playwright";

const snapshot = resolve(process.argv[2] ?? "fixtures/work-order-delay-demo.json");
const output = resolve(process.argv[3] ?? "test-results/work-order-delay");
const demo = spawn("python", ["-B", "scripts/work_order_delay_demo.py", snapshot, "--port", "0"],
  { stdio: ["ignore", "pipe", "inherit"] });
let browser;
try {
  const [chunk] = await Promise.race([
    once(demo.stdout, "data"),
    once(demo, "exit").then(() => assert.fail("prototype server exited before startup")),
  ]);
  const origin = String(chunk).trim();
  assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+\/$/);
  await mkdir(output, { recursive: true });
  browser = await chromium.launch({ headless: true, executablePath: process.env.MOM_CHROMIUM });
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  const unexpected = [];
  page.on("pageerror", error => unexpected.push(error.message));
  await page.goto(origin);
  const lookup = page.getByRole("textbox", { name: "员工问题" });
  const submit = page.getByRole("button", { name: "查询证据" });
  await lookup.fill("请查一下 WO-123 为什么晚了？");
  const reply = page.waitForResponse(response => response.url().endsWith("/api/work-order-delay"));
  await submit.click();
  const payload = await (await reply).json();
  await page.getByRole("heading", { name: "WO-123" }).waitFor();
  assert.match(await page.locator("#facts").innerText(), /30 分钟/);
  assert.match(await page.locator("#stops").innerText(), /缺料停工.*45 分钟.*跨过交期/);
  await page.getByText("来源与调用记录", { exact: true }).click();
  assert.match(await page.locator("#trace").innerText(), /find_work_order.*read_work_order_delay/s);
  assert.match(await page.locator("#observed").innerText(), /openmes/);
  if (process.argv[4]) {
    const expected = JSON.parse(await readFile(process.argv[4], "utf-8"));
    assert.deepEqual(payload, { lookup: expected.lookup, delay: expected.delay });
  }
  await page.screenshot({ path: resolve(output, "recorded-stop.png"), fullPage: true });

  await page.getByRole("button", { name: "核查 WO-124" }).click();
  await page.getByRole("heading", { name: "WO-124" }).waitFor();
  assert.match(await page.locator("#history-summary").innerText(), /迟交原因未知/);
  await page.screenshot({ path: resolve(output, "no-recorded-stop.png"), fullPage: true });

  await lookup.fill("WO-999 为什么晚了？");
  await submit.click();
  await page.getByText("没有找到可查看的工单。", { exact: true }).waitFor();
  assert.equal(await page.locator("#answer").isVisible(), false);
  await lookup.fill("WO-123* 为什么晚了？");
  await submit.click();
  await page.getByText("请在问题里提供一个工单号，例如 WO-123。", { exact: true }).waitFor();
  assert.equal(await page.locator("#answer").isVisible(), false);
  await lookup.fill("WO-123/ 为什么晚了？");
  await submit.click();
  await page.getByText("没有找到可查看的工单。", { exact: true }).waitFor();
  assert.equal(await page.locator("#answer").isVisible(), false);
  const wrongOrigin = await page.request.post(`${origin}api/work-order-delay`, {
    headers: { origin: "https://elsewhere.invalid" }, data: { order_number: "WO-123" },
  });
  assert.equal(wrongOrigin.status(), 403);
  const injectedScope = await page.request.post(`${origin}api/work-order-delay`, {
    headers: { origin: origin.slice(0, -1) }, data: { order_number: "WO-123", site: "OTHER" },
  });
  assert.equal(injectedScope.status(), 400);
  assert.deepEqual(unexpected, []);

  const mobile = await browser.newPage({ viewport: { width: 390, height: 844 }, isMobile: true });
  await mobile.goto(origin);
  await mobile.getByRole("button", { name: "核查 WO-123" }).click();
  await mobile.getByRole("heading", { name: "WO-123" }).waitFor();
  assert.ok(await mobile.evaluate(() => document.body.scrollWidth === document.documentElement.clientWidth));
  await mobile.screenshot({ path: resolve(output, "mobile.png"), fullPage: true });
  console.log("PASS: real MCP readback, evidence and uncertainty UI, access handling, desktop and mobile.");
} finally {
  if (browser) await browser.close();
  demo.kill();
}
