// Verify the documentation links advertised by the web introduction and acceptance index.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const binary = resolve(process.argv[2] ?? "target/debug/mom-mcp");
const temporary = await mkdtemp(join(tmpdir(), "mom-document-routes-"));
const child = spawn(binary, ["web", "--acceptance-only", "--db", join(temporary, "acceptance.sqlite"),
  "--port", "0"], {stdio:["ignore","pipe","inherit"]});
const exit = once(child, "exit");
const lines = createInterface({input:child.stdout});

try {
  const [line] = await Promise.race([
    once(lines, "line", {signal:AbortSignal.timeout(10_000)}),
    exit.then(() => assert.fail("Document route server exited during startup")),
  ]);
  const origin = /http:\/\/127\.0\.0\.1:\d+/.exec(line)?.[0];
  assert.ok(origin, line);
  const advertised = new Map();
  for (const [entry, pattern] of [
    ["/about", /<a\b[^>]*?\shref\s*=\s*["']([^"']+)["']/gi],
    ["/docs/acceptance/README.md", /\[[^\]\n]+\]\(<?([^\s)<>]+)>?(?:\s+"[^"]*")?\)/g],
  ]) {
    const url = new URL(entry, origin);
    const response = await fetch(url, {redirect:"error",signal:AbortSignal.timeout(5000)});
    assert.equal(response.status, 200, `Could not read document entry ${entry}`);
    const document = await response.text();
    const targets = [...document.matchAll(pattern)].map(([,href])=>new URL(href,url))
      .filter(target=>target.origin === origin && target.pathname.startsWith("/docs/"));
    assert.ok(targets.length > 0, `No documentation links found in ${entry}`);
    for (const target of targets) {
      const entries = advertised.get(target.pathname) ?? new Set();
      entries.add(entry);
      advertised.set(target.pathname, entries);
    }
  }

  const failures = [];
  for (const [pathname, entries] of advertised) {
    const target = new URL(pathname,origin);
    const response = await fetch(target, {redirect:"error",signal:AbortSignal.timeout(5000)});
    try {
      assert.equal(response.status, 200, `HTTP ${response.status}`);
      assert.match(response.headers.get("content-type") ?? "", /^text\/plain\b/);
      const source = await readFile(new URL(".." + pathname, import.meta.url), "utf8");
      assert.equal(await response.text(), source, "HTTP body differs from the linked repository file");
    } catch (error) {
      failures.push(`${pathname} from ${[...entries].join(", ")}: ${error.message}`);
    }
  }
  assert.deepEqual(failures, [], "Broken advertised document routes");
  for (const pathname of ["/docs/__missing__.md", "/docs/governance/guardrail-registry.toml"]) {
    const response = await fetch(new URL(pathname,origin), {redirect:"error",signal:AbortSignal.timeout(5000)});
    assert.equal(response.status, 404, `Unexpected document exposure at ${pathname}`);
  }
  console.log(`PASS: ${advertised.size} advertised document routes match their repository files; unpublished routes return 404`);
} finally {
  lines.close();
  child.kill();
  await exit;
  await rm(temporary,{recursive:true,force:true});
}
