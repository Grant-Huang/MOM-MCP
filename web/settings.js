const result = document.getElementById("result");
const draft = document.getElementById("draft");
const activationDraft = document.getElementById("activation-draft");
const activationFingerprint = document.getElementById("activation-fingerprint");
const structure = document.getElementById("site-structure");
let latestRequest = 0;
async function invoke(name, arguments_) {
  const request = ++latestRequest;
  structure.hidden = true;
  momUI.result(result, "正在读取操作结果", "info");
  try {
    const response = await fetch("/api/settings", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ name, arguments: arguments_ }),
    });
    const value = await response.json();
    if (request !== latestRequest) return;
    momUI.result(result, value.ok ? "操作完成" : "操作未成功", value.ok ? "success" : "error", value);
    if (name === "get_mes_settings" && value.ok) {
      showStructure(value.site_structure, "组织与工厂结构", value);
    }
    if (name === "preview_mes_settings_draft" && value.ok) {
      activationDraft.value = value.draft_id;
      activationFingerprint.value = value.candidate_fingerprint;
      if (value.site_structure) {
        showStructure(value.site_structure, "候选组织与工厂结构", value.proposed);
      }
    }
  } catch (error) {
    if (request === latestRequest) throw error;
  }
}
function workshopItem(name, centers) {
  const workshop = document.createElement("li");
  workshop.textContent = name;
  const list = document.createElement("ul");
  for (const center of centers) {
    const item = document.createElement("li");
    item.textContent = center.work_center + (center.active ? " · 启用" : " · 停用");
    list.append(item);
  }
  if (!centers.length) {
    const item = document.createElement("li");
    item.textContent = "暂无工作中心";
    list.append(item);
  }
  workshop.append(list);
  return workshop;
}
function on(id, handler) {
  document.getElementById(id).onclick = async () => {
    try {
      await handler();
    } catch (error) {
      const message = error instanceof SyntaxError ? "草稿参数必须是有效的 JSON" : "设置请求失败";
      momUI.result(result, message, "error");
    }
  };
}
function showStructure({ organization, plant }, title, settings) {
  document.getElementById("structure-title").textContent = title;
  document.getElementById("organization").textContent = organization.name + " · " + organization.organization_id;
  document.getElementById("plant").textContent = plant.name + " · " + plant.site_id;
  document.getElementById("default-item-unit").textContent = settings.default_item_unit ?? "未设置";
  document.getElementById("item-number-prefix").textContent = settings.item_number_prefix
    ? settings.item_number_prefix + "-000001"
    : "未设置";
  const receiptInspection = settings.default_receipt_inspection;
  document.getElementById("default-receipt-inspection").textContent = receiptInspection == null
    ? "未设置"
    : receiptInspection ? "需要检验" : "无需检验";
  document.getElementById("default-route-work-center").textContent = settings.default_route_work_center ?? "未设置";
  const workshops = plant.workshops.map(workshop =>
    workshopItem(workshop.name + " · " + workshop.workshop_id, workshop.work_centers));
  if (plant.unassigned_work_centers.length) {
    workshops.push(workshopItem("未归属车间", plant.unassigned_work_centers));
  }
  document.getElementById("workshops").replaceChildren(...workshops);
  structure.hidden = false;
}
on("read", () => invoke("get_mes_settings", {}));
function clearPreview() {
  latestRequest += 1;
  structure.hidden = true;
  activationDraft.value = "";
  activationFingerprint.value = "";
}
function saveDraft(tool) {
  clearPreview();
  return invoke(tool, JSON.parse(draft.value));
}
on("create", () => saveDraft("create_mes_settings_draft"));
on("import-template", () => saveDraft("import_mes_settings_template"));
on("validate", () => invoke("validate_mes_settings_draft", { draft_id: JSON.parse(draft.value).draft_id }));
on("preview", () => {
  clearPreview();
  return invoke("preview_mes_settings_draft", { draft_id: JSON.parse(draft.value).draft_id });
});
function changeDetails() {
  return {
    reason: document.getElementById("reason").value,
    idempotency_key: document.getElementById("change-key").value,
  };
}
on("activate", () => {
  if (!activationDraft.value || !activationFingerprint.value) {
    result.textContent = "请输入待启用草稿及其预览摘要";
    return;
  }
  return invoke("activate_mes_settings_draft", {
    ...changeDetails(),
    draft_id: activationDraft.value,
    candidate_fingerprint: activationFingerprint.value,
  });
});
on("restore", () => invoke("restore_mes_settings_version", {
  ...changeDetails(),
  expected_version: document.getElementById("expected-version").valueAsNumber,
  version: document.getElementById("restore-version").valueAsNumber,
}));
on("audit", () => invoke("list_mes_settings_changes", {
  after: document.getElementById("audit-after").valueAsNumber,
}));
