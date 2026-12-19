// Trusted navigation shows deployment facts and versioned sample definitions.
const main = document.getElementById("main");
const requested = new URLSearchParams(location.search).get("view");
const modeling = location.pathname === "/modeling";
const labels = {factory:"工厂结构", rules:"事件规则", templates:"场景模板", versions:"模型版本"};
const current = Object.hasOwn(labels, requested) ? requested : "factory";
const workspace = modeling ? "仿真建模" : "系统管理";

function text(tag, value) {
  const node = document.createElement(tag);
  node.textContent = value;
  return node;
}

function link(label, href) {
  const node = text("a", label);
  node.className = "secondary action-link";
  node.href = href;
  return node;
}

function section(title, ...content) {
  const node = document.createElement("section");
  node.className = "card stack";
  node.append(text("h2", title), ...content);
  return node;
}

function description(title, value) {
  return text("p", title + " · " + value);
}

async function read(path) {
  const response = await fetch(path, {cache:"no-store"});
  if (!response.ok) throw new Error(String(response.status));
  return response.json();
}

async function write(path, body) {
  const response = await fetch(path, {
    method: "POST",
    headers: {"content-type":"application/json", "x-mom-workbench":"1"},
    body: JSON.stringify(body),
  });
  const payload = await response.json();
  return {ok: response.ok, payload};
}

function field(label, name, value, type = "text") {
  const wrap = document.createElement("label");
  wrap.append(text("span", label));
  const input = document.createElement("input");
  input.name = name;
  input.id = name;
  input.type = type;
  input.value = value ?? "";
  input.setAttribute("aria-label", label);
  wrap.append(input);
  return wrap;
}

function check(label, name, checked) {
  const wrap = document.createElement("label");
  const input = document.createElement("input");
  input.type = "checkbox";
  input.name = name;
  input.id = name;
  input.checked = Boolean(checked);
  input.setAttribute("aria-label", label);
  wrap.append(input, text("span", label));
  return wrap;
}

function currentRules(form, baseline) {
  const number = name => Number(form.elements[name].value);
  return {
    baseline,
    scenario_id: form.elements.scenario_id.value.trim(),
    version: number("version"),
    title: form.elements.title.value.trim(),
    equipment: form.elements.equipment.checked,
    quality: form.elements.quality.checked,
    warehouse: form.elements.warehouse.checked,
    planning: form.elements.planning.checked,
    lean: form.elements.lean.checked,
    work_order_stages: form.elements.work_order_stages.checked,
    equipment_events: form.elements.equipment_events.checked,
    arrival_min_minutes: number("arrival_min_minutes"),
    arrival_max_minutes: number("arrival_max_minutes"),
    due_minute: number("due_minute"),
    machining_duration_minutes: number("machining_duration_minutes"),
    reject_every: number("reject_every"),
    rework_minutes: number("rework_minutes"),
    scrap_every: number("scrap_every"),
    item_id: form.elements.item_id.value.trim(),
    location: form.elements.location.value.trim(),
    count_minute: number("count_minute"),
    counted: form.elements.counted.value.trim(),
  };
}

function fillRules(form, rules, baseline) {
  const values = {
    scenario_id: baseline.scenario_id ?? "",
    version: baseline.version ?? 1,
    title: baseline.title ?? "",
    ...rules,
  };
  for (const [name, value] of Object.entries(values)) {
    const input = form.elements[name];
    if (!input) continue;
    if (input.type === "checkbox") input.checked = Boolean(value);
    else input.value = value ?? "";
  }
}

function showErrors(target, errors) {
  target.replaceChildren();
  if (!errors?.length) {
    target.append(text("p", "校验通过。可以保存草稿或注册新版本。"));
    return;
  }
  for (const error of errors) {
    target.append(text("p", `${error.field} · ${error.message} ${error.repair}`));
  }
}

async function versionsPage() {
  const catalog = await read("/api/modeling");
  const form = document.createElement("form");
  form.id = "modeling-rules";
  const baseline = document.createElement("select");
  baseline.id = "baseline";
  baseline.setAttribute("aria-label", "基线版本");
  for (const item of catalog.baselines) {
    const option = document.createElement("option");
    option.value = item.id;
    option.textContent = `${item.title} · ${item.kind === "complete" ? "五域模板" : "缺项模板"}`;
    baseline.append(option);
  }
  for (const item of catalog.versions) {
    const option = document.createElement("option");
    option.value = `version:${item.scenario_id}@${item.version}`;
    option.textContent = `${item.scenario_id} · 已注册版本 ${item.version}`;
    baseline.append(option);
  }
  const draftPick = document.createElement("select");
  draftPick.id = "saved-draft";
  draftPick.setAttribute("aria-label", "已保存草稿");
  draftPick.append(new Option("选择已保存草稿", ""));
  for (const item of catalog.drafts) {
    draftPick.append(new Option(`${item.draft_id} · ${item.scenario_id} · 版本 ${item.version}`, item.draft_id));
  }
  form.append(
    text("p", "选择工厂基线后，按设备、质量、仓库、计划和精益勾选需要生成的事实。校验由受信后端执行，注册新版本不会改变发布来源。"),
    baseline,
    field("新场景编号", "scenario_id", "wa-five-domain-edit"),
    field("新场景版本", "version", "1", "number"),
    field("场景标题", "title", "W-A 五域配置"),
    check("设备事实", "equipment", false),
    check("质量终检", "quality", false),
    check("仓库盘点", "warehouse", false),
    check("计划交期", "planning", false),
    check("精益阶段", "lean", false),
    check("工单阶段", "work_order_stages", false),
    check("设备事件", "equipment_events", false),
    field("到达最小分钟", "arrival_min_minutes", "", "number"),
    field("到达最大分钟", "arrival_max_minutes", "", "number"),
    field("交期分钟", "due_minute", "", "number"),
    field("加工时长分钟", "machining_duration_minutes", "", "number"),
    field("终检拒收间隔", "reject_every", "", "number"),
    field("返工时长分钟", "rework_minutes", "", "number"),
    field("报废间隔", "scrap_every", "", "number"),
    field("库存物料", "item_id", ""),
    field("库位", "location", ""),
    field("盘点分钟", "count_minute", "", "number"),
    field("盘点数量", "counted", ""),
    field("草稿编号", "draft_id", "draft-a"),
    draftPick,
  );
  const status = text("div", "");
  status.id = "modeling-status";
  status.setAttribute("role", "status");
  const applyBaseline = () => {
    const selected = catalog.baselines.find(item => item.id === baseline.value);
    if (selected) fillRules(form, selected.rules, {scenario_id: selected.id === "wa-cnc" ? "wa-cnc-edit" : "wa-five-domain-edit", version: 1, title: selected.title});
  };
  baseline.addEventListener("change", applyBaseline);
  applyBaseline();
  const button = (label, handler) => {
    const node = text("button", label);
    node.type = "button";
    node.className = "secondary";
    node.addEventListener("click", handler);
    return node;
  };
  const validate = button("校验生成规则", async () => {
    const result = await write("/api/modeling/validate", currentRules(form, baseline.value));
    showErrors(status, result.payload.errors);
  });
  const save = button("保存草稿", async () => {
    const result = await write("/api/modeling/drafts", {
      draft_id: form.elements.draft_id.value.trim(),
      rules: currentRules(form, baseline.value),
    });
    showErrors(status, result.ok ? [] : result.payload.errors);
    if (result.ok) status.append(text("p", `已保存草稿 ${result.payload.draft_id}`));
  });
  const compare = button("对比草稿 A/B", async () => {
    const result = await write("/api/modeling/compare", {left: "draft-a", right: "draft-b"});
    status.replaceChildren(text("p", result.payload.changes?.length
      ? result.payload.changes.map(change => change.field).join("、")
      : "两份草稿没有差异。"));
  });
  const publish = button("注册新版本", async () => {
    const result = await write("/api/modeling/publish", {draft_id: form.elements.draft_id.value.trim()});
    status.replaceChildren(text("p", result.ok
      ? `已注册 ${result.payload.scenario_id} 版本 ${result.payload.version}。发布来源未改变。`
      : (result.payload.code ?? "注册被拒绝")));
  });
  draftPick.addEventListener("change", async () => {
    if (!draftPick.value) return;
    const saved = await read(`/api/modeling/drafts/${draftPick.value}`);
    baseline.value = saved.rules.baseline;
    fillRules(form, saved.rules, saved.rules);
    form.elements.draft_id.value = saved.draft_id;
    status.replaceChildren(text("p", `已重新打开草稿 ${saved.draft_id}`));
  });
  form.append(validate, save, compare, publish, status);
  const registered = catalog.versions.map(item => description(item.scenario_id, `版本 ${item.version}`));
  return [section("五域生成规则", form), section("已注册模型版本", ...registered)];
}

function modelPage(deployment) {
  const model = deployment.model;
  if (current === "rules") {
    const rules = model.rules.map(rule => description(
      rule.event === "work_order_arrival" ? "工单到达" : rule.event,
      `${rule.delay.min_minutes} 至 ${rule.delay.max_minutes} 分钟`));
    return [section("W-A 样例事件规则", ...rules, link("查看仿真调试", "/#des"))];
  }
  if (current === "templates") {
    const templates = deployment.templates ?? [{
      scenario_id: model.scenario_id, version: model.scenario_version,
      title: model.title, download: "/modeling/template.json",
    }];
    const select = document.createElement("select");
    select.id = "scenario-template";
    select.setAttribute("aria-label", "场景模板");
    for (const item of templates) {
      const option = document.createElement("option");
      option.value = item.scenario_id;
      option.textContent = `${item.title} · 版本 ${item.version}`;
      select.append(option);
    }
    const summary = text("p", "");
    const download = link("下载所选模板", templates[0].download);
    const show = () => {
      const item = templates.find(entry => entry.scenario_id === select.value) ?? templates[0];
      summary.textContent = `${item.title} · ${item.scenario_id} · 版本 ${item.version}`;
      download.href = item.download;
    };
    select.addEventListener("change", show);
    show();
    const label = text("label", "选择带版本的场景模板");
    label.htmlFor = "scenario-template";
    return [section("内置场景模板", label, select, summary,
      text("p", "五域模板已包含工艺设备、工单到达与交期、班次产能、自动终检和返工、工单阶段以及库存收发与盘点。下载后按受信命令生成、注册、推进和绑定，不必改业务库。"),
      download, link("查看场景注册步骤", "/README.md#p1-场景工具"))];
  }
  if (current === "versions") {
    return [];
  }
  return [section(model.title, description("车间", model.flow.workshops.join("、")),
    description("工作中心", model.flow.work_centers.map(center => center.id).join("、")),
    description("登记设备", model.flow.devices.length + " 台"),
    link("使用场景模板", "/modeling?view=templates"),
    deployment.settings
      ? link("查看站点设置", "/settings")
      : text("p", "本站点设置未启用。需要管理配置时，请由部署人员为本机服务指定获准站点。"))];
}

function modelContext(model) {
  const bar = document.createElement("aside");
  bar.className = "scope-bar";
  bar.setAttribute("aria-label", "当前上下文");
  const line = document.createElement("div");
  line.className = "scope-line";
  const environment = text("span", "内置模拟");
  environment.className = "scope-env simulated";
  line.append(environment, text("span", `${model.title} · 场景版本 ${model.scenario_version}`));
  const evidence = document.createElement("details");
  evidence.append(text("summary", "来源与证据"),
    text("p", `内置场景 ${model.scenario_id} · 模型版本 ${model.version} · 尚无运行时钟。`),
    link("核对独立发布范围", "/#mcp"));
  bar.append(line,evidence);
  return bar;
}

async function render() {
  document.title = "MOM-MCP · " + (modeling ? labels[current] : workspace);
  momUI.navigation(modeling ? current : "system", modeling ? "modeling" : "system",
    modeling ? workspace + " / " + labels[current] : workspace);
  main.replaceChildren(text("h1", modeling ? labels[current] : workspace));
  if (!modeling) {
    main.append(section("高级验收", text("p", "受信操作者可检查工具发现、调用与原始响应。"),
      link("打开接入验收台", "/acceptance"), link("打开场景验收台", "/scenarios")));
    return;
  }
  const loading = text("p", "正在读取有效配置。");
  loading.setAttribute("role", "status");
  main.append(loading);
  try {
    const deployment = await read("/api/workspaces");
    if (current === "versions") {
      loading.replaceWith(modelContext(deployment.model), ...(await versionsPage()));
      return;
    }
    loading.replaceWith(modelContext(deployment.model), ...modelPage(deployment));
  } catch {
    loading.textContent = "暂时无法读取模型。请检查本机服务并重试。";
    const retry = text("button", "重试");
    retry.type = "button";
    retry.className = "secondary";
    retry.addEventListener("click", render);
    main.append(retry);
  }
}

render();
