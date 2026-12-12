const kpiProfiles = {
  normal: { label: "正常", detail: "按日到货，设备正常，工单首检通过。" },
  shortage: { label: "仅缺料", detail: "第 2–4 天取消计划到货。等料占用了计划开机窗口，未到料订单仍保留原交期。" },
  faults: { label: "仅设备故障", detail: "振动停机打断工序，恢复后从剩余时长继续。班外停机不计入 OEE 损失分钟。" },
  rework: { label: "仅质量返工", detail: "首检未通过的批次回到同一设备，返工完成后方可交付。返工耗时计入实动时间。" },
  combined: { label: "综合异常", detail: "三种异常同时生效。停机时先归因故障，缺料等待和故障分钟不会重复计算。" },
};
const formatKpi = value => value.toFixed(2);
const percentKpi = value => formatKpi(value * 100);
const numberKpi = value => new Intl.NumberFormat("zh-CN").format(value);

function comparisonDetail(name) {
  const selected = kpiEvidence.groups.find(group => group.name === name);
  const baseline = kpiEvidence.groups[0];
  const change = (value, base, unit) => {
    const delta = formatKpi(value - base);
    return `${Number(delta) > 0 ? "+" : ""}${delta} ${unit}`;
  };
  const categories = [
    ["实动", selected.running, "process"],
    ["故障", selected.fault, "stopped"],
    ["等料", selected.materialWait, "waiting"],
    ["空闲", selected.idle, "other"],
  ];
  return `<div class="metrics weekly-metrics">
    ${metric("设备综合效率 OEE", percentKpi(selected.oee), "%", `较正常 ${change(selected.oee * 100, baseline.oee * 100, "个百分点")}`)}
    ${metric("准交率", percentKpi(selected.onTimeRate), "%", `${selected.onTime} / ${selected.due} 张到期工单 · 较正常 ${change(selected.onTimeRate * 100, baseline.onTimeRate * 100, "个百分点")}`)}
    ${metric("库存覆盖", formatKpi(selected.coverageDays), "天", `较正常 ${change(selected.coverageDays, baseline.coverageDays, "天")}`)}
  </div>
  <div class="grid">
    ${panel(`${kpiProfiles[name].label} · 时间与产出`, kpiProfiles[name].detail, `
      <div class="chart" role="img" aria-label="${categories.map(([label, value]) => `${label} ${value} 分钟`).join("，")}">
        ${categories.filter(([, value]) => value > 0).map(([label, value, style]) =>
          `<span class="${style}" style="flex:${value}" title="${label} ${value} 分钟"></span>`).join("")}
      </div><div class="legend">${categories.map(([label, value, style]) =>
        `<span><i class="${style}"></i>${label} ${numberKpi(value)} 分钟</span>`).join("")}</div>
      <p class="small-note">每组计划开机 ${numberKpi(selected.planned)} 分钟。返工 ${selected.reworkedOrders} 张，耗时 ${numberKpi(selected.reworkMinutes)} 分钟，已包含在实动中。</p>`)}
    ${panel("核对指标口径", "覆盖天数采用本组实际领用量。设备故障和返工可能因领用放缓而使覆盖天数上升。", table(
      "分子与分母", ["指标", "本组读数"], [
        ["时间开动率", `${numberKpi(selected.running)} / ${numberKpi(selected.planned)} 分钟 · ${percentKpi(selected.availability)}%`],
        ["性能开动率", `${percentKpi(selected.performance)}% · 首轮完工折算标准时间 / 实动时间`],
        ["首检通过率", `${selected.goodFirstPieces} / ${selected.firstPieces} 件 · ${percentKpi(selected.quality)}%`],
        ["准交（合格完工）", `${selected.onTime} / ${selected.due} 张 · 其中 ${selected.openDue} 张到期未完工`],
        ["可发原料", `${selected.book} 账面 − ${selected.reserved} 已占用 = ${selected.available} 件`],
        ["近七天领用", `${selected.issues} 件 · 日均 ${formatKpi(selected.issues / 7)} 件`],
      ],
    ))}
  </div>`;
}

function kpiComparisonView() {
  return title("异常影响对照", "同一订单序列、交期与班表，比较缺料、设备故障和质量返工。", "模拟工厂 · 单设备对照",
    "每组 7 个日历日", "五组均完成 · 同种子")
    + `<div class="stack">
      ${panel("正常与异常", "每个单因素组只切换一种异常。可选择任意组查看指标分子、分母和现场损失。", table(
        "五组实测", ["场景", "OEE", "准交率", "库存覆盖天数"], kpiEvidence.groups.map(group => [
          kpiProfiles[group.name].label, `${percentKpi(group.oee)}%`, `${percentKpi(group.onTimeRate)}%`, formatKpi(group.coverageDays),
        ]),
      ))}
      <div><div class="weekly-topic-picker" role="group" aria-label="对照组">${kpiEvidence.groups.map(group =>
        `<button type="button" data-profile="${group.name}" aria-pressed="${group.name === "combined"}">${kpiProfiles[group.name].label}</button>`,
      ).join("")}</div><div id="kpi-detail" aria-live="polite">${comparisonDetail("combined")}</div></div>
    </div>`;
}

function bindKpiComparison() {
  const buttons = document.querySelectorAll("[data-profile]");
  for (const button of buttons) {
    button.addEventListener("click", () => {
      for (const option of buttons) option.setAttribute("aria-pressed", String(option === button));
      document.querySelector("#kpi-detail").innerHTML = comparisonDetail(button.dataset.profile);
    });
  }
}
