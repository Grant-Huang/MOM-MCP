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
  const origin = `http://127.0.0.1:${server.address().port}`;
  function smoke(overrides, { visible = "42", hidden = "43", vendor = "odoo", status = "draft", flags = [] } = {}) {
    const args = [vendor, origin, visible, hidden];
    if (status !== null) args.push(status);
    return execute(binary, [...args, ...flags], {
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
    assert.deepEqual(error.stderr.trim().split(/\r?\n/), [
      "Invalid source configuration field: token",
      "Invalid Odoo witness connection",
    ]);
    return true;
  });
  assert.deepEqual(requests, []);

  for (const invalid of ["0", "+43", "043", "9223372036854775808"]) {
    await assert.rejects(smoke({}, { hidden: invalid }), (error) => {
      assert.deepEqual(requests, []);
      assert.equal(error.code, 1);
      assert.equal(error.stderr.trim(), "Invalid out-of-scope sample ID");
      return true;
    });
  }

  await assert.rejects(smoke({}, { visible: "042" }), (error) => {
    assert.deepEqual(requests, []);
    assert.equal(error.code, 1);
    assert.equal(error.stderr.trim(), "Invalid visible sample ID");
    return true;
  });

  const strict = { flags: ["--require-odoo-witness"] };
  await assert.rejects(smoke({}, { ...strict, status: null }), (error) => {
    assert.equal(error.code, 1);
    assert.match(error.stderr, /^Expected: vendor /);
    assert.deepEqual(requests, []);
    return true;
  });
  await assert.rejects(smoke({ MOM_ODOO_WITNESS_TOKEN: undefined }, strict), (error) => {
    assert.equal(error.code, 1);
    assert.equal(error.stderr.trim(), "Missing MOM_ODOO_WITNESS_TOKEN for required Odoo witness");
    return true;
  });
  for (const invalid of ["", "primary-fixture"]) {
    await assert.rejects(smoke({ MOM_ODOO_WITNESS_TOKEN: invalid }, strict), (error) => {
      assert.equal(error.code, 1);
      assert.equal(error.stderr.trim(), "Odoo witness requires a distinct, nonempty read-only token");
      return true;
    });
  }
  await assert.rejects(smoke({}, { ...strict, vendor: "openmes" }), (error) => {
    assert.equal(error.code, 1);
    assert.equal(error.stderr.trim(), "--require-odoo-witness requires the odoo vendor");
    return true;
  });
  assert.deepEqual(requests, []);

  await assert.rejects(smoke({ MOM_ODOO_WITNESS_TOKEN: "unrelated-fixture" }, strict), (error) => {
    assert.equal(error.code, 1);
    assert.equal(error.stdout, "");
    assert.equal(error.stderr.trim(), "Odoo witness could not confirm the out-of-scope record");
    return true;
  });
  assert.deepEqual(requests.splice(0), [
    ["Bearer primary-fixture", 42],
    ["Bearer primary-fixture", 43],
    ["Bearer unrelated-fixture", 43],
  ]);

  const result = await smoke({}, strict);
  assert.match(result.stdout, /scope isolation independently confirmed/);
  assert.deepEqual(requests.splice(0), [
    ["Bearer primary-fixture", 42],
    ["Bearer primary-fixture", 43],
    ["Bearer witness-fixture", 43],
  ]);

  const basic = await smoke({ MOM_ODOO_WITNESS_TOKEN: undefined });
  assert.match(basic.stdout, /out-of-scope record not visible/);
  assert.deepEqual(requests, [
    ["Bearer primary-fixture", 42],
    ["Bearer primary-fixture", 43],
  ]);
});
