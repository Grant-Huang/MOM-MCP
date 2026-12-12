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
  reconciling: "恢复快照并通过只读工具核对台账",
  accepted: "对账通过，快照已可用",
  failed: "任务失败，快照不可用。可用当前参数重新提交。",
  interrupted: "上次任务中断，快照不可用。可重新提交。",
};
const terminal = phase => ["accepted", "failed", "interrupted"].includes(phase);
const state = {jobs: [], evidence: null, job: null, pending: false, request: null,
  lastWork: "#home", lastAdmin: "#des", returnFromMcp: "#home",
  draft: {days: "7", hours: "0", minutes: "0", seed: "43"}};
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
  <small>${escape(data.from)} 至 ${escape(data.until)}</small><span class="pill">已验收快照</span></div>`;
}

function evidenceLink(id, topic) {
  return `#evidence?snapshot=${encodeURIComponent(id)}&topic=${topic}`;
}

function home(page) {
  const data = state.evidence;
  const choices = state.jobs.filter(job => job.phase === "accepted");
  const selector = `<div class="context"><label for="choose-snapshot"><strong>运行快照</strong></label>
    <select id="choose-snapshot"><option value="">请选择已验收快照</option>${choices.map(({plan})=>
      `<option value="${escape(plan.id)}" ${page.snapshot === plan.id ? "selected" : ""}>
      W-A · ${plan.minutes} 分钟 · ${escape(plan.id.slice(0,8))}</option>`).join("")}</select></div>`;
  const title = heading("车间运营概览", "查看已验收的本地模拟运行及异常证据。", link("去后台预热", "#des"));
  if (!data) return title + selector + `<section class="card"><p>${choices.length ?
    "选择一份快照后查看运营指标。" : "暂无已验收快照。预热提交并对账通过后，快照会出现在这里。"}</p></section>`;
  const t = data.totals;
  const metrics = [
    ["开工等待中位数", t.medianPrestart === null ? "无已开工工单" : `${t.medianPrestart} 分钟`, "flow"],
    ["期末缺料", `${t.shortages} 张工单`, "stock"],
    ["设备停机", `${t.stopMinutes} 分钟`, "equipment"],
    ["一次通过率", t.firstPass === null ? "无首检结果" : `${t.firstPass}%`, "quality"],
  ];
  return title + selector + scope(data) + `<div class="grid metrics">${metrics.map(([label, value, topic]) =>
    link(`<span>${label}</span><strong>${value}</strong><small>查看记录</small>`, evidenceLink(page.snapshot, topic), "card metric")).join("")}</div>
    <div class="grid columns"><section class="card stack"><h2>产出与物料</h2>${table(["记录","结果"],
      [["新进工单", `${t.orders} 张`], ["合格入库", `${t.good} 件`], ["期末原料", `${t.stockClosing} 件`]])}</section>
    <section class="card stack"><h2>优先核查</h2>
      ${link(`缺料工单 · ${t.shortages} 张`, evidenceLink(page.snapshot, "stock"), "plain")}
      ${link(`停机记录 · ${data.details.equipment.length} 条`, evidenceLink(page.snapshot, "equipment"), "plain")}
      ${link(`首检未通过 · ${t.failed} 件`, evidenceLink(page.snapshot, "quality"), "plain")}
    </section></div>`;
}

function evidence(page) {
  const data = state.evidence;
  const title = heading("异常明细", topics[page.topic], link("返回所选快照", `#home?snapshot=${encodeURIComponent(page.snapshot || "")}`));
  if (!data) return title + '<p class="card">没有可读的已验收快照。</p>';
  const rows = data.details[page.topic];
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
    <section class="card stack workbench-evidence" style="margin-top:14px"><h2>${topics[page.topic]}记录 · ${rows.length} 条</h2>
      <p class="muted">${note[page.topic]}</p>${rows.length ? table(columns[page.topic], rows.map(row =>
        format[page.topic](row).map(escape))) : '<p>这个快照内没有相关记录。</p>'}</section>`;
}

function des() {
  const input = (name, label, max) => `<label class="field">${label}<input name="${name}" type="number" min="0" max="${max}" step="1" required value="${escape(state.draft[name])}"></label>`;
  return heading("DES 设置与预热","W-A 数控车间 · 使用固定版基础场景、班次及异常规则。",link("运行历史","#verify")) +
    `<div class="grid columns"><div class="stack"><form class="card stack" id="preheat-form">
      <h2>运行参数</h2><fieldset class="duration"><legend>预热时长</legend>${input("days","天",7)}${input("hours","小时",23)}${input("minutes","分钟",59)}</fieldset>
      ${input("seed","随机种子",4294967295)}
      <p class="muted">运行范围为 1 分钟至 7 天。从基础状态启动，每个任务使用独立的 Mock MES 数据库。</p>
      <div class="actions"><button class="primary" type="submit" id="submit-run">提交预热</button><span id="form-status" role="status"></span></div></form>
      <section class="card stack" id="job-progress" aria-label="运行状态"></section></div>
      <section class="card stack"><h2>本次写入目标</h2><div class="choices" role="group" aria-label="目标 MES">
      <label class="choice"><input type="radio" name="target" checked><strong>Mock MES</strong><span class="pill">本地预热</span></label>
      ${["Odoo","OpenMES","Carbon"].map(name =>
        `<label class="choice unavailable"><input type="radio" name="target" disabled><strong>${name}</strong><span class="pill neutral">写入待接入</span></label>`).join("")}</div></section></div>`;
}

function jobPanel(job, data) {
  if (!job) return "<h2>运行状态</h2><p>等待提交任务。</p>";
  const {plan, phase, minute} = job;
  const current = ["preparing","advancing","reconciling"].indexOf(phase);
  return `<div class="card-head"><h2>运行状态</h2><span class="pill ${["failed","interrupted"].includes(phase)?"warn":""}">${escape(plan.id.slice(0,8))}</span></div>
    <div class="run-panel"><p id="current-phase" role="status">${phases[phase] || "正在读取运行状态"}</p>
    <ol>${headings.map((title,i)=>`<li ${current===i?'aria-current="step"':phase==="accepted"||current>i?'class="done"':""}>${title}</li>`).join("")}</ol>
    <label for="elapsed">已提交 ${minute} / ${plan.minutes} 模拟分钟</label>
    <progress id="elapsed" value="${minute}" max="${plan.minutes}"></progress></div>
    ${phase === "accepted" ? `<ul>${(data?.checks || []).map(check=>`<li>${escape(check)}</li>`).join("")}</ul>
    ${link("在首页查看此快照",`#home?snapshot=${encodeURIComponent(plan.id)}`)}` : ""}`;
}

function verify() {
  const recent = [...state.jobs].sort((a,b)=>b.created.localeCompare(a.created));
  return heading("验证中心","查看系统保留的运行状态、已提交分钟和验收快照。",link("去预热","#des")) +
    `<section class="card stack"><h2>运行历史</h2>${recent.length ? table(["运行","时长","状态","操作"],
       recent.map(({plan,phase}) => [escape(plan.id.slice(0,8)), `${plan.minutes} 分钟`, phases[phase],
         link("查看状态",`#des?job=${encodeURIComponent(plan.id)}`,"plain")])) : "<p>暂无运行记录。</p>"}</section>`;
}

function mcp() {
  return heading("MCP 接入","服务到服务的独立接入入口。",link("返回上一页",state.returnFromMcp)) +
    '<section class="card stack"><h2>连接地址</h2><p><code>https://&lt;部署域名&gt;/MCP</code></p><p>兼容小写 /mcp。使用 Streamable HTTP 及部署方发放的集成令牌。</p></section>';
}

async function api(path, options) {
  const response = await fetch(apiRoot + path, {...options, cache: "no-store"});
  if (!response.ok) throw Error(String(response.status));
  return response.json();
}

function render(page) {
  const admin = ["des","verify"].includes(page.page);
  const links = admin ? [
    ["des","#des","◷","DES 设置与预热"], ["verify","#verify","✓","验证中心"],
    ["settings","/settings","⚙","站点设置"], ["about","/about","ⓘ","项目介绍"],
  ] : [
    ["home","#home","▦","运营概览"],
    ["evidence",state.evidence && page.snapshot ? evidenceLink(page.snapshot,page.topic) : "#home","≡","异常明细"],
  ];
  $("#crumb").textContent = `${admin ? "后台" : "工作台"} / ${titles[page.page]}`;
  $("#nav").innerHTML = links.map(([key,href,icon,label])=>
    `<a class="nav-btn" href="${escape(href)}" title="${label}" aria-label="${label}"
    ${page.page === key ? 'aria-current="page"' : ""}><span class="glyph" aria-hidden="true">${icon}</span>
    <span class="caption">${label}</span></a>`).join("");
  document.querySelectorAll("[data-mode]").forEach(button =>
    button.setAttribute("aria-pressed", String((button.dataset.mode === "admin") === admin)));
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
  state.evidence = null;
  state.job = null;
  render(page);
  try {
    const jobs = await api("/jobs");
    if (version !== routeVersion) return;
    state.jobs = jobs;
    if (["home","evidence"].includes(page.page) && page.snapshot) {
      const candidate = jobs.find(job => job.plan.id === page.snapshot && job.phase === "accepted");
      if (candidate) {
        const data = await api(`/snapshots/${encodeURIComponent(page.snapshot)}`);
        if (version !== routeVersion) return;
        state.evidence = data;
      }
    }
    if (page.page === "des") {
      const id = page.job || jobs.find(job => !terminal(job.phase))?.plan.id;
      if (id) {
        if (!page.job) {
          state.lastAdmin = `#des?job=${encodeURIComponent(id)}`;
          history.replaceState(null,"",state.lastAdmin);
        }
        updateJob(id,version);
      } else updateSubmit();
      return;
    }
    render(page);
  } catch {
    if (version === routeVersion) $("#main").insertAdjacentHTML("afterbegin",'<p class="note warn" role="alert">暂时无法读取运行数据，请重试。</p>');
  }
}

function updateSubmit() {
  const button = $("#submit-run");
  if (button) button.disabled = state.pending || Boolean(state.job && !terminal(state.job.phase));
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
        host.innerHTML = '<p class="note warn">找不到此任务。可从验证中心查看已有任务。</p>';
        return;
      }
      host.innerHTML = '<p class="note warn">暂时无法读取进度，将重试。</p>';
      poll = setTimeout(()=>updateJob(id,version),2000);
    }
  } finally {
    if (version === routeVersion) updateSubmit();
  }
}

document.addEventListener("click", event=>{
  const button = event.target.closest("button");
  if (button?.dataset.mode) location.hash = button.dataset.mode === "admin" ? state.lastAdmin : state.lastWork;
  if (button?.dataset.page === "mcp") {
    if (route().page !== "mcp") state.returnFromMcp = location.hash || "#home";
    location.hash = "mcp";
  }
  if (button?.id === "collapse") {
    const collapsed = $("#shell").classList.toggle("collapsed");
    button.setAttribute("aria-expanded",String(!collapsed));
    button.setAttribute("aria-label",collapsed?"展开侧栏":"折叠侧栏");
  }
});
document.addEventListener("change",event=>{
  if (event.target.id === "choose-snapshot") location.hash = event.target.value ?
    `home?snapshot=${encodeURIComponent(event.target.value)}` : "home";
});
document.addEventListener("input",event=>{
  if (event.target.closest("#preheat-form")) {
    state.draft[event.target.name] = event.target.value;
    state.request = null;
  }
});
document.addEventListener("submit",async event=>{
  if (event.target.id !== "preheat-form") return;
  event.preventDefault();
  if (state.pending || (state.job && !terminal(state.job.phase))) return;
  const data = new FormData(event.target);
  const minutes = Number(data.get("days"))*1440+Number(data.get("hours"))*60+Number(data.get("minutes"));
  if (minutes < 1 || minutes > 10080) {
    $("#form-status").textContent = "请输入 1 分钟至 7 天的总时长。";
    return;
  }
  const version = routeVersion;
  state.pending = true;
  updateSubmit();
  try {
    state.request ||= {id: crypto.randomUUID().replaceAll("-",""), target:"mock", minutes, seed:Number(data.get("seed"))};
    const {id} = await api("/jobs", {method:"POST",headers:{"content-type":"application/json","x-mom-workbench":"1"},
      body:JSON.stringify(state.request)});
    state.request = null;
    if (version === routeVersion) location.hash = `des?job=${encodeURIComponent(id)}`;
  } catch (error) {
    if (version === routeVersion) $("#form-status").textContent = error.message === "409" ?
      "已有预热任务在运行，请到验证中心查看。" : "暂时无法确认提交，请重试。";
  } finally {
    state.pending = false;
    updateSubmit();
  }
});
window.addEventListener("hashchange",navigate);
navigate();
