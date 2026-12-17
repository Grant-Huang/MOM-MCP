const screen = document.querySelector("#screen");
const metric = (label, value, unit, note, href) => {
  const body = `<span class="label">${label}</span><strong>${value}<small>${unit}</small></strong><span class="note">${note}</span>`;
  return href ? `<a class="metric" href="#${href}">${body}<span class="arrow" aria-hidden="true">↗</span></a>` : `<div class="metric">${body}</div>`;
};
const table = (caption, columns, rows) => `<div class="table-wrap"><table class="data-table"><caption>${caption}</caption><thead><tr>${columns.map(column => `<th scope="col">${column}</th>`).join("")}</tr></thead><tbody>${rows.map(row => `<tr>${row.map(cell => `<td>${cell}</td>`).join("")}</tr>`).join("")}</tbody></table></div>`;
const title = (heading, detail, mode = "演练样本", scope = "W-A · 合成业务数据", scopeDetail = mode === "演练样本" ? "各指标按所属记录窗口展示" : "固定验收记录 · 非实时") => `<div class="heading"><div><p class="context">${mode}</p><h1>${heading}</h1><p>${detail}</p></div><div class="scope"><strong>${scope}</strong>${scopeDetail}</div></div>`;
const panel = (heading, detail, content) => `<section class="panel"><h2>${heading}</h2><p>${detail}</p>${content}</section>`;
const chip = (text, type = "") => `<span class="badge ${type}">${text}</span>`;

// These are scoped catalog samples. Source names and operation IDs are illustrative.
const domains = {
  mes: { label: "MES/MOM", sources: ["OpenMES", "Odoo", "Carbon"] },
  erp: { label: "ERP", sources: ["Odoo", "Carbon"] },
};
const roles = { operator: "车间员工", inventory: "库存员工", analyst: "运营分析员" };
const versions = { OpenMES: "faccc52", Odoo: "19.0 Community", Carbon: "05bd067c" };

function mappingID(item, source) {
  return `${item.id} / ${source}`;
}
const operationSamples = [
  { domain: "mes", capability: "工单执行", operation: "读工单状态", id: "mes.work_order.read_status", roles: ["operator", "analyst"], maps: {
    OpenMES: ["工单详情 HTTP", "隔离接口验证", "示例 v1"], Odoo: ["制造单 JSON-2", "隔离接口验证", "示例 v2"], Carbon: ["Job 社区 REST", "隔离接口验证", "示例 v1"],
  } },
  { domain: "mes", capability: "设备效率", operation: "读产线日 OEE", id: "mes.line.read_oee_day", roles: ["analyst"], maps: {
    OpenMES: ["日产线 OEE HTTP", "隔离接口验证", "示例 v1"],
  } },
  { domain: "erp", capability: "库存台账", operation: "读实物盘点差异", id: "erp.inventory.read_cycle_count", roles: ["inventory", "analyst"], maps: {
    Odoo: ["库存量 JSON-2", "隔离接口验证", "示例 v1"],
  } },
  { domain: "erp", capability: "库存台账", operation: "读台账余额变化", id: "erp.inventory.read_balance_change", roles: ["inventory", "analyst"], maps: {
    Carbon: ["原生余额 SQL / PostgREST", "后端夹具验证", "示例 v1"],
  } },
];
const factory = {
  bindings: { mes: "OpenMES", erp: "Odoo" },
  enabled: new Set(operationSamples.map(({ id }) => id)),
  role: "analyst",
};

function options(values, selected) {
  return values.map(([value, label]) => `<option value="${value}"${value === selected ? " selected" : ""}>${label}</option>`).join("");
}

function providerCatalog() {
  return title("能力映射清单", "按业务域、能力和操作查阅各系统的来源映射与验证状态。", "MOM-MCP 提供者", "映射样本 · 只读", "软件证据与示例映射版本")
    + panel("厂商能力映射", "同一业务操作可以有多个候选来源。厂商原始目录及版本仍以厂商资料为准。",
      table("能力目录样本", ["业务域与能力", "业务操作", "候选来源与软件版本", "映射版本 · 示例", "原生入口", "验证状态"],
        operationSamples.flatMap(({ domain, capability, operation, id, maps }) =>
          Object.entries(maps).map(([source, [endpoint, status, revision]]) => [
            `${domains[domain].label} · ${capability}`, `${operation}<br><code>${id}</code>`, `${source}<br><code>${versions[source]}</code>`, revision, endpoint,
            chip(status, status === "后端夹具验证" ? "check" : ""),
          ]))))
    + `<p class="callout">例如「读工单状态」可映射到 Odoo、OpenMES 或 Carbon。工厂绑定 MES/MOM 后，客户端只看到该域选定的一个来源。<a href="#factory-tools">试一试工厂绑定 ↗</a></p>`;
}

function factoryTools() {
  const field = (name, label, values, selected) => `<div class="tool-field"><label for="factory-${name}">${label}</label>
    <select id="factory-${name}" name="${name}">${options(values, selected)}</select></div>`;
  const bindingFields = Object.entries(domains).map(([domain, { label, sources }]) => field(
    domain, `${label} 来源`, [["", "未绑定"], ...sources.map(source => [source, source])], factory.bindings[domain],
  )).join("");
  const enableFields = operationSamples.map(({ domain, id, operation }) =>
    `<label class="tool-toggle"><input type="checkbox" name="operation" value="${id}"${factory.enabled.has(id) ? " checked" : ""}> <span>${operation}<small>${domains[domain].label}</small></span></label>`).join("");
  return title("启用工具自测", "为每个业务域选一个来源，再切换样本角色核对可见工具。角色选择仅保存在本页内存中，正式员工授权由 AgentPod 管理。", "模拟工厂", "W-A · 本页自测配置", "浏览器会话 · 仅演练")
    + `<form id="factory-tool-form" class="grid">
      ${panel("业务域与员工", "同一个系统可分别绑定到 ERP 和 MES/MOM。", `<div class="tool-controls">${bindingFields}
      ${field("role", "样本角色", Object.entries(roles), factory.role)}</div>`)}
      ${panel("工厂启用的操作", "启用后仍需检查所选来源的映射和员工权限。", `<div class="tool-choices">${enableFields}</div>`)}
    </form><div id="factory-tool-results" aria-live="polite"></div>
    ${panel("试走一次只读调用", "按当前配置判断是否能派发。测试记录会保留当时的绑定和映射版本。", `
      <form id="factory-call-form" class="inline-form">
        <label class="tool-field">操作<select name="operation">${options(operationSamples.map(item => [item.id, item.operation]), operationSamples[0].id)}</select></label>
        <button class="inline-action" type="submit">模拟一次调用</button>
      </form><p id="factory-call-status" class="small-note" role="status"></p>
      <a class="context-link" href="#factory-calls">查看本厂调用记录 ↗</a>`)}`;
}

function resolveFactoryOperation(item) {
  const source = factory.bindings[item.domain];
  const mapping = item.maps[source];
  let reason;
  if (!factory.enabled.has(item.id)) reason = "工厂未启用";
  else if (!source) reason = "业务域未绑定";
  else if (!mapping) reason = "所选来源未接入此操作";
  else if (!item.roles.includes(factory.role)) reason = "当前角色无权限";
  return { source, mapping, reason };
}

function renderFactoryToolResults() {
  const visible = [];
  const excluded = [];
  for (const item of operationSamples) {
    const { source, mapping, reason } = resolveFactoryOperation(item);
    if (reason) excluded.push([item.operation, domains[item.domain].label, source || "—", reason]);
    else visible.push([item.operation, `<code>${item.id}</code>`, source, mapping[1]]);
  }
  document.querySelector("#factory-tool-results").innerHTML = `<div class="grid tool-results">
    ${panel("客户端可见工具", `${roles[factory.role]}可见 ${visible.length} 项。此处是发现预览。`, visible.length
      ? table("此角色的工具列表", ["操作", "工具 ID", "唯一来源", "验证状态"], visible) : `<p class="empty-state">当前条件下没有可见工具。</p>`)}
    ${panel("未出现的操作", "查看当前配置下各操作未显示的首个原因。", excluded.length
      ? table("排除记录", ["操作", "业务域", "已选来源", "原因"], excluded) : `<p class="empty-state">当前样本操作均可见。</p>`)}
    </div><p class="callout">预览取工厂启用、所选来源已接入和角色有权限的交集。来源缺少映射时，该操作留在排除记录中。自测配置仅在本页会话生效。</p>`;
}
const phases = [
  ["等物料", 60, "waiting"], ["换型", 20, "other"], ["加工", 120, "process"],
  ["待检", 40, "waiting"], ["返工", 30, "rework"], ["移交", 30, "other"],
  ["未分类", 20, "unknown"], ["加工", 40, "process"],
];

function timeline() {
  return `<section class="panel"><div class="panel-top"><div><h2>工单时间花在哪</h2><p>WO-101 · 08:00 下达，14:00 完成</p></div><a href="#flow">查看分段 ↗</a></div>
    <div class="chart" role="img" aria-label="工单流转：${phases.map(([label, minutes]) => `${label} ${minutes} 分钟`).join("，")}">
      ${phases.map(([label, minutes, style]) => `<span style="flex:${minutes}" class="${style}" title="${label} ${minutes} 分钟"></span>`).join("")}</div>
    <div class="axis"><span>08:00</span><span>10:00</span><span>12:00</span><span>14:00</span></div>
    <div class="legend">${[["加工 160", "process"], ["等待 100", "waiting"], ["返工 30", "rework"], ["换型与移交 50", "other"], ["未分类 20", "unknown"]].map(([text, style]) => `<span><i class="${style}"></i>${text} 分钟</span>`).join("")}</div></section>`;
}

const sourceCards = () => `<div class="sources">
  <article class="source-card">${chip("原生接口 · 隔离验证")}<h2>OpenMES · 日产线</h2><strong>81.25% OEE</strong><p>计划 480 分钟、运行 420 分钟，390 / 400 件合格。</p><p>正式环境需限制产线绑定。</p></article>
  <article class="source-card">${chip("原生接口 · 隔离验证")}<h2>Odoo · 实物盘点</h2><strong>−3 件盘差</strong><p>样本账面 20、实点 17。实点为零和未盘点分别保留。</p><p>原生记录没有实际盘点时点。</p></article>
  <article class="source-card">${chip("原生 SQL · 后端夹具", "check")}<h2>Carbon · 台账锚点</h2><strong>20 → 13 件</strong><p>净变动 −7，未核对领用、移库等明细。</p><p>完整后端和真实员工会话待验。</p></article>
</div>`;

const pages = {
  provider: providerCatalog,
  "factory-tools": factoryTools,
  overview: () => title("车间运营概览", "从等待、质量、停机和库存异常进入证据明细。") + `
    <div class="run-context"><span>${chip("固定验收样本", "gap")} 各指标保留各自的数据范围与时间窗口。</span><a class="context-link" href="#preheat">仿真与预热 ↗</a></div><div class="metrics">
    ${metric("记录到的工单等待", "100", "分钟", "WO-101 · 等物料与待检", "flow")}
    ${metric("一次通过率", "89.80%", "", "首检结果覆盖 98 / 100 件", "quality")}
    ${metric("故障停机覆盖", "70", "分钟", "MILL-01 · 重叠时段只计一次", "equipment")}
    ${metric("期末可发库存", "96", "件", "STEEL-A · WH-1 · 七天台账窗", "inventory")}
    </div><div class="grid">${timeline()}${panel("优先核对", "先确认缺口，再决定改善动作。", `<ul class="decisions">
    <li><strong><a href="#flow">核对缺料等待</a></strong><span>WO-101 等物料 60 分钟，先查看供料时间和库位。</span></li>
    <li><strong><a href="#quality">核对返工造成的损失</a></strong><span>一次通过率 89.80%，最终良率 96.91%，查看返工记录。</span></li>
    <li><strong><a href="#equipment">复核逾期保养</a></strong><span>MILL-01 两项过期，最长一项逾期 27 小时。</span></li></ul>`)}</div>
    ${panel("本厂数据核对", "工单、质量、设备和库存使用各自的验收样本。切换自测绑定或预热方案后，样本读数仍对应原验收记录。", `<a class="context-link" href="#factory-calls">查看本厂绑定及调用 ↗</a>`)}`,
  flow: () => title("工单流转", "查看耗时发生在哪个环节，以及交期差异。") + `<div class="metrics">${metric("下达至完成", "6", "小时", "WO-101 · 08:00–14:00")}${metric("记录到的等待", "100", "分钟", "等物料 60，待检 40")}${metric("超出交期", "30", "分钟", "计划交期 13:30")}${metric("未分类", "20", "分钟", "原始事件未覆盖")}</div><div class="grid">${timeline()}${panel("用这些数据判断什么", "本样本使用单工单的主时间线。", `<ul class="decisions"><li><strong>缺料与等检分开处理</strong><span>优先核对供料时点，质量等待单独检查检验排队。</span></li><li><strong>保留无记录的区间</strong><span>13:00–13:20 无可归类记录，暂留证据缺口。</span></li></ul>`)}</div>${panel("阶段明细", "来自合成业务演练。", table("WO-101", ["活动","分钟"], phases.map(([label, duration]) => [label,duration])))}`,
  quality: () => title("质量与返工", "同时查看首次判定、最终处置和记录覆盖。") + `<div class="metrics">${metric("一次通过率", "89.80%", "", "88 / 98 件首次结果已知")}${metric("结案良率", "96.91%", "", "94 / 97 件已结案")}${metric("有返工记录", "9", "件", "本工序 · 去重件数")}${metric("最终报废", "3", "件", "含返工后报废")}</div><div class="grid">${panel("工序质量样本", "GEAR-A-MILL · 100 件进入同一工序。", table("结算口径", ["记录","件数"], [["首次通过",88],["返工后通过",6],["报废",3],["仍在返工",1],["两种结果均未知",2]]))}${panel("用这些数据判断什么", "先核对同一批次的首次和最终结果。", `<ul class="decisions"><li><strong>找出被返工弥补的初次损失</strong><span>两项良率的分母不同，比较时同时看件数和覆盖。</span></li><li><strong>避免把无首检当作首检失败</strong><span>无首检仍可有最终处置，分别计入各自证据。</span></li></ul>`)}</div>` ,
  equipment: () => title("设备运维", "查看真实停机覆盖和预防保养的到期执行。") + `<div class="metrics">${metric("故障停机覆盖", "70", "分钟", "MILL-01 · 重叠合并")}${metric("平均恢复时间", "25", "分钟", "两项本窗内已恢复")}${metric("未恢复故障", "1", "起", "班次窗口结束时")}${metric("保养过期", "2", "项", "15:00 截点 · 最长 27 小时")}</div><div class="grid">${panel("故障与恢复", "MILL-01-SHIFT · 08:00–16:00。", table("合成停机记录", ["记录","停机","在窗口内恢复"], [["主轴 F-1","09:00","09:40"],["冷却 F-2","09:20","09:30"],["主轴 F-3","15:30",chip("未恢复","check")]]))}${panel("保养积压", "任务按过期时间排序。", table("15:00 时的保养状态", ["任务","状态"], [["PM-01","过期 27 小时"],["PM-02","过期 2 小时"],["PM-06","刚到期"]]))}</div><div class="callout"><strong>源证据</strong>　OpenMES 有隔离工位 30 分钟故障读回和全产线 81.25% OEE 读回。两份结果的范围各自独立。</div>` ,
  inventory: () => title("供需与库存", "区分承诺缺口、账面变化和实物盘差。") + `<div class="metrics">${metric("超剩余到期需求", "30", "件", "GEAR-A · 到期需求 120 件")}${metric("到期需求未覆盖", "30", "件", "GEAR-B · 到期需求 100 件")}${metric("可发库存覆盖", "7.47", "天", "STEEL-A · 按历史耗用估算")}${metric("实物盘差", "−5", "件", "STEEL-A · 对齐盘点时点")}</div><div class="grid">${panel("供需量对照", "窗口内数量对照，以各物料为单位。", table("计划复核输入", ["物料","到期需求","结果"], [["GEAR-A",120,"新增合格供给超剩余需求 30"],["GEAR-B",100,"当期供给缺 30"],["GEAR-C","未知","暂留空"]]))}${panel("盘点与库龄", "不同记录分别对账。", table("库存证据", ["记录","观察"], [["STEEL-A 收发","期末 150 件，≥90 天 20 件，库龄未知 15 件"],["STEEL-A 盘点","盘点时账面 144，实点 139"],["INSERT-B 台账","收发差 1 件，覆盖天数留空"]]))}</div><p class="callout"><strong>使用提示</strong>　超出窗口内需求的产量可作为提前备货或批量约束的核查线索。Odoo 原生读回盘点差异，Carbon 夹具读回台账余额，两项证据分别展示。</p>` ,
  workforce: () => title("人员动线与技能", "先核对记录覆盖，再做按班组的改善分析。", "数据方案", "待建立来源绑定") + `<div class="grid">${panel("人员空走", "OpenMES 已可记录活动起止和 travel 类型。", table("需新增或核验的字段", ["字段","支持的分析"], [["起点、终点、起止时间","按工位对统计移动耗时"],["运输任务与空载状态","区分空载、载货、未知"],["可信道路距离及版本","按布局比较距离，缺数据只报时长"]]))}${panel("技能调配", "Carbon 有员工技能、工位资格、班次与工时接口。", table("需对齐的记录", ["字段","支持的分析"], [["资质生效区间与工序要求","判定班次内是否具备所需资质"],["可用时段与实际任务","找出合资格但没有安排对应工序的时段"],["等待技能的工序需求","识别供给不足和调配机会"]]))}</div><p class="callout"><strong>当前可用读数</strong>　指标尚无现场样本。先从一个班组、一条路线、一个技能开始验收，只发布班组汇总和记录覆盖率。</p>` ,
  sources: () => title("数据来源与接入", "查看每条证据落在哪一层，以及连接由谁配置。", "接入状态", "隔离验证 · 正式部署待验收") + sourceCards() + `<div class="grid">${panel("连接职责", "将业务来源与 Agent 客户端的连接分开配置。", `<div class="paths"><div><b>MES / ERP</b>各自的角色与可见范围</div><div><b>MOM-MCP</b>来源绑定、读回与分析口径</div><div><b>AgentPod</b>连接端点、员工授权与调用策略</div></div>${table("设置入口", ["责任方","配置内容"], [["MOM-MCP 部署方","批准的来源地址、数据库/公司、站点、运行、固定记录和凭据引用"],["AgentPod 管理员","注册世界或 MCP 连接，绑定员工身份和工具访问范围，查看连接检查结果"]])}`)}${panel("现有接口与待接入", "此页面用于查看证据和交接信息。", `<ul class="decisions"><li><strong>世界协议</strong><span>现有只读端点支持工单快照和事件续读。</span></li><li><strong>运营分析 MCP</strong><span>独立快照原型可读 10 项业务分析。运维、库存及质量尚未登记为世界协议对象。</span></li><li><strong>正式接线</strong><span>需要真实身份与站点的批准绑定及范围内外验证。</span></li></ul>`)}</div><p class="callout"><strong>凭据位置</strong>　来源凭据由受信部署配置管理。这个静态原型只展示边界和状态，页面无需输入来源密钥。</p>`,
};

function render() {
  const hash = location.hash.slice(1);
  const page = Object.hasOwn(pages, hash) ? hash : "weekly";
  const provider = page.startsWith("provider") || page === "sources";
  document.querySelector("#factory-navigation").hidden = provider;
  document.querySelector("#provider-navigation").hidden = !provider;
  for (const [id, active] of [["factory-view", !provider], ["provider-view", provider]]) {
    const link = document.getElementById(id);
    if (active) link.setAttribute("aria-current", "true");
    else link.removeAttribute("aria-current");
  }
  screen.innerHTML = pages[page]();
  if (page === "factory-tools") {
    renderFactoryToolResults();
    document.querySelector("#factory-tool-form").addEventListener("change", ({ target }) => {
      if (target.name === "operation") {
        if (target.checked) factory.enabled.add(target.value);
        else factory.enabled.delete(target.value);
      } else if (target.name === "role") factory.role = target.value;
      else factory.bindings[target.name] = target.value;
      renderFactoryToolResults();
    });
  }
  for (const link of document.querySelectorAll(".sidebar nav a")) {
    if (link.hash === `#${page}`) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  }
  bindOperationsPage(page);
  window.scrollTo(0, 0);
}
