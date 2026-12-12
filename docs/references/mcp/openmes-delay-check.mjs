import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { readAnalysisBundle, readAnalysisSnapshot } from "./analysis-live-snapshot.mjs";

const [sessionsPath, output, origin = "http://127.0.0.1:18768"] = process.argv.slice(2);
const sessions = JSON.parse(await readFile(sessionsPath, "utf8"));
const base = { origin, source: "openmes", site: "WA", operation: "work_order_delay" };
for (const [index, session] of sessions.entries()) {
  const other = sessions[1 - index].orders[0];
  const deny = await fetch(`${origin}/api/v1/work-orders/${other.orderId}/stops`, {
    headers: { Accept: "application/json", Authorization: `Bearer ${session.token}` },
  });
  assert.ok([403, 404].includes(deny.status));
  let forbiddenCalls = 0;
  await assert.rejects(readAnalysisSnapshot({ ...base, ...other }, { token: session.token }, (...args) => {
    forbiddenCalls++;
    return fetch(...args);
  }), /HTTP (403|404)/);
  assert.equal(forbiddenCalls, 1, "a refused order must not fetch stop history");
  const snapshot = await readAnalysisBundle(session.orders.map(order => ({ ...base, ...order })), {
    token: session.token,
  });
  assert.ok(!Object.hasOwn(snapshot.work_order_delays, other.reference));
  assert.ok(!JSON.stringify(snapshot).includes("Non-public fixture note"));
  assert.ok(!JSON.stringify(snapshot).includes(session.token));
  await writeFile(join(output, `employee-${index + 1}.json`), JSON.stringify(snapshot) + "\n");
}
const unauthenticated = await fetch(`${origin}/api/v1/work-orders/${sessions[0].orders[0].orderId}/stops`, {
  headers: { Accept: "application/json" },
});
assert.equal(unauthenticated.status, 401);
console.log("PASS: two OpenMES Operator sessions, source stop access separated, unauthorized requests rejected.");
