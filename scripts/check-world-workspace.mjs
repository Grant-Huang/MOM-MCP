import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { createInterface } from "node:readline";
import { chromium } from "playwright";

const scratch = await mkdtemp(join(tmpdir(), "mom-world-check-"));
const root = resolve(".");
const token = randomBytes(32).toString("hex");
const tokenFile = join(scratch, "token");
const erpToken = randomBytes(32).toString("hex");
const erpTokenFile = join(scratch, "erp-token");
const upstreamToken = "stub-only-upstream-credential";
const processes = [];
let sourceStatus = 200;
const stub = createServer((request, response) => {
  request.resume();
  assert.equal(request.headers.authorization, "Bearer " + upstreamToken);
  response.writeHead(sourceStatus, {"content-type": "application/json"});
  const orders = [{id:17,name:"EXT-1",company_id:[7,"Company"],product_id:[24,"Bracket"],state:"confirmed"}];
  response.end(JSON.stringify(sourceStatus === 200 ? orders : {error:"private upstream message"}));
});

function launch(binding, extra = []) {
  const child = spawn("python3", ["-B", "scripts/start_mom_mcp.py", "--binding", binding,
    "--web-port", "0", "--mcp-port", "0", "--token-file", tokenFile,
    "--db", join(scratch, `web-${processes.length}.sqlite`), ...extra],
    {stdio:["ignore","pipe","pipe"],env:{...process.env,MOM_TEST_UPSTREAM:upstreamToken}});
  const exit = once(child, "exit");
  processes.push({child,exit});
  const read = async (stream, expression) => {
    const lines = createInterface({input:stream});
    try {
      for await (const line of lines) {
        const match = line.match(expression);
        if (match) return match[1];
      }
      assert.fail("Expected paired listener address");
    } finally {
      lines.close();
    }
  };
  return Promise.all([
    read(child.stdout, /at (http:\/\/127\.0\.0\.1:\d+)/),
    read(child.stderr, /on (127\.0\.0\.1:\d+)\/MCP/),
  ]).then(([web,mcp]) => ({web,mcp:`http://${mcp}/MCP`}));
}

async function rpc(mcp, method, params) {
  const response = await fetch(mcp, {method:"POST", signal:AbortSignal.timeout(5000), headers:{
    Authorization:`Bearer ${token}`, "Content-Type":"application/json",
    Accept:"application/json, text/event-stream", "MCP-Protocol-Version":"2025-11-25",
  },body:JSON.stringify({jsonrpc:"2.0",id:1,method,params})});
  assert.ok(response.ok);
  return response.json();
}

let browser;
try {
  await writeFile(tokenFile, token, {mode:0o600});
  await writeFile(erpTokenFile, erpToken, {mode:0o600});
  stub.listen(0,"127.0.0.1");
  await once(stub,"listening");
  const url = `http://127.0.0.1:${stub.address().port}`;
  const config = {instance:"plant-A", url, database:"private-db", company_id:7, token_env:"MOM_TEST_UPSTREAM"};
  const external = join(scratch,"external.json");
  const erp = join(scratch,"erp.json");
  const projection = join(scratch,"snapshot.json");
  await writeFile(external, JSON.stringify({mes:{kind:"odoo",...config}}));
  await writeFile(erp, JSON.stringify({erp:{...config,instance:"erp-A"}}));
  await writeFile(projection, JSON.stringify({
    mes:{kind:"snapshot",instance:"release-A",path:join(root,"fixtures/work-order-delay-demo.json")},
  }));
  execFileSync("python3", ["-B","scripts/check_world_adapter.py","--run-binding",join(scratch,"run")]);
  const simulation = join(scratch,"run/mes.json");
  const preview = JSON.parse(execFileSync("python3", ["-B","scripts/preview_world_binding.py",
    "--current",simulation,projection], {encoding:"utf8"}));
  assert.equal(preview.candidate_health,"snapshot_validated");
  assert.ok(Object.keys(preview.removed).some(name => name.includes("observe")));

  browser = await chromium.launch({executablePath:process.env.MOM_CHROMIUM || undefined});
  const page = await browser.newPage();
  const check = async (app, reportStatus, binding, environment) => {
    await page.goto(app.web);
    await page.getByRole("link",{name:"接入外部系统"}).click();
    const deadline = Date.now() + 12000;
    let current;
    do {
      current = await fetch(app.web + "/api/worlds").then(response => response.json());
      if (current?.mes?.status === reportStatus && current.mes.binding === binding) break;
      await delay(100);
    } while (Date.now() < deadline);
    assert.equal(current?.mes?.status, reportStatus);
    assert.equal(current?.mes?.binding, binding);
    await page.getByRole("button",{name:"刷新核验"}).click();
    await page.getByRole("link",{name:"MES",exact:true}).click();
    await page.getByRole("heading",{name:"MES 数据源"}).waitFor();
    await page.getByText(`绑定标识 ${binding}`,{exact:true}).waitFor();
    const status = {ready:"已核验",unauthorized:"未授权",offline:"来源离线"}[reportStatus];
    await page.getByRole("status").filter({hasText:status}).waitFor();
    assert.match(await page.locator("#main").innerText(), new RegExp(environment));
    const report = await fetch(app.web + "/api/worlds").then(response => response.json());
    for (const secret of [scratch,token,erpToken,upstreamToken,"private-db","EXT-1","private upstream message",url]) {
      assert.ok(!JSON.stringify(report).includes(secret));
      assert.ok(!(await page.locator("#main").innerText()).includes(secret));
    }
    const card = (await rpc(app.mcp,"tools/call",{name:"world.describe"})).result.structuredContent.capabilities;
    assert.ok(!JSON.stringify(card).includes("private-db"));
    assert.equal(report.mes.binding,card.binding.id);
    assert.equal(report.mes.card_revision,card.card_revision);
    assert.equal(report.mes.operations.filter(op => op.status === "enabled").length,
      card.operations.filter(op => op.status === "enabled").length);
    assert.equal((await rpc(app.mcp,"tools/call",{name:"advance_to"})).error.code,-32602);
    return report;
  };
  const run = await launch(simulation);
  await check(run,"ready","line-A","模拟");
  assert.equal((await rpc(run.mcp,"tools/call",{name:"world.observe",
    arguments:{selection:{type:"work_order"},limit:1}})).result.structuredContent.ok,true);
  const snapshot = await launch(projection);
  await check(snapshot,"ready","release-A","历史");
  const read = await rpc(snapshot.mcp,"tools/call",{name:"world.query",arguments:{
    operation:"mes.work_order.find", arguments:{order_number:"WO-123"},
  }});
  assert.equal(read.result.structuredContent.data.work_order,"WO-123");
  const live = await launch(external,["--erp-binding",erp,"--erp-token-file",erpTokenFile]);
  const report = await check(live,"ready","plant-A","隔离");
  assert.equal(report.erp.binding,"erp-A");
  assert.ok(report.erp.operations.some(op => op.tool === "world.query"));
  await page.getByRole("link",{name:"ERP",exact:true}).click();
  await page.getByText("绑定标识 erp-A").waitFor();
  sourceStatus = 403;
  await check(live,"unauthorized","plant-A","未授权");
  sourceStatus = 503;
  const offline = await check(live,"offline","plant-A","来源离线");
  assert.deepEqual(offline.mes.audit.map(entry => entry.status),["offline","unauthorized","ready"]);
  const denied = await rpc(live.mcp,"tools/call",{name:"world.observe",
    arguments:{selection:{type:"work_order"},limit:1}});
  assert.equal(denied.result.structuredContent.code,"WORLD_UNAVAILABLE");
  console.log("PASS: World Workspace, candidate preview, run and snapshot reads, MES/ERP bindings, denied and offline readback");
} finally {
  await browser?.close();
  for (const {child} of processes) child.kill();
  await Promise.all(processes.map(({exit}) => exit));
  stub.close();
  await rm(scratch,{recursive:true,force:true});
}
