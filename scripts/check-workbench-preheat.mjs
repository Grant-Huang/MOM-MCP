// Full browser flow through a real loopback web service and isolated Mock MES worker.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { chromium } from "playwright";

const root = await mkdtemp(join(tmpdir(), "mom-workbench-"));
const binary = resolve(process.argv[2] ?? "target/debug/mom-mcp");
const worker = resolve("scripts/run_workbench_preheat.py");

async function start(workerPath = worker) {
  const child = spawn(binary, ["web", "--db", join(root, "acceptance.sqlite"), "--port", "0",
    "--settings-site", "SITE-A", "--preheat-dir", join(root, "jobs"), "--preheat-worker", workerPath], {stdio: ["ignore", "pipe", "inherit"]});
  const exit = once(child, "exit");
  const lines = createInterface({input: child.stdout});
  const [line] = await Promise.race([
    once(lines, "line"),
    exit.then(() => assert.fail("Workbench failed to start")),
  ]);
  const base = line.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
  assert.ok(base, line);
  return {child, exit, base};
}

let server;
let browser;
try {
  server = await start();
  const api = (path, options) => fetch(server.base + "/api/preheat/" + path, options);
  const waitPhase = async (id, phases) => {
    const until = Date.now() + 30_000;
    while (Date.now() < until) {
      const job = await (await api("jobs/" + id)).json();
      if (phases.includes(job.phase)) return job.phase;
      await delay(100);
    }
    assert.fail("Did not observe " + phases.join(" or ") + " for " + id);
  };
  const known = {id:"a".repeat(32), minutes:1440, seed:43, target:"odoo"};
  const post = (body, headers = {}) => api("jobs", {method:"POST", headers:{"content-type":"application/json",
    "x-mom-workbench":"1", ...headers},body:JSON.stringify(body)});
  assert.equal((await post(known)).status, 422);
  assert.equal((await post({...known, target:"mock", minutes:20160 - 240 + 1})).status, 422);
  const invalid = await post({...known, id:"invalid", target:"mock"});
  assert.equal(invalid.status, 400);
  assert.deepEqual(await invalid.json(), {error:"INVALID_PLAN_ID"});
  const crossOrigin = await post({...known, target:"mock"}, {origin:"https://other.invalid"});
  assert.equal(crossOrigin.status, 403);
  assert.deepEqual(await crossOrigin.json(), {error:"ORIGIN_MISMATCH"});
  const missingHeader = await api("jobs", {method:"POST", headers:{"content-type":"application/json"},
    body:JSON.stringify({...known,target:"mock"})});
  assert.equal(missingHeader.status, 403);
  assert.deepEqual(await missingHeader.json(), {error:"WORKBENCH_HEADER_REQUIRED"});

  browser = await chromium.launch({executablePath:process.env.MOM_CHROMIUM || undefined});
  const page = await browser.newPage({viewport:{width:1366,height:768}});
  const capture = name => page.screenshot({path:"test-results/workbench-ui/" + name + ".png", animations:"disabled"});
  const pageErrors = [];
  page.on("pageerror", error=>pageErrors.push(error.message));
  await page.goto(server.base);
  await page.getByRole("heading", {name:"车间运营概览"}).waitFor();
  await page.getByRole("navigation",{name:"实验验收",exact:true}).waitFor();
  // An empty store states "尚未运行" instead of rows of unknowns, and keeps the
  // selection entry available for the first accepted snapshot.
  await page.locator("#main section.empty").getByText("尚未运行", {exact:false}).waitFor();
  await page.getByLabel("运行快照").waitFor();
  await page.locator("#context-bar").getByText("尚未运行", {exact:true}).waitFor();
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),1366);
  const jobsEmpty = await (await api("jobs")).json();
  assert.deepEqual(jobsEmpty, []);
  await page.keyboard.press("Tab");
  assert.equal(await page.evaluate(()=>document.activeElement.textContent.trim()),"跳到主要内容");
  await page.keyboard.press("Enter");
  assert.equal(await page.evaluate(()=>document.activeElement.id),"main");
  await page.getByRole("button",{name:"折叠侧栏"}).click();
  await page.reload();
  assert.equal(await page.getByRole("button",{name:"展开侧栏"}).getAttribute("aria-expanded"),"false");
  await page.getByRole("button",{name:"展开侧栏"}).click();
  await page.getByRole("link",{name:"受信管理"}).click();
  await page.getByRole("navigation",{name:"受信管理与验收"}).waitFor();
  await page.getByRole("link",{name:"站点设置",exact:true}).click();
  await page.getByRole("heading",{name:"站点设置验收"}).waitFor();
  assert.equal(await page.locator('[data-nav="settings"]').getAttribute("aria-current"),"page");
  await page.getByRole("button",{name:"读取工作中心与班次"}).click();
  await page.getByText("操作完成",{exact:true}).waitFor();
  const settings = JSON.parse(await page.locator("#result").textContent());
  assert.equal(settings.site_id,"SITE-A");
  await capture("01-site-settings");
  await page.getByRole("link",{name:"DES 设置与预热",exact:true}).click();
  await page.getByRole("heading",{name:"DES 设置与预热"}).waitFor();
  for (const target of ["Odoo","OpenMES","Carbon"]) {
    assert.ok(await page.getByRole("radio",{name:new RegExp(target)}).isDisabled());
  }
  await page.getByLabel("天",{exact:true}).fill("1");
  await page.getByRole("button",{name:"提交预热"}).click();
  await page.waitForURL(/#des\?job=[a-f0-9]{32}$/);
  const id = new URLSearchParams(new URL(page.url()).hash.split("?")[1]).get("job");
  const initial = await (await api("jobs/" + id)).json();
  assert.ok(["preparing","advancing"].includes(initial.phase));
  assert.equal((await api("snapshots/" + id)).status, 404);
  assert.equal((await post({...initial.plan, id:"b".repeat(32)})).status, 409);
  assert.equal((await post(initial.plan)).status, 200);
  assert.equal((await post({...initial.plan, seed:44})).status, 409);

  await page.reload();
  await page.getByText("对账通过，快照已可用").waitFor({timeout:180_000});
  await page.getByText("期初、收货、领用与期末库存").waitFor();
  await capture("02-preheat-accepted");
  const evidence = await (await api("snapshots/" + id)).json();
  // The snapshot reply carries backend-verified identity, environment, the
  // historical read-only marker and an observation time.
  assert.equal(evidence.environment.code, "R");
  assert.equal(evidence.environment.label, "内置模拟");
  assert.equal(evidence.identity, "S-" + id.slice(0, 12));
  assert.equal(evidence.historical, true);
  assert.ok(evidence.observed_at, "snapshot reply must carry an observation time");
  const listed = (await (await api("jobs")).json()).find(job => job.plan.id === id);
  assert.equal(listed.identity, "R-" + id.slice(0, 12));
  assert.equal(listed.environment.code, "R");
  assert.equal(listed.source, "Mock MES");
  assert.deepEqual(listed.virtual_clock, {minute: 1440, planned_minutes: 1440});
  assert.ok(listed.observed_at);
  assert.equal(evidence.minutes, 1440);
  assert.ok(evidence.details.equipment.length > 0);
  assert.ok(evidence.details.flow.length > 0);
  assert.equal(evidence.totals.stockOpening + evidence.totals.stockReceived -
    evidence.totals.stockConsumed, evidence.totals.stockClosing);
  assert.equal(evidence.checks.length, 4);
  assert.ok((await readFile(join(root, "jobs", id, "run", "runs.sqlite"))).length > 0);
  await page.getByRole("link",{name:"运行历史"}).click();
  await page.locator(".pill.success").filter({hasText:"对账通过，快照已可用"}).waitFor();
  await page.getByRole("link",{name:"查看状态"}).click();
  await page.getByRole("link",{name:"在首页查看此快照"}).click();
  await page.getByLabel("运行快照").selectOption(id);
  await capture("03-operations");
  // Business metrics come first; the technical identity table stays folded.
  const metrics = page.locator(".grid.metrics");
  const details = page.getByRole("group",{name:/来源与证据/});
  await metrics.waitFor();
  await details.waitFor();
  assert.ok(await page.evaluate(()=>{
    const metrics = document.querySelector(".grid.metrics");
    const details = document.querySelector("details.evidence");
    return Boolean(metrics && details && metrics.compareDocumentPosition(details) & Node.DOCUMENT_POSITION_FOLLOWING);
  }), "来源与证据 details must follow the business metrics");
  assert.equal(await details.evaluate(node=>node.open),false);
  const context = page.locator("#context-bar");
  await context.locator('[data-env="R"]').waitFor();
  await context.getByText("历史快照 · 只读",{exact:true}).waitFor();
  await context.getByText(/W-A · /,{exact:false}).waitFor();
  await page.getByLabel("运行快照").selectOption("");
  await page.getByText("请选择一份已验收快照",{exact:false}).waitFor();
  await page.getByLabel("运行快照").selectOption(id);
  // Keyboard: the disclosure opens without a pointer.
  await details.locator("summary").press("Enter");
  assert.equal(await details.evaluate(node=>node.open),true,"summary must toggle with Enter");
  await details.getByText("当前查看的快照来自最近一次实验运行",{exact:false}).waitFor();
  await details.getByText(/历史快照 · 只读/).waitFor();
  await capture("03b-source-evidence");
  await page.getByRole("link",{name:/设备停机.*分钟/}).click();
  await page.getByRole("heading",{name:/设备停机记录/}).waitFor();
  await page.getByText(evidence.details.equipment[0].ref,{exact:true}).waitFor();
  await capture("04-equipment-evidence");
  await page.getByRole("link",{name:"MCP 接入"}).click();
  // Without a paired startup the page explains why publication info is missing.
  const release = page.getByRole("group",{name:/来源与证据/});
  await release.locator("summary").click();
  await release.locator("td").getByText(/未获取发布信息：联合启动/).waitFor();
  assert.equal(await (await api("publication")).json(), null);
  await page.getByRole("link",{name:"返回上一页"}).click();
  await page.getByRole("heading",{name:/设备停机记录/}).waitFor();
  await page.getByRole("link",{name:"返回所选快照"}).click();
  await page.getByLabel("运行快照").waitFor();
  assert.equal(await page.getByLabel("运行快照").inputValue(),id);
  // The compact context bar survives the narrow viewport: it wraps, stays
  // inside the layout and still names the environment of the selected data.
  await page.setViewportSize({width:390,height:844});
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),390);
  await page.locator("#context-bar").locator('[data-env="R"]').waitFor();
  await page.locator("#context-bar").getByText("历史快照 · 只读",{exact:true}).waitFor();
  // The narrow-viewport sidebar state is applied by a matchMedia change handler,
  // which runs after the viewport resize settles. Wait for it instead of racing it.
  await page.locator(".shell.collapsed").waitFor();
  assert.equal(await page.locator(".shell").evaluate(node=>node.classList.contains("collapsed")),true);
  await page.getByRole("link",{name:"关于 MOM-MCP"}).click();
  await page.getByRole("heading",{name:/模拟离散制造现场/}).waitFor();
  assert.equal(await page.locator('[data-nav="about"]').getAttribute("aria-current"),"page");
  await page.getByRole("link",{name:"打开接入验收台"}).click();
  await page.getByRole("heading",{name:"接入验收台"}).waitFor();
  await page.getByRole("button",{name:"加载 MCP 工具"}).click();
  await page.getByText("已发现 2 个工具").waitFor();
  await page.getByRole("link",{name:"场景验收",exact:true}).click();
  await page.getByRole("heading",{name:"场景验收台"}).waitFor();
  await capture("05-mobile-acceptance");
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),390);
  const fonts = await page.evaluate(async () => {
    const families = ['DM Sans', 'Plus Jakarta Sans', 'JetBrains Mono'];
    return Promise.all(families.map(async family => (await document.fonts.load(`600 14px "${family}"`, "MOM-MCP 123")).length));
  });
  assert.deepEqual(fonts,[1,1,1],"bundled Web fonts must load");
  assert.deepEqual(pageErrors, []);

  const short = {...initial.plan,id:"c".repeat(32),minutes:1};
  assert.equal((await post(short)).status, 200);
  assert.equal(await waitPhase(short.id, ["accepted","failed"]), "accepted");
  const shortResponse = await api("snapshots/" + short.id);
  assert.equal(shortResponse.status, 200);
  const quietEvidence = await shortResponse.json();
  const quiet = quietEvidence.totals;
  assert.equal(quietEvidence.metrics.firstPass.denominator,0);
  assert.equal(quietEvidence.metrics.shortages.kind,"measured");
  await page.goto(server.base + "/#evidence?snapshot=" + short.id + "&topic=stock");
  await page.getByRole("heading",{name:"缺料记录 · 0 条"}).waitFor();
  const stubs = spawnSync("python3", ["-B","scripts/check_preheat_evidence.py","--browser-fixtures",join(root,"jobs")],
    {stdio:"inherit"});
  assert.equal(stubs.status,0);
  for (const number of [0x417,0x418]) {
    const external = number.toString(16).padStart(32,"0");
    await page.goto(server.base + "/#home?snapshot=" + external);
    // External isolation stubs must be presented as a different environment
    // than the built-in mock snapshot: distinct objects never share a label.
    await page.locator("#context-bar").locator('[data-env="S"]').waitFor();
    await page.locator("#context-bar").getByText("隔离测试",{exact:true}).waitFor();
    await page.getByRole("link",{name:/一次通过率.*未知/}).click();
    await page.getByText("没有可核验的来源记录。").waitFor();
    await page.locator("#context-bar").locator('[data-env="S"]').waitFor();
    await page.getByRole("link",{name:"缺料",exact:true}).click();
    await page.getByRole("heading",{name:"缺料记录 · 未知"}).waitFor();
  }
  assert.equal(quiet.orders, 0);
  assert.equal(quiet.good, 0);
  assert.equal(quiet.stockOpening, quiet.stockClosing);
  assert.equal(quiet.firstPass, null);
  assert.equal(quiet.medianPrestart, null);

  const interrupted = {...initial.plan,id:"d".repeat(32),minutes:10080};
  assert.equal((await post(interrupted)).status, 200);
  await waitPhase(interrupted.id, ["advancing"]);
  server.child.kill();
  await server.exit;
  server = await start();
  assert.equal((await (await api("jobs/" + interrupted.id)).json()).phase, "interrupted");
  assert.equal((await api("snapshots/" + interrupted.id)).status, 404);
  assert.deepEqual(await (await api("snapshots/" + id)).json(), evidence);
  assert.ok((await fetch(server.base + "/about")).ok);
  assert.ok((await fetch(server.base + "/acceptance")).ok);
  assert.ok((await fetch(server.base + "/docs/acceptance/MOCK_PREHEAT_WORKBENCH.md")).ok);

  const nested = join(root, "manual", "missing-parent", "job");
  const direct = spawnSync("python3", ["-B", worker, nested, binary, "1", "43"],
    {encoding:"utf8",timeout:15_000});
  assert.equal(direct.status, 0, direct.error?.message ?? direct.stderr);
  assert.equal(JSON.parse(await readFile(join(nested, "evidence.json"), "utf8")).minutes, 1);

  const abandoned = join(root, "abandoned");
  await mkdir(abandoned);
  const deadParent = spawnSync("python3", ["-B", worker, abandoned, binary, "10080", "43", "--watch-parent"],
    {stdio:"ignore",timeout:10_000});
  assert.equal(deadParent.status, 1, "worker exits when its parent pipe closes");

  // A receipt whose source cannot be resolved stays an unverified environment;
  // the backend decides, and the digest still carries no secret value.
  const unverified = spawn(binary, ["web", "--db", join(root, "unverified.sqlite"), "--port", "0",
    "--preheat-dir", join(root, "unverified-jobs"), "--preheat-worker", worker],
    {stdio:["ignore","pipe","inherit"], env:{...process.env, MOM_PUBLICATION:JSON.stringify(
      {id:[0,0,0,0,255,255,255,255], source:"Unknown", observed_at:"2030-01-02T08:00:00+08:00", world_query:false})}});
  const unverifiedExit = once(unverified, "exit");
  const unverifiedLines = createInterface({input:unverified.stdout});
  const [unverifiedLine] = await Promise.race([
    once(unverifiedLines, "line"),
    unverifiedExit.then(() => assert.fail("Unverified-source workbench failed to start")),
  ]);
  const unverifiedBase = unverifiedLine.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
  assert.ok(unverifiedBase, unverifiedLine);
  const unverifiedPublication = await (await fetch(unverifiedBase + "/api/preheat/publication")).json();
  assert.deepEqual(unverifiedPublication.environment, {code:"U", label:"未核实来源"});
  assert.equal(unverifiedPublication.source, "Unknown");
  assert.equal(unverifiedPublication.identity, "P-" + unverifiedPublication.digest);
  unverified.kill();
  await unverifiedExit;

  server.child.kill();
  await server.exit;
  const failureWorker = join(root, "failure.py");
  await writeFile(failureWorker,
    'import pathlib, sys\npathlib.Path(sys.argv[1], "evidence.json").write_text("{}")\nraise SystemExit(1)\n');
  server = await start(failureWorker);
  const rejected = {...initial.plan,id:"e".repeat(32)};
  assert.equal((await post(rejected)).status, 200);
  await waitPhase(rejected.id, ["failed"]);
  assert.equal((await api("snapshots/" + rejected.id)).status, 404);
  await page.goto(server.base + "/#des?job=" + rejected.id);
  await page.locator(".note.error").filter({hasText:"任务失败，快照不可用"}).waitFor();
  await page.route("**/api/preheat/jobs", route => route.abort());
  await page.getByRole("link",{name:"验证中心",exact:true}).click();
  await page.getByRole("alert").filter({hasText:"暂时无法读取运行数据"}).waitFor();
  await page.unroute("**/api/preheat/jobs");
  await page.getByRole("button",{name:"重试"}).click();
  await page.locator(".pill.error").filter({hasText:"任务失败，快照不可用"}).waitFor();
  console.log(`PASS: real 1-day preheat, restart-safe accepted snapshot, ${evidence.details.equipment.length} stops, ${evidence.totals.good} good pieces, browser drilldown and refusal checks`);
} finally {
  if (browser) await browser.close();
  if (server) {
    server.child.kill();
    await server.exit;
  }
  await rm(root,{recursive:true,force:true});
}
