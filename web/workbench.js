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
  lastWork: "#home", lastAdmin: "#des", returnFromMcp: "#home",
  targets: {}, draft: {days: "7", hours: "0", minutes: "0", seed: "43", target: "mock"}};
const externalTargets = {odoo: "Odoo", openmes: "OpenMES"};
const targetLabel = target => externalTargets[target] ? `${externalTargets[target]} · 隔离模拟` : "Mock MES";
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

function scope(data) {
  return `<div class="context"><strong>${escape(data.site)} · ${escape(data.source)}</strong>
  <small>${escape(data.from)} 至 ${escape(data.until)}</small><span class="pill success">已验收快照</span></div>`;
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
    <select id="choose-snapshot" ${state.loading ? "disabled" : ""}><option value="">请选择已验收快照</option>${choices.map(({plan})=>
      `<option value="${escape(plan.id)}" ${page.snapshot === plan.id ? "selected" : ""}>
      W-A · ${targetLabel(plan.target)} · ${plan.minutes} 分钟 · ${escape(plan.id.slice(0,8))}</option>`).join("")}</select></div>`;
  const title = heading("车间运营概览", "本机实验验收 · 查看已对账的模拟运行和异常证据。", link("去后台预热", "#des"));
  if (state.loading) return title + selector + '<p class="note info" role="status">正在读取运行快照</p>';
  if (!data) return title + selector + bindingSummary(page) + `<section class="empty"><p>${choices.length ?
    "选择一份快照后查看运营指标。" : "暂无已验收快照。预热提交并对账通过后，快照会出现在这里。"}</p></section>`;
  const metrics = [
    ["开工等待中位数", "medianPrestart", " 分钟", "flow"],
    ["期末缺料", "shortages", " 张工单", "stock"],
    ["设备停机", "stopMinutes", " 分钟", "equipment"],
    ["一次通过率", "firstPass", "%", "quality"],
  ];
  return title + selector + bindingSummary(page) + scope(data) + `<div class="grid metrics">${metrics.map(([label, key, unit, topic]) =>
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
  return heading("DES 设置与预热","本机受信管理 · 使用固定场景、班次及异常规则调试 W-A 数控车间。",link("运行历史","#verify")) +
    `<div class="grid columns"><div class="stack"><form class="card stack" id="preheat-form">
      <h2>新任务参数</h2><fieldset class="duration"><legend>预热时长</legend>${input("days","天",13)}${input("hours","小时",23)}${input("minutes","分钟",59)}</fieldset>
      ${input("seed","随机种子",4294967295)}
      <p class="muted">Mock MES 最长约 13 天 20 小时（逐分钟推进受受信命令预算约束；更长需粗档）。Odoo、OpenMES 与 Carbon 隔离场景最长 7 天（Carbon 写入待接入）。</p>
      <div class="actions"><button class="primary" type="submit" id="submit-run" ${state.loading ? "disabled" : ""}>提交预热</button><span class="note form-feedback" id="form-status" role="status"></span></div></form>
      <section class="card stack" id="job-progress" aria-label="运行状态">${jobPanel(null)}</section></div>
      <section class="card stack"><h2>本次写入目标</h2><div class="choices" role="group" aria-label="目标 MES">
      <label class="choice"><input form="preheat-form" type="radio" name="target" value="mock" ${state.draft.target === "mock" ? "checked" : ""}><strong>Mock MES</strong><span class="pill info">本地预热</span></label>
      ${Object.entries(externalTargets).map(([target, name]) => `<label class="choice ${state.targets[target] ? "" : "unavailable"}">
        <input form="preheat-form" type="radio" name="target" value="${target}" ${state.targets[target] ? "" : "disabled"}
          ${state.draft.target === target ? "checked" : ""}>
        <strong>${name}</strong><span class="pill ${state.targets[target] ? "info" : "neutral"}">${state.targets[target] ? "隔离模拟" : "未配置隔离库"}</span></label>`).join("")}
      <label class="choice unavailable"><input type="radio" name="target" disabled><strong>Carbon</strong><span class="pill neutral">写入待接入</span></label></div></section></div>`;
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
  return heading("验证中心","查看系统保留的运行状态、已提交分钟和验收快照。",link("去预热","#des")) +
    `<section class="card stack"><h2>运行历史</h2>${state.loading ? '<p class="note info" role="status">正在读取运行历史</p>' : recent.length ? table(["运行","时长","状态","操作"],
       recent.map(({plan,phase}) => [`${escape(plan.id.slice(0,8))} · ${targetLabel(plan.target)}`, `${plan.minutes} 分钟`, phaseBadge(phase),
         link("查看状态",`#des?job=${encodeURIComponent(plan.id)}`,"plain")])) : '<p class="empty">暂无运行记录。</p>'}</section>`;
}

function bindingSummary(page) {
  const recent = [...state.jobs].sort((a,b) => b.created.localeCompare(a.created));
  const run = recent.find(job => !terminal(job.phase)) || recent[0];
  const data = state.evidence;
  const publication = state.publication;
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
  } else rows.push(row("对外 MCP 发布"));
  const local = !run || !data ? "未知" : run.plan.id === page.snapshot ? "匹配" : "不匹配";
  // Local acceptance evidence and published work-order projections are distinct artifacts.
  const published = !publication ? "发布绑定未知" : !data ? "查看与发布是否匹配未知" :
    "查看与发布不匹配（本地验收快照与授权工单快照）";
  return `<section class="card stack" aria-label="来源与范围"><h2>来源与范围</h2>
    <p>当前或最近预热任务与查看快照：${local} · ${published}</p>
    ${table(["对象","标识","来源","时间范围","状态与能力"],rows)}
    <small>预热和查看快照不会改变对外授权。发布信息仅对应本机联合启动的监听服务。</small></section>`;
}

function mcp(page) {
  return heading("MCP 接入","服务到服务的独立接入入口。",link("返回上一页",state.returnFromMcp)) + bindingSummary(page) +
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
    if (!targets[state.draft.target]) state.draft.target = "mock";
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
