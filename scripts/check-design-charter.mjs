import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const read = path => readFileSync(resolve(root, path), "utf8");
const charter = resolve(root, "docs/DESIGN_CHARTER.md");
const entries = ["AGENTS.md", "README.md", "DEV_STANDARD.md", "docs/DESIGN.md", ".github/pull_request_template.md", ".github/ISSUE_TEMPLATE/work_assignment.md"];
for (const file of entries) {
  const link = read(file).match(/\]\(([^)]*DESIGN_CHARTER\.md)\)/)?.[1];
  assert.ok(link, `${file} needs a charter link`);
  assert.equal(resolve(root, dirname(file), link), charter, file);
}
const rules = read("AGENTS.md").split("<!-- charter-core:start -->")[1]?.split("<!-- charter-core:end -->")[0]?.trim();
assert.ok(rules);
assert.ok(read("AGENTS.md").indexOf("charter-core:start") < read("AGENTS.md").indexOf("# MOM-MCP delivery"));
const body = read("docs/DESIGN_CHARTER.md");
for (let n = 1; n <= 5; n++) {
  assert.match(rules, new RegExp(`^- C${n} `, "m"));
  assert.match(body, new RegExp(`^\\| C${n} `, "m"));
}
assert.equal(read("AGENTS.md").split("<!-- charter-core:start -->").length, 2);
const guides = execFileSync("git", ["ls-files", "--cached", "--others", "--exclude-standard", "-z"], {cwd: root, encoding: "utf8"})
  .split("\0").filter(name => /(^|\/)agents\.md$/i.test(name));
for (const file of guides.filter(name => name !== "AGENTS.md")) {
  const link = read(file).match(/\]\(([^)]*DESIGN_CHARTER\.md)\)/)?.[1];
  assert.ok(link, `${file} must defer to the root charter`);
  assert.equal(resolve(root, dirname(file), link), charter, file);
  assert.match(read(file), /AGENTS\.md/, file);
}
for (const name of ["acceptance", "daily-audit", "weekly-audit", "pr-risk"]) {
  assert.match(read(`.github/workflows/${name}.yml`), /node scripts\/check-design-charter\.mjs/);
}
if (process.argv.includes("--brief")) {
  process.stdout.write(`开工前阅读 AGENTS.md 和 docs/DESIGN_CHARTER.md。PR 记录条款、工作空间及回归证据。\n\n${rules}\n`);
} else {
  console.log("PASS: design charter links, core rules and automated entry points");
}
