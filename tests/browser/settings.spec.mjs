import { expect, test } from "@playwright/test";

test("P16-UI Read site settings outside the production gateway", async ({ page }) => {
  await page.goto("/settings");
  await page.getByRole("button", { name: "读取工作中心与班次" }).click();
  await expect(page.getByRole("status")).toContainText('"site_id": "SITE-A"');
  const settings = JSON.parse(await page.getByRole("status").textContent());
  expect(settings.active_version).toBe(1);
  expect(settings.shifts[0].work_center).toBe("MACH-01");
  const request = { data: { name: "get_mes_settings", arguments: {} } };
  const denied = await page.request.post("/api/scenarios", request);
  expect(denied.status()).toBe(400);
  expect((await denied.json()).code).toBe("UNKNOWN_TOOL");
  request.data.arguments = { site_id: "SITE-B" };
  const forged = await page.request.post("/api/settings", request);
  expect((await forged.json()).code).toBe("INVALID_ARGUMENT");
});

test("P16-03 Preview a night shift without activating it", async ({ page }) => {
  await page.goto("/settings");
  const status = page.getByRole("status");
  await page.getByLabel("草稿参数").fill(JSON.stringify({
    draft_id: "NIGHT", base_version: 1, idempotency_key: "night",
    work_centers: [{ work_center: "MACH-01", active: true }],
    shifts: [{ shift_id: "NIGHT", work_center: "MACH-01", start_local: "22:00", end_local: "06:00" }],
  }));
  await page.getByRole("button", { name: "保存草稿" }).click();
  await expect(status).toContainText('"draft_id": "NIGHT"');
  await page.getByRole("button", { name: "校验草稿" }).click();
  await expect(status).toContainText('"valid": true');
  await page.getByRole("button", { name: "预览影响" }).click();
  await expect(status).toContainText('"existing_runs_affected": false');
  await expect(status).toContainText('"start_local": "22:00"');
  await page.getByRole("button", { name: "读取工作中心与班次" }).click();
  await expect(status).toContainText('"start_local": "08:00"');
  await expect(status).toContainText('"active_version": 1');
});

test("P16-06 Activate a night shift and restore its previous settings", async ({ page }) => {
  await page.goto("/settings");
  const status = page.getByRole("status");
  await page.getByLabel("草稿参数").fill(JSON.stringify({
    draft_id: "LIVE-NIGHT", base_version: 1, idempotency_key: "live-night",
    work_centers: [{ work_center: "MACH-01", active: true }],
    shifts: [{ shift_id: "LIVE-NIGHT", work_center: "MACH-01", start_local: "22:00", end_local: "06:00" }],
  }));
  await page.getByRole("button", { name: "保存草稿" }).click();
  await expect(status).toContainText('"draft_id": "LIVE-NIGHT"');
  await page.getByRole("button", { name: "预览影响" }).click();
  await expect(status).toContainText('"candidate_fingerprint"');
  await page.getByLabel("变更原因").fill("启用夜班");
  await page.getByLabel("幂等键").fill("activate-live-night");
  await page.getByRole("button", { name: "启用已预览设置" }).click();
  await expect(status).toContainText('"active_version": 2');
  await page.getByRole("button", { name: "读取工作中心与班次" }).click();
  await expect(status).toContainText('"start_local": "22:00"');
  await page.getByLabel("变更原因").fill("恢复原班次");
  await page.getByLabel("幂等键").fill("restore-day");
  await page.getByLabel("预期当前版本").fill("2");
  await page.getByLabel("回退目标版本").fill("1");
  await page.getByRole("button", { name: "回退到历史版本" }).click();
  await expect(status).toContainText('"active_version": 3');
  await page.getByRole("button", { name: "读取工作中心与班次" }).click();
  await expect(status).toContainText('"start_local": "08:00"');
  await page.getByRole("button", { name: "查询变更记录" }).click();
  await expect(status).toContainText('"changes"');
  const { changes } = JSON.parse(await status.textContent());
  expect(changes.map(change => [change.change, change.actor, change.active_version])).toEqual([
    ["activation", "acceptance", 2], ["restore", "acceptance", 3],
  ]);
  const request = { data: { name: "activate_mes_settings_draft", arguments: {} } };
  const denied = await page.request.post("/api/scenarios", request);
  expect(denied.status()).toBe(400);
  expect((await denied.json()).code).toBe("UNKNOWN_TOOL");
  const remoteHost = await page.request.post("/api/settings", {
    ...request,
    headers: { host: "remote.example" },
  });
  expect(remoteHost.status()).toBe(403);
  expect((await remoteHost.json()).code).toBe("SETTINGS_ACCESS_DENIED");
});

test("P17-UI Read the organization and workshops for the bound site", async ({ page }) => {
  await page.goto("/settings");
  const structure = page.getByRole("region", { name: "组织与工厂结构" });
  await page.getByRole("button", { name: "读取工作中心与班次" }).click();
  await expect(structure).toBeVisible();
  await expect(structure.getByText("西区制造运营 · ORG-A", { exact: true })).toBeVisible();
  await expect(structure.getByText("温哥华工厂 · SITE-A", { exact: true })).toBeVisible();
  const workshops = structure.getByRole("list", { name: "工厂车间" });
  await expect(workshops).toContainText("机加工车间");
  await expect(workshops.getByText("MACH-01 · 启用", { exact: true })).toBeVisible();
  await expect(workshops).toContainText("质量检验车间");
  await expect(structure).not.toContainText("上海工厂");

  const response = await page.request.post("/api/settings", {
    data: { name: "get_mes_settings", arguments: { site_id: "SITE-B" } },
  });
  expect(await response.json()).toEqual({ ok: false, code: "INVALID_ARGUMENT" });
});

test("P17-02 Keep the activation fields aligned with the latest preview", async ({ page }) => {
  await page.addInitScript(() => {
    const fetch = window.fetch;
    window.fetch = async (...args) => {
      const response = await fetch(...args);
      const read = response.json.bind(response);
      response.json = async () => {
        const value = await read();
        if (value.draft_id === "FIRST" || value.draft_id === "PENDING") {
          // Signal after the page has processed this response's promise callbacks.
          setTimeout(() => { document.documentElement.dataset.previewRead = value.draft_id; }, 0);
        }
        return value;
      };
      return response;
    };
  });
  let releaseFirst;
  const firstResponse = new Promise(resolve => { releaseFirst = resolve; });
  let releasePending;
  const pendingResponse = new Promise(resolve => { releasePending = resolve; });
  const fingerprint = { FIRST: "a".repeat(64), SECOND: "b".repeat(64), PENDING: "c".repeat(64) };
  await page.route("**/api/settings", async route => {
    const { name, arguments: args } = route.request().postDataJSON();
    if (name !== "preview_mes_settings_draft") return route.fallback();
    if (args.draft_id === "FIRST") await firstResponse;
    if (args.draft_id === "PENDING") await pendingResponse;
    return route.fulfill({
      json: { ok: true, draft_id: args.draft_id, candidate_fingerprint: fingerprint[args.draft_id] },
    });
  });
  try {
    await page.goto("/settings");
    const draft = page.getByLabel("草稿参数");
    const preview = page.getByRole("button", { name: "预览影响" });
    await draft.fill('{"draft_id":"FIRST"}');
    const first = page.waitForRequest(request => request.url().endsWith("/api/settings") &&
      request.postDataJSON().arguments.draft_id === "FIRST");
    await preview.click();
    await first;
    await draft.fill('{"draft_id":"SECOND"}');
    await preview.click();
    await expect(page.getByRole("status")).toContainText('"draft_id": "SECOND"');
    releaseFirst();
    await expect(page.locator("html")).toHaveAttribute("data-preview-read", "FIRST");
    await expect(page.getByRole("status")).toContainText('"draft_id": "SECOND"');
    await expect(page.getByLabel("待启用草稿")).toHaveValue("SECOND");
    await expect(page.getByLabel("预览摘要")).toHaveValue(fingerprint.SECOND);

    await draft.fill('{"draft_id":"PENDING"}');
    const pending = page.waitForRequest(request => request.url().endsWith("/api/settings") &&
      request.postDataJSON().arguments.draft_id === "PENDING");
    await preview.click();
    await pending;
    await draft.fill("{");
    await page.getByRole("button", { name: "导入模板为草稿" }).click();
    releasePending();
    await expect(page.locator("html")).toHaveAttribute("data-preview-read", "PENDING");
    await expect(page.getByRole("status")).toHaveText("草稿参数必须是有效的 JSON");
    await expect(page.getByLabel("待启用草稿")).toHaveValue("");
    await expect(page.getByLabel("预览摘要")).toHaveValue("");
  } finally {
    releaseFirst();
    releasePending();
  }
});

test("P17-04 Preview and activate a work center workshop change", async ({ page }) => {
  await page.goto("/settings");
  const status = page.getByRole("status");
  const read = page.getByRole("button", { name: "读取工作中心与班次" });
  await read.click();
  await expect(status).toContainText('"site_structure"');
  const before = JSON.parse(await status.textContent());
  const active = page.getByRole("region", { name: "组织与工厂结构", exact: true });
  const shop = (region, name) => region.locator("#workshops > li").filter({ hasText: name });
  await expect(shop(active, "机加工车间")).toContainText("MACH-01");
  const draft = {
    draft_id: `MOVE-${before.active_version}`,
    base_version: before.active_version,
    idempotency_key: `workshop-draft-${before.active_version}`,
    work_centers: before.work_centers,
    shifts: before.shifts,
    workshop_assignments: { "MACH-01": "SHOP-A-ASSEMBLY" },
  };
  await page.getByLabel("草稿参数").fill(JSON.stringify(draft));
  await page.getByRole("button", { name: "保存草稿" }).click();
  await expect(status).toContainText(`"draft_id": "${draft.draft_id}"`);
  await page.getByRole("button", { name: "预览影响" }).click();
  const proposed = page.getByRole("region", { name: "候选组织与工厂结构", exact: true });
  await expect(shop(proposed, "装配车间")).toContainText("MACH-01");
  await expect(shop(proposed, "机加工车间")).not.toContainText("MACH-01");
  await expect(active).toBeHidden();

  await page.getByLabel("变更原因").fill("调整工作中心归属");
  await page.getByLabel("幂等键").fill(`workshop-activate-${before.active_version}`);
  await page.getByRole("button", { name: "启用已预览设置" }).click();
  await expect(status).toContainText(`"active_version": ${before.active_version + 1}`);
  await read.click();
  await expect(shop(active, "装配车间")).toContainText("MACH-01");
  await expect(shop(active, "机加工车间")).not.toContainText("MACH-01");
});

test("P18-UI Preview and activate a default material unit", async ({ page }) => {
  await page.goto("/settings");
  const status = page.getByRole("status");
  const read = page.getByRole("button", { name: "读取工作中心与班次" });
  const active = page.getByRole("region", { name: "组织与工厂结构", exact: true });
  await read.click();
  await expect(active.locator("#default-item-unit")).toHaveText("未设置");
  const before = JSON.parse(await status.textContent());
  const draft = {
    draft_id: `UNIT-${before.active_version}`,
    base_version: before.active_version,
    idempotency_key: `unit-draft-${before.active_version}`,
    work_centers: before.work_centers,
    shifts: before.shifts,
    default_item_unit: "kg",
  };
  await page.getByLabel("草稿参数").fill(JSON.stringify(draft));
  await page.getByRole("button", { name: "保存草稿" }).click();
  await expect(status).toContainText(`"draft_id": "${draft.draft_id}"`);
  await page.getByRole("button", { name: "预览影响" }).click();
  const proposed = page.getByRole("region", { name: "候选组织与工厂结构", exact: true });
  await expect(proposed.locator("#default-item-unit")).toHaveText("kg");
  await page.getByLabel("变更原因").fill("配置重量单位");
  await page.getByLabel("幂等键").fill(`unit-activate-${before.active_version}`);
  await page.getByRole("button", { name: "启用已预览设置" }).click();
  await expect(status).toContainText(`"active_version": ${before.active_version + 1}`);
  await read.click();
  await expect(active.locator("#default-item-unit")).toHaveText("kg");
});

test("P18-03 Preview and activate an automatic material numbering prefix", async ({ page }) => {
  await page.goto("/settings");
  const status = page.getByRole("status");
  const read = page.getByRole("button", { name: "读取工作中心与班次" });
  const active = page.getByRole("region", { name: "组织与工厂结构", exact: true });
  await read.click();
  await expect(active.locator("#item-number-prefix")).toHaveText("未设置");
  const before = JSON.parse(await status.textContent());
  const draft = {
    draft_id: `PREFIX-${before.active_version}`,
    base_version: before.active_version,
    idempotency_key: `prefix-draft-${before.active_version}`,
    work_centers: before.work_centers,
    shifts: before.shifts,
    item_number_prefix: "MAT",
  };
  await page.getByLabel("草稿参数").fill(JSON.stringify(draft));
  await page.getByRole("button", { name: "保存草稿" }).click();
  await expect(status).toContainText(`"draft_id": "${draft.draft_id}"`);
  await page.getByRole("button", { name: "预览影响" }).click();
  const proposed = page.getByRole("region", { name: "候选组织与工厂结构", exact: true });
  await expect(proposed.locator("#item-number-prefix")).toHaveText("MAT-000001");
  await page.getByLabel("变更原因").fill("设置物料编号前缀");
  await page.getByLabel("幂等键").fill(`prefix-activate-${before.active_version}`);
  await page.getByRole("button", { name: "启用已预览设置" }).click();
  await expect(status).toContainText(`"active_version": ${before.active_version + 1}`);
  await read.click();
  await expect(active.locator("#item-number-prefix")).toHaveText("MAT-000001");
});

test("P19-UI Preview and activate a default receipt inspection policy", async ({ page }) => {
  await page.goto("/settings");
  const status = page.getByRole("status");
  const read = page.getByRole("button", { name: "读取工作中心与班次" });
  const active = page.getByRole("region", { name: "组织与工厂结构", exact: true });
  const proposed = page.getByRole("region", { name: "候选组织与工厂结构", exact: true });
  await read.click();
  await expect(active.getByText("收货检验默认值", { exact: true })).toBeVisible();
  const before = JSON.parse(await status.textContent());
  const draft = {
    draft_id: `INSPECTION-${before.active_version}`,
    base_version: before.active_version,
    idempotency_key: `inspection-draft-${before.active_version}`,
    work_centers: before.work_centers,
    shifts: before.shifts,
    default_receipt_inspection: false,
  };
  await page.getByLabel("草稿参数").fill(JSON.stringify(draft));
  await page.getByRole("button", { name: "保存草稿" }).click();
  await expect(status).toContainText(`"draft_id": "${draft.draft_id}"`);
  await page.getByRole("button", { name: "预览影响" }).click();
  await expect(proposed.getByText("无需检验", { exact: true })).toBeVisible();
  await page.getByLabel("变更原因").fill("配置默认收货检验");
  await page.getByLabel("幂等键").fill(`inspection-activate-${before.active_version}`);
  await page.getByRole("button", { name: "启用已预览设置" }).click();
  await expect(status).toContainText(`"active_version": ${before.active_version + 1}`);
  await read.click();
  await expect(active.getByText("无需检验", { exact: true })).toBeVisible();
});

test("P19-03 Preview and activate a default route work center", async ({ page }) => {
  await page.goto("/settings");
  const status = page.getByRole("status");
  const read = page.getByRole("button", { name: "读取工作中心与班次" });
  const active = page.getByRole("region", { name: "组织与工厂结构", exact: true });
  const proposed = page.getByRole("region", { name: "候选组织与工厂结构", exact: true });
  await read.click();
  await expect(active.locator("#default-route-work-center")).toHaveText("未设置");
  const before = JSON.parse(await status.textContent());
  const center = before.work_centers.find(entry => entry.active).work_center;
  const draft = {
    draft_id: `ROUTE-DEFAULT-${before.active_version}`,
    base_version: before.active_version,
    idempotency_key: `route-draft-${before.active_version}`,
    work_centers: before.work_centers,
    shifts: before.shifts,
    default_route_work_center: center,
  };
  await page.getByLabel("草稿参数").fill(JSON.stringify(draft));
  await page.getByRole("button", { name: "保存草稿" }).click();
  await expect(status).toContainText(`"draft_id": "${draft.draft_id}"`);
  await page.getByRole("button", { name: "预览影响" }).click();
  await expect(proposed.locator("#default-route-work-center")).toHaveText(center);
  await page.getByLabel("变更原因").fill("配置工艺默认工作中心");
  await page.getByLabel("幂等键").fill(`route-activate-${before.active_version}`);
  await page.getByRole("button", { name: "启用已预览设置" }).click();
  await expect(status).toContainText(`"active_version": ${before.active_version + 1}`);
  await read.click();
  await expect(active.locator("#default-route-work-center")).toHaveText(center);
});

test("P20-UI Import preview and apply a site settings template", async ({ page }) => {
  await page.goto("/settings");
  const status = page.getByRole("status");
  const read = page.getByRole("button", { name: "读取工作中心与班次" });
  const active = page.getByRole("region", { name: "组织与工厂结构", exact: true });
  const proposed = page.getByRole("region", { name: "候选组织与工厂结构", exact: true });
  await read.click();
  await expect(active.locator("#item-number-prefix")).toBeVisible();
  const before = JSON.parse(await status.textContent());
  const request = {
    draft_id: `TEMPLATE-${before.active_version}`,
    base_version: before.active_version,
    idempotency_key: `template-import-${before.active_version}`,
    template: {
      format_version: 1,
      settings: {
        work_centers: before.work_centers,
        shifts: before.shifts,
        item_number_prefix: "STOCK",
        default_receipt_inspection: true,
      },
    },
  };
  await page.getByLabel("草稿参数").fill(JSON.stringify(request));
  await page.getByRole("button", { name: "导入模板为草稿" }).click();
  await expect(status).toContainText(`"draft_id": "${request.draft_id}"`);
  await page.getByRole("button", { name: "预览影响" }).click();
  await expect(proposed.locator("#item-number-prefix")).toHaveText("STOCK-000001");
  await expect(proposed.locator("#default-receipt-inspection")).toHaveText("需要检验");
  request.draft_id += "-REVISED";
  request.idempotency_key += "-revised";
  request.template.settings.item_number_prefix = "RECV";
  await page.getByLabel("草稿参数").fill(JSON.stringify(request));
  await page.getByRole("button", { name: "导入模板为草稿" }).click();
  await expect(status).toContainText(`"draft_id": "${request.draft_id}"`);
  await expect(page.getByLabel("待启用草稿")).toHaveValue("");
  await expect(page.getByLabel("预览摘要")).toHaveValue("");
  await page.getByRole("button", { name: "预览影响" }).click();
  await expect(proposed.locator("#item-number-prefix")).toHaveText("RECV-000001");
  await page.getByLabel("变更原因").fill("应用收货配置模板");
  await page.getByLabel("幂等键").fill(`template-apply-${before.active_version}`);
  await page.getByRole("button", { name: "启用已预览设置" }).click();
  await expect(status).toContainText(`"active_version": ${before.active_version + 1}`);
  await read.click();
  await expect(active.locator("#item-number-prefix")).toHaveText("RECV-000001");
  await expect(active.locator("#default-receipt-inspection")).toHaveText("需要检验");
});
