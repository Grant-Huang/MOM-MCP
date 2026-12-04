const result = document.getElementById("result");
const draft = document.getElementById("draft");
const activationDraft = document.getElementById("activation-draft");
const activationFingerprint = document.getElementById("activation-fingerprint");
async function invoke(name, arguments_) {
  const response = await fetch("/api/settings", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ name, arguments: arguments_ }),
  });
  const value = await response.json();
  result.textContent = JSON.stringify(value, null, 2);
  return value;
}
function on(id, handler) {
  document.getElementById(id).onclick = async () => {
    try {
      await handler();
    } catch (error) {
      result.textContent = error instanceof SyntaxError ? "草稿参数必须是有效的 JSON" : "设置请求失败";
    }
  };
}
on("read", () => invoke("get_mes_settings", {}));
on("create", () => invoke("create_mes_settings_draft", JSON.parse(draft.value)));
on("validate", () => invoke("validate_mes_settings_draft", { draft_id: JSON.parse(draft.value).draft_id }));
on("preview", async () => {
  activationDraft.value = "";
  activationFingerprint.value = "";
  const value = await invoke("preview_mes_settings_draft", { draft_id: JSON.parse(draft.value).draft_id });
  if (value.ok) {
    activationDraft.value = value.draft_id;
    activationFingerprint.value = value.candidate_fingerprint;
  }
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
