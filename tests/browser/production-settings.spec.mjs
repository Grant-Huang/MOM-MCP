import { expect, test } from "@playwright/test";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

async function withProductionBrowser(start, options, verify) {
  const directory = await mkdtemp(join(tmpdir(), "mom-production-settings-"));
  const db = join(directory, "settings.sqlite3");
  const target = process.env.CARGO_TARGET_DIR || process.env.CARGO_BUILD_TARGET_DIR || "target";
  const binary = process.env.MOM_ACCEPTANCE_BINARY || resolve(target, "debug", "mom-mcp");
  // These scenarios exercise the compatibility acceptance pages against production settings.
  const server = spawn(binary, [
    "web", "--acceptance-only", "--port", "0", "--db", join(directory, "runs.sqlite3"),
    "--settings-site", "SITE-A", "--settings-db", db, "--settings-drafts",
    "--settings-activation-actor", "acceptance", "--production-site", "SITE-A",
    "--production-settings-db", db, "--production-start", start, ...options,
  ], { stdio: ["ignore", "pipe", "pipe"] });
  const lines = createInterface({ input: server.stdout });
  let errors = "";
  server.stderr.setEncoding("utf8");
  server.stderr.on("data", (chunk) => { errors += chunk; });

  try {
    const origin = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("Web startup timed out")), 8_000);
      lines.on("line", (line) => {
        const prefix = "Serving acceptance environment at ";
        if (line.startsWith(prefix)) {
          clearTimeout(timer);
          resolve(line.slice(prefix.length));
        }
      });
      server.once("error", (error) => {
        clearTimeout(timer);
        reject(error);
      });
      server.once("exit", (code) => {
        clearTimeout(timer);
        reject(new Error(`Web exited (${code}): ${errors}`));
      });
    });
    await verify(origin);
  } finally {
    lines.close();
    if (server.pid && server.exitCode === null && server.signalCode === null) {
      const exited = once(server, "exit");
      server.kill();
      await exited;
    }
    await rm(directory, { recursive: true, force: true });
  }
}

test("P16-08 Dispatch with the site settings pinned to each run", async ({ page }) => {
  await withProductionBrowser("2026-03-08T07:59:00Z", [], async origin => {
    const call = async (path, name, args) => {
      const response = await page.request.post(origin + path, { data: { name, arguments: args } });
      expect(response.ok()).toBeTruthy();
      return response.json();
    };
    const scenarios = (name, args) => call("/api/scenarios", name, args);
    const settings = (name, args) => call("/api/settings", name, args);
    const status = page.getByRole("status");
    const openRun = async (version, load) => {
      if (load) {
        await page.goto(origin);
        await page.getByRole("link", { name: "打开场景验收台" }).click();
        await page.getByRole("button", { name: "加载场景" }).click();
        await expect(status).toContainText('"scenarios"');
        await page.getByLabel("已发布场景").selectOption("cnc@11");
      }
      await page.getByRole("button", { name: "打开场景" }).click();
      await expect(status).toContainText(`"settings_version": ${version}`);
      return await page.getByLabel("当前运行").inputValue();
    };
    const oldRun = await openRun(1, true);
    expect(await settings("create_mes_settings_draft", {
      draft_id: "NIGHT", base_version: 1, idempotency_key: "draft",
      work_centers: [{ work_center: "MACH-01", active: true }],
      shifts: [{ shift_id: "NIGHT", work_center: "MACH-01", start_local: "22:00", end_local: "06:00" }],
    })).toMatchObject({ ok: true });
    const preview = await settings("preview_mes_settings_draft", { draft_id: "NIGHT" });
    expect(await settings("activate_mes_settings_draft", {
      draft_id: "NIGHT", candidate_fingerprint: preview.candidate_fingerprint,
      idempotency_key: "activate", reason: "试行夜班",
    })).toMatchObject({ ok: true, active_version: 2 });
    const newRun = await openRun(2, false);
    expect(newRun).not.toBe(oldRun);
    await page.getByLabel("当前运行").selectOption(oldRun);
    await page.getByRole("button", { name: "查看运行" }).click();
    await expect(status).toContainText('"settings_version": 1');

    for (const run_id of [oldRun, newRun]) {
      expect(await scenarios("call_tool", { run_id, name: "release_work_orders",
        arguments: { work_orders: ["WO-1", "WO-2"], expected_cursor: 0, idempotency_key: "release" },
      })).toMatchObject({ ok: true, cursor: 2 });
    }
    const dispatch = (run_id) => scenarios("call_tool", { run_id, name: "dispatch_operation",
      arguments: { work_order: "WO-1", operation: "machining", work_center: "MACH-01", expected_cursor: 2, idempotency_key: "dispatch" },
    });
    expect(await dispatch(oldRun)).toMatchObject({ ok: false, code: "WORK_CENTER_OFF_SHIFT" });
    expect(await dispatch(newRun)).toMatchObject({ ok: true, cursor: 3 });
  });
});

test("P21-UI Continue CNC work across a shift gap", async ({ page, browser }) => {
  await withProductionBrowser("2026-01-15T23:58:00Z", ["--control-tools"], async origin => {
    const call = async (client, path, name, args) => {
      const response = await client.post(origin + path, { data: { name, arguments: args } });
      expect(response.ok()).toBeTruthy();
      return response.json();
    };
    const settings = (name, args) => call(page.request, "/api/settings", name, args);
    expect(await settings("create_mes_settings_draft", {
      draft_id: "HANDOFF", base_version: 1, idempotency_key: "draft",
      work_centers: ["MACH-01", "MACH-02"].map(work_center => ({ work_center, active: true })),
      shifts: ["MACH-01", "MACH-02"].flatMap(work_center => [
        { shift_id: `DAY-${work_center}`, work_center, start_local: "08:00", end_local: "16:00" },
        { shift_id: `EVENING-${work_center}`, work_center, start_local: "16:05", end_local: "23:00" },
      ]),
    })).toMatchObject({ ok: true });
    const preview = await settings("preview_mes_settings_draft", { draft_id: "HANDOFF" });
    expect(await settings("activate_mes_settings_draft", {
      draft_id: "HANDOFF", candidate_fingerprint: preview.candidate_fingerprint,
      idempotency_key: "activate", reason: "交接班次",
    })).toMatchObject({ ok: true, active_version: 2 });

    await page.goto(origin);
    await page.getByRole("link", { name: "打开场景验收台" }).click();
    const status = page.getByRole("status");
    await page.getByRole("button", { name: "加载场景" }).click();
    await expect(status).toContainText('"scenarios"');
    await page.getByLabel("已发布场景").selectOption("cnc@13");
    await page.getByRole("button", { name: "打开场景" }).click();
    await expect(status).toContainText('"settings_version": 2');
    const run_id = await page.getByLabel("当前运行").inputValue();
    const scenarios = (client, name, args = {}) => call(client, "/api/scenarios", name, { run_id, ...args });
    const business = (client, name, args = {}) => scenarios(client, "call_tool", { name, arguments: args });
    const shiftWrite = (client, name, args) => business(client, name, { operation: "machining", ...args });
    const day = page.request;
    expect(await business(day, "release_work_orders", {
      work_orders: ["WO-1", "WO-2"], expected_cursor: 0, idempotency_key: "release",
    })).toMatchObject({ ok: true, cursor: 2 });
    expect(await shiftWrite(day, "dispatch_operation", {
      work_order: "WO-1", work_center: "MACH-01", expected_cursor: 2, idempotency_key: "dispatch",
    })).toMatchObject({ ok: true, cursor: 3 });
    expect(await business(day, "issue_material", { work_order: "WO-1", batch: "LOT-1", idempotency_key: "issue" }))
      .toMatchObject({ ok: true, cursor: 4 });
    expect(await shiftWrite(day, "start_operation", { work_order: "WO-1", expected_cursor: 4, idempotency_key: "start" }))
      .toMatchObject({ ok: true, cursor: 5 });
    expect(await shiftWrite(day, "pause_operation", {
      work_order: "WO-1", reason: "换班交接", expected_cursor: 5, idempotency_key: "pause",
    })).toMatchObject({ ok: true, cursor: 6 });
    expect(await scenarios(day, "advance_run", { max_minutes: 2, max_events: 100 })).toMatchObject({ clock: 2 });
    const backlog = { work_order: "WO-2", work_center: "MACH-02", expected_cursor: 6, idempotency_key: "backlog" };
    expect(await shiftWrite(day, "dispatch_operation", backlog)).toMatchObject({ code: "WORK_CENTER_OFF_SHIFT" });

    const incoming = await browser.newContext();
    try {
      const evening = incoming.request;
      expect(await scenarios(evening, "get_run")).toMatchObject({ run_id, clock: 2, cursor: 6, settings_version: 2 });
      expect(await shiftWrite(evening, "get_operation", { work_order: "WO-1" }))
        .toMatchObject({ operation: { status: "paused", work_center: "MACH-01" } });
      expect(await business(evening, "list_dispatch_queue"))
        .toMatchObject({ operations: [{ work_order: "WO-2", status: "ready" }] });
      expect(await scenarios(evening, "advance_run", { max_minutes: 5, max_events: 100 })).toMatchObject({ clock: 7 });
      expect(await shiftWrite(evening, "dispatch_operation", backlog)).toMatchObject({ ok: true, cursor: 7 });
      expect(await shiftWrite(evening, "resume_operation", {
        work_order: "WO-1", expected_cursor: 7, idempotency_key: "resume",
      })).toMatchObject({ ok: true, cursor: 8 });
    } finally {
      await incoming.close();
    }
    await page.getByRole("button", { name: "查看运行" }).click();
    await expect(status).toContainText('"cursor": 8');
  });
});

test("P21-03 Read the work center handoff from the scenario console", async ({ page }) => {
  await withProductionBrowser("2026-01-15T23:58:00Z", [], async origin => {
    await page.goto(origin);
    await page.getByRole("link", { name: "打开场景验收台" }).click();
    const status = page.getByRole("status");
    await page.getByRole("button", { name: "加载场景" }).click();
    await expect(status).toContainText('"scenarios"');
    await page.getByLabel("已发布场景").selectOption("cnc@13");
    await page.getByRole("button", { name: "打开场景" }).click();
    await expect(status).toContainText('"settings_version": 1');
    const run_id = await page.getByLabel("当前运行").inputValue();
    const release = await page.request.post(origin + "/api/scenarios", { data: {
      name: "call_tool",
      arguments: { run_id, name: "release_work_order", arguments: {
        work_order: "WO-1", expected_cursor: 0, idempotency_key: "release",
      } },
    } });
    expect(await release.json()).toMatchObject({ ok: true, cursor: 1 });
    await page.getByLabel("搜索词").fill("交接");
    await page.getByLabel("操作类型").selectOption("read");
    await page.getByRole("button", { name: "搜索工具" }).click();
    await expect(status).toContainText('"name": "list_shift_handoff"');
    await page.getByLabel("匹配工具").selectOption("list_shift_handoff");
    await page.getByRole("button", { name: "查看工具契约" }).click();
    await expect(page.getByLabel("工具契约")).toContainText('"effect": "read"');
    await page.getByLabel("JSON 参数").fill('{"work_center":"MACH-01"}');
    await page.getByRole("button", { name: "调用工具" }).click();
    await expect(status).toContainText('"shift_id": "SHIFT-1"');
    expect(JSON.parse(await status.textContent())).toMatchObject({
      shift: { work_center: "MACH-01", local_time: "2026-01-15T15:58:00-08:00" },
      operations: [{ work_order: "WO-1", operation: "machining", status: "ready" }],
    });
  });
});

test("P22-UI Read the night shift on both sides of local midnight", async ({ page }) => {
  await withProductionBrowser("2026-01-16T07:58:00Z", ["--control-tools"], async origin => {
    const call = async (path, name, args) => {
      const response = await page.request.post(origin + path, { data: { name, arguments: args } });
      expect(response.ok()).toBeTruthy();
      return response.json();
    };
    const settings = (name, args) => call("/api/settings", name, args);
    expect(await settings("create_mes_settings_draft", {
      draft_id: "OVERNIGHT", base_version: 1, idempotency_key: "draft",
      work_centers: [{ work_center: "MACH-01", active: true }],
      shifts: [{ shift_id: "NIGHT", work_center: "MACH-01", start_local: "22:00", end_local: "06:00" }],
    })).toMatchObject({ ok: true });
    const preview = await settings("preview_mes_settings_draft", { draft_id: "OVERNIGHT" });
    expect(await settings("activate_mes_settings_draft", {
      draft_id: "OVERNIGHT", candidate_fingerprint: preview.candidate_fingerprint,
      idempotency_key: "activate", reason: "启用跨午夜夜班",
    })).toMatchObject({ ok: true, active_version: 2 });

    await page.goto(origin);
    await page.getByRole("link", { name: "打开场景验收台" }).click();
    const status = page.getByRole("status");
    await page.getByRole("button", { name: "加载场景" }).click();
    await expect(status).toContainText('"scenarios"');
    await page.getByLabel("已发布场景").selectOption("cnc@13");
    await page.getByRole("button", { name: "打开场景" }).click();
    await expect(status).toContainText('"settings_version": 2');
    const run_id = await page.getByLabel("当前运行").inputValue();
    const scenarios = (name, args = {}) => call("/api/scenarios", name, { run_id, ...args });
    expect(await scenarios("call_tool", { name: "release_work_order", arguments: {
      work_order: "WO-1", expected_cursor: 0, idempotency_key: "release",
    } })).toMatchObject({ ok: true, cursor: 1 });
    await page.getByLabel("搜索词").fill("交接");
    await page.getByRole("button", { name: "搜索工具" }).click();
    await expect(status).toContainText('"name": "list_shift_handoff"');
    await page.getByLabel("匹配工具").selectOption("list_shift_handoff");
    await page.getByLabel("JSON 参数").fill('{"work_center":"MACH-01"}');
    for (const [advance, clock, day, time, shift_id] of [
      [0, 0, "15", "23:58", "NIGHT"],
      [2, 2, "16", "00:00", "NIGHT"],
      [360, 362, "16", "06:00", null],
      [1080, 1442, "17", "00:00", "NIGHT"],
    ]) {
      if (advance) {
        expect(await scenarios("advance_run", { max_minutes: advance, max_events: 100 })).toMatchObject({ clock });
      }
      await page.getByRole("button", { name: "调用工具" }).click();
      const local_time = `2026-01-${day}T${time}:00-08:00`;
      await expect(status).toContainText(local_time);
      expect(JSON.parse(await status.textContent())).toMatchObject({
        run_id, settings_version: 2, shift: { shift_id, local_time },
        operations: [{ work_order: "WO-1", operation: "machining", status: "ready" }],
      });
    }
    await page.getByRole("button", { name: "查看运行" }).click();
    await expect(status).toContainText('"clock": 1442');
    expect(JSON.parse(await status.textContent())).toMatchObject({ run_id, cursor: 1 });
  });
});

test("P22-02 Rejoin a multi-day run from a fresh browser session", async ({ page, browser }) => {
  await withProductionBrowser("2026-01-16T07:58:00Z", ["--control-tools"], async origin => {
    await page.goto(origin);
    await page.getByRole("link", { name: "打开场景验收台" }).click();
    const status = page.getByRole("status");
    await page.getByRole("button", { name: "加载场景" }).click();
    await expect(status).toContainText('"scenarios"');
    await page.getByLabel("已发布场景").selectOption("cnc@13");
    await page.getByRole("button", { name: "打开场景" }).click();
    await expect(status).toContainText('"settings_version": 1');
    const run_id = await page.getByLabel("当前运行").inputValue();
    const scenarios = async (name, args = {}) => {
      const response = await page.request.post(origin + "/api/scenarios", { data: { name, arguments: { run_id, ...args } } });
      expect(response.ok()).toBeTruthy();
      return response.json();
    };
    expect(await scenarios("call_tool", { name: "release_work_order", arguments: {
      work_order: "WO-1", expected_cursor: 0, idempotency_key: "release",
    } })).toMatchObject({ ok: true, cursor: 1 });
    expect(await scenarios("advance_run", { max_minutes: 1442, max_events: 100 })).toMatchObject({ clock: 1442 });
    const delivered = await scenarios("read_events");
    expect(delivered.events.length).toBeGreaterThan(0);

    const nextSession = await browser.newContext();
    try {
      const incoming = await nextSession.newPage();
      await incoming.goto(page.url());
      const incomingStatus = incoming.getByRole("status");
      const input = incoming.getByLabel("运行编号", { exact: true });
      const resume = incoming.getByRole("button", { name: "接续运行" });
      const runs = incoming.getByLabel("当前运行");
      const search = incoming.getByRole("button", { name: "搜索工具" });

      await input.fill("0".repeat(32));
      await resume.click();
      await expect(incomingStatus).toContainText('"code": "RUN_NOT_FOUND"');
      await expect(runs).toBeDisabled();
      await input.fill(` ${run_id} `);
      await input.press("Enter");
      await expect(incomingStatus).toContainText('"clock": 1442');
      expect(JSON.parse(await incomingStatus.textContent())).toMatchObject({ run_id, clock: 1442, cursor: 1, closed: false });
      await expect(runs).toHaveValue(run_id);
      await expect(runs.locator("option")).toHaveCount(1);

      await incoming.getByLabel("搜索词").fill("交接");
      await search.click();
      await expect(incomingStatus).toContainText('"name": "list_shift_handoff"');
      const tool = incoming.getByLabel("匹配工具");
      await tool.selectOption("list_shift_handoff");
      await incoming.getByLabel("JSON 参数").fill('{"work_center":"MACH-01"}');
      await incoming.getByRole("button", { name: "调用工具" }).click();
      await expect(incomingStatus).toContainText("2026-01-17T00:00:00-08:00");
      expect(JSON.parse(await incomingStatus.textContent())).toMatchObject({
        operations: [{ work_order: "WO-1", status: "ready" }],
      });

      await input.fill("0".repeat(32));
      await resume.click();
      await expect(incomingStatus).toContainText('"code": "RUN_NOT_FOUND"');
      await expect(runs).toHaveValue(run_id);
      await expect(tool).toHaveValue("list_shift_handoff");
      await input.fill(run_id);
      await resume.click();
      await expect(incomingStatus).toContainText('"cursor": 1');
      await expect(runs.locator("option")).toHaveCount(1);
      await expect(tool.locator("option")).toHaveCount(0);

      expect(await scenarios("close_run")).toMatchObject({ closed: true });
      await incoming.getByRole("button", { name: "查看运行" }).click();
      await expect(incomingStatus).toContainText('"closed": true');
      await expect(search).toBeDisabled();
      await expect(incoming.getByRole("button", { name: "关闭运行" })).toBeDisabled();
      await incoming.getByRole("button", { name: "读取事件" }).click();
      await expect(incomingStatus).toContainText('"clock": 1442');
      expect(JSON.parse(await incomingStatus.textContent())).toEqual(delivered);
    } finally {
      await nextSession.close();
    }
  });
});

test("P24-UI Distinguish a live CNC order plan from new site settings", async ({ page }) => {
  await withProductionBrowser("2026-01-15T23:58:00Z", [], async origin => {
    const call = async (path, name, args = {}) => {
      const response = await page.request.post(origin + path, { data: { name, arguments: args } });
      expect(response.ok()).toBeTruthy();
      return response.json();
    };
    const settings = (name, args) => call("/api/settings", name, args);
    const tool = (run_id, name, args) => call("/api/scenarios", "call_tool", { run_id, name, arguments: args });
    const release = (run, order, expected_cursor) => tool(run, "release_work_order", {
      work_order: order, expected_cursor, idempotency_key: `release-${order}`,
    });
    const dispatch = (run) => tool(run, "dispatch_operation", {
      work_order: "WO-1", operation: "machining", work_center: "MACH-01", expected_cursor: 1, idempotency_key: "dispatch",
    });

    await page.goto(origin);
    await page.getByRole("link", { name: "打开场景验收台" }).click();
    const status = page.getByRole("status");
    const current = page.getByLabel("当前运行");
    await page.getByRole("button", { name: "加载场景" }).click();
    await page.getByLabel("已发布场景").selectOption("cnc@13");
    await page.getByRole("button", { name: "打开场景" }).click();
    await expect(status).toContainText('"settings_version": 1');
    const original = await current.inputValue();

    expect(await release(original, "WO-1", 0)).toMatchObject({ snapshot: { route_version: "route-1" } });
    expect(await dispatch(original)).toMatchObject({ ok: true, cursor: 2 });
    expect(await tool(original, "revise_route", {
      route_version: "route-2", work_centers: ["MACH-01", "ASM-02", "QA-01"], expected_cursor: 2, idempotency_key: "revise",
    })).toMatchObject({ ok: true, cursor: 3 });
    expect(await release(original, "WO-2", 3)).toMatchObject({
      snapshot: { route_version: "route-2", work_centers: ["MACH-01", "ASM-02", "QA-01"] },
    });
    expect(await settings("create_mes_settings_draft", {
      draft_id: "EVENING", base_version: 1, idempotency_key: "draft",
      work_centers: [{ work_center: "MACH-01", active: true }],
      shifts: [{ shift_id: "EVENING", work_center: "MACH-01", start_local: "18:00", end_local: "23:00" }],
    })).toMatchObject({ ok: true });
    const preview = await settings("preview_mes_settings_draft", { draft_id: "EVENING" });
    expect(await settings("activate_mes_settings_draft", {
      draft_id: "EVENING", candidate_fingerprint: preview.candidate_fingerprint, idempotency_key: "activate", reason: "变更班次",
    })).toMatchObject({ active_version: 2 });

    await page.getByRole("button", { name: "打开场景" }).click();
    await expect(status).toContainText('"settings_version": 2');
    const newer = await current.inputValue();
    expect(newer).not.toBe(original);
    expect(await release(newer, "WO-1", 0)).toMatchObject({ ok: true });
    expect(await dispatch(newer)).toMatchObject({ code: "WORK_CENTER_OFF_SHIFT", settings_version: 2 });

    await current.selectOption(original);
    await page.getByRole("button", { name: "查看运行" }).click();
    await expect(status).toContainText('"settings_version": 1');
    await page.getByLabel("搜索词").fill("get_work_order");
    await page.getByRole("button", { name: "搜索工具" }).click();
    await page.getByLabel("匹配工具").selectOption("get_work_order");
    for (const [work_order, route_version, assembly] of [
      ["WO-1", "route-1", "ASM-01"],
      ["WO-2", "route-2", "ASM-02"],
    ]) {
      await page.getByLabel("JSON 参数").fill(JSON.stringify({ work_order }));
      await page.getByRole("button", { name: "调用工具" }).click();
      await expect(status).toContainText(`"route_version": "${route_version}"`);
      expect(JSON.parse(await status.textContent())).toMatchObject({
        work_order, snapshot: { work_centers: ["MACH-01", assembly, "QA-01"] },
      });
    }
  });
});

test("P24-02 Show the selected run site and pinned settings version", async ({ page, browser }) => {
  const openRun = async (tab) => {
    await tab.getByRole("button", { name: "打开场景" }).click();
    await expect(tab.getByRole("status")).toContainText('"run_id"');
    return tab.getByLabel("当前运行").inputValue();
  };
  const load = async (tab) => {
    await tab.getByRole("button", { name: "加载场景" }).click();
    await tab.getByLabel("已发布场景").selectOption("cnc@13");
  };
  const readBinding = async (tab, version) => {
    const binding = tab.getByRole("region", { name: "运行设置", exact: true });
    await expect(binding).toBeVisible();
    await expect(binding.locator("#run-site")).toHaveText("SITE-A");
    await expect(binding.locator("#run-settings-version")).toHaveText(String(version));
  };

  await page.goto("/scenarios");
  await load(page);
  await openRun(page);
  await expect(page.getByRole("region", { name: "运行设置", exact: true })).toBeHidden();

  await withProductionBrowser("2026-01-15T23:58:00Z", [], async origin => {
    const settings = async (name, args) => {
      const response = await page.request.post(origin + "/api/settings", { data: { name, arguments: args } });
      expect(response.ok()).toBeTruthy();
      return response.json();
    };
    await page.goto(origin);
    await page.getByRole("link", { name: "打开场景验收台" }).click();
    await load(page);
    const first = await openRun(page);
    await readBinding(page, 1);
    expect(await settings("create_mes_settings_draft", {
      draft_id: "LATE", base_version: 1, idempotency_key: "draft",
      work_centers: [{ work_center: "MACH-01", active: true }],
      shifts: [{ shift_id: "LATE", work_center: "MACH-01", start_local: "18:00", end_local: "22:00" }],
    })).toMatchObject({ ok: true });
    const preview = await settings("preview_mes_settings_draft", { draft_id: "LATE" });
    expect(await settings("activate_mes_settings_draft", {
      draft_id: "LATE", candidate_fingerprint: preview.candidate_fingerprint,
      idempotency_key: "activate", reason: "变更生产班次",
    })).toMatchObject({ active_version: 2 });
    await page.getByRole("button", { name: "查看运行" }).click();
    await expect(page.getByRole("status")).toContainText('"settings_version": 1');
    await readBinding(page, 1);

    const later = await openRun(page);
    await readBinding(page, 2);
    expect(later).not.toBe(first);
    await page.getByLabel("当前运行").selectOption(first);
    await readBinding(page, 1);
    await page.getByLabel("运行编号", { exact: true }).fill("0".repeat(32));
    await page.getByRole("button", { name: "接续运行" }).click();
    await expect(page.getByRole("status")).toContainText('"code": "RUN_NOT_FOUND"');
    await readBinding(page, 1);
    await expect(page.getByLabel("当前运行")).toHaveValue(first);

    const next = await browser.newContext();
    try {
      const resumed = await next.newPage();
      await resumed.goto(page.url());
      await expect(resumed.getByRole("region", { name: "运行设置", exact: true })).toBeHidden();
      await resumed.getByLabel("运行编号", { exact: true }).fill(first);
      await resumed.getByRole("button", { name: "接续运行" }).click();
      await readBinding(resumed, 1);
      await expect(resumed.getByLabel("当前运行")).toHaveValue(first);
    } finally {
      await next.close();
    }
  });
});
