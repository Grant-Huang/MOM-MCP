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

// The environment (P/S/R/未核实) is whatever the backend declared on the job,
// snapshot or publication reply. It is never inferred from a URL, a name or the
// selected experiment. Historical snapshots add their own read-only marker.
const environmentIcons = {R: "flask", S: "shield", P: "globe", U: "question"};
const environmentTones = {R: "info", S: "warning", P: "success", U: "neutral"};

function environmentChip(environment) {
  if (!environment?.code) return "";
  const icon = momUI.icon(environmentIcons[environment.code] || "question");
  return `<span class="pill ${environmentTones[environment.code] || "neutral"} env" data-env="${escape(environment.code)}" title="环境：${escape(environment.label)}">${icon}${escape(environment.label)}</span>`;
}

const historicalBadge =
  `<span class="pill historical" title="历史快照是只读记录，查看它不会改变发布授权">${momUI.icon("history")}历史快照 · 只读</span>`;

const stamp = value => value ? String(value).slice(0, 16).replace("T", " ") : "未记录";

const state = {loading: true, jobs: [], evidence: null, job: null, pending: false, request: null,
  lastWork: "#home", lastAdmin: "#des", returnFromMcp: "#home",
  targets: {}, draft: {days: "7", hours: "0", minutes: "0", seed: "43", target: "mock"}};
const externalTargets = {odoo: "Odoo", openmes: "OpenMES"};
const titles = {home: "运营概览", evidence: "异常明细", des: "DES 设置与预热", verify: "验证中心", mcp: "MCP 接入"};
const apiRoot = "/api/preheat";
const headings = ["识别运行", "推进模拟时间", "读回与对账"];

function route() {
  const [page, search] = location.hash.slice(1).split("?");
  const params = new URLSearchParams(search);
  const topic = params.get("topic");
  return {
    page: Object.hasOwn(titles, page) ? page : "home",
    snapshot: params.get("snapshot"),
    job: params.get("job"),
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

function recentRun() {
  const recent = [...state.jobs].sort((a, b) => b.created.localeCompare(a.created));
  return recent.find(job => !terminal(job.phase)) || recent[0];
}

// Compact context bar shared by the three workspaces in the shell header.
// Environment, object, site and virtual time come only from API replies.
function contextBar(page) {
  const data = state.evidence;
  const run = recentRun();
  const current = state.loading ? '<span class="muted">正在读取数据环境</span>'
    : data ? `${environmentChip(data.environment)}${historicalBadge}
      <span class="stamp">${escape(data.site ?? "站点未记录")} · ${escape(stamp(data.from))} 至 ${escape(stamp(data.until))}</span>`
    : run ? `${environmentChip(run.environment)}
      <span class="stamp">${escape(run.identity)} · 已推进 ${run.minute} / ${run.plan.minutes} 模拟分钟</span>`
    : '<span class="muted">尚未运行</span>';
  const publication = ["home", "mcp"].includes(page.page) ? state.publication : null;
  return current + (publication ? environmentChip(publication.environment) : "");
}

function scope(data) {
  return `<div class="context" aria-label="查看范围"><strong>${escape(data.site ?? "站点未记录")} · ${escape(data.source ?? "来源未记录")}</strong>
  <small>虚拟时钟 ${escape(stamp(data.from))} 至 ${escape(stamp(data.until))} · 观测于 ${escape(stamp(data.observed_at))}</small>
  ${environmentChip(data.environment)}${data.historical ? historicalBadge : ""}</div>`;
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

function home(page) {
  const data = state.evidence;
  const choices = state.jobs.filter(job => job.phase === "accepted");
  const selector = `<div class="context"><label for="choose-snapshot"><strong>运行快照</strong></label>
    <select id="choose-snapshot" ${state.loading ? "disabled" : ""}><option value="">请选择已验收快照</option>${choices.map(job =>
      `<option value="${escape(job.plan.id)}" ${page.snapshot === job.plan.id ? "selected" : ""}>
      ${escape(job.identity)} · ${escape(job.environment?.label ?? "未核实来源")} · ${escape(job.source ?? "")} · ${job.plan.minutes} 分钟</option>`).join("")}</select></div>`;
  const title = heading("车间运营概览", "本机实验验收 · 查看已对账的模拟运行和异常证据。", link("去后台预热", "#des"));
  if (state.loading) return title + selector + '<p class="note info" role="status">正在读取运行快照</p>';
  if (!data) {
    const empty = choices.length
      ? '<section class="empty"><p>请选择一份已验收快照，查看它的运营指标。</p></section>'
      : `<section class="empty"><p><strong>尚未运行。</strong>暂无已验收快照。提交预热并对账通过后，这里会显示运营指标。</p>
        ${link("去预热", "#des", "secondary")}</section>`;
    return title + selector + empty + evidencePanel(page);
  }
  const metrics = [
    ["开工等待中位数", "medianPrestart", " 分钟", "flow"],
    ["期末缺料", "shortages", " 张工单", "stock"],
    ["设备停机", "stopMinutes", " 分钟", "equipment"],
    ["一次通过率", "firstPass", "%", "quality"],
  ];
  return title + selector + scope(data) + `<div class="grid metrics">${metrics.map(([label, key, unit, topic]) =>
    link(`<span>${label}</span><strong>${metricValue(data, key, unit)}</strong><small>${metricLabel(data, key)}</small>`, evidenceLink(page.snapshot, topic), "card metric")).join("")}</div>
    <div class="grid columns"><section class="card stack"><h2>产出与物料</h2>${table(["记录","结果"],
      [["新进工单","orders"," 张"], ["合格入库","good"," 件"], ["期初原料","stockOpening"," 件"],
       ["补货","stockReceived"," 件"], ["消耗","stockConsumed"," 件"], ["期末原料","stockClosing"," 件"]]
        .map(([label,key,unit]) => [label, `${metricValue(data,key,unit)} · ${metricLabel(data,key)}`]))}</section>
    <section class="card stack"><h2>优先核查</h2>
      ${link(`缺料工单 · ${metricValue(data,"shortages"," 张")}`, evidenceLink(page.snapshot, "stock"), "plain")}
      ${link(`停机记录 · ${data.details.equipment.length} 条`, evidenceLink(page.snapshot, "equipment"), "plain")}
      ${link(`首检未通过 · ${metricValue(data,"failed"," 件")}`, evidenceLink(page.snapshot, "quality"), "plain")}
    </section></div>` + evidencePanel(page);
}

function evidence(page) {
  const data = state.evidence;
  const title = heading("异常明细", topics[page.topic], link("返回所选快照", `#home?snapshot=${encodeURIComponent(page.snapshot || "")}`));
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
  return title + scope(data) + `<div class="row-actions">${Object.entries(topics).map(([key, label]) =>
    link(label, evidenceLink(page.snapshot, key), key === page.topic ? "primary" : "secondary")).join("")}</div>
    <section class="card stack workbench-evidence"><h2>${topics[page.topic]}记录 · ${rows ? `${rows.length} 条` : "未知"}</h2>
      <p class="muted">${keys[page.topic].map(key => metricLabel(data, key)).join("<br>")}</p>
      ${rows ? `<p class="muted">${note[page.topic]}</p>` : ""}${rows?.length ? table(columns[page.topic], rows.map(row =>
        format[page.topic](row).map(escape))) : `<p class="empty">${rows ? "这个快照内没有相关记录。" : "没有可核验的来源记录。"} </p>`}</section>`;
}

function des() {
  const input = (name, label, max) => `<label class="field">${label}<input name="${name}" type="number" min="0" max="${max}" step="1" required value="${escape(state.draft[name])}"></label>`;
  const choice = (name, label) => {
    const entry = state.targets[name];
    const ready = name === "mock" || Boolean(entry?.configured);
    const marker = !entry ? "" : entry.configured === false
      ? '<span class="pill neutral">未配置隔离库</span>'
      : environmentChip(entry.environment);
    return `<label class="choice ${ready ? "" : "unavailable"}">
      <input form="preheat-form" type="radio" name="target" value="${name}" ${ready ? "" : "disabled"}
        ${state.draft.target === name ? "checked" : ""}>
      <strong>${label}</strong>${marker}</label>`;
  };
  return heading("DES 设置与预热","本机受信管理 · 使用固定场景、班次及异常规则调试 W-A 数控车间。",link("运行历史","#verify")) +
    `<div class="grid columns"><div class="stack"><form class="card stack" id="preheat-form">
      <h2>新任务参数</h2><fieldset class="duration"><legend>预热时长</legend>${input("days","天",13)}${input("hours","小时",23)}${input("minutes","分钟",59)}</fieldset>
      ${input("seed","随机种子",4294967295)}
      <p class="muted">Mock MES 最长约 13 天 20 小时（逐分钟推进受受信命令预算约束；更长需粗档）。Odoo、OpenMES 与 Carbon 隔离场景最长 7 天（Carbon 写入待接入）。</p>
      <div class="actions"><button class="primary" type="submit" id="submit-run" ${state.loading ? "disabled" : ""}>提交预热</button><span class="note form-feedback" id="form-status" role="status"></span></div></form>
      <section class="card stack" id="job-progress" aria-label="运行状态">${jobPanel(null)}</section></div>
      <section class="card stack"><h2>本次写入目标</h2><div class="choices" role="group" aria-label="目标 MES">
      ${choice("mock", state.targets.mock?.source ?? "Mock MES")}
      ${Object.entries(externalTargets).map(([name, label]) => choice(name, label)).join("")}
      <label class="choice unavailable"><input type="radio" name="target" disabled><strong>Carbon</strong><span class="pill neutral">写入待接入</span></label></div></section></div>`;
}

function jobPanel(job, data) {
  if (!job) return '<h2>运行状态</h2>' + (state.loading
    ? '<p class="note info" role="status">正在读取运行状态</p>'
    : '<p class="empty">尚未运行：等待提交任务。</p>');
  const {plan, phase, minute, written_minute, audited_minute, identity, environment, source} = job;
  const current = ["preparing","advancing","reconciling"].indexOf(
    phase === "writing" ? "advancing" : phase === "reading" ? "reconciling" : phase);
  const status = phase === "advancing" && source ? `正在推进 DES，上一分钟的 ${source} 数据已对账` : phases[phase];
  return `<div class="card-head"><h2>运行状态</h2><span class="status-group">${environmentChip(environment)}<code>${escape(identity)}</code></span></div>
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
  return heading("验证中心","查看系统保留的运行状态、已提交分钟和验收快照。",link("去预热","#des")) +
    `<section class="card stack"><h2>运行历史</h2>${state.loading ? '<p class="note info" role="status">正在读取运行历史</p>' : recent.length ? table(["运行","环境","时长","状态","操作"],
       recent.map(({plan,identity,environment,source,phase}) => [`<code>${escape(identity)}</code> · ${escape(source ?? "")}`,
         environmentChip(environment), `${plan.minutes} 分钟`, phaseBadge(phase),
         link("查看状态",`#des?job=${encodeURIComponent(plan.id)}`,"plain")]))
      : '<p class="empty">尚未运行：暂无预热任务记录。提交预热后这里会列出每次运行。</p>'}</section>`;
}

// Full technical identity table, folded away so business metrics come first.
// Every value is quoted from a backend reply; missing objects explain why
// instead of showing bare "未知" rows.
function evidencePanel(page) {
  const run = recentRun();
  const data = state.evidence;
  const publication = state.publication;
  const reason = (title, note) => [title, `<span class="muted">${note}</span>`, "", "", "", ""];
  const rows = [
    run ? ["实验运行", `<code>${escape(run.identity)}</code>`, environmentChip(run.environment),
        escape(run.source ?? "未核实来源"),
        `虚拟时钟 0 至 ${run.minute} / ${run.plan.minutes} 模拟分钟<br><small class="muted">观测于 ${escape(stamp(run.observed_at))}</small>`,
        escape(phases[run.phase] ?? "等待状态")]
      : reason("实验运行", "尚未运行：还没有预热任务。"),
    data ? ["查看快照", `<code>${escape(data.identity)}</code>`, `${environmentChip(data.environment)}${historicalBadge}`,
        escape(data.source ?? "来源未记录"),
        `虚拟时钟 ${escape(stamp(data.from))} 至 ${escape(stamp(data.until))}<br><small class="muted">观测于 ${escape(stamp(data.observed_at))}</small>`,
        "运营指标、异常明细 · 只读"]
      : reason("查看快照", page.snapshot
          ? "所选标识没有已验收的快照，没有可查看的内容。"
          : "未选择快照：请从「运行快照」选择一份已验收快照。"),
    publication ? ["对外 MCP 发布", `<code>${escape(publication.identity)}</code>`, environmentChip(publication.environment),
        escape(publication.source === "Unknown" ? "未核实来源" : publication.source),
        `观测于 ${escape(stamp(publication.observed_at))}`,
        `发布凭据摘要 ${escape(publication.digest)} · 工单查找、迟交证据${publication.world_query ? "、世界查询" : ""}`]
      : reason("对外 MCP 发布", "未获取发布信息：联合启动没有向本机工作台提供发布凭据摘要。独立启动 Web 时没有对外发布授权。"),
  ];
  const sentences = [];
  if (run && data) {
    sentences.push(run.plan.id === page.snapshot
      ? "当前查看的快照来自最近一次实验运行。"
      : "查看与最近运行不匹配：查看的是另一份快照。");
  }
  // Local acceptance evidence and published work-order projections are distinct artifacts.
  if (!publication) sentences.push("未获取发布信息，无法核实对外发布。");
  else if (!data) sentences.push("已收到发布凭据摘要；它与查看快照是否同源未知。");
  else sentences.push("查看与发布不匹配（本地验收快照与授权工单投影是不同对象）。");
  return `<details class="card stack evidence" aria-label="来源与证据">
    <summary><strong>来源与证据</strong><span class="muted">核实运行、快照与发布的标识、环境和观测时间</span></summary>
    <p class="muted">${sentences.join("")}</p>
    ${table(["对象","标识","环境","来源","时间与观测","状态与能力"], rows)}
    <small>预热和查看快照不会改变对外授权。发布信息仅对应本机联合启动的监听服务。</small></details>`;
}

function mcp(page) {
  return heading("MCP 接入","服务到服务的独立接入入口。",link("返回上一页",state.returnFromMcp)) + evidencePanel(page) +
    '<section class="card stack"><h2>连接地址</h2><p><code>https://&lt;部署域名&gt;/MCP</code></p><p>兼容小写 /mcp。使用 Streamable HTTP 及部署方发放的集成令牌。</p></section>';
}

async function api(path, options) {
  const response = await fetch(apiRoot + path, {...options, cache: "no-store"});
  if (!response.ok) throw Error(String(response.status));
  return response.json();
}

function render(page) {
  const view = page.page === "mcp" ? state.returnFromMcp.slice(1).split("?")[0] : page.page;
  const mode = ["des", "verify"].includes(view) ? "admin" : "work";
  const evidenceNav = $('[data-nav="evidence"]');
  evidenceNav.hidden = !page.snapshot;
  if (page.snapshot) evidenceNav.href = evidenceLink(page.snapshot, page.topic);
  const section = mode === "admin" ? "受信管理" : "实验验收";
  momUI.navigation(page.page, mode, `${section} / ${titles[page.page]}`);
  // One compact context bar for every workspace, fed only by API replies.
  $("#context-bar").innerHTML = contextBar(page);
  $("#main").innerHTML = {home,evidence,des,verify,mcp}[page.page](page);
}

let routeVersion = 0;
let poll;
async function navigate() {
  const version = ++routeVersion;
  clearTimeout(poll);
  const page = route();
  if (["des","verify"].includes(page.page)) state.lastAdmin = location.hash || "#des";
  if (["home","evidence"].includes(page.page)) state.lastWork = location.hash || "#home";
  state.loading = true;
  state.publication = null;
  state.evidence = null;
  state.job = null;
  render(page);

  try {
    const [jobs, targets, publication] = await Promise.all([api("/jobs"), api("/targets"),
      ["home","mcp"].includes(page.page) ? api("/publication").catch(() => null) : null]);
    if (version !== routeVersion) return;
    state.publication = publication;
    state.jobs = jobs;
    state.targets = targets;
    if (!targets[state.draft.target]?.configured) state.draft.target = "mock";
    if (["home","evidence","mcp"].includes(page.page) && page.snapshot) {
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
      const id = page.job || jobs.find(job => !terminal(job.phase))?.plan.id;
      if (id) {
        if (!page.job) {
          state.lastAdmin = `#des?job=${encodeURIComponent(id)}`;
          history.replaceState(null,"",state.lastAdmin);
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
  if (button) button.disabled = state.loading || state.pending || Boolean(state.job && !terminal(state.job.phase));
}

async function updateJob(id, version) {
  try {
    const job = await api(`/jobs/${encodeURIComponent(id)}`);
    if (version !== routeVersion) return;
    state.job = job;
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
  const action = event.target.closest('a[data-view], [data-nav="mcp"], #retry-data');
  if (!action || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  event.preventDefault();
  if (action.id === "retry-data") {
    navigate();
  } else if (action.dataset.view) {
    location.hash = action.dataset.view === "admin" ? state.lastAdmin : state.lastWork;
  } else if (route().page !== "mcp") {
    state.returnFromMcp = location.hash || "#home";
    const selected = new URLSearchParams(state.lastWork.split("?")[1]).get("snapshot");
    location.hash = selected ? `mcp?snapshot=${encodeURIComponent(selected)}` : "mcp";
  }
});
document.addEventListener("change",event=>{
  if (event.target.id === "choose-snapshot") location.hash = event.target.value ?
    `home?snapshot=${encodeURIComponent(event.target.value)}` : "home";
});
document.addEventListener("input",event=>{
  if (event.target.form?.id === "preheat-form") {
    state.draft[event.target.name] = event.target.value;
    state.request = null;
  }
});
document.addEventListener("submit",async event=>{
  if (event.target.id !== "preheat-form") return;
  event.preventDefault();
  if (state.loading || state.pending || (state.job && !terminal(state.job.phase))) return;
  const data = new FormData(event.target);
  const target = data.get("target");
  const minutes = Number(data.get("days"))*1440+Number(data.get("hours"))*60+Number(data.get("minutes"));
  const mockMax = 20160 - 240;
  if (minutes < 1 || minutes > mockMax) {
    momUI.feedback($("#form-status"), "请输入 1 分钟至约 13 天 20 小时的总时长（Mock 逐分钟预算）。", "warning");
    return;
  }
  if (externalTargets[target] && minutes > 7 * 1440) {
    momUI.feedback($("#form-status"), `${externalTargets[target]} 隔离预热最长 7 天。`, "warning");
    return;
  }
  const version = routeVersion;
  state.pending = true;
  momUI.feedback($("#form-status"), "正在提交预热", "info");
  updateSubmit();
  try {
    state.request ||= {id: crypto.randomUUID().replaceAll("-",""), target, minutes, seed:Number(data.get("seed"))};
    const {id} = await api("/jobs", {method:"POST",headers:{"content-type":"application/json","x-mom-workbench":"1"},
      body:JSON.stringify(state.request)});
    state.request = null;
    if (version === routeVersion) location.hash = `des?job=${encodeURIComponent(id)}`;
  } catch (error) {
    if (version === routeVersion) {
      const busy = error.message === "409";
      const message = busy ? "已有预热任务在运行，请到验证中心查看。" : "暂时无法确认提交，请重试。";
      momUI.feedback($("#form-status"), message, busy ? "warning" : "error");
    }
  } finally {
    state.pending = false;
    updateSubmit();
  }
});
window.addEventListener("hashchange",navigate);
navigate();
