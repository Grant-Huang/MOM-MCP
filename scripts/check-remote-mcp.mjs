// Exercise the same MCP exchange an external HTTP client will send through the TLS proxy.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { request as httpRequest } from "node:http";
import { once } from "node:events";
import { chmod, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const temporary = await mkdtemp(join(tmpdir(), "mom-mcp-http-"));
const credential = randomBytes(32).toString("hex");
const secretPath = join(temporary, "credential");
await writeFile(secretPath, credential + "\n", { mode: 0o600 });
const binary = resolve(process.argv[2] ?? "target/debug/examples/analysis_snapshot");
const snapshot = resolve(process.argv[3] ?? "fixtures/work-order-delay-demo.json");
const publicHost = "mom-mcp.example";
const child = spawn(binary, [snapshot, "--http-listen", "127.0.0.1:0", "--http-token-file", secretPath,
  "--http-host", publicHost],
  { stdio: ["ignore", "ignore", "pipe"] });
const closed = once(child, "exit");
try {
  const [chunk] = await Promise.race([
    once(child.stderr, "data"),
    closed.then(() => assert.fail("The HTTP MCP listener failed to start")),
  ]);
  const address = /MCP listening on (127\.0\.0\.1:\d+)\/MCP/.exec(String(chunk))?.[1];
  assert.ok(address, String(chunk));
  let id = 0;
  const protocolVersion = "2025-11-25";
  const exchange = (method, params = {}, options = {}) => {
    const { token = credential, path = "/MCP", origin, notification } = options;
    const headers = { "content-type": "application/json", accept: "application/json, text/event-stream",
      "mcp-protocol-version": protocolVersion };
    if (token !== null) headers.authorization = `Bearer ${token}`;
    if (origin) headers.origin = origin;
    return fetch(`http://${address}${path}`, {
      method: "POST", headers, signal: AbortSignal.timeout(5000),
      body: JSON.stringify({ jsonrpc: "2.0", method, params, ...(notification ? {} : { id: ++id }) }),
    });
  };
  for (const path of ["/MCP", "/mcp"]) {
    const anonymous = await exchange("tools/list", {}, { token: null, path });
    assert.equal(anonymous.status, 401);
    assert.equal(anonymous.headers.get("www-authenticate"), "Bearer");
    await anonymous.text();
    const invalid = await exchange("tools/list", {}, { token: "0".repeat(64), path });
    assert.equal(invalid.status, 401);
    await invalid.text();
  }
  const crossOrigin = await exchange("tools/list", {}, { origin: "https://other.invalid" });
  assert.equal(crossOrigin.status, 403);
  await crossOrigin.text();

  const initialized = await exchange("initialize", {
    protocolVersion, capabilities: {}, clientInfo: { name: "remote-mcp-acceptance", version: "1" },
  });
  assert.equal(initialized.status, 200);
  assert.equal(initialized.headers.get("cache-control"), "no-store");
  assert.equal(initialized.headers.get("mcp-session-id"), null);
  assert.equal((await initialized.json()).result.protocolVersion, protocolVersion);
  const notification = await exchange("notifications/initialized", {}, { notification: true });
  assert.equal(notification.status, 202);
  await notification.text();

  const tools = (await (await exchange("tools/list", {}, { path: "/mcp" })).json()).result.tools;
  assert.deepEqual(tools.map(tool => tool.name).sort(), ["find_work_order", "read_work_order_delay"]);
  assert.ok(tools.every(tool => tool.annotations.readOnlyHint));
  const call = async (name, args) =>
    (await (await exchange("tools/call", { name, arguments: args })).json());
  const { reference } = (await call("find_work_order", { order_number: "WO-123" })).result.structuredContent;
  const data = (await call("read_work_order_delay", { reference })).result.structuredContent;
  assert.equal(data.evidence.late_seconds, 1800);
  assert.equal(data.evidence.root_cause, "not_established");
  assert.equal((await call("find_work_order", { order_number: "WO-999" })).result.structuredContent.code, "NOT_VISIBLE");
  assert.equal((await call("read_work_order_delay", { reference: "ORDER-999" })).result.structuredContent.code, "NOT_VISIBLE");
  assert.equal((await call("advance_to", {})).error.code, -32602);
  assert.equal((await call("read_production_due", { reference })).error.code, -32602);
  const withHost = host => new Promise((done, reject) => {
    const req = httpRequest(`http://${address}/MCP`, {
      method: "POST", signal: AbortSignal.timeout(5000),
      headers: { host, authorization: `Bearer ${credential}`, accept: "application/json, text/event-stream",
        "content-type": "application/json", "mcp-protocol-version": protocolVersion },
    }, res => {
      res.resume();
      res.on("end", () => done(res.statusCode));
      res.on("error", reject);
    });
    req.on("error", reject);
    req.end(JSON.stringify({ jsonrpc: "2.0", id: ++id, method: "tools/list", params: {} }));
  });
  assert.equal(await withHost(publicHost), 200);
  assert.ok([400, 403].includes(await withHost("unapproved.example")));
  const badBind = spawnSync(binary,
    [snapshot, "--http-listen", "0.0.0.0:0", "--http-token-file", secretPath], { encoding: "utf8", timeout: 5000 });
  assert.notEqual(badBind.status, 0);
  assert.match(badBind.stderr, /loopback/);
  if (process.platform !== "win32") {
    const publicFile = join(temporary, "nonprivate");
    await writeFile(publicFile, credential, { mode: 0o644 });
    await chmod(publicFile, 0o644);
    const badFile = spawnSync(binary,
      [snapshot, "--http-listen", "127.0.0.1:0", "--http-token-file", publicFile], { encoding: "utf8", timeout: 5000 });
    assert.notEqual(badFile.status, 0);
    assert.match(badFile.stderr, /must be private/);
  }
  console.log("PASS: authenticated /MCP and /mcp, initialization, scoped discovery, evidence readback and access refusals.");
} finally {
  child.kill();
  await closed;
  await rm(temporary, { recursive: true, force: true });
}
