import { expect, test } from "@playwright/test";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

test("P16-08 Dispatch with the site settings pinned to each run", async ({ page }) => {
  const directory = await mkdtemp(join(tmpdir(), "mom-production-settings-"));
  const db = join(directory, "settings.sqlite3");
  const target = process.env.CARGO_TARGET_DIR || process.env.CARGO_BUILD_TARGET_DIR || "target";
  const binary = process.env.MOM_ACCEPTANCE_BINARY || resolve(target, "debug", "mom-mcp");
  const server = spawn(binary, [
    "web", "--port", "0", "--db", join(directory, "runs.sqlite3"),
    "--settings-site", "SITE-A", "--settings-db", db, "--settings-drafts",
    "--settings-activation-actor", "acceptance", "--production-site", "SITE-A",
    "--production-settings-db", db, "--production-start", "2026-03-08T07:59:00Z",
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
  } finally {
    lines.close();
    if (server.pid && server.exitCode === null && server.signalCode === null) {
      const exited = once(server, "exit");
      server.kill();
      await exited;
    }
    await rm(directory, { recursive: true, force: true });
  }
});
