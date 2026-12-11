import assert from "node:assert/strict";
import test from "node:test";
import { checkCarbonSessions } from "./carbon-analysis-session-check.mjs";

const config = { projectKey: "local-anon", a: employee("a", 1, 3, 20, 13), b: employee("b", 2, 4, 6, 10) };

function employee(company, openEntry, closeEntry, expectedOpening, expectedClosing) {
  return { email: `${company}@example.test`, password: "fixture-password", expectedOpening, expectedClosing,
    binding: { source: "carbon", origin: "http://127.0.0.1:8888", site: "test", reference: `LEDGER-${company}`,
      companyId: company, itemId: `part-${company}`, locationId: `store-${company}`,
      item: "PART", location: "STORE", unit: "piece", openEntry, closeEntry } };
}

function fixture(mode) {
  const calls = [];
  const answer = (value, status = 200) => new Response(JSON.stringify(value), { status });
  const request = async (url, options) => {
    calls.push({ route: url.pathname, method: options.method, url });
    assert.equal(options.headers.apikey, "local-anon");
    assert.equal(options.redirect, "error");
    if (url.pathname === "/auth/v1/token") {
      const id = JSON.parse(options.body).email[0];
      assert.equal(url.searchParams.get("grant_type"), "password");
      assert.equal(options.method, "POST");
      return answer({ user: { role: "authenticated", id: mode === "same" ? "shared" : id }, access_token: `tok-${id}` });
    }
    assert.equal(options.method, "GET");
    assert.equal(options.body, undefined);
    const caller = options.headers.Authorization.at(-1);
    const { binding, expectedOpening, expectedClosing } = config[caller];
    if (url.pathname === "/rest/v1/itemLedger") {
      if (!url.searchParams.has("companyId")) return answer(mode === "ledger-leak" ? [{ entryNumber: 4 }] : []);
      return answer([binding.openEntry, binding.closeEntry].map((entryNumber, index) => ({ entryNumber,
        companyId: caller, itemId: binding.itemId, locationId: binding.locationId,
        createdAt: `2026-07-01T0${8 + index}:00:00Z` })));
    }
    assert.equal(url.pathname, "/rest/v1/rpc/get_item_ledger_balance");
    if (url.searchParams.get("company_id") !== caller) return mode === "rpc-leak" ? answer(50) : answer({}, 403);
    return answer(+url.searchParams.get("entry_number") === binding.openEntry ? expectedOpening : expectedClosing);
  };
  return { calls, request };
}

test("real-session protocol checks own balances and both independent isolation paths", async () => {
  const { calls, request } = fixture();
  const report = await checkCarbonSessions(config, request);
  assert.equal(report.own_company[0].inventory["LEDGER-a"].closing_on_hand, 13);
  assert.equal(report.own_company[1].inventory["LEDGER-b"].opening_on_hand, 6);
  assert.equal(report.cross_company.ledger, "200_empty_both_directions");
  assert.equal(report.cross_company.balance, "403_both_directions");
  assert.equal(calls.filter(call => call.method === "POST").length, 2);
  assert.equal(calls.filter(call => call.route === "/rest/v1/itemLedger" && !call.url.searchParams.has("companyId")).length, 2);
  assert.doesNotMatch(JSON.stringify(report), /fixture-password|tok-a|tok-b/);
});

test("rejects cross-company ledger or balance visibility and shared sessions", async () => {
  await assert.rejects(checkCarbonSessions(config, fixture("ledger-leak").request), /ledger rows were visible/);
  await assert.rejects(checkCarbonSessions(config, fixture("rpc-leak").request), /expected HTTP 403/);
  await assert.rejects(checkCarbonSessions(config, fixture("same").request), /distinct sessions/);
});

test("rejects same-company or different-origin bindings without logging in", async () => {
  const noRequest = () => assert.fail("unexpected request");
  for (const binding of [{ ...config.b.binding, companyId: "a" }, { ...config.b.binding, origin: "https://elsewhere.example" }]) {
    await assert.rejects(checkCarbonSessions({ ...config, b: { ...config.b, binding } }, noRequest), /two distinct ledger bindings/);
  }
});
