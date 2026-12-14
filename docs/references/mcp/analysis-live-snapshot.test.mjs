import assert from "node:assert/strict";
import test from "node:test";
import { readAnalysisBundle, readAnalysisSnapshot } from "./analysis-live-snapshot.mjs";

const binding = { origin: "http://127.0.0.1:18765", site: "WA", reference: "REF-1" };
const credentials = { token: "employee-session", projectKey: "public-key" };
const odoo = { ...binding, source: "odoo", database: "test-stock", item: "PART-A", location: "STOCK-A",
  quantId: 1, companyId: 2, productId: 3, locationId: 4, uomId: 5 };
const quant = { id: 1, company_id: [2, "company"], product_id: [3, "item"], location_id: [4, "location"],
  product_uom_id: [5, "Units"], quantity: 20, inventory_quantity: 0,
  inventory_quantity_set: true, inventory_diff_quantity: -20, is_outdated: false };
const openmes = { ...binding, source: "openmes", lineId: 2, recordId: 1, line: "LINE-A",
  from: "2026-05-15T00:00:00+08:00", until: "2026-05-16T00:00:00+08:00" };
const lineDay = { id: 1, line_id: 2, workstation_id: null, shift_id: null, record_date: "2026-05-15",
  planned_minutes: 480, operating_minutes: 420, ideal_cycle_minutes: "1.25", total_produced: 300, good_produced: 290 };
const carbon = { ...binding, source: "carbon", companyId: "ca", itemId: "pi", locationId: "la",
  openEntry: 1, closeEntry: 3, item: "PART-A", location: "WAREHOUSE", unit: "piece" };
const anchors = [1, 3].map((entryNumber) => ({ entryNumber, companyId: "ca", itemId: "pi",
  locationId: "la", createdAt: `2026-05-15T0${entryNumber}:00:00Z` }));
const response = (value, status = 200) => new Response(JSON.stringify(value), { status });

test("snapshot bundles preserve verified metadata and reject mixed sources before fetching", async () => {
  const first = {...odoo, sourceInstance: "WA 工厂 / MES 主实例", sourceVersion: "fixture-rev-1"};
  const second = {...first, reference: "REF-2"};
  const snapshot = await readAnalysisBundle([first, second], credentials, async () => response([quant]));
  assert.equal(snapshot.source_instance, first.sourceInstance);
  assert.equal(snapshot.source_version, first.sourceVersion);
  assert.deepEqual(Object.keys(snapshot.cycle_counts), ["REF-1", "REF-2"]);
  const noRequest = () => assert.fail("inconsistent or invalid metadata reached a source");
  await assert.rejects(readAnalysisBundle([first, {...second, sourceVersion: "fixture-rev-2"}],
    credentials, noRequest), /consistent source metadata/);
  await assert.rejects(readAnalysisSnapshot({...first, sourceInstance: "invalid\ninstance"},
    credentials, noRequest), /Invalid public source instance or version/);
  await assert.rejects(readAnalysisSnapshot({...first, sourceVersion: "\ud800"},
    credentials, noRequest), /Invalid public source instance or version/);
});

test("Odoo requests only the bound quant and preserves a recorded zero count", async () => {
  const snapshot = await readAnalysisSnapshot(odoo, credentials, async (url, options) => {
    assert.equal(url.pathname, "/json/2/stock.quant/search_read");
    assert.equal(options.method, "POST");
    assert.equal(options.headers.Authorization, "Bearer employee-session");
    assert.equal(options.headers["X-Odoo-Database"], "test-stock");
    assert.equal(options.redirect, "error");
    const payload = JSON.parse(options.body);
    assert.deepEqual(payload.context.allowed_company_ids, [2]);
    assert.deepEqual(payload.domain, [["id", "=", 1], ["company_id", "=", 2], ["product_id", "=", 3],
      ["location_id", "=", 4], ["product_uom_id", "=", 5]]);
    return response([{ ...quant, private_worker_id: "discard-me" }]);
  });
  const count = snapshot.cycle_counts["REF-1"];
  assert.equal(count.counted_on_hand, 0);
  assert.equal(count.counted_at, null);
  assert.equal(count.recorded_book_at_count, 20);
  assert.equal(count.unit, "Units");
  assert.ok(!JSON.stringify(snapshot).includes("discard-me"));
});

test("Odoo leaves stale count bases and unrecorded counts unknown", async () => {
  for (const row of [{ ...quant, is_outdated: true }, { ...quant, inventory_quantity_set: false }]) {
    const snapshot = await readAnalysisSnapshot(odoo, credentials, async () => response([row]));
    const count = snapshot.cycle_counts["REF-1"];
    assert.equal(count.recorded_book_at_count, null);
    assert.equal(count.counted_on_hand, row.inventory_quantity_set ? 0 : null);
  }
  await assert.rejects(readAnalysisSnapshot(odoo, credentials, async () => response([{ ...quant,
    inventory_diff_quantity: -19 }])), /count basis is inconsistent/);
  await assert.rejects(readAnalysisSnapshot(odoo, credentials, async () => response([{ ...quant,
    company_id: [9, "other"] }])), /does not match binding/);
});

test("OpenMES fetches an exact day and excludes other lines, shifts and extra rows", async () => {
  const snapshot = await readAnalysisSnapshot(openmes, credentials, async (url, options) => {
    assert.equal(url.pathname, "/api/v1/oee");
    assert.equal(options.method, "GET");
    assert.deepEqual(Object.fromEntries(url.searchParams), {
      line_id: "2", date_from: "2026-05-15", date_to: "2026-05-15", page: "1", per_page: "2", lean: "1",
    });
    return response({ data: [lineDay], meta: { total: 1 } });
  });
  assert.equal(snapshot.equipment["REF-1"].ideal_seconds_per_piece, 75);
  for (const row of [{ ...lineDay, line_id: 9 }, { ...lineDay, shift_id: 7 },
    { ...lineDay, record_date: "2026-05-16" }]) {
    await assert.rejects(readAnalysisSnapshot(openmes, credentials, async () => response({ data: [row], meta: { total: 1 } })), /does not match binding/);
  }
  await assert.rejects(readAnalysisSnapshot(openmes, credentials, async () => response({ data: [lineDay], meta: { total: 2 } })), /does not match binding/);
});

test("Carbon checks both anchors before either native balance call", async () => {
  const requests = [];
  const snapshot = await readAnalysisSnapshot(carbon, credentials, async (url, options) => {
    assert.equal(options.method, "GET");
    assert.equal(options.headers.apikey, "public-key");
    requests.push(url.pathname);
    if (requests.length === 1) return response(anchors);
    assert.equal(url.searchParams.get("company_id"), "ca");
    assert.equal(url.searchParams.get("item_id"), "pi");
    assert.equal(url.searchParams.get("location_id"), "la");
    return response(url.searchParams.get("entry_number") === "1" ? 20 : "13");
  });
  assert.deepEqual(requests, ["/rest/v1/itemLedger", "/rest/v1/rpc/get_item_ledger_balance", "/rest/v1/rpc/get_item_ledger_balance"]);
  assert.equal(snapshot.inventory["REF-1"].opening_on_hand, 20);
  assert.equal(snapshot.inventory["REF-1"].closing_on_hand, 13);
  assert.equal(snapshot.inventory["REF-1"].closing_issuable, null);
  assert.equal(snapshot.inventory["REF-1"].movements, null);
  let attempted = 0;
  await assert.rejects(readAnalysisSnapshot(carbon, credentials, async () => {
    attempted++;
    return response([anchors[0], { ...anchors[1], companyId: "other" }]);
  }), /anchors do not match binding/);
  assert.equal(attempted, 1);
  await assert.rejects(readAnalysisSnapshot(carbon, credentials, async () => response([
    { ...anchors[0], createdAt: "2026-02-30T01:00:00Z" }, anchors[1],
  ])), /anchors do not match binding/);
});

test("invalid origins, source identifiers and dates fail before requests", async () => {
  const noRead = () => assert.fail("unexpected source request");
  for (const origin of ["http://example.org", "https://source.example/path", "https://name@source.example", "https://source.example/?token=x"]) {
    await assert.rejects(readAnalysisSnapshot({ ...odoo, origin }, credentials, noRead), /Invalid source origin/);
  }
  await assert.rejects(readAnalysisSnapshot({ ...carbon, itemId: "x,y" }, credentials, noRead), /Invalid Carbon ledger binding/);
  await assert.rejects(readAnalysisSnapshot({ ...openmes, from: "2026-02-30T00:00:00Z" }, credentials, noRead), /Invalid OpenMES/);
  await assert.rejects(readAnalysisSnapshot({ ...openmes, from: "2026-05-15T00:00:00+14:00",
    until: "2026-05-16T00:00:00-12:00" }, credentials, noRead), /Invalid OpenMES/);
  await assert.rejects(readAnalysisSnapshot({ ...openmes, from: "2026-05-15T00:00:00.001+08:00",
    until: "2026-05-16T00:00:00.001+08:00" }, credentials, noRead), /Invalid OpenMES/);
  await assert.rejects(readAnalysisSnapshot({ ...carbon, openEntry: 4 }, credentials, noRead), /Invalid Carbon ledger binding/);
});

test("unsupported precision and source refusal publish no usable snapshot", async () => {
  await assert.rejects(readAnalysisSnapshot(odoo, credentials, async () => response([{ ...quant,
    quantity: "20.00000000000000000001" }])), /Unsupported source quantity or precision/);
  let attempts = 0;
  await assert.rejects(readAnalysisSnapshot(carbon, credentials, async () => {
    attempts++;
    return response({ private: "do not echo" }, 403);
  }), { message: "Source returned HTTP 403" });
  assert.equal(attempts, 1);
});

const carbonMovements = { ...carbon, closeEntry: 9, includeMovements: true };
const movementAnchor = { ...anchors[1], entryNumber: 9 };
const ledgerRows = [
  [2, "Purchase", "Purchase Receipt", "12.0", null],
  [4, "Consumption", null, -7, null],
  [5, "Transfer", "Transfer Receipt", 3, null],
  [6, "Transfer", "Transfer Shipment", -2, null],
  [7, "Negative Adjmt.", null, -1, null],
  [8, "Purchase", "Purchase Receipt", 99, "Rejected"],
  [9, "Assembly Output", null, 5, null],
].map(([entryNumber, itemLedgerType, documentType, quantity, trackedEntityStatus]) => ({
  ...movementAnchor, entryNumber, itemLedgerType, documentType, quantity, trackedEntityStatus,
  private_worker: "not-a-public-field",
}));

function carbonMovementRequest({ rows = ledgerRows, unit = carbon.unit, close = 30, status = 200,
  range = `0-${rows.length - 1}/${rows.length}` } = {}) {
  return async (url, options) => {
    const input = Object.fromEntries(url.searchParams);
    if (url.pathname.endsWith("/get_item_ledger_balance")) {
      return response(input.entry_number === "1" ? 20 : close);
    }
    if (url.pathname.endsWith("/item")) {
      assert.equal(input.companyId, "eq.ca");
      assert.equal(input.id, "eq.pi");
      return response([{ id: "pi", companyId: "ca", unitOfMeasureCode: unit }]);
    }
    if (!input.and) return response([anchors[0], movementAnchor]);
    assert.equal(url.pathname, "/rest/v1/itemLedger");
    assert.equal(options.headers.Prefer, "count=exact");
    assert.equal(input.and, "(entryNumber.gt.1,entryNumber.lte.9)");
    assert.equal(input.order, "entryNumber.asc");
    assert.equal(input.itemId, "eq.pi");
    assert.equal(input.companyId, "eq.ca");
    assert.equal(input.locationId, "eq.la");
    return new Response(JSON.stringify(rows), { status, headers: { "Content-Range": range } });
  };
}

test("Carbon reconciles a complete movement interval and retains unknown issuable stock", async () => {
  const snapshot = await readAnalysisSnapshot(carbonMovements, credentials, carbonMovementRequest());
  const inventory = snapshot.inventory["REF-1"];
  assert.equal(inventory.closing_issuable, null);
  assert.equal(inventory.layers, null);
  assert.deepEqual(inventory.movements, {
    receipts: 12, production_issues: 7, transfers_in: 3, transfers_out: 2, other_net: 4,
  });
  assert.equal(JSON.stringify(snapshot).includes("private_worker"), false);
});

test("Carbon movement window refuses truncation, out-of-scope rows, duplicates and mismatched balances", async () => {
  for (const mismatch of [
    { rows: ledgerRows.slice(1), range: "0-5/7", status: 206 },
    { rows: [ledgerRows[0], ...ledgerRows] },
    { rows: [{ ...ledgerRows[0], locationId: "other" }, ...ledgerRows.slice(1)] },
    { rows: [{ ...ledgerRows[0], entryNumber: 1 }, ...ledgerRows.slice(1)] },
    { rows: [{ ...ledgerRows[0], quantity: "12.5" }, ...ledgerRows.slice(1)] },
    { rows: ledgerRows.slice(0, -1) },
    { unit: "kg" },
    { close: 31 },
  ]) {
    await assert.rejects(readAnalysisSnapshot(carbonMovements, credentials, carbonMovementRequest(mismatch)),
      /ledger|precision|inventory unit|source record range/);
  }
});
