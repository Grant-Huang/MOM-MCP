// Follow local documentation links from the introduction and acceptance index.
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
  const pending = new Map([
    ["/about", new Set(["entry"])],
    ["/docs/acceptance/README.md", new Set(["entry"])],
  ]);
  const broken = new Map();
  const repositoryLinks = new Set();
  const repositoryPrefix = "https://github.com/Grant-Huang/MOM-MCP/blob/master/";
  const repositoryPath = new URL(repositoryPrefix).pathname;
  for (const [path, entries] of pending) {
    const target = new URL(path, origin);
    const response = await fetch(target, {redirect:"error",signal:AbortSignal.timeout(5000)});
    const html = path === "/about";
    try {
      assert.equal(response.status, 200, `HTTP ${response.status}`);
      assert.match(response.headers.get("content-type") ?? "", html ? /^text\/html\b/ : /^text\/plain\b/);
      const source = await readFile(new URL(html ? "../index.html" : ".." + target.pathname, import.meta.url), "utf8");
      const body = await response.text();
      if (html) {
        // The response wraps the repository's introduction in the shared Web shell.
        const main = text => text.match(/<main\b[\s\S]*?<\/main>/)?.[0];
        assert.ok(main(source), "The repository introduction must contain a main region");
        assert.equal(main(body), main(source), "Introduction content differs from the repository file");
      } else {
        assert.equal(body, source, "HTTP body differs from the linked repository file");
      }

      if (!html && !target.pathname.endsWith(".md")) continue;
      const prose = html ? body : body.replace(/^ {0,3}(`{3,}|~{3,})[^\n]*\n[\s\S]*?^ {0,3}\1[ \t]*$/gm, "");
      const pattern = html ? /<a\b[^>]*?\shref\s*=\s*["']([^"']+)["']/gi :
        /\[[^\]\n]+\]\(<?([^\s)<>]+)>?(?:\s+"[^"]*")?\)/g;
      for (const [,href] of prose.matchAll(pattern)) {
        const next = new URL(href,target);
        if (next.href.startsWith(repositoryPrefix)) {
          repositoryLinks.add(next.pathname.slice(repositoryPath.length));
        }
        if (next.origin !== origin) continue;
        if (html && !next.pathname.startsWith("/docs/")) continue;
        // Drop anchors from HTTP requests and visit each route only once, even in cycles.
        const route = next.pathname + next.search;
        if (!pending.has(route)) pending.set(route, new Set());
        pending.get(route).add(path);
      }
      if (html) assert.ok([...pending.values()].some(sources=>sources.has(path)), "No document links found");
    } catch (error) {
      broken.set(path, error.message);
    }
  }
  const failures = [...broken].map(([path,message])=>
    `${path} from ${[...pending.get(path)].join(", ")}: ${message}`);
  // Links intentionally kept at GitHub still need a repository target. CI remains offline.
  for (const path of repositoryLinks) {
    try {
      await readFile(new URL("../" + path, import.meta.url));
    } catch {
      failures.push(`Missing GitHub repository file: ${path}`);
    }
  }
  assert.deepEqual(failures, [], "Broken advertised document routes");
  for (const pathname of ["/docs/__missing__.md", "/docs/governance/guardrail-registry.toml"]) {
    const response = await fetch(new URL(pathname,origin), {redirect:"error",signal:AbortSignal.timeout(5000)});
    assert.equal(response.status, 404, `Unexpected document exposure at ${pathname}`);
  }
  console.log(`PASS: ${pending.size - 1} reachable document routes match their repository files; ${repositoryLinks.size} GitHub file references resolve in the checkout; unpublished routes return 404`);
} finally {
  lines.close();
  child.kill();
  await exit;
  await rm(temporary,{recursive:true,force:true});
}
