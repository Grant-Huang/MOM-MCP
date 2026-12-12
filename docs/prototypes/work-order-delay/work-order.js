const form = document.querySelector("#question");
const question = document.querySelector("#employee-question");
const status = document.querySelector("#status");
const answer = document.querySelector("#answer");
const submit = form.querySelector('[type="submit"]');
const byId = (id, text) => { document.getElementById(id).textContent = text; };
const labels = {
  completed_late: "已完工 · 迟交", completed_on_time: "按期完工",
  overdue_open: "已超期 · 未完工", open: "未完工", cancelled: "已取消", unknown_deadline: "交期未知",
};
const categories = {
  operational: "生产组织停工", material_shortage: "缺料停工", machine_failure: "设备故障",
  quality_hold: "质量暂扣", engineering_change: "工程变更", other: "其他停工",
};
const relation = {
  spans_deadline: "跨过交期", before_deadline: "交期前结束", at_or_after_deadline: "交期时或之后开始",
};
const formatTime = value => value ? new Date(value).toISOString().slice(0, 16).replace("T", " ") + " UTC" : "—";
const minutes = seconds => Number.isInteger(seconds / 60) ? seconds / 60 : (seconds / 60).toFixed(1);

function item(tag, text) {
  const node = document.createElement(tag);
  node.textContent = text;
  return node;
}

function show(result) {
  const { lookup, delay } = result;
  if (lookup.code === "AMBIGUOUS") {
    status.textContent = "有多张已授权工单使用这个编号，需由管理员确认唯一编号。";
    return;
  }
  if (lookup.code === "NOT_VISIBLE" || delay?.code === "NOT_VISIBLE") {
    status.textContent = "没有找到可查看的工单。";
    return;
  }
  const { evidence, observed_at: observedAt } = delay;
  const { due, late_seconds: late, stops, stop_evidence_status: state } = evidence;
  byId("answer-title", lookup.work_order);
  byId("outcome", labels[due.outcome]);
  byId("summary", `${lookup.source === "openmes" ? "OpenMES" : lookup.source} · ${lookup.site} · ${lookup.line}`);
  const facts = [["制造交期", formatTime(due.production.deadline)],
    ["实际完工", formatTime(due.production.completed_at)], ["超期", late === null ? "未知" : `${minutes(late)} 分钟`]];
  document.querySelector("#facts").replaceChildren(...facts.map(([label, value]) => {
    const row = document.createElement("div");
    row.append(item("dt", label), item("dd", value));
    return row;
  }));
  const summaries = {
    stops_recorded: "下列停工来自工单原始记录，可以用于核查迟交。根因仍需确认。",
    no_stops_recorded: "该工单没有已记录的停工，迟交原因未知。",
    unavailable: "停工历史目前不可用，迟交原因未知。",
  };
  byId("history-summary", summaries[state]);
  document.querySelector("#stops").replaceChildren(...(stops ?? []).map(stop => item("li",
    `${categories[stop.category]} · ${minutes(stop.observed_seconds)} 分钟 · ${relation[stop.deadline_relation] ?? "交期关系未知"} · ${formatTime(stop.stopped_at)} 至 ${stop.resumed_at ? formatTime(stop.resumed_at) : "尚未恢复"} · ${stop.evidence_ref}`)));
  document.querySelector("#trace").replaceChildren(
    item("li", `find_work_order · 找到 ${lookup.work_order}`),
    item("li", `read_work_order_delay · 读取 ${delay.reference} 的交期和停工记录`),
  );
  byId("observed", `来源 ${delay.source} · 观测 ${formatTime(observedAt)}`);
  answer.hidden = false;
}

form.addEventListener("submit", async event => {
  event.preventDefault();
  answer.hidden = true;
  // This prototype extracts one visible order number. An agent can pass the same number to MCP directly.
  const tokens = question.value.match(/(?<![A-Z0-9._/*%+-])WO-[A-Z0-9._/*%+-]+/gi) ?? [];
  const numbers = [...new Set(tokens.map(value => value.toUpperCase()))];
  if (numbers.length !== 1 || !/^WO-[A-Z0-9._/-]{1,61}$/.test(numbers[0])) {
    status.textContent = "请在问题里提供一个工单号，例如 WO-123。";
    return;
  }
  status.textContent = "正在查找工单并读取证据…";
  submit.disabled = true;
  try {
    const response = await fetch("/api/work-order-delay", {
      method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ order_number: numbers[0] }),
    });
    if (!response.ok) throw new Error("Unable to read work order");
    status.textContent = "";
    show(await response.json());
  } catch {
    status.textContent = "暂时无法读取工单，请重试。";
  } finally {
    submit.disabled = false;
  }
});

for (const button of document.querySelectorAll("[data-query]")) {
  button.addEventListener("click", () => {
    if (submit.disabled) return;
    question.value = button.dataset.query;
    form.requestSubmit();
  });
}
