// Check the documented launcher and the legacy acceptance opt-out on real listeners.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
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
  const pair = start("python3",[...launcher,"--db","pilot.sqlite","--token-file",tokenFile]);
  const [web,mcp] = await Promise.all([
    listen(pair,"stdout",/at http:\/\/(127\.0\.0\.1:\d+)/),
    listen(pair,"stderr",/on (127\.0\.0\.1:\d+)\/MCP/),
  ]);
  const homepage = await (await fetch(web+"/")).text();
  assert.match(homepage,/<title>MOM-MCP · 运营工作台<\/title>/);
  assert.match(homepage,/href="\/about"/);
  assert.match(await (await fetch(web+"/about")).text(),/<title>MOM-MCP · 制造场景模拟<\/title>/);
  assert.deepEqual(await (await fetch(web+"/api/preheat/jobs")).json(),[]);
  assert.equal((await fetch(mcp+"/")).status,404);
  assert.equal((await fetch(mcp+"/api/preheat/jobs")).status,404);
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
  }
  assert.equal((await fetch(web+"/mcp")).status,404);
  pair.child.kill();
  assert.deepEqual(await pair.exit,[0,null]);
  for (const origin of [web,mcp]) await assert.rejects(fetch(origin,{signal:AbortSignal.timeout(3000)}));

  const bad = start("python3",[...launcher,"--db","bad.sqlite","--token-file",join(scratch,"missing-token")]);
  // Both children inherit these streams, so close also confirms the workbench stops on MCP failure.
  const [exitCode] = await once(bad.child,"close",{signal:AbortSignal.timeout(5000)});
  assert.equal(exitCode,1);

  const legacy = start(join(root,"target/debug/mom-mcp"),[
    "web","--acceptance-only","--db","legacy.sqlite","--port","0",
  ]);
  const old = await listen(legacy,"stdout",/at http:\/\/(127\.0\.0\.1:\d+)/);
  assert.match(await (await fetch(old+"/")).text(),/<title>MOM-MCP · 制造场景模拟<\/title>/);
  assert.equal((await fetch(old+"/api/preheat/jobs")).status,404);
  console.log("PASS: workbench /, /about, both MCP paths with public Host and token, isolated routes, shutdown, legacy opt-out");
} finally {
  for (const {child} of processes) child.kill();
  await Promise.all(processes.map(({exit})=>exit));
  await rm(scratch,{recursive:true,force:true});
}
