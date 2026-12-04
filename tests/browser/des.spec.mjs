import { test, expect } from "@playwright/test";

test("P2-UI shared clock and reproducible delivered events", async ({ page }) => {
  await page.goto("/scenarios");
  const status = page.getByRole("status");
  const button = (name) => page.getByRole("button", { name, exact: true });
  const active = page.getByLabel("当前运行");
  await button("加载场景").click();
  await expect(status).toContainText("model_version");
  await page.getByLabel("已发布场景").selectOption("cnc@1");
  await page.getByLabel("随机种子").fill("42");
  async function open() {
    await button("打开场景").click();
    await expect(status).toContainText('"run_id"');
    return active.inputValue();
  }
  async function events() {
    await button("读取事件").click();
    await expect(status).toContainText('"events"');
    return JSON.parse(await status.textContent());
  }
  const first = await open();
  expect((await events()).clock).toBe(0);
  await button("推进一个事件").click();
  await expect(status).toContainText('"event_cursor": 1');
  const baseline = await events();
  expect(baseline.clock).toBeGreaterThan(0);
  expect(baseline.events[0].kind).toBe("cnc_vibration");

  const second = await open();
  expect(second).not.toBe(first);
  expect((await events()).clock).toBe(0);
  await button("推进一个事件").click();
  await expect(status).toContainText('"event_cursor": 1');
  expect(await events()).toEqual(baseline);

  await active.selectOption(first);
  await button("查看运行").click();
  await expect(status).toContainText(`"clock": ${baseline.clock}`);
  await button("关闭运行").click();
  await expect(status).toContainText('"closed": true');
  await active.selectOption(second);
  await button("关闭运行").click();
  await expect(status).toContainText('"closed": true');
});

test("P8C-07 DES equipment stop and maintenance recovery", async ({ page }) => {
  await page.goto("/scenarios");
  const status = page.getByRole("status");
  const button = (name) => page.getByRole("button", { name, exact: true });
  await button("加载场景").click();
  await page.getByLabel("已发布场景").selectOption("cnc@15");
  await page.getByLabel("随机种子").fill("42");
  await button("打开场景").click();
  await expect(status).toContainText('"run_id"');
  await button("搜索工具").click();

  async function invoke(name, args, expected) {
    await page.getByLabel("匹配工具").selectOption(name);
    await page.getByLabel("JSON 参数").fill(JSON.stringify(args));
    await button("调用工具").click();
    await expect(status).toContainText(expected);
    return JSON.parse(await status.textContent());
  }
  async function advance(cursor) {
    await button("推进一个事件").click();
    await expect(status).toContainText(`"event_cursor": ${cursor}`);
  }

  await advance(1);
  await advance(2);
  const stopped = await invoke("mes_status", { work_order: "WO-1" }, '"equipment_down": true');
  await invoke("request_maintenance", { asset: "CNC-1", expected_cursor: stopped.cursor, idempotency_key: "maintenance" }, "maintenance_requested");
  await advance(3);
  await advance(4);
  await advance(5);
  await invoke("mes_status", { work_order: "WO-1" }, '"equipment_down": false');
});

test("P23-UI Distinguish CNC shortage downtime and work-order hold", async ({ page }) => {
  await page.goto("/scenarios");
  const status = page.getByRole("status");
  const button = (name) => page.getByRole("button", { name, exact: true });
  await button("加载场景").click();
  await page.getByLabel("已发布场景").selectOption("cnc@15");
  await page.getByLabel("随机种子").fill("42");
  await button("打开场景").click();
  await expect(status).toContainText('"run_id"');
  const run_id = await page.getByLabel("当前运行").inputValue();
  const api = async (name, args = {}) => {
    const response = await page.request.post("/api/scenarios", { data: { name, arguments: { run_id, ...args } } });
    expect(response.ok()).toBeTruthy();
    return response.json();
  };
  const work = (name, args) => api("call_tool", { name, arguments: args });
  const put = async (name, args, key = name) => {
    const { cursor } = await api("get_run");
    const result = await work(name, { ...args, expected_cursor: cursor, idempotency_key: key });
    expect(result, name).toMatchObject({ ok: true });
    return result;
  };
  const op = { work_order: "WO-1", operation: "machining" };
  await put("release_work_order", { work_order: "WO-1" });
  await put("dispatch_operation", { ...op, work_center: "MACH-01" });
  await put("issue_material", { work_order: "WO-1", batch: "LOT-1" });
  await put("start_operation", op);
  await put("post_operation_report", { ...op, quantity: 4 }, "partial");
  await put("create_work_order", { work_order: "WO-ROLL", template_work_order: "WO-2", source_demand: "ROLL" });
  expect(await api("advance_run", { max_events: 2 })).toMatchObject({ ok: true });

  await button("搜索工具").click();
  const invoke = async (name, args, expected) => {
    await page.getByLabel("匹配工具").selectOption(name);
    await page.getByLabel("JSON 参数").fill(JSON.stringify(args));
    await button("调用工具").click();
    await expect(status).toContainText(expected);
    return JSON.parse(await status.textContent());
  };
  const machine = () => invoke("mes_status", { work_order: "WO-1" }, '"equipment_down"');
  expect(await machine()).toMatchObject({ equipment_down: true, blocking: "EQUIPMENT_UNAVAILABLE", on_hand: 6 });
  await put("hold_work_order", { work_order: "WO-1", reason: "交班复核" });
  expect(await invoke("get_release_readiness", { work_order: "WO-ROLL" }, "MATERIAL_SHORTAGE")).toMatchObject({ ready: false });
  const held = await machine();
  expect(held).toMatchObject({ equipment_down: true, blocking: "WORK_ORDER_HELD", on_hand: 6 });
  await invoke("request_maintenance", { asset: "CNC-1", expected_cursor: held.cursor, idempotency_key: "repair" }, "maintenance_requested");
  expect(await api("advance_run", { max_events: 3 })).toMatchObject({ ok: true });
  expect(await machine()).toMatchObject({ equipment_down: false, blocking: "WORK_ORDER_HELD", on_hand: 6 });
  await put("resume_work_order", { work_order: "WO-1" });
  expect(await put("post_operation_report", { ...op, quantity: 6 }, "finish")).toMatchObject({ reported_quantity: 10, remaining: 0 });
  expect(await invoke("get_release_readiness", { work_order: "WO-ROLL" }, "MATERIAL_SHORTAGE")).toMatchObject({ ready: false });
});

test("P23-02 Continue events from the last read cursor", async ({ page, browser }) => {
  await page.goto("/scenarios");
  const status = page.getByRole("status");
  const button = (name) => page.getByRole("button", { name, exact: true });
  const active = page.getByLabel("当前运行");
  const offset = page.getByLabel("已读事件游标", { exact: true });
  await expect(offset).toBeDisabled();
  await button("加载场景").click();
  await page.getByLabel("已发布场景").selectOption("cnc@15");
  await page.getByLabel("随机种子").fill("42");
  const open = async () => {
    await button("打开场景").click();
    await expect(status).toContainText('"run_id"');
    return active.inputValue();
  };
  const read = async () => {
    await button("读取事件").click();
    await expect(status).toContainText('"events"');
    return JSON.parse(await status.textContent());
  };
  const firstRun = await open();
  await expect(offset).toHaveValue("0");
  await button("推进一个事件").click();
  await expect(status).toContainText('"event_cursor": 1');
  const firstPage = await read();
  expect(firstPage.events.map(event => event.cursor)).toEqual([1]);
  await expect(offset).toHaveValue("1");

  await button("推进一个事件").click();
  await expect(status).toContainText('"event_cursor": 2');
  const secondPage = await read();
  expect(secondPage.events.map(event => event.cursor)).toEqual([2]);
  await expect(offset).toHaveValue("2");
  expect((await read()).events).toEqual([]);

  const secondRun = await open();
  expect(secondRun).not.toBe(firstRun);
  await expect(offset).toHaveValue("0");
  expect((await read()).events).toEqual([]);
  await offset.fill("2");
  await button("读取事件").click();
  await expect(status).toContainText('"code": "INVALID_CURSOR"');
  await expect(offset).toHaveValue("2");
  await active.selectOption(firstRun);
  await expect(offset).toHaveValue("2");
  await active.selectOption(secondRun);
  await expect(offset).toHaveValue("0");
  await active.selectOption(firstRun);
  await button("关闭运行").click();
  await expect(status).toContainText('"closed": true');

  const other = await browser.newContext();
  try {
    const incoming = await other.newPage();
    await incoming.goto(page.url());
    await incoming.getByLabel("运行编号", { exact: true }).fill(firstRun);
    await incoming.getByRole("button", { name: "接续运行" }).click();
    const incomingStatus = incoming.getByRole("status");
    await expect(incomingStatus).toContainText('"closed": true');
    const incomingOffset = incoming.getByLabel("已读事件游标", { exact: true });
    await expect(incomingOffset).toHaveValue("0");
    await incomingOffset.fill(String(firstPage.event_cursor));
    await incomingOffset.press("Enter");
    await expect(incomingStatus).toContainText('"events"');
    expect(JSON.parse(await incomingStatus.textContent())).toEqual(secondPage);
    await expect(incomingOffset).toHaveValue("2");
  } finally {
    await other.close();
  }
});
