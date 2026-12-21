"""Hourly coordination B. Default command is read-only; see README for delivery rules."""
import argparse
import datetime as dt
import hashlib
import json
import os
import re
import subprocess
from dataclasses import dataclass

REPO = "Grant-Huang/MOM-MCP"
ROOT = "repos/" + REPO + "/"
WEB = "https://github.com/" + REPO
CONTROL = 491
BOT = "github-actions[bot]"
NOW = dt.datetime.now(dt.timezone.utc)
ROLES = {"待开发": "开发", "请求修改": "开发", "待评审": "评审", "待复审": "评审",
         "评审通过待合并": "评审", "待技术验收": "规划设计", "待最终签收": "规划设计",
         "待部署授权": "规划设计", "待部署复验": "部署"}


def read(endpoint, pages=False):
    args = ["gh", "api", ROOT + endpoint]
    if pages:
        args[-1] += ("&" if "?" in endpoint else "?") + "per_page=100"
        args += ["--paginate", "--jq", ".[]"]
    out = subprocess.check_output(args, text=True, timeout=120)
    return [json.loads(row) for row in out.splitlines()] if pages else json.loads(out)


def age(time):
    return (NOW - dt.datetime.fromisoformat(time.replace("Z", "+00:00"))).total_seconds()/3600


def stamp(c):
    return c.get("submitted_at") or c.get("created_at") or ""


def trusted(c):
    return (c.get("author_association") in {"OWNER", "MEMBER", "COLLABORATOR"}
            and (c.get("user") or {}).get("type") == "User")


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def rows(issue):
    body = issue.get("body") or ""
    start, end = "<!-- coordination-b:start -->", "<!-- coordination-b:end -->"
    if body.count(start) != 1 or body.count(end) != 1:
        raise ValueError("缺少唯一的 #491 责任表区域")
    section = body.split(start)[1].split(end)[0]
    table = []
    for line in section.splitlines():
        if not line.startswith("|#"):
            continue
        fields = tuple(s.strip() for s in line.strip("|").split("|"))
        if len(fields) != 8 or not re.match(r"#\d+\b", fields[0]):
            raise ValueError("#491 责任表格式不符")
        table.append(fields)
    if not table:
        raise ValueError("#491 无有效责任行")
    # Completed rows belong to the historical index, never to the active owner check.
    return [r for r in table if r[1] != "已验收归档"], section


def original(row):
    return int(re.match(r"#(\d+)", row[0])[1])


def inconsistent(row):
    _, state, owner, *_ = row
    return (not all(row) or owner not in ROLES.values()
            or (state != "验收失败" and ROLES.get(state) != owner))


@dataclass(frozen=True)
class Notice:
    issue: int
    subject: int
    event: str
    level: str
    owner: str
    action: str
    exit: str
    link: str
    time: str

    @property
    def key(self):
        return digest([self.issue, self.subject, self.event, self.level])

    @property
    def marker(self):
        return f"<!-- hourly-b:{self.key} -->"

    def body(self):
        return (f"{self.marker}\n## 巡检协调｜{self.level}｜#{self.subject}\n"
                f"唯一执行人：**{self.owner} Agent**。{self.action}。\n\n"
                f"退出条件：{self.exit}。请沿原链路回执，已接管无需重复认领。\n\n"
                f"[事件证据]({self.link}) · 事件 UTC {self.time} · "
                f"[原单 #{self.issue}]({WEB}/issues/{self.issue}) · [总控]({WEB}/issues/{CONTROL})")


def planning(issue, subject, event, level, action, link, time):
    return Notice(issue, subject, event, level, "规划设计", action,
                  "核实最新证据并在原单与总控确定唯一执行人、下一步及解锁条件", link, time)


def audit_table(table, section):
    waits = {}
    conflicts = set()
    for row in table:
        scope, state, owner, version, proof, action, done, time = row
        n = original(row)
        if inconsistent(row) or sum(r[0] == scope for r in table) > 1:
            if scope not in conflicts:
                conflicts.add(scope)
                # Do not forward arbitrary Markdown, user mentions or external URLs.
                label = re.sub(r"[^# A-Za-z0-9\u4e00-\u9fff/]", "", scope)[:90]
                participants = sorted({(r[1], r[2], r[3]) for r in table if r[0] == scope})
                times = [r[-1] for r in table if r[0] == scope and
                         re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ", r[-1])]
                yield planning(CONTROL, n, digest((scope, participants)), "责任冲突",
                               f"核对「{label}」重复认领或缺失执行人", f"{WEB}/issues/{CONTROL}",
                               max(times, default=NOW.strftime("%Y-%m-%dT%H:00:00Z（发现）")))
            continue
        for dep in re.findall(r"(?:等待|依赖|阻塞于|须先完成)\s*#(\d+)", action):
            if int(dep) != n:
                waits.setdefault(n, set()).add(int(dep))
        if re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ", time) and age(time) >= 4:
            # A stale timestamp alone is not evidence of a deadlock.
            print(f"- #{n} 总控记录满 4h，需核实后续实质进展与自主解锁条件")
    for start in sorted(waits):
        stack, seen = [(start, [start])], set()
        while stack:
            node, path = stack.pop()
            if node in seen:
                continue
            seen.add(node)
            for dep in waits.get(node, ()):
                if dep == start:
                    chain = " → ".join(f"#{i}" for i in path + [start])
                    yield planning(CONTROL, start, chain, "循环等待", f"核对 {chain} 的真实依赖，先释放独立项",
                                   f"{WEB}/issues/{CONTROL}", "见总控对应行")
                elif dep > start:
                    stack.append((dep, path + [dep]))
    for end in re.findall(r"截至 (\d{4}-\d\d-\d\d \d\d:\d\d:\d\d) UTC", section):
        if -6 < age(end+"Z") < 0:
            yield planning(CONTROL, CONTROL, end, "窗口不足 6h", "核实锁定版本、操作员、前置授权和恢复余量，禁止扩大授权",
                           f"{WEB}/issues/{CONTROL}", end+"Z（到期）")


def sha_refs(text):
    # Compare the entire supplied token, even when two revisions share a prefix.
    return re.findall(r"(?<![0-9a-fA-F])[0-9a-f]{7,40}(?![0-9a-fA-F])", text)


def verdict(c, n, sha):
    if not trusted(c) or c.get("state") in {"DISMISSED", "PENDING"} or not stamp(c):
        return None
    body = (c.get("body") or "").strip()
    if c.get("commit_id") and c["commit_id"] != sha:
        return None
    heading = re.match(r"^## 评审结论[｜|](请求修改|评审通过待合并|需要规划设计[^｜|\n]*)"
                       r"[｜|]PR #(\d+)[｜|]([0-9a-f]{7,40})\b", body)
    if heading:
        if int(heading[2]) == n and sha.startswith(heading[3]):
            return heading[1]
        return None
    if not c.get("commit_id") and not any(sha.startswith(ref) for ref in sha_refs(body)):
        return None
    if c.get("state") == "CHANGES_REQUESTED" or re.search(
            r"review-state: request-changes|【请求修改】|^请求修改|^阻塞项[：:][ \t]*(?![ \t无])\S", body, re.M):
        return "请求修改"
    if c.get("state") == "APPROVED" or "review-state: approved" in body:
        return "评审通过待合并"
    return None


def developer(c):
    """Only explicit replies, never quoted requests, reminders or the Actions bot."""
    title = (c.get("body") or "").strip().split("\n")[0]
    return trusted(c) and bool(re.match(
        r"^## (?:开发 Agent[｜|](?:确认接管|已接管|开始修改|修改回复|逐项回复)|"
        r"(?:修改回复|逐项回复|确认接管)[｜|].*开发 Agent)", title))


def developer_ack(c, n, sha):
    if not developer(c):
        return False
    title = c["body"].strip().splitlines()[0]
    if re.search(r"#\d+", title) and not re.search(fr"#{n}\b", title):
        return False
    # An older revision named in a takeover title cannot acknowledge a later request.
    refs = sha_refs(title)
    if refs:
        return any(sha.startswith(ref) for ref in refs)
    return any(sha.startswith(ref) for ref in sha_refs(c["body"]))


def pr_notice(p, row, events, comments, head_time):
    n, issue, sha = p["number"], original(row), p["head"]["sha"]
    link = f"{WEB}/pull/{n}"
    state = row[1]
    if state == "待部署授权":
        return None
    if p["merged_at"]:
        merged = p["merged_at"]
        handoffs = [c for c in comments if trusted(c) and stamp(c) >= merged
                    and re.match(fr"^## 交接[｜|]#{issue}[｜|]", c["body"])
                    and (re.search(fr"#{n}\b", c["body"]) or p["merge_commit_sha"][:7] in c["body"])]
        if handoffs:
            if state == "待部署复验" and re.search(r"等(?:待)?[^。；，\n]{0,32}合并|待合并", row[5]):
                return planning(issue, n, merged, "部署依赖已合并",
                                "核对已交接的合并版本与部署授权，移除过期等待但不得扩大授权", link, merged)
            if state in {"待评审", "待复审", "评审通过待合并", "请求修改"}:
                return planning(issue, n, merged, "交接已到", "同步技术验收并核对独立部署范围", link, merged)
        elif age(merged) >= 1:
            return Notice(issue, n, merged, "合并满 1h 缺交接", "评审", "核对实际合并 SHA 并按原单模板首次交接",
                          "回链总控和专题，列出未覆盖范围及部署增量", link, merged)
        return None
    if p["state"] != "open" or p["draft"]:
        return None
    ordered = sorted(events, key=stamp)
    decisions = [(c, verdict(c, n, sha)) for c in ordered]
    last = [(c, result) for c, result in decisions if result]
    if not last:
        if age(head_time) < 1:
            return None
        if state == "请求修改" and not any(developer_ack(c, n, sha) for c in events):
            return planning(issue, n, sha, "新提交满 1h", "核对开发逐项回复和新提交是否齐备，避免遗漏复审",
                            link, head_time)
        if state in {"待复审", "待评审", "请求修改"}:
            return Notice(issue, n, sha, "提交满 1h 待核", "评审", f"核对 {sha[:7]} 交付完整性和原阻塞项",
                          "给出针对当前 SHA 的明确结论", link, head_time)
        return None
    c, result = last[-1]
    time = stamp(c)
    event = f"{sha}:{c['id']}"
    evidence = c["html_url"]
    if not re.fullmatch(re.escape(link) + r"(?:#(?:issuecomment-|pullrequestreview-|discussion_r)\d+|/files#r\d+)", evidence):
        return None
    if result == "请求修改":
        if any(stamp(x) > time and developer_ack(x, n, sha) for x in events):
            return None
        if age(time) < 1:
            return None
        if state not in {"请求修改", "待评审", "待复审"}:
            return planning(issue, n, event, "责任冲突", "核对请求修改与总控状态，按本次 SHA 明确接管",
                            evidence, time)
        if age(time) >= 4:
            return planning(issue, n, event, "修改请求 4h 未接管",
                            "优先协调原开发，核实是否确实无法自主解除，仅需决策时上报", evidence, time)
        if age(time) >= 2:
            return Notice(issue, n, event, "请求修改满 2h 协调", "开发",
                          f"优先处理 {sha[:7]} 的阻塞项，立即回报接管与预计提交时间，受阻则列明缺失条件",
                          "逐项回复并提交新 SHA，转评审复核", evidence, time)
        return Notice(issue, n, event, "请求修改满 1h 待接管", "开发", "在原 PR 确认接管并给出预计提交时间",
                      "逐项回复并提交新 SHA，转评审复核", evidence, time)
    if result == "评审通过待合并" and p.get("mergeable_state") in {"dirty", "blocked", "unstable", "unknown"}:
        return planning(issue, n, event, "合并条件待核", "按当前 SHA 核实冲突、检查和审批，不沿用旧授权", evidence, time)
    if result == "评审通过待合并" and state in {"待复审", "待评审", "评审通过待合并"}:
        return Notice(issue, n, event, result, "评审", "核查最新 CI、冲突与合并授权",
                      "满足条件后按授权合并并完成首次交接，受阻时列出缺口", evidence, time)
    return planning(issue, n, event, "需裁定", "核实设计问题或证据冲突，未裁定前保留阻塞", evidence, time)


def comments(n):
    return read(f"issues/{n}/comments", True)


def table_now():
    issue = read(f"issues/{CONTROL}")
    if issue["state"] != "open" or not trusted(issue):
        raise ValueError("总控已关闭或来源不受信，暂停协调")
    return rows(issue)


def mapped(table, n):
    return [row for row in table if re.search(fr"#{n}\b", row[0]) and original(row) != n]


def issue_notice(n, entries):
    pending = [c for c in entries if trusted(c) and re.match(fr"^## 交接[｜|]#{n}[｜|]", c["body"])]
    if not pending:
        return None
    c = pending[-1]
    title = c["body"].splitlines()[0]
    if "已验收" in title or age(stamp(c)) < 2:
        return None
    # A developer naming the next owner is not an acceptance by that owner.
    if any(trusted(x) and stamp(x) > stamp(c)
           and re.match(r"^## (?:规划设计 Agent[｜|](?:技术验收|确认接管|验收复核|规则 A)|"
                        r"(?:技术验收|规则 A|验收复核)[^\n]*[｜|]规划设计 Agent)", x["body"])
           and (str(c["id"]) in x["body"] or re.search(fr"#{n}\b", x["body"]))
           for x in entries):
        return None
    return planning(n, n, str(c["id"]), "交接满 2h", "按规则 A 核实交接证据和剩余签收范围",
                    f"{WEB}/issues/{n}#issuecomment-{c['id']}", stamp(c))


def for_pr(n, table, verbose=False):
    p = read(f"pulls/{n}")
    sha = p["head"]["sha"]
    events = read(f"pulls/{n}/reviews", True) + comments(n) + read(f"pulls/{n}/comments", True)
    if verbose:
        print(f"- PR #{n} · {sha[:7]} · {len(events)} 条讨论及评审")
    matches = mapped(table, n)
    if not matches:
        if verbose:
            print(f"- #{n} 未在总控范围列定位，暂不派工")
        return
    if not trusted(p) or (p["head"]["repo"] or {}).get("full_name") != REPO:
        return
    source = original(matches[0])
    if any(inconsistent(row) for row in matches) or len({r[0] for r in matches}) < len(matches):
        # audit_table already routes the conflicting scope to planning exactly once.
        return
    if len(matches) != 1:
        yield planning(CONTROL, n, sha, "范围待核", "逐验收范围核实 PR 与原单的唯一映射",
                       f"{WEB}/pull/{n}", p["created_at"])
        return
    if source != CONTROL:
        original_issue = read(f"issues/{source}")
        if (original_issue["state"] != "open" or not trusted(original_issue)
                or "pull_request" in original_issue):
            return
    entries = comments(source)
    # Include explicit, PR-specific acknowledgements recorded on the original issue.
    events.extend(c for c in entries if developer(c) and re.search(fr"#{n}\b", c["body"]))
    head_time = p["created_at"]
    if not p["merged_at"]:
        commits = read(f"pulls/{n}/commits", True)
        if not commits or commits[-1]["sha"] != sha:
            print(f"- #{n} HEAD 变化或提交记录不完整，留待下一轮")
            return
        head_time = max(head_time, commits[-1]["commit"]["committer"]["date"])
        if verbose:
            checks = read(f"commits/{sha}/check-runs?per_page=100")["check_runs"]
            print(f"- #{n} 首屏检查 {len(checks)} 项，合并状态 {p['mergeable_state']}")
    notice = pr_notice(p, matches[0], events, entries, head_time)
    if not notice:
        return
    current = read(f"pulls/{n}")
    if current["head"]["sha"] != sha or current["state"] != p["state"] or current["draft"] != p["draft"]:
        return
    yield notice


def scan(write=False):
    table, section = table_now()
    yield from audit_table(table, section)
    opened = read("issues?state=open", True)
    since = (NOW-dt.timedelta(days=1)).strftime("%Y-%m-%dT%H:%M:%SZ")
    changed = read("issues?state=all&since="+since, True)
    prs = {x["number"] for x in opened if "pull_request" in x}
    prs.update(x["number"] for x in changed if x.get("pull_request", {}).get("merged_at"))
    # Keep indexed PRs in view even after the recent merge window.
    indexed = {int(x) for r in table for x in re.findall(r"#(\d+)\b", r[0]) if int(x) != original(r)}
    for n in indexed - prs:
        if "pull_request" in read(f"issues/{n}"):
            prs.add(n)
    for i in opened:
        if "pull_request" in i:
            continue
        n = i["number"]
        entries = comments(n)
        if not re.search(fr"#{n}\b", section):
            print(f"- #{n} 待核总控归属")
        matching = [row for row in table if original(row) == n]
        if matching and all(r[1] == "待技术验收" for r in matching) and n != CONTROL:
            notice = issue_notice(n, entries)
            if notice:
                yield notice
    for n in sorted(prs, reverse=True):
        if not write or mapped(table, n):
            yield from for_pr(n, table, not write)
    print(f"开放原单及汇总 {len(opened) - sum('pull_request' in i for i in opened)} · 开放及近期合并 PR {len(prs)}")


def refresh(candidate):
    """Recompute from GitHub, never write a message supplied by a previous job."""
    table, section = table_now()
    n = candidate.subject
    if candidate.link.startswith(WEB+"/pull/"):
        return candidate in for_pr(n, table)
    if candidate.level == "交接满 2h":
        matching = [row for row in table if original(row) == n]
        return (bool(matching) and all(r[1] == "待技术验收" for r in matching)
                and issue_notice(n, comments(n)) == candidate)
    return candidate in audit_table(table, section)


def post(n, body):
    return json.loads(subprocess.check_output(
        ["gh", "api", ROOT + f"issues/{n}/comments", "-X", "POST", "--input", "-"],
        input=json.dumps({"body": body}), text=True, timeout=60))


def deliver(item):
    for target in dict.fromkeys((item.issue, CONTROL)):
        issue = read(f"issues/{item.issue}")
        if issue["state"] != "open" or "pull_request" in issue or not trusted(issue):
            return
        history = comments(target)
        if any(c["user"]["login"] == BOT and c["body"].startswith(item.marker+"\n") for c in history):
            continue
        if not refresh(item):
            print(f"- #{item.subject} 证据已变化，停止投递")
            return
        result = post(target, item.body())
        saved = read(f"issues/comments/{result['id']}")
        if (saved["body"] != item.body() or saved["user"]["login"] != BOT or
                saved["issue_url"] != f"https://api.github.com/{ROOT}issues/{target}"):
            raise RuntimeError("协调评论写后复核失败")
        print(f"- 已协调 #{target} · 评论 {result['id']}")


def run(write=False):
    if write and (os.getenv("GITHUB_REPOSITORY") != REPO or os.getenv("GITHUB_REF") != "refs/heads/master"
                  or os.getenv("GITHUB_EVENT_NAME") not in ("schedule", "workflow_dispatch")
                  or os.getenv("GITHUB_ACTIONS") != "true"):
        raise RuntimeError("仅默认分支可信定时或手动流程允许协调")
    found = {item.key: item for item in scan(write)}
    print(f"待核线索 {len(found)}")
    if not write:
        print("只读扫描，未发出协调评论" if found else "空候选，无需投递")
        for item in found.values():
            print(f"- {item.level} · #{item.subject} · {item.owner} · [证据]({item.link})")
        if os.getenv("GITHUB_OUTPUT"):
            with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
                print("keys="+json.dumps(sorted(found)), file=out)
        return
    # The read job transfers only opaque fingerprints. Filter again after a fresh scan.
    for key in json.loads(os.environ["COORDINATION_KEYS"]):
        if key in found:
            deliver(found[key])


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--deliver", action="store_true")
    run(parser.parse_args().deliver)
