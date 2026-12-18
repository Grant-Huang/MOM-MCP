// Check the documented launcher and the legacy acceptance opt-out on real listeners.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { chromium } from "playwright";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { request } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const scratch = await mkdtemp(join(tmpdir(), "mom-default-start-"));
const root = resolve(".");
const credential = randomBytes(32).toString("hex");
const tokenFile = join(scratch, "mcp-token");
const publicHost = "mom-mcp.example";
const processes = [];
let browser;
let phase = "start paired listeners";

function start(binary, args) {
  const child = spawn(binary, args, {cwd:scratch, stdio:["ignore","pipe","pipe"]});
  const exit = once(child,"exit");
  processes.push({child,exit});
  return {child,exit};
}

function listen({child,exit}, stream, pattern) {
  const lines = createInterface({input:child[stream]});
  return Promise.race([
    (async () => {
      for await (const line of lines) {
        const match = pattern.exec(line);
        if (match) return "http://" + match[1];
      }
      assert.fail("Missing listener address");
    })(),
    exit.then(([code]) => assert.fail("Listener exited during startup: " + code)),
  ]).finally(()=>lines.close());
}

function exchange(origin,path,token,host,method = "initialize",params = {
  protocolVersion:"2025-11-25",capabilities:{},clientInfo:{name:"default-start-test",version:"1"},
}) {
  return new Promise((done, reject) => {
    const req = request(origin+path,{method:"POST",signal:AbortSignal.timeout(5000),headers:{
      "content-type":"application/json",accept:"application/json, text/event-stream",
      "mcp-protocol-version":"2025-11-25",
      ...(host?{host}:{}), ...(token?{authorization:"Bearer "+token}:{}),
    }},res=>{
      let body="";
      res.setEncoding("utf8").on("data",chunk=>body+=chunk);
      res.on("end",()=>done({status:res.statusCode,body}));
      res.on("error",reject);
    });
    req.on("error",reject);
    req.end(JSON.stringify({jsonrpc:"2.0",id:1,method,params}));
  });
}

try {
  await writeFile(tokenFile,credential+"\n",{mode:0o600});
  const launcher = [join(root,"scripts/start_mom_mcp.py"),"--web-port","0","--mcp-port","0",
    "--snapshot",join(root,"fixtures/work-order-delay-demo.json"),"--mcp-host",publicHost];
  const pair = start("python3",["-B",...launcher,"--db","pilot.sqlite","--token-file",tokenFile]);
  const [web,mcp] = await Promise.all([
    listen(pair,"stdout",/at http:\/\/(127\.0\.0\.1:\d+)/),
    listen(pair,"stderr",/on (127\.0\.0\.1:\d+)\/MCP/),
  ]);
  phase = "check public authorization and tool surface";
  const homepage = await (await fetch(web+"/")).text();
  assert.match(homepage,/<title>MOM-MCP · 系统概览<\/title>/);
  assert.match(homepage,/href="\/about"/);
  assert.match(await (await fetch(web+"/about")).text(),/<title>MOM-MCP · 制造场景模拟<\/title>/);
  assert.deepEqual(await (await fetch(web+"/api/preheat/jobs")).json(),[]);
  assert.equal((await fetch(mcp+"/")).status,404);
  assert.equal((await fetch(mcp+"/api/preheat/jobs")).status,404);
  assert.equal((await fetch(mcp+"/api/experiments")).status,404);
  assert.equal((await fetch(mcp+"/lab")).status,404);
  assert.equal((await fetch(mcp+"/api/workspaces")).status,404);
  assert.equal((await fetch(mcp+"/ui.css")).status,404);
  assert.equal((await fetch(web+"/ui/fonts/not-a-font.woff2")).status,404);
  assert.equal((await fetch(web+"/settings")).status,404);
  assert.match(homepage, /data-nav="settings"[^>]* hidden>/);
  for (const path of ["/mcp","/MCP"]) {
    assert.equal((await exchange(mcp,path,null,publicHost)).status,401);
    assert.equal((await exchange(mcp,path,"0".repeat(64),publicHost)).status,401);
    const authenticated = await exchange(mcp,path,credential,publicHost);
    assert.equal(authenticated.status,200);
    assert.equal(JSON.parse(authenticated.body).result.protocolVersion,"2025-11-25");
    const described = await exchange(mcp,path,credential,publicHost,"tools/call",{name:"world.describe"});
    assert.equal(JSON.parse(described.body).result.structuredContent.capabilities.card_version,"1.2");
    const discovery = await exchange(mcp,path,credential,publicHost,"tools/list",{});
    const tools = JSON.parse(discovery.body).result.tools.map(tool => tool.name);
    for (const name of ["advance_to","open_scenario","get_mes_settings","activate_mes_settings_draft","call_tool"]) {
      assert.ok(!tools.includes(name), name);
      const direct = await exchange(mcp,path,credential,publicHost,"tools/call",{name,arguments:{}});
      assert.equal(JSON.parse(direct.body).error.code,-32602,name);
    }
  }
  assert.equal((await fetch(web+"/mcp")).status,404);
  const query = async () => {
    const reply = await exchange(mcp,"/MCP",credential,publicHost,"tools/call",{
      name:"world.query",arguments:{operation:"mes.work_order.find",arguments:{order_number:"WO-123"}},
    });
    const result = JSON.parse(reply.body).result.structuredContent;
    assert.equal(result.data.work_order,"WO-123");
    return result.data;
  };
  phase = "query the published snapshot and submit an independent preheat";
  const before = await query();
  const publication = await (await fetch(web+"/api/preheat/publication")).json();
  assert.deepEqual(Object.keys(publication).sort(),["id","observed_at","source","world_query"]);
  assert.equal(publication.source,"OpenMES");
  assert.equal((await fetch(mcp+"/api/preheat/publication")).status,404);
  const id = "b".repeat(32);
  const headers = {"content-type":"application/json","x-mom-workbench":"1"};
  const plan = {id,minutes:1,seed:43,target:"mock"};
  const preview = await fetch(web+"/api/preheat/preview", {method:"POST",headers,body:JSON.stringify(plan)});
  assert.equal(preview.status,200);
  const {confirmation} = await preview.json();
  const submitted = await fetch(web+"/api/preheat/jobs", {method:"POST",headers,
    body:JSON.stringify({plan,confirmation})});
  assert.equal(submitted.status,200);
  phase = "wait for preheat acceptance in Chromium";
  browser = await chromium.launch({executablePath:process.env.MOM_CHROMIUM || undefined});
  const page = await browser.newPage();
  await page.goto(web);
  // Poll from Node: a waitForFunction whose page function is async resolves on
  // its first evaluation (the Promise object is truthy), racing the worker.
  let accepted = "";
  for (let until = Date.now() + 180_000; accepted !== "accepted" && Date.now() < until;) {
    const job = await (await fetch(web+"/api/preheat/jobs/"+id)).json();
    assert.notEqual(job.phase,"failed","Preheat failed");
    accepted = job.phase;
    if (accepted !== "accepted") await new Promise(done => setTimeout(done,500));
  }
  assert.equal(accepted,"accepted");
  phase = "select the accepted snapshot";
  await page.goto(web + "/#home");
  await page.getByLabel("运行快照").selectOption(id);
  const details = page.getByText("来源与证据",{exact:true});
  const context = page.getByRole("complementary",{name:"当前上下文"});
  await context.getByText("历史快照 · 只读").waitFor();
  for (const viewport of [{width:1366,height:768},{width:390,height:844}]) {
    await page.setViewportSize(viewport);
    assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),viewport.width);
  }
  await details.focus();
  await page.keyboard.press("Enter");
  await page.getByText(/查看与发布不匹配/).waitFor();
  phase = "follow the World Workspace link and reload with the selected snapshot";
  await page.setViewportSize({width:1366,height:768});
  await Promise.all([
    page.waitForURL(url => url.pathname === "/world" && url.searchParams.get("snapshot") === id),
    page.getByRole("link",{name:"世界接入"}).click(),
  ]);
  await page.reload();
  await details.click();
  await page.getByText(/查看与发布不匹配/).waitFor();
  const summary = page.getByRole("region",{name:"来源与范围"});
  const text = await summary.innerText();
  for (const field of ["R-bbbbbbbbbbbb","S-bbbbbbbbbbbb","OpenMES","Mock MES","世界查询"]) {
    assert.ok(text.includes(field), text);
  }
  for (const secret of [credential, scratch, root, "WO-123"]) {
    assert.ok(!(await page.locator("body").innerText()).includes(secret));
    assert.ok(!JSON.stringify(publication).includes(secret));
  }
  phase = "archive an experiment and verify publication isolation";
  const labId = "1".repeat(32);
  const lab = async (path, body) => {
    const response = await fetch(web + "/api/experiments" + path, {method:"POST",
      headers:{"content-type":"application/json","x-mom-workbench":"1"},body:JSON.stringify(body)});
    assert.equal(response.status,200);
  };
  await lab("", {id:labId,name:"发布隔离",factory:{kind:"sample"},scenario:"wa-weekly-analysis",minutes:1,seed:43,initial_stock:0});
  await lab("/" + labId + "/archive", {});
  await page.goto(web + "/lab?id=" + labId);
  await page.getByText("已归档",{exact:true}).waitFor();
  assert.deepEqual(await (await fetch(web+"/api/preheat/publication")).json(),publication);
  const discovered = await exchange(mcp,"/MCP",credential,publicHost,"tools/list",{});
  const publicTools = JSON.parse(discovered.body).result.tools;
  assert.ok(publicTools.length > 0);
  for (const field of ["seed","initial_stock","model_version","input_fingerprint","/lab"]) {
    assert.ok(!JSON.stringify(publicTools).includes(field), field);
  }
  assert.deepEqual(await query(),before);
  pair.child.kill();
  assert.deepEqual(await pair.exit,[0,null]);
  for (const origin of [web,mcp]) await assert.rejects(fetch(origin,{signal:AbortSignal.timeout(3000)}));

  phase = "redeploy another approved snapshot";
  const updated = JSON.parse(await readFile(join(root,"fixtures/work-order-delay-demo.json"),"utf8"));
  updated.source = "odoo";
  const other = join(scratch,"other.json");
  await writeFile(other,JSON.stringify(updated));
  const replacement = start("python3",["-B",
    ...launcher.map(value => value.endsWith("work-order-delay-demo.json") ? other : value),
    "--db","pilot.sqlite","--token-file",tokenFile,"--no-world-card-v1-2",
  ]);
  const nextWeb = await listen(replacement,"stdout",/at http:\/\/(127\.0\.0\.1:\d+)/);
  await page.goto(nextWeb + "/world?snapshot=" + id);
  await details.click();
  await summary.getByText("Odoo",{exact:true}).waitFor();
  assert.doesNotMatch(await summary.innerText(),/世界查询|OpenMES/);
  assert.notDeepEqual((await (await fetch(nextWeb+"/api/preheat/publication")).json()).id,publication.id);
  replacement.child.kill();
  assert.deepEqual(await replacement.exit,[0,null]);

  phase = "reject the missing credential";
  const bad = start("python3",["-B",...launcher,"--db","bad.sqlite","--token-file",join(scratch,"missing-token")]);
  // A rejected credential file must prevent paired startup.
  const [exitCode] = await once(bad.child,"close",{signal:AbortSignal.timeout(5000)});
  assert.equal(exitCode,1);

  phase = "start the acceptance-only compatibility listener";
  const legacy = start(join(root,"target/debug/mom-mcp"),[
    "web","--acceptance-only","--db","legacy.sqlite","--port","0",
  ]);
  const old = await listen(legacy,"stdout",/at http:\/\/(127\.0\.0\.1:\d+)/);
  assert.match(await (await fetch(old+"/")).text(),/<title>MOM-MCP · 制造场景模拟<\/title>/);
  assert.equal((await fetch(old+"/api/preheat/jobs")).status,404);
  console.log("PASS: paired publication, independent preheat, reload, redeployment, authenticated routes and shutdown");
} catch (error) {
  if (process.env.GITHUB_ACTIONS === "true") {
    const line = /check-default-start\.mjs:(\d+):/.exec(error.stack ?? "")?.[1] ?? 1;
    console.error(`::error file=scripts/check-default-start.mjs,line=${line}::${phase} (${error.name})`);
  }
  throw error;
} finally {
  await browser?.close();
  for (const {child} of processes) child.kill();
  await Promise.all(processes.map(({exit})=>exit));
  await rm(scratch,{recursive:true,force:true});
}
