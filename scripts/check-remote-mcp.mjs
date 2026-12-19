// Exercise the same MCP exchange an external HTTP client will send through the TLS proxy.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { request as httpRequest } from "node:http";
import { once } from "node:events";
import { chmod, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const temporary = await mkdtemp(join(tmpdir(), "mom-mcp-http-"));
const credential = randomBytes(32).toString("hex");
const secretPath = join(temporary, "credential");
await writeFile(secretPath, credential + "\n", { mode: 0o600 });
const binary = resolve(process.argv[2] ?? "target/debug/examples/analysis_snapshot");
const snapshot = resolve(process.argv[3] ?? "fixtures/work-order-delay-demo.json");
const withCard = !process.argv.includes("--no-world-card-v1-2");
const explicitCard = process.argv.includes("--world-card-v1-2");
const disconnected = process.argv.includes("--world-work-orders-disconnected");
const publicHost = "mom-mcp.example";
const child = spawn(binary, [snapshot, "--http-listen", "127.0.0.1:0", "--http-token-file", secretPath,
  "--http-host", publicHost, ...(!withCard ? ["--no-world-card-v1-2"] : explicitCard ? ["--world-card-v1-2"] : []),
  ...(disconnected ? ["--world-work-orders-disconnected"] : [])],
  { stdio: ["ignore", "ignore", "pipe"] });
const closed = once(child, "exit");
const lines = createInterface({input: child.stderr});
try {
  const [line] = await Promise.race([
    once(lines, "line"),
    closed.then(() => assert.fail("The HTTP MCP listener failed to start")),
  ]);
  const address = /MCP listening on (127\.0\.0\.1:\d+)\/MCP/.exec(line)?.[1];
  assert.ok(address, line);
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
  if (withCard) {
    const params = { name: "world.query", arguments: { operation: "mes.work_order.find",
      arguments: { order_number: "WO-123" } } };
    for (const [options, status] of [[{ token: null }, 401], [{ token: "0".repeat(64) }, 401],
      [{ origin: "https://other.invalid" }, 403]]) {
      const refused = await exchange("tools/call", params, options);
      assert.equal(refused.status, status);
      assert.doesNotMatch(await refused.text(), /ORDER-123/);
    }
  }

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
  const ordinary = disconnected ? [] : ["find_work_order", "read_work_order_delay"];
  const world = withCard ? ["world.describe", "world.observe", "world.query", "world.subscribe"] : [];
  assert.deepEqual(tools.map(tool => tool.name).sort(), [...ordinary, ...world].sort());
  assert.ok(tools.every(tool => tool.annotations.readOnlyHint && !tool.annotations.destructiveHint));
  const call = async (name, args) =>
    (await (await exchange("tools/call", { name, arguments: args })).json());
  const structured = async (name, args) => (await call(name, args)).result.structuredContent;
  const orderArgs = { order_number: "WO-123" };
  const find = args => structured("world.query", { operation: "mes.work_order.find", arguments: args });
  const read = args => structured("world.query", { operation: "mes.work_order.read_delay", arguments: args });
  if (withCard) {
    const described = await structured("world.describe", {});
    const card = described.capabilities;
    assert.equal(described.ok, true);
    assert.equal(described.protocol_version, 1);
    assert.equal(card.card_version, "1.2");
    assert.match(card.card_revision, /^[a-f0-9]{64}$/);
    assert.equal(card.card_revision, (await structured("world.describe", {})).capabilities.card_revision);
    assert.equal(card.access_mode, "read_only");
    assert.equal(card.source.system, "openmes");
    assert.equal(card.source.label, "OpenMES");
    assert.equal(card.source.version, "unknown");
    assert.equal(card.source.instance, undefined);
    assert.deepEqual([card.actions, card.object_types, card.event_kinds], [[], [], []]);
    const [lookup, delay] = card.operations;
    assert.ok(lookup.fields.some(field => field.name === "work_order" && field.meaning.includes("供用户核对")));
    assert.ok(delay.fields.some(field => field.name === "evidence.due.production.work_order"));
    assert.deepEqual(card.operations.map(op => op.id), ["mes.work_order.find", "mes.work_order.read_delay"]);
    assert.ok(card.operations.every(op => op.kind === "query" && op.maturity === "prototype" &&
      op.freshness.mode === "snapshot" && op.scope.limits.some(limit =>
        limit.dimension === "site" && limit.value === "WA" && limit.enforcement === "binding")));
    assert.deepEqual(delay.parameters[0].from, { operation: lookup.id, field: "reference" });
    assert.equal(lookup.parameters[0].from, undefined);
    assert.ok(lookup.fields.some(field => field.name === delay.parameters[0].from.field));
    assert.deepEqual(card.operations.map(op => op.tool).filter(Boolean), ordinary);
    assert.ok(card.operations.every(op => op.status === (disconnected ? "not_connected" : "enabled")));
    for (const tool of ["world.observe", "world.subscribe"]) {
      assert.equal((await structured(tool, {})).code, "UNSUPPORTED_CAPABILITY");
    }
    assert.equal((await structured("world.query", { operation: "advance_to", arguments: {} })).code, "INVALID_ARGUMENT");
    assert.equal((await structured("world.query", { operation: lookup.id, arguments: [] })).code, "INVALID_ARGUMENT");
    assert.equal((await structured("world.query", { operation: lookup.id, arguments: orderArgs, site: "WB" })).code,
      "INVALID_ARGUMENT");
    if (disconnected) {
      assert.equal((await find(orderArgs)).code, "UNSUPPORTED_CAPABILITY");
      assert.equal((await read({ reference: "ORDER-123" })).code, "UNSUPPORTED_CAPABILITY");
      assert.equal((await call("find_work_order", orderArgs)).error.code, -32602);
      assert.equal((await call("read_work_order_delay", { reference: "ORDER-123" })).error.code, -32602);
    } else {
      for (const args of [{}, { order_number: 123 }, { order_number: "A".repeat(65) },
        { order_number: "WO-123", site: "WB" }, { order_number: "WO 123" }]) {
        assert.equal((await find(args)).code, "INVALID_ARGUMENT");
      }
      assert.equal((await read({ reference: "A".repeat(129) })).code, "INVALID_ARGUMENT");
    }
  } else {
    assert.equal((await call("world.describe", {})).error.code, -32602);
  }
  if (!disconnected) {
    const lookup = await structured("find_work_order", orderArgs);
    const { reference } = lookup;
    const data = await structured("read_work_order_delay", { reference });
    assert.equal(data.evidence.late_seconds, 1800);
    assert.equal(data.evidence.root_cause, "not_established");
    assert.equal(data.evidence.stops[0].category, "material_shortage");
    assert.equal((await structured("find_work_order", { order_number: "WO-999" })).code, "NOT_VISIBLE");
    assert.equal((await structured("read_work_order_delay", { reference: "ORDER-999" })).code, "NOT_VISIBLE");
    if (withCard) {
      for (const [result, name, expected] of [
        [await find(orderArgs), "mes.work_order.find", lookup],
        [await read({ reference }), "mes.work_order.read_delay", data],
      ]) {
        const {time_context: time, ...legacy} = result;
        assert.deepEqual(legacy, { ok: true, protocol_version: 1, operation: name, data: expected,
          as_of: expected.observed_at, truncated: false });
        assert.equal(time.kind, "historical_snapshot");
        assert.equal(time.source_observed_at, expected.observed_at);
        assert.ok(Number.isFinite(Date.parse(time.captured_at)));
        assert.ok(!Object.hasOwn(time, "watermark") && !Object.hasOwn(time, "committed_minute"));
      }
      assert.deepEqual(await read({ reference: "ORDER-999" }), await find({ order_number: "WO-999" }));
      assert.deepEqual(await read({ reference: "ORDER-999" }), { ok: false, protocol_version: 1,
        code: "NOT_VISIBLE", message: "Production record is not visible" });
    }
  }
  assert.equal((await call("advance_to", {})).error.code, -32602);
  assert.equal((await call("read_production_due", { reference: "ORDER-123" })).error.code, -32602);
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
  const badProjection = spawnSync(binary,
    ["fixtures/analysis-snapshot.json", "--http-listen", "127.0.0.1:0", "--http-token-file", secretPath],
    { encoding: "utf8", timeout: 5000 });
  assert.notEqual(badProjection.status, 0);
  assert.match(badProjection.stderr, /requires a work-order delay projection/);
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
  console.log(`PASS: local HTTP authorization, discovery, and work-order contract (${disconnected ? "v1.2 suspended" :
    withCard ? "v1.2 enabled" : "ordinary tools only"}).`);
} finally {
  child.kill();
  await closed;
  await rm(temporary, { recursive: true, force: true });
}
