const $ = (id) => document.getElementById(id);
const scenarios = new Map();
const runs = new Map();
const eventCursors = new Map();
let busy = false;
let controlEnabled = false;

function show(value) {
  momUI.result($("response"), value.ok ? "操作完成" : "操作未成功", value.ok ? "success" : "error", value);
}

function controls() {
  const run = runs.get($("run").value);
  const site = run?.site_id;
  const settingsVersion = run?.settings_version;
  $("run-business-cursor").hidden = run?.cursor == null;
  $("business-cursor").textContent = run?.cursor ?? "";
  $("run-settings").hidden = !site || settingsVersion == null;
  $("run-site").textContent = site ?? "";
  $("run-settings-version").textContent = settingsVersion ?? "";
  $("load").disabled = busy;
  $("scenario").disabled = busy || !scenarios.size;
  $("open").disabled = busy || !scenarios.size;
  $("seed").disabled = busy;
  $("resume").disabled = $("resume-run-id").disabled = busy;
  $("run").disabled = busy || !runs.size;
  $("read-run").disabled = $("events").disabled = $("event-after").disabled = busy || !run;
  $("advance").disabled = $("repair").disabled = busy || !run || run.closed;
  $("close").disabled = $("find").disabled = busy || !run || run.closed;
  $("tool").disabled = $("describe").disabled = $("invoke").disabled =
    busy || !run || run.closed || !$("tool").options.length;
}

function clearSearch() {
  $("tool").replaceChildren();
  $("contract").textContent = "";
  $("contract-details").hidden = true;
  $("arguments").value = "{}";
}

function selectRun(run) {
  const id = run.run_id;
  if (!runs.has(id)) {
    const scenario = `${run.scenario_id}@${run.version}`;
    const title = scenarios.get(scenario)?.title ?? scenario;
    $("run").add(new Option(`${title} · ${id.slice(0, 8)}`, id));
  }
  runs.set(id, run);
  $("run").value = id;
  $("event-after").value = eventCursors.get(id) ?? 0;
  clearSearch();
}

async function request(name, args = {}) {
  const response = await fetch("/api/scenarios", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name, arguments: args }),
  });
  return response.json();
}

async function action(callback) {
  if (busy) return;
  busy = true;
  momUI.result($("response"), "正在处理", "info");
  controls();
  try {
    show(await callback());
  } catch {
    show({ ok: false, code: "REQUEST_FAILED" });
  } finally {
    busy = false;
    controls();
  }
}

$("load").onclick = () => action(async () => {
  const result = await request("list_scenarios");
  if (result.ok) {
    scenarios.clear();
    for (const spec of result.scenarios) scenarios.set(`${spec.scenario_id}@${spec.version}`, spec);
    $("scenario").replaceChildren(...Array.from(scenarios, ([id, spec]) => new Option(spec.title, id)));
  }
  return result;
});

$("open").onclick = () => action(async () => {
  const { scenario_id, version } = scenarios.get($("scenario").value);
  const args = { scenario_id, version };
  if (controlEnabled) {
    const seed = $("seed").valueAsNumber;
    if (!Number.isSafeInteger(seed) || seed < 0) return { ok: false, code: "INVALID_SEED" };
    args.seed = seed;
  }
  const result = await request("open_scenario", args);
  if (result.ok) selectRun(result);
  return result;
});

$("resume-run").onsubmit = (event) => {
  event.preventDefault();
  action(async () => {
    const run_id = $("resume-run-id").value.trim();
    const result = await request("get_run", { run_id });
    if (result.ok) selectRun(result);
    return result;
  });
};

$("run").onchange = () => {
  $("event-after").value = eventCursors.get($("run").value) ?? 0;
  clearSearch();
  controls();
};
$("read-run").onclick = () => action(async () => {
  const result = await request("get_run", { run_id: $("run").value });
  if (result.ok) {
    runs.set(result.run_id, result);
    if (result.closed) clearSearch();
  }
  return result;
});
$("close").onclick = () => action(async () => {
  const result = await request("close_run", { run_id: $("run").value });
  if (result.ok) {
    runs.set(result.run_id, result);
    clearSearch();
  }
  return result;
});

$("search").onsubmit = (event) => {
  event.preventDefault();
  action(async () => {
    const args = { run_id: $("run").value, query: $("query").value };
    for (const field of ["domain", "effect"]) if ($(field).value) args[field] = $(field).value;
    const result = await request("search_tools", args);
    clearSearch();
    if (result.ok) $("tool").replaceChildren(...result.tools.map(({ name }) => new Option(name, name)));
    return result;
  });
};

$("tool").onchange = () => { $("contract-details").hidden = true; };
$("describe").onclick = () => action(async () => {
  const result = await request("describe_tool", { run_id: $("run").value, name: $("tool").value });
  if (result.ok) {
    $("contract").textContent = JSON.stringify(result.tool, null, 2);
    $("contract-details").hidden = false;
    $("contract-details").open = true;
  }
  return result;
});

$("call").onsubmit = (event) => {
  event.preventDefault();
  action(async () => {
    let args;
    try {
      args = JSON.parse($("arguments").value);
      if (!args || Array.isArray(args) || typeof args !== "object") throw new Error();
    } catch {
      return { ok: false, code: "INVALID_JSON_OBJECT" };
    }
    return request("call_tool", { run_id: $("run").value, name: $("tool").value, arguments: args });
  });
};
controls();

$("event-read").onsubmit = (event) => {
  event.preventDefault();
  action(async () => {
    const run_id = $("run").value;
    const after = $("event-after").valueAsNumber;
    const result = await request("read_events", { run_id, after });
    if (result.ok) {
      eventCursors.set(run_id, result.event_cursor);
      $("event-after").value = result.event_cursor;
    }
    return result;
  });
};
$("advance").onclick = () => action(() => request("advance_run", { run_id: $("run").value }));
$("repair").onclick = () => action(() => request("intervene_run", { run_id: $("run").value, action: "maintenance" }));
fetch("/api/control-enabled").then((response) => response.json()).then((enabled) => {
  controlEnabled = enabled;
  $("seed-control").hidden = !enabled;
  $("control").hidden = !enabled;
}).catch(() => {});
