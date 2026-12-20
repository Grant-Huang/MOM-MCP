const form = document.querySelector("#lab-form");
const selection = document.querySelector("#lab-selection");
const status = document.querySelector("#lab-status");
const preview = document.querySelector("#lab-preview");
const detail = document.querySelector("#lab-detail");
const createButton = document.querySelector("#lab-create");
let pending;
let timer;
let busy = false;
let inputRevision = 0;

const errors = {
  SITE_NOT_AUTHORIZED: "此实例未授权所选工厂。",
  SETTINGS_VERSION_NOT_FOUND: "找不到所选的已发布设置版本。",
  SCENARIO_SETTINGS_INCOMPATIBLE: "所选版本缺少场景要求的启用工作中心。",
  INVALID_STOCK_INTERVENTION: "干预库存必须在允许范围内，并与场景默认库存不同。",
  SCENARIO_NOT_AVAILABLE: "当前实验室未启用所选场景。",
  PREFLIGHT_BLOCKED: "完整方案仍有缺失前提。请回到建模补配置，或改为接受部分覆盖。",
  STALE_PREVIEW: "预览已过期。请按当前版本、时长和覆盖方式重新预览。",
  INVALID_TIME_WINDOW: "仿真时长超出允许范围。",
  INVALID_EXPERIMENT_NAME: "请输入有效的实验名称。",
  EXPERIMENT_ARCHIVED: "该实验已归档。",
  MODEL_VERSION_UNAVAILABLE: "当前实例缺少该实验冻结的模型版本。",
  EXPERIMENT_STATE_CONFLICT: "当前实验或任务状态不允许此操作。",
  RUN_NOT_STARTED: "运行未启动。请等待当前任务完成后重试。",
};

const groups = {baseline:"基准组", intervention:"干预组"};
const phases = {
  preparing:"正在准备", advancing:"正在推进", reconciling:"正在对账",
  accepted:"已验收", failed:"失败", interrupted:"已中断",
};
const metrics = {
  orders:"工单数", good:"良品", failed:"首检失败", firstPass:"首检通过率",
  shortages:"缺料项", stockOpening:"期初库存", stockReceived:"收货", stockConsumed:"领用",
  stockClosing:"期末库存", medianPrestart:"开工前等待中位数", stopMinutes:"设备停机分钟",
};

function element(tag, text) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  return node;
}

function id() {
  return crypto.randomUUID().replaceAll("-", "");
}

async function request(path = "", payload) {
  const options = payload === undefined ? {} : {
    method:"POST",
    headers:{"content-type":"application/json", "x-mom-workbench":"1"},
    body:JSON.stringify(payload),
  };
  const response = await fetch("/api/experiments" + path, options);
  if (!response.ok) {
    const body = await response.json().catch(() => ({}));
    throw new Error(errors[body.error] ?? `请求失败（${response.status}）`);
  }
  return response.json();
}

function windowLabel(input) {
  const end = new Date(Date.parse(input.start) + input.minutes * 60000).toISOString();
  return `${input.start} 至 ${end}`;
}

function frozenConfig(input, opening, intervention, includeFingerprint = true) {
  const table = element("dl");
  const source = input.factory?.kind === "site"
    ? `${input.settings.site_id}，已发布版本 ${input.settings.active_version}`
    : "W-A 独立样例";
  const rows = {
    "工厂设置":source, "场景":`${input.scenario.title} v${input.scenario.version}`,
    "时间窗":windowLabel(input), "随机种子":input.seed,
    "模型版本":`${input.scenario.model} v${input.scenario.model_version}`, "模型构建指纹":input.model_version,
    "期初库存":`默认 ${opening}，干预覆盖为 ${intervention}`,
  };
  if (includeFingerprint) rows["输入指纹"] = input.fingerprint;
  for (const [label, value] of Object.entries(rows)) {
    table.append(element("dt", label), element("dd", value));
  }
  const effective = element("details");
  effective.append(element("summary", "查看班次、工作中心与模型参数"),
    element("pre", JSON.stringify({settings:input.settings, model:input.scenario.model_parameters}, null, 2)));
  const section = element("div");
  section.className = "stack";
  section.append(table, effective);
  return section;
}

function button(label, action, disabled = false) {
  const node = element("button", label);
  node.type = "button";
  node.className = "secondary";
  node.disabled = disabled;
  node.addEventListener("click", () => perform(action));
  return node;
}

async function perform(action) {
  if (busy) return;
  busy = true;
  try {
    status.textContent = "";
    await action();
  } catch (error) {
    status.textContent = error.message;
  } finally {
    busy = false;
  }
}

form.elements.scenario.addEventListener("change", () => {
  const five = form.elements.scenario.value === "wa-five-domain" || form.elements.scenario.value.includes("@");
  for (const box of form.querySelectorAll("input[name=target]")) box.checked = five;
});

form.addEventListener("input", () => {
  inputRevision++;
  pending = undefined;
  createButton.disabled = true;
  preview.replaceChildren();
});

form.addEventListener("submit", event => {
  event.preventDefault();
  perform(async () => {
    const fields = new FormData(form);
    const factory = fields.get("factory");
    const [site, version] = factory.split("/");
    const input = {
      id: id(), name:fields.get("name"),
      factory: factory === "sample" ? {kind:"sample"} : {kind:"site", site, version:Number(version)},
      scenario:fields.get("scenario"), minutes:Number(fields.get("minutes")), seed:Number(fields.get("seed")),
      initial_stock:Number(fields.get("initial_stock")),
      targets: fields.getAll("target"),
      coverage: fields.get("coverage") || "complete",
    };
    const revision = inputRevision;
    const result = await request("/preview", input);
    if (revision !== inputRevision) return;
    pending = {...input, preview_fingerprint: result.preview_fingerprint};
    const report = element("div");
    report.id = "lab-preflight";
    for (const item of result.preflight.items) {
      const line = element("p", `${item.domain} · ${item.id} · ${item.status} · ${item.reason} ${item.repair}`);
      if (item.status === "missing_config") {
        const repair = element("a", "返回建模修改");
        repair.href = "/modeling?view=versions";
        line.append(" ", repair);
      }
      report.append(line);
    }
    report.append(element("p", result.preflight.note));
    preview.replaceChildren(frozenConfig(result.baseline, result.baseline.scenario.manufacturing.initial_stock,
      result.intervention.scenario.manufacturing.initial_stock), report);
    createButton.disabled = false;
  });
});

createButton.addEventListener("click", () => perform(async () => {
  if (!pending) return;
  const result = await request("", pending);
  form.reset();
  pending = undefined;
  createButton.disabled = true;
  preview.replaceChildren();
  await loadList(result.id);
}));

const evidenceKinds = {measured:"实测", derived:"推导", preset:"预设", unknown:"未知"};

function metricCell(evidence, key) {
  const cell = element("td");
  const metric = evidence.metrics?.[key];
  const value = evidence.totals[key];
  cell.append(element("strong", metric && Number.isFinite(value) ? value : "未知"));
  const trace = metric ? [evidenceKinds[metric.kind], metric.scope, metric.basis, metric.reason].filter(Boolean).join(" · ")
    : "缺少指标依据";
  const source = element("small", trace);
  source.className = "muted";
  cell.append(element("br"), source);
  return cell;
}

function compare(jobs) {
  const base = jobs.find(row => row.job.plan.membership.group === "baseline" && !row.job.plan.membership.reproduced_from);
  const changed = jobs.find(row => row.job.plan.membership.group === "intervention" && !row.job.plan.membership.reproduced_from);
  if (!base || !changed) return element("p", "待对照：基准组和干预组均需运行。");
  if (base.job.phase !== "accepted" || changed.job.phase !== "accepted") {
    return element("p", "待对照：两组均需通过对账验收。");
  }
  if (!base.evidence || !changed.evidence) return element("p", "无法对照：缺少已验收快照。");
  const a = base.evidence;
  const b = changed.evidence;
  if (["source", "site", "from", "until", "model_version"].some(key => a[key] !== b[key])) {
    return element("p", "无法对照：两组的来源、时间窗或模型版本不同。");
  }
  const table = element("table");
  table.append(element("caption", "基准组和干预组对照"));
  const header = element("tr");
  for (const label of ["指标", "基准组", "干预组", "差异"]) header.append(element("th", label));
  table.createTHead().append(header);
  const body = table.createTBody();
  for (const [key, label] of Object.entries(metrics)) {
    const left = a.totals[key];
    const right = b.totals[key];
    const row = body.insertRow();
    const comparable = a.metrics?.[key] && b.metrics?.[key]
      && Number.isFinite(left) && Number.isFinite(right);
    row.append(element("th", label), metricCell(a, key), metricCell(b, key),
      element("td", comparable ? Math.round((right - left) * 100) / 100 : "缺少证据"));
  }
  const container = element("div");
  container.className = "table-wrap";
  container.append(table);
  return container;
}

const labScope = document.querySelector("#lab-scope");
const labRunScope = document.querySelector("#lab-run-scope");
const publication = document.querySelector("#lab-publication");

async function loadPublication() {
  const read = path => fetch(path,{cache:"no-store"}).then(r=>r.json()).catch(()=>null);
  const [snapshot, worlds] = await Promise.all([read("/api/preheat/publication"),read("/api/worlds")]);
  if (snapshot) {
    const digest = snapshot.id.map(byte => byte.toString(16).padStart(2,"0")).join("");
    publication.textContent = `对外发布 P-${digest} · ${snapshot.source === "Unknown" ? "未知来源" : snapshot.source} · 观测 ${snapshot.observed_at}`;
  } else if (worlds?.mes?.binding) {
    const binding = worlds.mes;
    publication.textContent = `对外绑定 ${binding.binding} · ${binding.source ?? "未知来源"} · ${binding.published ? "本机监听已核验" : "发布未核实"}`;
  } else {
    publication.textContent = "发布绑定未知 · 本机尚未取得联合监听的核验结果，公网路由未核实。";
  }
}
loadPublication();

async function loadDetail() {
  clearTimeout(timer);
  const selected = selection.value;
  if (!selected) {
    detail.replaceChildren();
    labScope.textContent = "请选择实验";
    labRunScope.replaceChildren();
    return;
  }
  const path = "/" + selected;
  const {experiment, jobs} = await request(path);
  if (selection.value !== selected) return;
  const {definition, input, archived} = experiment;
  labScope.textContent = `${definition.name} · ${input.settings.site_id ?? "W-A"} · ${windowLabel({...input, ...definition})}`;
  labRunScope.replaceChildren(...jobs.map(({job,evidence}) => element("li",
    `R-${job.plan.id.slice(0,12)} · 第 ${job.minute} 模拟分钟${evidence ? ` · S-${evidence.snapshot} · 历史快照只读` : ""}`)));

  const active = jobs.some(({job}) => !["accepted", "failed", "interrupted"].includes(job.phase));
  const items = [element("h3", definition.name), element("p", archived ? "已归档" : "进行中"),
    frozenConfig({...input, ...definition, scenario:input.scenario, settings:input.settings},
      input.scenario.manufacturing.initial_stock, definition.initial_stock, false)];
  if (input.preflight?.items) {
    const frozen = element("div");
    frozen.id = "lab-frozen-preflight";
    frozen.append(element("p", `冻结预检版本 ${input.preview_fingerprint?.slice(0, 12) ?? "未知"}`));
    for (const item of input.preflight.items) {
      frozen.append(element("p", `${item.id} · ${item.status} · ${item.reason}`));
    }
    const accepted = jobs.find(({job, reconciliation}) => job.phase === "accepted" && reconciliation?.items);
    if (accepted) {
      const labels = {matched:"匹配", no_events:"无事件", missing_facts:"缺事实"};
      frozen.append(element("p", "已按冻结预检对照运行证据。"));
      for (const item of accepted.reconciliation.items) {
        frozen.append(element("p", `${item.id} · ${labels[item.outcome] ?? item.outcome} · ${item.reason}`));
      }
      frozen.append(element("p", accepted.reconciliation.note));
    } else {
      frozen.append(element("p", "尚无运行证据，预检结果保留到运行结束后对账。"));
    }
    items.push(frozen);
  }
  const actions = element("div");
  actions.className = "actions";
  for (const [group, label] of Object.entries(groups)) {
    if (!jobs.some(({job}) => job.plan.membership.group === group)) {
      actions.append(button("运行" + label, async () => {
        await request(path + "/runs", {id:id(), group});
        await loadDetail();
      }, archived || active));
    }
  }
  if (!archived) actions.append(button("归档实验", async () => {
    await request(path + "/archive", {});
    await loadList(selected);
  }, active));
  items.push(actions, compare(jobs));
  for (const {job, evidence} of jobs) {
    const membership = job.plan.membership;
    const card = element("article");
    card.className = "card stack";
    const label = groups[membership.group] + (membership.reproduced_from ? " · 复现" : "");
    card.append(element("h4", label), element("p", `${phases[job.phase] ?? job.phase} · ${job.minute} 分钟`));
    if (evidence) {
      const original = jobs.find(row => row.job.plan.id === membership.reproduced_from);
      const match = original?.evidence && evidence.input_fingerprint === original.evidence.input_fingerprint
        && Object.keys(metrics).every(key => evidence.totals[key] === original.evidence.totals[key]);
      const receipt = element("dl");
      for (const [field, value] of Object.entries({
        "来源":evidence.source, "运行":evidence.run_id, "快照":evidence.snapshot, "输入指纹":evidence.input_fingerprint,
      })) receipt.append(element("dt", field), element("dd", value));
      card.append(receipt);
      if (original) card.append(element("p", match ? "复现的业务摘要一致" : "复现的业务摘要或输入存在差异"));
      if (!archived) card.append(button("按冻结输入复现" + groups[membership.group], async () => {
        await request(path + "/runs", {id:id(), group:membership.group, reproduced_from:job.plan.id});
        await loadDetail();
      }, active));
    } else if (["failed", "interrupted"].includes(job.phase) && !archived) {
      card.append(button("恢复" + label, async () => {
        await request(path + "/runs/" + job.plan.id + "/resume", {});
        await loadDetail();
      }, active));
    }
    items.push(card);
  }
  detail.replaceChildren(...items);
  if (active) timer = setTimeout(() => {
    loadDetail().catch(error => { status.textContent = error.message; });
  }, 1000);
}

async function loadList(selected = selection.value) {
  const experiments = await request();
  selection.replaceChildren(new Option("请选择", ""), ...experiments.map(({definition, archived}) =>
    new Option(definition.name + (archived ? "（已归档）" : ""), definition.id)));
  selection.value = selected;
  if (selected) history.replaceState(null, "", "?id=" + selected + location.hash);
  await loadDetail();
}

selection.addEventListener("change", () => {
  history.replaceState(null, "", (selection.value ? "?id=" + selection.value : "/lab") + location.hash);
  perform(loadDetail);
});

perform(async () => {
  const allowed = await request("/versions");
  if (allowed) for (const version of allowed.versions) {
    form.elements.factory.add(new Option(`${allowed.site} · 已发布版本 ${version}`, `${allowed.site}/${version}`));
  }
  const catalog = await request("/scenarios");
  const scenario = form.elements.scenario;
  for (const item of catalog.scenarios) {
    if (![...scenario.options].some(option => option.value === item.id)) {
      scenario.add(new Option(`${item.title} · 版本 ${item.version}`, item.id));
    }
  }
  await loadList(new URLSearchParams(location.search).get("id") ?? "");
});

function markLabSection() {
  const archived = location.hash === "#existing-experiments";
  momUI.navigation(archived ? "archive" : "plans", "lab",
    archived ? "模拟实验室 / 实验档案" : "模拟实验室 / 实验方案");
}

window.addEventListener("hashchange", markLabSection);
markLabSection();
