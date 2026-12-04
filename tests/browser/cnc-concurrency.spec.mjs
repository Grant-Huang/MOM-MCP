import { expect, test } from "@playwright/test";

test("P25-UI Reconcile competing CNC dispatches from two consoles", async ({ page, browser }) => {
  await page.goto("/scenarios");
  await page.getByRole("button", { name: "加载场景" }).click();
  await page.getByLabel("已发布场景").selectOption("cnc@13");
  await page.getByRole("button", { name: "打开场景" }).click();
  await expect(page.getByRole("status")).toContainText('"run_id"');
  const run_id = await page.getByLabel("当前运行").inputValue();
  const response = await page.request.post("/api/scenarios", { data: {
    name: "call_tool", arguments: { run_id, name: "release_work_orders", arguments: {
      work_orders: ["WO-1", "WO-2"], expected_cursor: 0, idempotency_key: "release",
    } },
  } });
  expect(response.ok()).toBeTruthy();
  expect(await response.json()).toMatchObject({ ok: true, cursor: 2 });

  const context = await browser.newContext();
  try {
    const peer = await context.newPage();
    await peer.goto(new URL("/scenarios", page.url()).href);
    await peer.getByLabel("运行编号").fill(run_id);
    await peer.getByRole("button", { name: "接续运行" }).click();
    await expect(peer.getByLabel("当前运行")).toHaveValue(run_id);
    const prepare = async (session, order) => {
      await session.getByLabel("搜索词").fill("dispatch");
      await session.getByRole("button", { name: "搜索工具" }).click();
      await session.getByLabel("匹配工具").selectOption("dispatch_operation");
      const args = { work_order: order, operation: "machining", work_center: "MACH-01",
        expected_cursor: 2, idempotency_key: order };
      await session.getByLabel("JSON 参数").fill(JSON.stringify(args));
      return args;
    };
    const orders = ["WO-1", "WO-2"];
    const consoles = [page, peer];
    const requests = await Promise.all(consoles.map((session, index) => prepare(session, orders[index])));
    const submit = async (session) => {
      await session.getByRole("button", { name: "调用工具" }).click();
      const status = session.getByRole("status");
      await expect(status).toContainText('"ok"');
      return JSON.parse(await status.textContent());
    };
    const results = await Promise.all(consoles.map(submit));
    const winner = results.findIndex(({ ok }) => ok);
    expect(winner).toBeGreaterThanOrEqual(0);
    const loser = 1 - winner;
    expect(results[winner]).toMatchObject({ ok: true, cursor: 3 });
    expect(results[loser]).toMatchObject({ ok: false, code: "VERSION_CONFLICT", cursor: 3 });
    const rejected = consoles[loser];
    await rejected.getByLabel("JSON 参数").fill(JSON.stringify({ ...requests[loser], expected_cursor: 3 }));
    expect(await submit(rejected)).toMatchObject({ ok: false, code: "RESOURCE_BUSY", occupied_by: orders[winner] });
    expect(await submit(consoles[winner])).toEqual(results[winner]);
  } finally {
    await context.close();
  }
});
