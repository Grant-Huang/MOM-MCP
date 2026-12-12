// The browser keeps demonstration records in memory. Nothing here starts a run or calls an adapter.
const callHistory = [];
const demoClientCalls = [
  {
    id: "示例 EXT-001", consumer: "外部客户端 · AgentPod 演示", scope: "示例租户 / 工厂 A",
    operation: operationSamples[0], source: "OpenMES", instance: "示例车间实例",
    revision: operationSamples[0].maps.OpenMES[2], outcome: "模拟已派发", sourceCalls: 1,
  },
  {
    id: "示例 EXT-002", consumer: "外部客户端 · AgentPod 演示", scope: "示例租户 / 工厂 A",
    operation: operationSamples[2], source: "Odoo", instance: "",
    revision: "", outcome: "未调用 · 角色无权限", sourceCalls: 0,
  },
];

function callLog(caption, records) {
  if (records.length === 0) return '<p class="small-note">当前没有演示记录。</p>';
  return `<div class="evidence-log">${table(caption,
    ["调用方 / 范围", "业务操作", "选定的来源", "解析到的映射", "结果 / 来源请求"],
    records.map(record => [
      `${record.consumer}<span class="subline">${record.scope} · ${record.id}</span>`,
      record.operation.operation,
      `${record.source || "未绑定"}${record.instance ? `<span class="subline">${record.instance}</span>` : ""}`,
      record.revision ? `<code>${mappingID(record.operation, record.source)}</code><span class="subline">${record.revision}</span>` : "未解析",
      `${record.outcome}<span class="subline">${record.sourceCalls} 次 · 演示</span>`,
    ]))}</div>`;
}

function providerCalls() {
  return title("调用观测", "按调用方核对每次请求选了哪个来源、解析到哪个映射版本。", "MOM-MCP 提供者", "演示记录 · 服务端待接线", "仅演示 · 无实时采集")
    + panel("调用记录", "外部示例与本页自测分别标注。实际接线后，仅可观测经过 MOM-MCP 入口的请求。", `
      <div class="inline-form"><label class="tool-field">调用方
        <select id="consumer-filter">${options([["all", "全部"], ["external", "外部客户端"], ["local", "本地模拟工厂"]], "all")}</select>
      </label><a class="context-link" href="#factory-tools">生成本厂演示记录 ↗</a></div>
      <div id="provider-call-log" aria-live="polite"></div>`)
    + `<p class="callout">展示调用方、授权范围、操作、实例别名、映射版本和派发次数。客户端直连第三方的调用超出观测范围。只有工具发现或授权拦截时，来源请求数为零。</p>`;
}

function refreshProviderCalls(filter) {
  const records = filter === "external" ? demoClientCalls
    : filter === "local" ? callHistory : [...callHistory, ...demoClientCalls];
  document.querySelector("#provider-call-log").innerHTML = callLog("调用示例", records);
}

function factoryCalls() {
  return title("本厂来源与调用", "核对本厂当前绑定，追溯本次浏览器自测选择的映射。", "模拟工厂", "W-A · 本页自测记录", "浏览器会话 · 仅演练")
    + `<div class="stack">
      ${panel("当前来源", "每个业务域独立选择一个系统。修改绑定只影响后续自测。", table("本厂业务域",
        ["业务域", "当前来源", "范围"], Object.entries(domains).map(([key, domain]) => [
          domain.label, factory.bindings[key] || "未绑定", "本页演示配置",
        ])) + '<a class="context-link" href="#factory-tools">调整绑定与试走调用 ↗</a>')}
      ${panel("本厂调用记录", "保留每次自测的角色、来源和映射版本。此页只展示本厂记录。", callLog("W-A 调用自测", callHistory))}
      ${panel("仿真数据", "仿真分析样本来自本地数据。对 Mock MES（模拟制造执行系统）的直接访问不使用厂商能力映射。", '<a class="context-link" href="#preheat">查看运行与预热证据 ↗</a>')}
    </div>`;
}

function providerChanges() {
  const choices = operationSamples.flatMap((item, index) => Object.keys(item.maps).map(source =>
    [`${index}/${source}`, `${item.operation} · ${source}`]));
  return title("映射变更预览", "评估暂停单条映射会影响哪些操作，再提交正式变更审核。", "MOM-MCP 提供者", "影响预览 · 待接线", "只评估范围 · 不执行变更")
    + `<div class="grid">
      ${panel("预览暂停", "选择要评估的一条映射。当前浏览器的自测配置可参与评估。", `
        <label class="tool-field">候选映射<select id="change-mapping">${options(choices, choices[0][0])}</select></label>
        <div id="mapping-impact" aria-live="polite"></div>`)}
      ${panel("正式管控流程", "正式发布需要核对映射版本、已有绑定和近期消费情况。", `<ol class="compact-list">
        <li>生成新版本和差异，检查读取字段、权限以及被影响的工具。</li>
        <li>按仓库规则审核、会签并保留批准记录。</li>
        <li>发布或暂停，保留原版本及审计证据。回滚使用上一批准版本。</li>
        <li>工厂管理员另行调整本厂绑定。操作缺失时暂停对外提供。</li>
      </ol>`)}
      </div><p class="callout">暂停预览不会修改映射。外部部署影响需要按已授权的绑定数据和调用记录核对，当前状态为未知。</p>`;
}

function refreshMappingImpact(value) {
  const [index, source] = value.split("/");
  const item = operationSamples[Number(index)];
  const { reason } = resolveFactoryOperation(item);
  const usesMapping = factory.bindings[item.domain] === source;
  const impact = usesMapping ? reason ? `当前已不可用，原因是${reason}` : "此操作将从当前角色的工具列表移除" : "当前绑定不使用此映射";
  document.querySelector("#mapping-impact").innerHTML = table("影响范围", ["对象", "模拟结果"], [
    ["W-A 模拟工厂", `${impact}。来源不会自动切换。`],
    ["外部客户端", "未知 · 待核对部署绑定和实际调用记录"],
    ["已产生的审计记录", "保留当时的映射和版本"],
  ]);
}

// Scenarios cite existing acceptance evidence and distinguish future targets from passed cases.
const preheatScenarios = {
  weekly: {
    label: "W-A 七天运营", minutes: 10080, status: "已验收 · 独立运行",
    window: "两班连续推进 7 个日历日",
    evidence: "订单、故障与维修间隔采用正值截断正态分布。运行涵盖缺料补料、质检拒收和振动停机，业务结果见七天运营分析。",
  },
  checkpoint: {
    label: "W-A 快照分支", minutes: 170, status: "已验收 · 固定记录", window: "170 分钟保存，原运行推进至 180 分钟",
    evidence: "P25-21 已验证从快照开新运行，且原运行与分支独立。P25-23 验证了恢复基线。",
  },
  odoo: {
    label: "Odoo 数据准备", minutes: 1440, status: "验收目标", window: "1440 分钟目标窗口",
    evidence: "须独立核对仿真快照、Odoo 写入批次和回读。当前页面只有 Odoo 隔离读证据。",
  },
};

function preheatView() {
  return title("仿真与预热", "在分析前先把车间推进到所需状态，核对数据覆盖，再选定运行快照。", "模拟工厂", "W-A · 固定验收与方案预览", "分析运行按快照与窗口绑定")
    + `<div class="grid">
      ${panel("选择预热方案", "DES（离散事件仿真）按事件推进车间。这里可查看方案和已有验收。", `
        <label class="tool-field">车间方案<select id="preheat-scenario">${options(
          Object.entries(preheatScenarios).map(([id, scenario]) => [id, scenario.label]), "checkpoint",
        )}</select></label><div id="preheat-plan" aria-live="polite"></div>`)}
      ${panel("运行计划", "先确定启动方式和目标分钟。生成计划只用于复核参数。", `
        <form id="preheat-form" class="tool-controls">
          <label class="tool-field">起点<select name="start">
            <option value="基础状态">基础状态</option><option value="已批准快照">已批准快照</option>
          </select></label>
          <label class="tool-field">推进分钟<input name="minutes" type="number" min="1" step="1" required></label>
          <label class="tool-field">随机种子<input name="seed" type="number" min="0" step="1" placeholder="沿用车间设定"></label>
          <div><button class="inline-action" type="submit">生成计划预览</button></div>
        </form>
        <p id="preheat-status" class="small-note" role="status"></p>`)}
    </div><div class="stack">
      ${panel("运行与快照", "运行是一次仿真实例，快照保存某时点的运行状态。", `<ol class="compact-list">
        <li>选择车间和起点，记录班表、工艺、初始库存、故障及维修参数、随机种子。</li>
        <li>推进仿真时钟，核对事件时间边界和业务读回，再保存快照。</li>
        <li>从快照开独立分支。验收后为分析选定运行、快照和观察窗口。</li>
      </ol><p class="small-note">现有受信接口支持推进、保存、从快照打开及重置。原型只预览方案。</p>`)}
    ${panel("分析前的数据覆盖检查", "预热完成后，逐项核对记录及边界。缺项保留为空，指标按各自窗口计算。", table(
      "供分析使用的记录", ["方面", "核对的数据与可支持的分析", "当前可举的证据"],
      [
        ["人", "出勤、任务起止、移动路径与技能资格 · 排队、空走、技能闲置", "空走和技能闲置待建立来源绑定"],
        ["机", "设备状态、停机、修复、保养 · 停机和恢复时长", "合成维修样本；OpenMES 隔离故障及 OEE"],
        ["料", "期初、收发、在制和实点 · 缺料、超产、盘差", "合成库存窗；Odoo 隔离盘点及 Carbon 余额夹具"],
        ["法", "工单、工艺步骤、切换与等待 · 周期及瓶颈", "世界协议可读工单；工作台有合成流转样本"],
        ["环", "班次时区、工位布局及环境测量 · 按工况切分", "环境影响缺少对齐的现场证据"],
        ["测", "首检、最终处置、抽样范围 · 一次通过率、返工", "合成质量样本，现场连续测量待验"],
      ],
    ))}</div>
    <p class="callout">当前选项用于预览预热计划。七天运营分析使用一次独立的已验证运行。<a href="#weekly">查看已运行的七天分析 ↗</a></p>`;
}

function refreshPreheatPlan(id) {
  const scenario = preheatScenarios[id];
  document.querySelector("#preheat-form").elements.minutes.value = scenario.minutes;
  document.querySelector("#preheat-status").textContent = "";
  document.querySelector("#preheat-plan").innerHTML = table("方案证据", ["状态", "时间范围"], [
    [chip(scenario.status, id === "odoo" ? "check" : ""), scenario.window],
  ]) + `<p class="small-note">${scenario.evidence}</p>`;
}

function bindOperationsPage(page) {
  if (page === "weekly") {
    bindWeeklyView();
  } else if (page === "kpi-comparison") {
    bindKpiComparison();
  } else if (page === "provider-calls") {
    refreshProviderCalls("all");
    document.querySelector("#consumer-filter").addEventListener("change", event => refreshProviderCalls(event.target.value));
  } else if (page === "provider-changes") {
    const mapping = document.querySelector("#change-mapping");
    refreshMappingImpact(mapping.value);
    mapping.addEventListener("change", event => refreshMappingImpact(event.target.value));
  } else if (page === "preheat") {
    refreshPreheatPlan("checkpoint");
    document.querySelector("#preheat-scenario").addEventListener("change", event => refreshPreheatPlan(event.target.value));
    const form = document.querySelector("#preheat-form");
    const status = document.querySelector("#preheat-status");
    form.addEventListener("input", () => { status.textContent = ""; });
    form.addEventListener("submit", event => {
      event.preventDefault();
      const { start, minutes, seed } = form.elements;
      status.textContent = `计划从${start.value}推进 ${minutes.value} 分钟，随机种子${seed.value || "沿用车间设定"}。仿真尚未执行。`;
    });
  } else if (page === "factory-tools") {
    const form = document.querySelector("#factory-call-form");
    form.addEventListener("submit", event => {
      event.preventDefault();
      const operation = operationSamples.find(item => item.id === form.elements.operation.value);
      const { source, mapping, reason } = resolveFactoryOperation(operation);
      // Freeze the resolution inputs as labels for this call. Later bindings only affect new calls.
      const record = {
        id: `自测 WA-${String(callHistory.length + 1).padStart(3, "0")}`,
        consumer: "本地模拟工厂", scope: `W-A / ${roles[factory.role]}`,
        operation, source, instance: reason ? "" : "演示实例",
        revision: reason ? "" : mapping[2],
        outcome: reason ? `未调用 · ${reason}` : "模拟已派发",
        sourceCalls: reason ? 0 : 1,
      };
      callHistory.unshift(record);
      document.querySelector("#factory-call-status").textContent = `${record.id} · ${record.outcome}`;
    });
  }
}

Object.assign(pages, {
  "provider-calls": providerCalls,
  "provider-changes": providerChanges,
  "factory-calls": factoryCalls,
  preheat: preheatView,
  weekly: weeklyView,
  "kpi-comparison": kpiComparisonView,
});

const sidebarToggle = document.querySelector("#sidebar-toggle");
sidebarToggle.addEventListener("click", () => {
  const collapsed = document.body.classList.toggle("sidebar-collapsed");
  const label = collapsed ? "展开侧栏" : "折叠侧栏";
  sidebarToggle.setAttribute("aria-expanded", String(!collapsed));
  sidebarToggle.setAttribute("aria-label", label);
  sidebarToggle.title = label;
});

window.addEventListener("hashchange", render);
render();
