// The workbench uses audited snapshots. Draft form values never become dashboard data.
const $ = selector => document.querySelector(selector);
const escape = value => String(value).replace(/[&<>"']/g, char =>
  ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"})[char]);
const topics = {
  flow: "开工等待",
  stock: "缺料",
  equipment: "设备停机",
  quality: "首检未通过",
};
const phases = {
  preparing: "准备场景和隔离运行库",
  advancing: "推进 DES 并提交 Mock MES 业务记录",
  writing: "提交本分钟业务记录",
  reading: "读回工单和库存，核对本分钟",
  reconciling: "恢复快照并通过只读工具核对台账",
  accepted: "对账通过，快照已可用",
  failed: "任务失败，快照不可用。可用当前参数重新提交。",
  interrupted: "上次任务中断，快照不可用。可重新提交。",
};
const terminal = phase => ["accepted", "failed", "interrupted"].includes(phase);
const phaseTones = {accepted: "success", interrupted: "warning", failed: "error"};

function phaseBadge(phase) {
  return `<span class="pill ${phaseTones[phase] || "info"}">${phases[phase] || "等待状态"}</span>`;
}

const state = {loading: true, jobs: [], evidence: null, job: null, pending: false, request: null,
  workspace: {}, publicationUnavailable: false, worldUnavailable: false, world: null, diagnosis: null, experiments: [],
  targets: {}, draft: {days: "7", hours: "0", minutes: "0", seed: "43", target: sessionStorage.getItem("mom-preheat-target") ?? "mock"}};
const externalTargets = {odoo: "Odoo", openmes: "OpenMES"};
const targetLabel = target => externalTargets[target] ? `${externalTargets[target]} · 隔离模拟` : "Mock MES";
// Mirror of the trusted submit limits: Mock minute grain inside the command budget,
// configured isolation targets up to 7 days. The server revalidates both (#430).
const mockLimit = 20160 - 240;
const externalLimit = 7 * 1440;
const limitFor = target => externalTargets[target] ? externalLimit : mockLimit;
const targetValid = () => state.draft.target === "mock" || Boolean(state.targets[state.draft.target]);
const draftMinutes = () => Number(state.draft.days) * 1440 + Number(state.draft.hours) * 60 + Number(state.draft.minutes);
// Operator-facing name of a submit target inside the confirmation flow (#430);
// run history and the binding summary keep the shorter targetLabel wording.
const choiceName = target => target === "mock" ? "内置模拟 MES" : `${externalTargets[target]} · 隔离模拟`;
const titles = {overview: "系统概览", home: "运营概览", evidence: "异常明细", des: "DES 设置与预热", verify: "验证中心", world: "业务域与来源", mcp: "MCP 接入"};
const apiRoot = "/api/preheat";
const headings = ["识别运行", "推进模拟时间", "读回与对账"];

function route() {
  const [page, search] = location.hash.slice(1).split("?");
  const params = new URLSearchParams(location.pathname === "/world" ? location.search : search);
  const topic = params.get("topic");
  return {
    page: location.pathname === "/world" ? "world" : Object.hasOwn(titles, page) ? page : "overview",
    domain: params.get("domain"),
    view: params.get("view"),
    operation: params.get("operation"),
    snapshot: params.has("snapshot") ? params.get("snapshot") : sessionStorage.getItem("mom-snapshot"),
    job: params.get("job"),
    back: params.get("back"),
    topic: Object.hasOwn(topics, topic) ? topic : "stock",
  };
}

function link(text, path, style = "secondary") {
  return `<a class="${style} action-link" href="${escape(path)}">${text}</a>`;
}

function heading(title, caption, action = "") {
  return `<div class="head"><div><h1>${title}</h1><p class="muted">${caption}</p></div>${action}</div>`;
}

function table(headers, rows) {
  return `<div class="table-wrap"><table><thead><tr>${headers.map(header =>
    `<th scope="col">${header}</th>`).join("")}</tr></thead><tbody>${rows.map(row =>
    `<tr>${row.map(cell => `<td>${cell}</td>`).join("")}</tr>`).join("")}</tbody></table></div>`;
}

function evidenceLink(id, topic) {
  return `#evidence?snapshot=${encodeURIComponent(id)}&topic=${topic}`;
}

const evidenceTypes = {measured: "实测", derived: "推导", preset: "预设", unknown: "未知"};

function metricValue(data, key, unit) {
  const value = data.metrics?.[key] && data.totals[key];
  return Number.isFinite(value) ? escape(value) + unit : "未知";
}

function metricLabel(data, key) {
  const metric = data.metrics?.[key];
  if (!metric) return "未知 · 缺少指标依据";
  return [evidenceTypes[metric.kind], metric.scope, metric.basis, metric.reason].filter(Boolean).map(escape).join(" · ");
}

function overview() {
  const introduction = heading("系统概览", "从接入制造来源、查看工厂模型或准备模拟实验开始。正式员工在 AgentPod 处理业务。");
  if (state.loading) return introduction + '<p class="note info" role="status">正在读取本机工作空间。</p>';
  const spaces = {
    world: ["世界接入", "核对业务域、部署方授权的来源、发布状态与诊断。", "接入外部系统", "/world"],
    modeling: ["仿真建模", "查看 W-A 工厂结构、事件规则和可用模型版本。", "创建工厂模型", "/modeling"],
    lab: ["模拟实验室", "选择工厂和设置版本，冻结方案后运行并复盘。", "开始模拟实验", "/lab"],
  };
  let recent;
  try { recent = localStorage.getItem("mom-ui-current-workspace"); } catch {}
  if (!Object.hasOwn(spaces, recent) || !state.workspace[recent]) recent = null;
  const paths = Object.entries(spaces).map(([id, [title, description, action, href]]) =>
    `<article class="card stack"><h2>${title}</h2><p>${description}</p>${
      state.workspace[id] ? link(action, href, "primary") : '<p class="muted">当前实例未启用。可从系统管理查看可用工具。</p>'
    }</article>`).join("");
  const sorted = [...state.jobs].sort((left, right) => right.created.localeCompare(left.created));
  const experiment = state.experiments[0];
  const latest = sorted[0];
  const recentItems = [
    experiment && link(escape(experiment.definition.name), "/lab?id=" + encodeURIComponent(experiment.definition.id)),
    latest && link("查看最近预热任务", "#des?job=" + encodeURIComponent(latest.plan.id)),
  ].filter(Boolean);
  const pending = sorted.filter(job => ["failed", "interrupted"].includes(job.phase)).slice(0, 3);
  const binding = state.world?.mes;
  const source = binding && binding.status !== "ready"
    ? `<p>制造执行来源 · ${worldStatus[binding.status]?.[0] ?? "未核实"}。前往诊断与审计查明原因。</p>`
    : state.publicationUnavailable || state.worldUnavailable
    ? '<p role="status">来源状态暂不可查。前往诊断与审计重试。</p>'
    : state.publication || binding?.status === "ready" ? '<p>已收到发布回执。前往诊断与审计查看连接检查方法。</p>'
    : '<p>未收到授权来源的发布回执。请在世界接入核对部署绑定。</p>';
  return introduction + `<section class="stack" aria-label="开始任务"><div class="grid overview-paths">${paths}</div></section>
    <div class="grid columns overview-status">
      <section class="card stack"><h2>最近对象</h2>
        ${recentItems.length ? `<div class="actions">${recentItems.join("")}</div>` : "<p>暂无实验和预热记录。</p>"}
        ${recent ? `<div class="actions">${link("继续" + spaces[recent][0], spaces[recent][3])}</div>` : ""}
      </section>
      <section class="card stack"><h2>待处理问题</h2>${source}
        <div class="actions">${link("打开诊断与审计", "/world?view=diagnostics")}</div>
        ${pending.length ? `<ul>${pending.map(job => `<li>${escape(job.plan.id.slice(0,8))} · ${link(
          job.phase === "failed" ? "任务失败，查看状态" : "任务中断，查看状态", "#des?job=" + encodeURIComponent(job.plan.id), "plain")}</li>`).join("")}</ul>` : ""}
      </section>
    </div>`;
}

function mcpLink(page) {
  const query = new URLSearchParams({back: location.hash || "#home"});
  if (page.snapshot) query.set("snapshot", page.snapshot);
  return link("MCP 接入", "#mcp?" + query);
}

function home(page) {
  const data = state.evidence;
  const choices = state.jobs.filter(job => job.phase === "accepted");
  const selector = `<div class="context"><label for="choose-snapshot"><strong>运行快照</strong></label>
    <select id="choose-snapshot" ${state.loading ? "disabled" : ""}><option value="">请选择已验收快照</option>${choices.map(({plan})=>
      `<option value="${escape(plan.id)}" ${page.snapshot === plan.id ? "selected" : ""}>
      W-A · ${targetLabel(plan.target)} · ${plan.minutes} 分钟 · ${escape(plan.id.slice(0,8))}</option>`).join("")}</select></div>`;
  const title = heading("车间运营概览", "本机实验验收 · 查看已对账的模拟运行和异常证据。", `<div class="actions">${link("去预热", "#des")}${mcpLink(page)}</div>`);
  if (state.loading) return title + selector + '<p class="note info" role="status">正在读取运行快照</p>';
  if (!data) return title + selector + `<section class="empty"><p>${choices.length ?
    "选择一份快照后查看运营指标。" : state.jobs.length ? "暂无已验收快照。请查看运行进度。" : "尚未运行。暂无已验收快照。"}</p></section>`;
  const metrics = [
    ["开工等待中位数", "medianPrestart", " 分钟", "flow"],
    ["期末缺料", "shortages", " 张工单", "stock"],
    ["设备停机", "stopMinutes", " 分钟", "equipment"],
    ["一次通过率", "firstPass", "%", "quality"],
  ];
  return title + selector + `<div class="grid metrics">${metrics.map(([label, key, unit, topic]) =>
    link(`<span>${label}</span><strong>${metricValue(data, key, unit)}</strong><small>${metricLabel(data, key)}</small>`, evidenceLink(page.snapshot, topic), "card metric")).join("")}</div>
    <div class="grid columns"><section class="card stack"><h2>产出与物料</h2>${table(["记录","结果"],
      [["新进工单","orders"," 张"], ["合格入库","good"," 件"], ["期初原料","stockOpening"," 件"],
       ["补货","stockReceived"," 件"], ["消耗","stockConsumed"," 件"], ["期末原料","stockClosing"," 件"]]
        .map(([label,key,unit]) => [label, `${metricValue(data,key,unit)} · ${metricLabel(data,key)}`]))}</section>
    <section class="card stack"><h2>优先核查</h2>
      ${link(`缺料工单 · ${metricValue(data,"shortages"," 张")}`, evidenceLink(page.snapshot, "stock"), "plain")}
      ${link(`停机记录 · ${data.details.equipment.length} 条`, evidenceLink(page.snapshot, "equipment"), "plain")}
      ${link(`首检未通过 · ${metricValue(data,"failed"," 件")}`, evidenceLink(page.snapshot, "quality"), "plain")}
    </section></div>`;
}

function evidence(page) {
  const data = state.evidence;
  const title = heading("异常明细", topics[page.topic], `<div class="actions">${link("返回所选快照", `#home?snapshot=${encodeURIComponent(page.snapshot || "")}`)}${mcpLink(page)}</div>`);
  if (state.loading) return title + '<p class="note info" role="status">正在读取异常证据</p>';
  if (!data) return title + '<p class="empty">没有可读的已验收快照。</p>';
  const keys = {stock:["shortages"], quality:["failed","firstPass"], equipment:["stopMinutes"], flow:["medianPrestart"]};
  const available = keys[page.topic].every(key => data.metrics?.[key]?.kind && data.metrics[key].kind !== "unknown");
  const rows = available ? data.details[page.topic] : null;
  const columns = {
    stock: ["工单", "期末观察分钟", "阻塞"],
    quality: ["工单", "检验分钟", "状态"],
    equipment: ["停机记录", "设备", "停机分钟", "恢复分钟"],
    flow: ["工单", "到达分钟", "开工分钟", "等待分钟"],
  };
  const format = {
    stock: row => [row.ref, row.minute, "缺料"],
    quality: row => [row.ref, row.minute, "质量冻结"],
    equipment: row => [row.ref, row.asset, row.minute, row.end ?? "期末未恢复"],
    flow: row => [row.ref, row.arrival, row.minute, row.minutes],
  };
  const note = {
    stock: "缺料状态取自已恢复快照的工单只读结果。",
    quality: "显示首检未通过且在已恢复快照中仍处于质量冻结的工单。",
    equipment: "截至快照时点仍未恢复的记录保留开放状态。",
    flow: "本表仅包含已经开工的工单，按等待时间由长到短排列。",
  };
  return title + `<div class="row-actions">${Object.entries(topics).map(([key, label]) =>
    link(label, evidenceLink(page.snapshot, key), key === page.topic ? "primary" : "secondary")).join("")}</div>
    <section class="card stack workbench-evidence"><h2>${topics[page.topic]}记录 · ${rows ? `${rows.length} 条` : "未知"}</h2>
      <p class="muted">${keys[page.topic].map(key => metricLabel(data, key)).join("<br>")}</p>
      ${rows ? `<p class="muted">${note[page.topic]}</p>` : ""}${rows?.length ? table(columns[page.topic], rows.map(row =>
        format[page.topic](row).map(escape))) : `<p class="empty">${rows ? "这个快照内没有相关记录。" : "没有可核验的来源记录。"} </p>`}</section>`;
}

// Quote the write target, horizon, scope and impact before the operator commits (#430, C4).
const writeImpacts = {
  mock: "在本机隔离运行库生成工单、库存、批次与质检记录；不写入生产系统，也不改变对外发布授权。",
  odoo: "写入已配置的 Odoo 隔离模拟库。库地址与凭据只保存在本机受信进程，不经过浏览器。",
  openmes: "写入已配置的 OpenMES 隔离模拟库。库地址与凭据只保存在本机受信进程，不经过浏览器。",
};

function confirmSummary() {
  const target = state.draft.target;
  const valid = targetValid();
  const minutes = draftMinutes();
  const stale = !valid ? '<p class="note warning" role="alert">所选写入目标已失效或未配置。请重新选择写入目标后提交；不会自动切换到其他目标。</p>' : "";
  const over = valid && !(minutes >= 1 && minutes <= limitFor(target)) ? `<p class="note warning" role="alert">${
    externalTargets[target] ? `${externalTargets[target]} 隔离预热最长 7 天。` : "内置模拟 MES 逐分钟预热最长约 13 天 20 小时。"}请调整时长后再提交。</p>` : "";
  const rows = [
    ["写入目标", valid ? `${choiceName(target)} · ${externalTargets[target] ? "已配置的隔离模拟库" : "本机隔离运行库"}` : "无有效写入目标"],
    ["时长", `${state.draft.days} 天 ${state.draft.hours} 小时 ${state.draft.minutes} 分钟（共 ${minutes} 模拟分钟）`],
    ["范围", `固定 W-A 数控车间场景 · 0 至 ${minutes} 模拟分钟`],
    ["写入影响", valid ? writeImpacts[target] : "选择有效写入目标后才能提交。"],
  ];
  return stale + `<dl>${rows.map(([title, detail]) => `<dt>${title}</dt><dd>${escape(detail)}</dd>`).join("")}</dl>` + over;
}

function submitLabel() {
  return targetValid() ? `开始预热 · ${choiceName(state.draft.target)}` : "重新选择写入目标后开始预热";
}

function targetChoices() {
  return `<label class="choice"><input form="preheat-form" type="radio" name="target" value="mock" ${state.draft.target === "mock" ? "checked" : ""}><strong>内置模拟 MES</strong><span class="pill info">本机隔离</span></label>
    ${Object.entries(externalTargets).map(([target, name]) => `<label class="choice ${state.targets[target] ? "" : "unavailable"}">
      <input form="preheat-form" type="radio" name="target" value="${target}" ${state.targets[target] ? "" : "disabled"}
        ${state.draft.target === target && state.targets[target] ? "checked" : ""}>
      <strong>${name}</strong><span class="pill ${state.targets[target] ? "info" : "neutral"}">${state.targets[target] ? "隔离模拟" : "未配置隔离库"}</span></label>`).join("")}
    <label class="choice unavailable"><input type="radio" name="target" disabled><strong>Carbon</strong><span class="pill neutral">写入待接入</span></label>`;
}

function des() {
  const input = (name, label, max) => `<label class="field">${label}<input name="${name}" type="number" min="0" max="${max}" step="1" required value="${escape(state.draft[name])}"></label>`;
  // DOM, visual and keyboard order all follow: target, parameters, confirmation, submit.
  return heading("DES 设置与预热","模拟实验室 · 准备 W-A 的模拟数据并生成验收快照。",link("运行历史","#verify")) +
    `<div class="grid columns"><div class="stack">
      <section class="card stack" aria-labelledby="target-heading"><h2 id="target-heading">选择写入目标</h2>
        <div class="choices" role="group" aria-labelledby="target-heading" id="target-choices">${targetChoices()}</div>
        <p class="muted">每个任务写入各自的隔离运行库。未配置的目标保持不可选；目标失效后需要重新选择，不会自动切换。</p></section>
      <form class="card stack" id="preheat-form" aria-labelledby="params-heading">
        <h2 id="params-heading">设置参数</h2><fieldset class="duration"><legend>预热时长</legend>${input("days","天",13)}${input("hours","小时",23)}${input("minutes","分钟",59)}</fieldset>
        ${input("seed","随机种子",4294967295)}
        <p class="muted">内置模拟 MES 最长约 13 天 20 小时（逐分钟推进受受信命令预算约束；更长需粗档）。Odoo、OpenMES 与 Carbon 隔离场景最长 7 天（Carbon 写入待接入）。</p></form>
      <section class="card stack" aria-labelledby="confirm-heading"><h2 id="confirm-heading">核对并提交</h2>
        <div class="confirm" id="submit-confirm" aria-live="polite">${state.loading ? '<p class="muted" role="status">正在读取目标配置</p>' : confirmSummary()}</div>
        <p id="plan-summary">核验后显示写入范围与影响。</p>
        <div class="actions"><button class="secondary" type="button" id="preview-run">核对写入计划</button>
          <button class="primary" type="submit" form="preheat-form" id="submit-run" ${state.loading ? "disabled" : ""}>${state.loading ? "开始预热" : submitLabel()}</button>
          <span class="note form-feedback" id="form-status" role="status"></span></div></section></div>
      <section class="card stack" id="job-progress" aria-label="运行状态">${jobPanel(null)}</section></div>`;
}

function jobPanel(job, data) {
  if (!job) return '<h2>运行状态</h2>' + (state.loading
    ? '<p class="note info" role="status">正在读取运行状态</p>'
    : '<p class="empty">等待提交任务。</p>');
  const {plan, phase, minute, written_minute, audited_minute} = job;
  const source = externalTargets[plan.target];
  const current = ["preparing","advancing","reconciling"].indexOf(
    phase === "writing" ? "advancing" : phase === "reading" ? "reconciling" : phase);
  const status = phase === "advancing" && source ? `正在推进 DES，上一分钟的 ${source} 数据已对账` : phases[phase];
  return `<div class="card-head"><h2>运行状态</h2><span class="pill neutral">${escape(plan.id.slice(0,8))}</span></div>
    <div class="run-panel"><p id="current-phase" class="note ${phaseTones[phase] || "info"}" role="status">${status || "正在读取运行状态"}</p>
    <ol>${headings.map((title,i)=>`<li ${current===i?'aria-current="step"':phase==="accepted"||current>i?'class="success"':""}>${title}</li>`).join("")}</ol>
    <label for="elapsed">${source ? "DES 已提交" : "已提交"} ${minute} / ${plan.minutes} 模拟分钟</label>
    <progress id="elapsed" value="${minute}" max="${plan.minutes}"></progress>
    ${source ? `<label for="written">${source} 已写入 ${written_minute ?? 0} / ${plan.minutes} 模拟分钟</label>
    <progress id="written" value="${written_minute ?? 0}" max="${plan.minutes}"></progress>
    <label for="audited">${source} 已对账 ${audited_minute ?? 0} / ${plan.minutes} 模拟分钟</label>
    <progress id="audited" value="${audited_minute ?? 0}" max="${plan.minutes}"></progress>` : ""}</div>
    ${phase === "accepted" ? `<ul>${(data?.checks || []).map(check=>`<li>${escape(check)}</li>`).join("")}</ul>
    ${link("在首页查看此快照",`#home?snapshot=${encodeURIComponent(plan.id)}`)}` : ""}`;
}

function verify() {
  const recent = [...state.jobs].sort((a,b)=>b.created.localeCompare(a.created));
  const experiments = state.experiments.slice(0, 5);
  return heading("验证中心","查看实验分组状态、已提交分钟和验收快照。",link("去预热","#des")) +
    `<section class="card stack"><h2>实验运行</h2>${experiments.length ? table(["实验","状态","查看分组进度"],
      experiments.map(({definition, archived}) => [escape(definition.name), archived ? "已归档" : "可查看",
        link("查看分组进度","/lab?id=" + encodeURIComponent(definition.id),"plain")]))
      : state.loading ? '<p role="status">正在读取实验。</p>' : '<p class="empty">暂无实验。可从实验方案创建。</p>'}</section>` +
    `<section class="card stack"><h2>运行历史</h2>${state.loading ? '<p class="note info" role="status">正在读取运行历史</p>' : recent.length ? table(["运行","时长","状态","操作"],
       recent.map(({plan,phase}) => [`${escape(plan.id.slice(0,8))} · ${targetLabel(plan.target)}`, `${plan.minutes} 分钟`, phaseBadge(phase),
         link("查看状态",`#des?job=${encodeURIComponent(plan.id)}`,"plain")])) : '<p class="empty">暂无运行记录。</p>'}</section>`;
}

function bindingSummary(page) {
  const recent = [...state.jobs].sort((a,b) => b.created.localeCompare(a.created));
  const run = page.page === "des" && state.job || recent.find(job => !terminal(job.phase)) || recent[0];
  const data = state.evidence;
  const publication = state.publication;
  const adapter = state.world?.mes;
  const row = (title, id, source, time, capabilities) =>
    [title, ...[id,source,time,capabilities].map(value => escape(value ?? "未知"))];
  const rows = [
    run ? row("预热任务", "R-" + run.plan.id.slice(0,12), targetLabel(run.plan.target),
      `0 至 ${run.minute} 模拟分钟（计划 ${run.plan.minutes}）`, phases[run.phase]) : row("预热任务"),
    data ? row("查看快照", "S-" + page.snapshot.slice(0,12), data.source,
      `${data.from} 至 ${data.until}`, "运营指标、异常明细") : row("查看快照"),
  ];
  if (publication) {
    const digest = publication.id.map(byte => byte.toString(16).padStart(2,"0")).join("");
    rows.push(row("对外 MCP 发布", "P-" + digest, publication.source === "Unknown" ? "未知" : publication.source,
      "观测于 " + publication.observed_at, "工单查找、迟交证据" + (publication.world_query ? "、世界查询" : "")));
  } else if (adapter?.binding) {
    rows.push(row("对外 MCP 发布", adapter.binding, adapter.source, adapter.checked_at,
      `${worldStatus[adapter.status]?.[0] ?? "未核实"} · ${adapter.operations?.filter(op => op.status === "enabled").length ?? 0} 项能力`));
  } else rows.push(row("对外 MCP 发布", null, null, null, "本机尚未取得联合监听的核验结果，公网路由未核实"));
  const local = !run || !data ? "未知" : run.plan.id === page.snapshot ? "匹配" : "不匹配";
  // Local acceptance evidence and published work-order projections are distinct artifacts.
  const published = state.publicationUnavailable ? "发布状态暂不可查" : !publication && !adapter?.binding ? "发布绑定未知" : !data || !publication ? "查看与发布是否匹配未知" :
    "查看与发布不匹配（本地验收快照与授权工单快照）";
  return `<section class="stack" aria-label="来源与范围">
    <p>当前或最近预热任务与查看快照：${local} · ${published}</p>
    ${table(["对象","标识","来源","时间范围","状态与能力"],rows)}
    <small>预热和查看快照不会改变对外授权。发布信息仅对应本机联合启动的监听服务。</small></section>`;
}

const worldViews = {domains:"业务域与来源", capabilities:"业务能力和映射", diagnostics:"诊断与审计"};

const diagnosisCause = {
  available: "可读取",
  missing_config: "场景缺配置",
  facts_not_generated: "运行尚未生成事实",
  deployment_unauthorized: "部署未授权",
  source_offline: "来源离线",
  scope_filter: "范围过滤",
  window_empty: "窗口无记录",
  measured_zero: "实测零",
  client_disabled: "客户端关闭",
  unconfigured: "未配置绑定",
};

const worldStatus = {
  ready: ["已核验", "查看当前可用能力和发布范围。"],
  unconfigured: ["未配置", "请部署方配置绑定并以联合启动方式运行。独立端点的状态在此页未知。"],
  unauthorized: ["未授权", "请部署方核对集成身份及来源的读取授权。"],
  missing_mapping: ["缺少映射", "请部署方核对能力卡和当前版本的业务映射。"],
  offline: ["来源离线", "请核对当前来源及监听器。连接保持原绑定。"],
  unverified: ["未核实", "请检查联合启动诊断，确认来源已响应。"],
};
const worldEnvironment = {production:"正式", isolated:"隔离", simulated:"模拟", historical:"历史"};

function diagnosisTable(operation) {
  const report = state.diagnosis;
  if (!report) return "<p>尚未取得受信诊断。页面不推测原因。</p>";
  const items = (report.items ?? []).filter(item => !operation || item.id === operation);
  if (!items.length) return "<p>没有对应的诊断记录。</p>";
  return `<p>最近核验 ${escape(report.checked_at ?? "无记录")}。${escape(report.client_note ?? "")}</p>` +
    table(["操作","字段","公开状态","原因","依据","责任方","建议动作","核验时间"], items.map(item => [
      escape(item.label ?? item.id),
      escape(item.field ?? "—"),
      item.public_status === "enabled" ? "已接入" : item.public_status === "not_connected" ? "未接入" : "未核实",
      escape(diagnosisCause[item.cause] ?? item.cause),
      escape(item.evidence ?? ""),
      escape(item.owner ?? ""),
      escape(item.action ?? ""),
      escape(item.checked_at ?? ""),
    ]));
}

function world(page) {
  const rows = [["mes","MES",state.world?.mes], ["erp","ERP",state.world?.erp]];
  const detailsLink = id => {
    const params = new URLSearchParams({domain:id});
    if (page.snapshot) params.set("snapshot",page.snapshot);
    if (page.view) params.set("view", page.view);
    return "/world?" + params;
  };
  const selected = rows.find(([id]) => id === (page.domain || (page.view !== "domains" && page.view ? "mes" : null)));
  const overview = heading(worldViews[page.view] ?? "业务域与来源", "部署方管理业务来源、语义映射和发布。此页为只读核验。",
    '<button id="retry-data" type="button" class="secondary">刷新核验</button>');
  const listing = table(["业务域","当前来源","环境","可用能力","状态","最后核验"], rows.map(([id,label,report]) => {
    const [status] = worldStatus[report?.status] ?? worldStatus.unconfigured;
    return [link(label,detailsLink(id),"plain"), escape(report?.source ?? "未知"),
      worldEnvironment[report?.environment] ?? "未知",
      report?.status === "ready" ? (report.operations ?? []).filter(op => op.status === "enabled").length : "未知",
      state.loading ? "核验中" : status, escape(report?.checked_at ?? "无记录")];
  }));
  const guide = link("部署与核验步骤", "/docs/WORLD_PROTOCOL.md");
  let detail = "";
  if (selected) {
    const [,label,report] = selected;
    const [status,next] = worldStatus[report?.status] ?? worldStatus.unconfigured;
    const operations = report?.operations ?? [];
    const sections = {
      source: `<section class="card stack"><h2>${label} 数据源</h2><p>${escape(report?.source ?? "未知")} · ${worldEnvironment[report?.environment] ?? "未知"}</p><p>绑定标识 ${escape(report?.binding ?? "未知")}</p></section>`,
      capabilities: `<section class="card stack"><h2>业务能力</h2>${table(["操作","调用入口","状态","诊断"], operations.map(op =>
        [escape(op.id),escape(op.tool),op.status === "enabled" ? "已映射" : "缺少映射",
          link("查看依据", `/world?domain=${encodeURIComponent(selected[0])}&view=diagnostics&operation=${encodeURIComponent(op.id)}`)]))}</section>
      <section class="card stack"><h2>字段映射</h2><p>版本 ${escape(report?.mapping_version ?? "未知")}</p>${table(["操作","能力卡声明字段"], operations.filter(op => op.fields.length).map(op =>
        [escape(op.id),op.fields.map(escape).join("、")]))}</section>`,
      publication: `<section class="card stack"><h2>MCP 发布</h2><p>${report?.published ? "本机授权监听已核验" : "发布绑定未知"}</p>
      <p>使用部署方核准的绑定和集成身份访问 <code>/MCP</code>。外部代理由部署方另行核验。</p>${guide}</section>`,
      diagnostics: `<section class="card stack"><h2>连接诊断</h2><p role="status">${status}</p><p>${next}</p></section>
      <section class="card stack"><h2>操作诊断</h2>${diagnosisTable(page.operation)}</section>
      <section class="card stack"><h2>核验记录</h2>${table(["时间","状态"], (report?.audit ?? []).map(entry =>
        [escape(entry.checked_at),worldStatus[entry.status]?.[0] ?? "未核实"]))}</section>`,
    };
    const visible = Object.hasOwn(sections, page.view)
      ? sections.source + sections[page.view]
      : Object.values(sections).join("");
    detail = `<div class="stack">${visible}</div>`;
  }
  const warning = state.loading ? "" : state.worldUnavailable
    ? '<p class="note error" role="status">来源状态暂不可查。请重试，或按部署说明核对监听服务。</p>'
    : !state.world ? '<section class="card stack"><h2>业务域来源未核实</h2><p>当前没有来源核验报告。请由部署方核对授权绑定和联合启动日志。</p></section>' : "";
  const back = /^#(?:home|evidence)(?:\?|$)/.test(page.back ?? "") ? "/" + page.back : "/";
  return overview + `<div class="stack">${warning}<section class="card stack"><h2>业务域</h2>${listing}${guide}</section>
    ${detail}${link("返回上一页",back)}</div>`;
}

function mcp(page) {
  const back = /^#(?:home|evidence)(?:\?|$)/.test(page.back ?? "") ? page.back : "/world";
  return heading("MCP 接入","服务到服务的独立接入入口。",link("返回上一页",back)) +
    '<section class="card stack"><h2>连接地址</h2><p><code>https://&lt;部署域名&gt;/MCP</code></p><p>兼容小写 /mcp。使用 Streamable HTTP 及部署方发放的集成令牌。</p></section>';
}

function api(path, options) {
  return json(apiRoot + path, options);
}

async function json(path, options) {
  const response = await fetch(path, {...options, cache: "no-store"});
  if (!response.ok) throw Object.assign(Error(String(response.status)),
    {status: response.status, body: await response.json().catch(() => null)});
  return response.json();
}

const environmentLabels = {
  production: ["◆","正式生产"], isolated: ["◇","隔离测试"],
  simulated: ["◈","内置模拟"], historical: ["◇","未核实来源"], unverified: ["?","未核实来源"],
};

function contextBar(page) {
  const report = page.page === "world" ? state.world?.[page.domain || "mes"] : null;
  const run = page.page === "des" ? state.job : null;
  const snapshot = !run && page.page !== "world" ? state.evidence : null;
  const context = snapshot?.context;
  const kind = report?.environment || run?.environment || context?.environment || "unverified";
  const [icon, environment] = environmentLabels[kind];
  const fields = report ? [report.source, report.binding, report.observed_at ? "观测 " + report.observed_at :
    report.checked_at && "核验 " + report.checked_at] :
    run ? [targetLabel(run.plan.target), run.site, `第 ${run.minute} 模拟分钟`] :
    snapshot ? [context?.source, context?.site, context?.clock && `第 ${context.clock.minute} 模拟分钟`] :
    [state.loading ? "正在读取范围" : state.jobs.length ? "请选择范围" : "尚未运行"];
  const historic = context?.historical || kind === "historical";
  return `<aside class="scope-bar" aria-label="当前上下文">
    <div class="scope-line"><span class="scope-env ${kind}"><span aria-hidden="true">${icon}</span> ${environment}</span>
    ${historic ? '<span class="pill neutral">历史快照 · 只读</span>' : ""}
    <span>${fields.filter(Boolean).map(escape).join(" · ")}</span></div>
    <details id="scope-evidence"><summary>来源与证据</summary>${bindingSummary(page)}</details></aside>`;
}

function refreshContext(page) {
  const host = $("#workbench-context");
  const updated = document.createElement("template");
  updated.innerHTML = contextBar(page);
  if (host.firstElementChild) {
    host.querySelector(".scope-line").replaceWith(updated.content.querySelector(".scope-line"));
    host.querySelector("#scope-evidence > section").replaceWith(updated.content.querySelector("#scope-evidence > section"));
  } else host.append(updated.content);
}

function render(page) {
  const mode = {overview:"overview", home:"lab", evidence:"lab", des:"modeling", verify:"lab", world:"world", mcp:"world"}[page.page];
  const evidenceNav = $('[data-nav="evidence"]');
  evidenceNav.hidden = !page.snapshot;
  if (page.snapshot) evidenceNav.href = "/" + evidenceLink(page.snapshot, page.topic);
  const worldNav = $('[data-space="world"]');
  if (page.snapshot) {
    const query = new URLSearchParams({snapshot:page.snapshot});
    if (["home","evidence"].includes(page.page)) query.set("back", location.hash);
    worldNav.href = "/world?" + query;
  } else {
    worldNav.href = "/world";
  }
  const section = {overview:"", lab:"模拟实验室 / ", modeling:"仿真建模 / ", world:"世界接入 / "}[mode];
  const view = page.page === "world" ? Object.hasOwn(worldViews, page.view) ? page.view : "domains" : page.page;
  const title = worldViews[view] ?? titles[page.page];
  document.title = "MOM-MCP · " + title;
  momUI.navigation(view, mode, section + title);
  if (!$("#workbench-context")) $("#main").insertAdjacentHTML("beforebegin", '<div id="workbench-context"></div>');
  $("#shell-context").hidden = true;
  refreshContext(page);
  $("#main").innerHTML = {overview, home, evidence, des, verify, world, mcp}[page.page](page);
}

let routeVersion = 0;
let poll;
async function navigate() {
  const version = ++routeVersion;
  clearTimeout(poll);
  const page = route();
  const query = location.pathname === "/world" ? location.search : location.hash.split("?")[1];
  if (new URLSearchParams(query).has("snapshot")) {
    if (page.snapshot) sessionStorage.setItem("mom-snapshot",page.snapshot);
    else sessionStorage.removeItem("mom-snapshot");
  }
  state.loading = true;
  state.publication = null;
  state.publicationUnavailable = false;
  state.world = null;
  state.worldUnavailable = false;
  state.evidence = null;
  state.job = null;
  render(page);

  try {
    if (page.page === "overview") {
      const [deployment, jobs, publication, experiments, worldReport] = await Promise.all([
        json("/api/workspaces"), api("/jobs"), api("/publication").catch(() => undefined),
        json("/api/experiments").catch(() => []),
        json("/api/worlds").catch(() => undefined),
      ]);
      if (version !== routeVersion) return;
      Object.assign(state, {workspace:deployment.workspace, jobs, publication, publicationUnavailable:publication === undefined,
        experiments, world:worldReport, worldUnavailable:worldReport === undefined, loading:false});
      render(page);
      return;
    }
    const inWorld = page.page === "world";
    const [jobs, targets, publication, worldReport, experiments, diagnosis] = await Promise.all([
      inWorld ? api("/jobs").catch(() => []) : api("/jobs"),
      page.page === "des" ? api("/targets") : {},
      api("/publication").catch(() => undefined),
      json("/api/worlds").catch(() => undefined),
      page.page === "verify" ? json("/api/experiments") : [],
      inWorld ? json("/api/worlds/diagnosis").catch(() => null) : null,
    ]);
    if (version !== routeVersion) return;
    state.publication = publication;
    state.publicationUnavailable = publication === undefined;
    state.world = worldReport;
    state.worldUnavailable = worldReport === undefined;
    state.diagnosis = diagnosis;
    state.jobs = jobs;
    state.experiments = experiments;
    state.targets = targets;
    if (page.page === "des" && state.draft.target !== "mock" && !targets[state.draft.target]) {
      // An unavailable selection is dropped, never silently switched: the confirm
      // step asks for re-selection instead (#430).
      clearWriteTarget();
    }
    if (page.snapshot) {
      const candidate = jobs.find(job => job.plan.id === page.snapshot && job.phase === "accepted");
      if (candidate) {
        const data = await api(`/snapshots/${encodeURIComponent(page.snapshot)}`);
        if (version !== routeVersion) return;
        state.evidence = data;
      }
    }
    state.loading = false;
    if (page.page === "des") {
      render(page);
      updateSubmit();
      const id = page.job || jobs.find(job => !terminal(job.phase))?.plan.id;
      if (id) {
        if (!page.job) {
          history.replaceState(null,"",`#des?job=${encodeURIComponent(id)}`);
        }
        updateJob(id,version);
      } else {
        $("#job-progress").innerHTML = jobPanel(null);
        updateSubmit();
      }
      return;
    }
    render(page);
  } catch {
    if (version !== routeVersion) return;
    state.loading = false;
    render(page);
    $("#main").insertAdjacentHTML("afterbegin", '<div class="status-group note error"><p role="alert">暂时无法读取运行数据。</p><button type="button" class="secondary" id="retry-data">重试</button></div>');
  }
}

function updateSubmit() {
  const button = $("#submit-run");
  if (!button) return;
  const name = state.draft.target === "mock" ? "内置模拟 MES" : externalTargets[state.draft.target];
  const summary = $("#submit-confirm");
  if (summary && !state.loading) {
    const html = confirmSummary();
    // Progress polling re-runs this every 700ms; only touch the live region on a real change.
    if (summary.dataset.rendered !== html) {
      summary.dataset.rendered = html;
      summary.innerHTML = html;
    }
  }
  if (!state.loading) {
    const label = submitLabel();
    if (button.textContent !== label) button.textContent = label;
  }
  const busy = state.loading || state.pending || !targetValid()
    || Boolean(state.job && !terminal(state.job.phase))
    || !(draftMinutes() >= 1 && draftMinutes() <= limitFor(state.draft.target));
  // The server-verified confirmation gates the submit; the client checks keep
  // the button honest while the operator types (#430).
  button.disabled = busy || !state.approval;
  const preview = $("#preview-run");
  if (preview) preview.disabled = busy || !name;
  $("#preheat-form").querySelectorAll("fieldset, input[name=seed]").forEach(control => {
    control.disabled = state.pending;
  });
  const planSummary = $("#plan-summary");
  if (planSummary) planSummary.textContent = state.approval ?
    `已核验写入 ${choiceName(state.draft.target)} · ${state.approval.site} · ${environmentLabels[state.approval.environment][1]} · ${state.approval.destination} · ${state.approval.minutes} 分钟。 ${state.approval.impact}。` :
    name ? `当前选择 ${name}。核验后显示写入范围与影响。` : "请选择可用的写入目标。";
}

async function updateJob(id, version) {
  try {
    const job = await api(`/jobs/${encodeURIComponent(id)}`);
    if (version !== routeVersion) return;
    state.job = job;
    refreshContext(route());
    let data;
    if (job.phase === "accepted") data = await api(`/snapshots/${encodeURIComponent(id)}`);
    if (version !== routeVersion) return;
    const host = $("#job-progress");
    if (host && (host.dataset.phase !== job.phase || host.dataset.minute !== String(job.minute))) {
      host.dataset.phase = job.phase;
      host.dataset.minute = job.minute;
      host.innerHTML = jobPanel(job,data);
    }
    if (!terminal(job.phase)) poll = setTimeout(()=>updateJob(id,version),700);
  } catch (error) {
    if (version === routeVersion) {
      const host = $("#job-progress");
      delete host.dataset.phase;
      if (["400","404"].includes(error.message)) {
        state.job = null;
        host.innerHTML = '<p class="note warning" role="status">找不到此任务。可从验证中心查看已有任务。</p>';
        return;
      }
      host.innerHTML = '<p class="note warning" role="status">暂时无法读取进度，将重试。</p>';
      poll = setTimeout(()=>updateJob(id,version),2000);
    }
  } finally {
    if (version === routeVersion) updateSubmit();
  }
}

document.addEventListener("click", event=>{
  if (event.target.closest("#retry-data")) navigate();
});
document.addEventListener("change",event=>{
  if (event.target.id === "choose-snapshot") location.hash = event.target.value ?
    `home?snapshot=${encodeURIComponent(event.target.value)}` : "home?snapshot=";
});
document.addEventListener("input",event=>{
  if (event.target.form?.id === "preheat-form") {
    state.draft[event.target.name] = event.target.value;
    if (event.target.name === "target") sessionStorage.setItem("mom-preheat-target",event.target.value);
    state.request = null;
    state.approval = null;
    momUI.feedback($("#form-status"), "", "info");
    updateSubmit();
  }
});

const writeHeaders = {"content-type":"application/json","x-mom-workbench":"1"};
async function writeRequest(path, body) {
  const response = await fetch(apiRoot + path, {method:"POST",headers:writeHeaders,body:JSON.stringify(body)});
  const result = await response.json().catch(() => ({}));
  if (!response.ok) throw Object.assign(Error(result.error ?? String(response.status)),
    {status: response.status, body: result});
  return result;
}
const writeErrors = {
  JOB_CONFLICT:"已有预热任务在运行，请到验证中心查看。",
  CONFIRMATION_STALE:"核对已过期，请重新核对。",
  TARGET_CHANGED:"写入目标已改变，请重新选择并核对。",
  ISOLATION_UNVERIFIED:"无法核实当前隔离目标，请检查授权和连接后重新核对。",
  INVALID_TARGET_OR_DURATION:"请选择可用目标和有效时长。隔离预热最长 7 天。",
  TARGET_UNCONFIGURED:"该目标未在本机配置或已下线，请重新选择写入目标。",
  TARGET_UNSUPPORTED:"该写入目标不在允许范围内，请选择内置模拟 MES 或已配置的隔离目标。",
  MINUTES_OUT_OF_RANGE:"时长超出该目标允许的范围，请调整后重新提交。",
  TARGET_CONFIG_CHANGED:"写入目标配置在页面核对后发生了变化，请刷新目标列表并重新核对后提交。",
};
// The server names what happened and what to do next; quote it verbatim (#430).
const quoted = error => error.body?.reason ? `${error.body.reason}${error.body.remedy}` : "";

function clearWriteTarget() {
  state.approval = null;
  state.request = null;
  state.draft.target = "";
  sessionStorage.setItem("mom-preheat-target","");
  document.querySelectorAll('#target-choices input[name="target"]').forEach(target => { target.checked = false; });
}

async function refreshRejectedTargets(error, version) {
  if (["ISOLATION_UNVERIFIED","TARGET_CHANGED","TARGET_UNCONFIGURED","TARGET_UNSUPPORTED"].includes(error)) {
    clearWriteTarget();
  }
  if (!["TARGET_UNCONFIGURED","TARGET_CONFIG_CHANGED","TARGET_UNSUPPORTED"].includes(error)) return;
  state.request = null;
  const targets = await api("/targets").catch(() => state.targets);
  if (version !== routeVersion) return;
  state.targets = targets;
  if (!targetValid()) clearWriteTarget();
  $("#target-choices").innerHTML = targetChoices();
}

document.addEventListener("click",async event=>{
  if (event.target.id !== "preview-run") return;
  const form = $("#preheat-form");
  if (!form.reportValidity() || state.pending) return;
  const data = new FormData(form);
  const plan = {
    id: crypto.randomUUID().replaceAll("-",""),
    target: data.get("target"),
    minutes: Number(data.get("days"))*1440 + Number(data.get("hours"))*60 + Number(data.get("minutes")),
    seed: Number(data.get("seed")),
  };
  const version = routeVersion;
  state.request = plan;
  state.approval = null;
  state.pending = true;
  updateSubmit();
  momUI.feedback($("#form-status"), "正在核对写入计划", "info");
  try {
    const result = await writeRequest("/preview",plan);
    if (version === routeVersion && state.request === plan) {
      state.approval = result;
      momUI.feedback($("#form-status"), "请确认写入位置与影响。", "info");
    }
  } catch (error) {
    if (version === routeVersion && state.request === plan) {
      momUI.feedback($("#form-status"), quoted(error) || (writeErrors[error.message] ?? "核对失败，请重试。"), "error");
      await refreshRejectedTargets(error.message, version);
    }
  } finally {
    state.pending = false;
    updateSubmit();
  }
});

document.addEventListener("submit",async event=>{
  if (event.target.id !== "preheat-form") return;
  event.preventDefault();
  if ($("#submit-run").disabled || !state.approval) return;
  const version = routeVersion;
  state.pending = true;
  momUI.feedback($("#form-status"), "正在提交预热", "info");
  updateSubmit();
  try {
    const {id} = await writeRequest("/jobs",{plan:state.request,confirmation:state.approval.confirmation,
      revision: state.targets.revision});
    state.request = null;
    state.approval = null;
    if (version === routeVersion) location.hash = `des?job=${encodeURIComponent(id)}`;
  } catch (error) {
    if (version !== routeVersion) return;
    const code = error.message;
    const busy = error.status === 409;
    // Quote the server's structured refusal; the local map only covers codes
    // that can arrive without a structured body (network layer, proxies).
    momUI.feedback($("#form-status"), quoted(error) || (writeErrors[code] ??
      (busy ? "已有预热任务在运行，请到验证中心查看。" : "暂时无法确认提交，请重试。")),
      busy || error.status === 422 ? "warning" : "error");
    if (!["JOB_CONFLICT","IDEMPOTENCY_CONFLICT"].includes(code)) state.approval = null;
    await refreshRejectedTargets(code, version);
  } finally {
    state.pending = false;
    updateSubmit();
  }
});
window.addEventListener("hashchange",navigate);
navigate();
