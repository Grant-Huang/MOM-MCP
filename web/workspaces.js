// Trusted navigation shows deployment facts and versioned sample definitions.
const main = document.getElementById("main");
const requested = new URLSearchParams(location.search).get("view");
const modeling = location.pathname === "/modeling";
const labels = {factory:"工厂结构", rules:"事件规则", templates:"场景模板", versions:"模型版本"};
const current = Object.hasOwn(labels, requested) ? requested : "factory";
const workspace = modeling ? "仿真建模" : "系统管理";

function text(tag, value) {
  const node = document.createElement(tag);
  node.textContent = value;
  return node;
}

function link(label, href) {
  const node = text("a", label);
  node.className = "secondary action-link";
  node.href = href;
  return node;
}

function section(title, ...content) {
  const node = document.createElement("section");
  node.className = "card stack";
  node.append(text("h2", title), ...content);
  return node;
}

function description(title, value) {
  return text("p", title + " · " + value);
}

async function read(path) {
  const response = await fetch(path, {cache:"no-store"});
  if (!response.ok) throw new Error(String(response.status));
  return response.json();
}

function modelPage(deployment) {
  const model = deployment.model;
  if (current === "rules") {
    const rules = model.rules.map(rule => description(
      rule.event === "work_order_arrival" ? "工单到达" : rule.event,
      `${rule.delay.min_minutes} 至 ${rule.delay.max_minutes} 分钟`));
    return [section("W-A 样例事件规则", ...rules, link("查看仿真调试", "/#des"))];
  }
  if (current === "templates") {
    const templates = deployment.templates ?? [{
      scenario_id: model.scenario_id, version: model.scenario_version,
      title: model.title, download: "/modeling/template.json",
    }];
    const select = document.createElement("select");
    select.id = "scenario-template";
    select.setAttribute("aria-label", "场景模板");
    for (const item of templates) {
      const option = document.createElement("option");
      option.value = item.scenario_id;
      option.textContent = `${item.title} · 版本 ${item.version}`;
      select.append(option);
    }
    const summary = text("p", "");
    const download = link("下载所选模板", templates[0].download);
    const show = () => {
      const item = templates.find(entry => entry.scenario_id === select.value) ?? templates[0];
      summary.textContent = `${item.title} · ${item.scenario_id} · 版本 ${item.version}`;
      download.href = item.download;
    };
    select.addEventListener("change", show);
    show();
    const label = text("label", "选择带版本的场景模板");
    label.htmlFor = "scenario-template";
    return [section("内置场景模板", label, select, summary,
      text("p", "五域模板已包含工艺设备、工单到达与交期、班次产能、自动终检和返工、工单阶段以及库存收发与盘点。下载后按受信命令生成、注册、推进和绑定，不必改业务库。"),
      download, link("查看场景注册步骤", "/README.md#p1-场景工具"))];
  }
  if (current === "versions") {
    return [section("W-A 模型版本", description(model.title, `${model.name} · 模型版本 ${model.version}`),
      description("场景登记", `${model.scenario_id} · 版本 ${model.scenario_version}`),
      link("查看场景模板", "/modeling?view=templates"))];
  }
  return [section(model.title, description("车间", model.flow.workshops.join("、")),
    description("工作中心", model.flow.work_centers.map(center => center.id).join("、")),
    description("登记设备", model.flow.devices.length + " 台"),
    link("使用场景模板", "/modeling?view=templates"),
    deployment.settings
      ? link("查看站点设置", "/settings")
      : text("p", "本站点设置未启用。需要管理配置时，请由部署人员为本机服务指定获准站点。"))];
}

function modelContext(model) {
  const bar = document.createElement("aside");
  bar.className = "scope-bar";
  bar.setAttribute("aria-label", "当前上下文");
  const line = document.createElement("div");
  line.className = "scope-line";
  const environment = text("span", "内置模拟");
  environment.className = "scope-env simulated";
  line.append(environment, text("span", `${model.title} · 场景版本 ${model.scenario_version}`));
  const evidence = document.createElement("details");
  evidence.append(text("summary", "来源与证据"),
    text("p", `内置场景 ${model.scenario_id} · 模型版本 ${model.version} · 尚无运行时钟。`),
    link("核对独立发布范围", "/#mcp"));
  bar.append(line,evidence);
  return bar;
}

async function render() {
  document.title = "MOM-MCP · " + (modeling ? labels[current] : workspace);
  momUI.navigation(modeling ? current : "system", modeling ? "modeling" : "system",
    modeling ? workspace + " / " + labels[current] : workspace);
  main.replaceChildren(text("h1", modeling ? labels[current] : workspace));
  if (!modeling) {
    main.append(section("高级验收", text("p", "受信操作者可检查工具发现、调用与原始响应。"),
      link("打开接入验收台", "/acceptance"), link("打开场景验收台", "/scenarios")));
    return;
  }
  const loading = text("p", "正在读取有效配置。");
  loading.setAttribute("role", "status");
  main.append(loading);
  try {
    const deployment = await read("/api/workspaces");
    loading.replaceWith(modelContext(deployment.model), ...modelPage(deployment));
  } catch {
    loading.textContent = "暂时无法读取模型。请检查本机服务并重试。";
    const retry = text("button", "重试");
    retry.type = "button";
    retry.className = "secondary";
    retry.addEventListener("click", render);
    main.append(retry);
  }
}

render();
