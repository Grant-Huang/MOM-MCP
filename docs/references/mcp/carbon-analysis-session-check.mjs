// Verify ledger reads with ordinary employee sessions from the same Carbon gateway.
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { readAnalysisSnapshot } from "./analysis-live-snapshot.mjs";

class CheckError extends Error {}
const ensure = (test, message) => { if (!test) throw new CheckError(message); };

export async function checkCarbonSessions({ a, b, projectKey }, request = fetch) {
  const sameGateway = a?.binding && b?.binding && a.binding.origin === b.binding.origin;
  ensure(sameGateway && a.binding.source === "carbon" && b.binding.source === "carbon"
    && a.binding.companyId !== b.binding.companyId && a.binding.reference !== b.binding.reference
    && new Set([a.binding.openEntry, a.binding.closeEntry, b.binding.openEntry, b.binding.closeEntry]).size === 4,
  "Use two distinct ledger bindings at one Carbon gateway");
  const origin = URL.canParse(a.binding.origin) ? new URL(a.binding.origin) : null;
  ensure(origin && origin.href === `${origin.origin}/` && (origin.protocol === "https:"
    || origin.protocol === "http:" && ["127.0.0.1", "[::1]"].includes(origin.hostname)), "Invalid Carbon gateway");
  ensure(typeof projectKey === "string" && /^[!-~]+$/.test(projectKey)
    && [a, b].every(entry => typeof entry.email === "string" && entry.email.includes("@")
      && typeof entry.password === "string" && entry.password.length > 0
      && [entry.binding.openEntry, entry.binding.closeEntry, entry.expectedOpening, entry.expectedClosing].every(Number.isSafeInteger))
    && a.email.toLowerCase() !== b.email.toLowerCase(), "Use separate employees and independent expected balances");

  function call(path, query, bearer, body) {
    const url = new URL(path, origin);
    url.search = new URLSearchParams(query);
    const headers = { apikey: projectKey, Accept: "application/json" };
    if (bearer) headers.Authorization = `Bearer ${bearer}`;
    if (body) headers["Content-Type"] = "application/json";
    return request(url, { headers, method: body ? "POST" : "GET", redirect: "error",
      body: body ? JSON.stringify(body) : undefined, signal: AbortSignal.timeout(10_000) });
  }

  async function login(entry) {
    const response = await call("/auth/v1/token", { grant_type: "password" }, null,
      { email: entry.email, password: entry.password });
    ensure(response.status === 200, `Employee login returned HTTP ${response.status}`);
    const result = await response.json();
    ensure(result?.user?.role === "authenticated" && typeof result.user.id === "string"
      && result.user.id.length > 0 && typeof result.access_token === "string"
      && /^[\w.-]+$/.test(result.access_token), "Expected an authenticated employee session");
    return { id: result.user.id, token: result.access_token };
  }

  const sessionA = await login(a);
  const sessionB = await login(b);
  ensure(sessionA.id !== sessionB.id && sessionA.token !== sessionB.token, "Employees must have distinct sessions");

  async function own(entry, session) {
    const snapshot = await readAnalysisSnapshot(entry.binding, { token: session.token, projectKey }, request);
    const row = snapshot.inventory[entry.binding.reference];
    ensure(row.opening_on_hand === entry.expectedOpening && row.closing_on_hand === entry.expectedClosing,
      "Observed balances did not match the independently confirmed ledger");
    return snapshot;
  }

  const ownA = await own(a, sessionA);
  const ownB = await own(b, sessionB);
  for (const [other, session] of [[b.binding, sessionA], [a.binding, sessionB]]) {
    // Omit company filters to verify Carbon's row policy, independent of binding filters.
    const anchors = await call("/rest/v1/itemLedger", { select: "entryNumber",
      entryNumber: `in.(${other.openEntry},${other.closeEntry})`, limit: "3" }, session.token);
    ensure(anchors.status === 200, `Ledger isolation read returned HTTP ${anchors.status}`);
    const rows = await anchors.json();
    ensure(Array.isArray(rows) && rows.length === 0, "Cross-company ledger rows were visible");
    // The balance routine has a separate source authorization check from table reads.
    const balance = await call("/rest/v1/rpc/get_item_ledger_balance", { company_id: other.companyId,
      location_id: other.locationId, item_id: other.itemId, entry_number: other.closeEntry }, session.token);
    ensure(balance.status === 403, `Cross-company balance expected HTTP 403; received ${balance.status}`);
  }
  return { own_company: [ownA, ownB], cross_company: { ledger: "200_empty_both_directions",
    balance: "403_both_directions" } };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    ensure(process.argv.length === 3, "Usage: node carbon-analysis-session-check.mjs EMPLOYEE_BINDINGS.json");
    const { a, b } = JSON.parse(await readFile(process.argv[2], "utf8"));
    const env = process.env;
    const result = await checkCarbonSessions({ projectKey: env.MOM_ANALYSIS_CARBON_PROJECT_KEY,
      a: { ...a, email: env.MOM_CARBON_A_EMAIL, password: env.MOM_CARBON_A_PASSWORD },
      b: { ...b, email: env.MOM_CARBON_B_EMAIL, password: env.MOM_CARBON_B_PASSWORD } });
    console.log(JSON.stringify(result));
  } catch (error) {
    console.error(error instanceof CheckError ? error.message : "Carbon session verification failed");
    process.exitCode = 1;
  }
}
