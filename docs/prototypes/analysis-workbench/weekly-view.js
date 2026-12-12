// The weekly panel and all five drilldowns use the same verified run export.
const weeklyTopics = {
  lean: { label: "精益生产", question: "订单到首道开工，时间花在哪？", axis: "开工前历时中位数 · 分钟", series: "prestart" },
  manufacturing: { label: "制造运营", question: "每天进来多少工单，产出多少合格品？", axis: "当日入库的合格品 · 件", series: "good" },
  equipment: { label: "设备运维", question: "振动停机集中在哪一天？", axis: "VMC-01 故障停机 · 分钟", series: "stopMinutes" },
  inventory: { label: "库存分析", question: "原料库存何时降到零？补料到账后发生了什么？", axis: "RAW-01 每日期末账面库存 · 件", series: "rawClosing" },
  quality: { label: "质量分析", question: "首检合格多少？还有多少待处置？", axis: "当日完检未通过 · 件", series: "failed" },
};

const weeklyNumber = value => value == null ? "—" : new Intl.NumberFormat("zh-CN").format(value);
const weeklyDay = day => `第 ${day.day} 天`;

function weeklyMetrics(topic, totals) {
  const cards = {
    lean: [
      ["开工前历时中位数", totals.medianPrestart, "分钟", `${totals.started} 张已开工工单`],
      ["进单到完工中位数", totals.medianFlow, "分钟", `${totals.closed} 张已完工工单`],
      ["期末尚未开工", totals.unstarted, "张", `其中 ${totals.shortages} 张读回为缺料`],
    ],
    manufacturing: [
      ["新进工单", totals.orders, "张", "来自工单进入事件"],
      ["已确认完工", totals.closed, "张", "以工单完工记录为准"],
      ["合格品入库", totals.good, "件", "与产出趋势、收货和序列号关联"],
    ],
    equipment: [
      ["振动停机", totals.faults, "起", "设备 VMC-01"],
      ["停机覆盖", totals.stopMinutes, "分钟", "按时间窗口合计"],
      ["平均恢复", totals.mttr, "分钟", `${totals.restored} 起已恢复故障`],
    ],
    inventory: [
      ["期初库存", totals.stockOpening, "件", "原料 LOT-1"],
      ["补料 / 生产耗用", `${totals.stockReceived} / ${weeklyNumber(totals.stockConsumed)}`, "件", "按原料台账过账"],
      ["期末库存", totals.stockClosing, "件", "对账差额 0 件"],
    ],
    quality: [
      ["一次通过率", totals.firstPass, "%", `${weeklyNumber(totals.passed)} 件首检通过`],
      ["首检未通过", totals.failed, "件", "待处置，未入合格品库存"],
      ["首检结果覆盖", totals.firstCoverage, "%", `${totals.awaitingResult} 件已派质检待结果`],
    ],
  };
  return cards[topic].map(([name, value, unit, note]) => metric(name,
    typeof value === "number" ? weeklyNumber(value) : value, unit, note)).join("");
}

function renderWeeklyPanel(topic) {
  const { question, axis, series } = weeklyTopics[topic];
  const { days, totals, faults } = weeklyEvidence;
  const max = Math.max(1, ...days.map(day => day[series] ?? 0));
  const details = {
    lean: () => table("每日开工", ["日期", "新进工单", "已开工工单的开工前历时中位数"],
      days.map(day => [weeklyDay(day), day.arrivals, weeklyNumber(day.prestart)])),
    manufacturing: () => table("每日进单、入库", ["日期", "新进工单", "合格品入库"],
      days.map(day => [weeklyDay(day), day.arrivals, day.good])),
    equipment: () => table("最近五起停机", ["故障编号", "起始分钟", "恢复分钟", "本窗停机"],
      faults.slice(-5).reverse().map(fault => [
        fault.ref, fault.start, fault.end ?? "未恢复", `${(fault.end ?? weeklyEvidence.minutes) - fault.start} 分钟`,
      ])),
    inventory: () => table("每日原料台账", ["日期", "补料", "耗用", "期末账面"],
      days.map(day => [weeklyDay(day), day.rawReceipts, day.rawConsumed, day.rawClosing])),
    quality: () => table("每日已记录的首检结果", ["日期", "通过", "未通过", "一次通过率"],
      days.map(day => {
        const firstResults = day.passed + day.failed;
        const rate = firstResults ? `${(100 * day.passed / firstResults).toFixed(2)}%` : "—";
        return [weeklyDay(day), day.passed, day.failed, rate];
      })),
  };
  const notes = {
    lean: `开工前历时含等料、排队和非班次时间。工单 <strong>${totals.flowSample.order}</strong> 从放行至完工 ${totals.flowSample.elapsed} 分钟，能确认的机加工 ${totals.flowSample.processed} 分钟，其余 ${totals.flowSample.unclassified} 分钟保留未分类。`,
    manufacturing: "进单、完工和合格品入库分别对账。此车间运行没有核实交期，准交率留空。",
    equipment: `两次停机之间从上次恢复起算，平均经过 ${totals.meanBetween} 日历分钟，范围 ${totals.minBetween}–${totals.maxBetween} 分钟。缺少同口径的设备实际运行分钟，运行口径的平均故障间隔和设备综合效率留空。`,
    inventory: `第 ${weeklyNumber(totals.stockZeroAt)} 分钟账面首次为零，第 ${weeklyNumber(totals.replenishedAt)} 分钟补料入账。期末有 ${totals.shortages} 张工单读回为缺料。实物盘点、可发库存和库龄待核对。`,
    quality: `待处置数独立于报废和返工。另有 ${totals.awaitingDispatch} 张已完成装配、待派质检的工单。一次通过率只用首检结果已知的件数作分母。`,
  };
  const chart = `<div class="weekly-bars" role="img" aria-label="${axis}，${days.map(day =>
    `${weeklyDay(day)} ${weeklyNumber(day[series])}`).join("，")}">
    ${days.map(day => `<div class="weekly-bar-row"><span>${weeklyDay(day)}</span><div class="weekly-track">
      <div class="weekly-bar" style="width:${(day[series] ?? 0) / max * 100}%"></div>
      </div><strong>${weeklyNumber(day[series])}</strong></div>`).join("")}</div>`;
  return `<div class="metrics weekly-metrics">${weeklyMetrics(topic, totals)}</div><div class="grid">
    ${panel(question, axis, chart)}
    ${panel("证据明细", notes[topic], details[topic]())}
  </div>`;
}

function weeklyView() {
  return title("七天运营分析", "同一次车间运行，核对进单、生产、停机、原料和质量的相互影响。",
    "模拟工厂 · W-A", "已完成并复核 · 独立运行", "10,080 分钟 · UTC")
    + `<div class="run-context"><span><strong>运行区间</strong> ${weeklyEvidence.from.slice(0, 10)} 06:00 至 ${weeklyEvidence.until.slice(0, 10)} 06:00 UTC</span>
      <div class="run-links"><a class="context-link" href="#preheat">仿真与预热 ↗</a>
      <a class="context-link" href="#kpi-comparison">查看异常影响对照 ↗</a></div></div>
    <div class="weekly-topic-picker" role="group" aria-label="分析主题">${Object.entries(weeklyTopics).map(([id, item]) =>
      `<button type="button" aria-pressed="${id === "lean"}" data-topic="${id}">${item.label}</button>`).join("")}</div>
    <div id="weekly-panel" aria-live="polite">${renderWeeklyPanel("lean")}</div>
    <p class="callout">本页为离散事件仿真的已验收数据。人员动线、技能闲置和环境数据需要其他来源。<a href="#workforce">查看人员数据覆盖 ↗</a></p>`;
}

function bindWeeklyView() {
  const buttons = document.querySelectorAll(".weekly-topic-picker button");
  for (const button of buttons) {
    button.addEventListener("click", () => {
      for (const option of buttons) option.setAttribute("aria-pressed", String(option === button));
      document.querySelector("#weekly-panel").innerHTML = renderWeeklyPanel(button.dataset.topic);
    });
  }
}
