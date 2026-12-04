import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createServer } from "node:http";
import test from "node:test";
import { promisify } from "node:util";

const execute = promisify(execFile);

test("validates Odoo smoke settings before contacting the source", async (t) => {
  const requests = [];
  const server = createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    const order = JSON.parse(body).domain[0][2];
    const role = request.headers.authorization;
    requests.push([role, order]);
    const visible = role === "Bearer primary-fixture" && order === 42;
    const witnessed = role === "Bearer witness-fixture" && order === 43;
    const rows = visible || witnessed
      ? [{ id: order, name: "MO-fixture", state: "draft", write_date: "2026-11-01 08:30:00" }]
      : [];
    response.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(rows));
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  t.after(() => new Promise((resolve) => server.close(resolve)));

  const binary = process.env.MOM_ODOO_ADAPTER_SMOKE ?? "target/debug/examples/external_order_smoke";
  const args = ["odoo", `http://127.0.0.1:${server.address().port}`, "42", "43", "draft"];
  function smoke(overrides) {
    return execute(binary, args, {
      env: {
        ...process.env,
        MOM_SAMPLE_TOKEN: "primary-fixture",
        MOM_ODOO_DATABASE: "fixture-db",
        MOM_ODOO_WITNESS_TOKEN: "witness-fixture",
        MOM_SAMPLE_SOURCE_UPDATED_AT: "2026-11-01T00:30:00-08:00",
        ...overrides,
      },
      timeout: 10_000,
    });
  }

  await assert.rejects(smoke({ MOM_SAMPLE_SOURCE_UPDATED_AT: "local time" }), (error) => {
    assert.equal(error.code, 1);
    assert.equal(error.stderr.trim(), "Expected source update time must be RFC3339");
    return true;
  });
  assert.deepEqual(requests, []);

  await assert.rejects(smoke({ MOM_ODOO_WITNESS_TOKEN: "invalid\nheader" }), (error) => {
    assert.equal(error.code, 1);
    assert.equal(error.stderr.trim(), "Invalid Odoo witness connection");
    return true;
  });
  assert.deepEqual(requests, []);

  const result = await smoke({});
  assert.match(result.stdout, /scope isolation independently confirmed/);
  assert.deepEqual(requests, [
    ["Bearer primary-fixture", 42],
    ["Bearer primary-fixture", 43],
    ["Bearer witness-fixture", 43],
  ]);
});
