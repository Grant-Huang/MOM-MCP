"""Private, outbound-only claim receiver for the #539 S3 pilot. No GitHub writes."""
import argparse
import datetime as dt
import getpass
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import time
import uuid
from dataclasses import dataclass

import coordination as b

ROOT = Path.home() / ".mom-mcp-claims"
ROLE = "部署"
EVENT = "S3-457-538"
VERSION = "S3"
SCOPES = ("S3-450", "S3-451")
# Reviewed public receipts, not targets or credentials. An edited receipt needs revalidation.
PINS = {
    7892275645: (516, "c0b81280360958bc6532e77a1a095cdc76952b7a216dcc37138942d7cbe51310"),
}


class Stop(Exception):
    """Only constant, redacted reason codes are printed."""


def utc():
    return int(time.time())


def epoch(value):
    return int(dt.datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp())


def gh(path, pages=False):
    args = ["gh", "api", "--hostname", "github.com", b.ROOT + path]
    if pages:
        args[-1] += ("&" if "?" in path else "?") + "per_page=100"
        args += ["--paginate", "--jq", ".[]"]
    output = subprocess.check_output(args, stderr=subprocess.DEVNULL, timeout=90)
    return [json.loads(line) for line in output.splitlines()] if pages else json.loads(output)


@dataclass(frozen=True)
class Task:
    scope: str
    version: str
    event: str
    level: str
    original_time: int
    issue: int = 457
    role: str = ROLE
    repo: str = b.REPO

    @property
    def key(self):
        return b.digest([self.repo, self.issue, self.role, self.scope, self.version, self.event, self.level])


def receipts(entries, scope, since, event=EVENT):
    """Manual takeover suppresses delivery. It does not prove automated receipt."""
    found = {}
    for c in sorted(entries, key=b.stamp):
        if not b.trusted(c) or epoch(b.stamp(c)) <= since:
            continue
        body = c["body"]
        header = body.strip().split("\n")[0]
        if not re.search(r"部署 Agent|accept516-A", header) or re.search(r"催办|协调|待接管|阻塞移交", header):
            continue
        if re.search(r"S3-457-[0-9]+", header) and not re.search(fr"{event}\b", header):
            continue
        for line in body.splitlines():
            if not re.search(fr"{scope}\b|#{scope[-3:]}\b", line):
                continue
            when = epoch(b.stamp(c))
            if re.search(r"接管回执|确认接管|已接管|已接单|开始核对|开始复验|复验完成", line + " " + header):
                found.setdefault("manual", when)
            if not re.search(fr"{event}\b", header + " " + line) or scope not in line:
                continue
            if "确认接管" in line:
                found.setdefault("ack", when)
            if "首项动作" in line and b.WEB + "/" in line:
                found.setdefault("first_action", when)
            if "复验完成" in line and b.WEB + "/" in line:
                found.setdefault("finished", when)
    return found


def authorized_event(row, entries, scope):
    """Resolve one immutable #457 task. A newer reminder or table edit has no authority."""
    links = re.findall(re.escape(b.WEB) + r"/issues/457#issuecomment-([1-9][0-9]{0,11})\)", row[4])
    if len(links) != 1:
        return None
    source = int(links[0])
    if source <= 7902158427:  # v1.4's final manual receipt, including the old task and reminders
        return None
    linked = [c for c in entries if c["id"] == source]
    if len(linked) != 1:
        return None
    c = linked[0]
    if (not b.trusted(c) or c["issue_url"] != f"https://api.github.com/{b.ROOT}issues/457"
            or c["updated_at"] != c["created_at"]):
        return None
    original = epoch(c["created_at"])
    if not 0 <= utc() - original <= 86400 or not original <= epoch(row[-1]) <= utc():
        return None
    text = c["body"].strip()
    title = text.partition("\n")[0]
    if EVENT in text or re.search(r"提醒|催办|协调|巡检|请接管|回执|归档|转述|撤销|停止|取消|暂停", title):
        return None
    # One scope only. Optional explicit authorization remains available, never required.
    scopes = set(re.findall(r"S3-(?:450|451)\b", text))
    scopes.update("S3-"+n for n in re.findall(r"#(450|451)\b", text))
    if scopes != {scope}:
        return None
    explicit = re.fullmatch(fr"## 只读通知授权｜S3-457-[1-9][0-9]{{0,11}}｜{scope}", title)
    if explicit:
        if c["author_association"] != "OWNER":
            return None
    elif not (re.search(r"只读|核对|复验|核查|核实|检查", text)
              and re.search(r"任务|验收|复验|核对|核查|核实|检查", title)):
        return None
    if re.search(r"待授权|禁止投递|停止催办|已接管|暂停|撤销|取消|已完成", text):
        return None
    for later in entries:
        if (b.trusted(later) and later["created_at"] > c["created_at"]
                and (scope in later["body"] or f"#{scope[-3:]}" in later["body"])
                and re.search(r"禁止投递|撤销|取消|暂停|停止催办", later["body"])):
            return None
    # Only the immutable numeric ID, never words from the task, is copied to the session.
    return f"S3-457-{source}", original


def snapshot():
    """Derive tasks solely from fresh authenticated GitHub reads, never push payloads."""
    issues = {}
    entries = {}
    for n in (457, 450, 451, 516, 491):
        i = gh(f"issues/{n}")
        if i["url"] != f"https://api.github.com/{b.ROOT}issues/{n}" or not b.trusted(i) or "pull_request" in i:
            raise Stop("untrusted-source")
        issues[n] = i
        entries[n] = gh(f"issues/{n}/comments", True)
    # Linked PRs are only a freshness guard; this pilot never acts on a PR.
    prs = gh("pulls?state=open", True)
    heads = sorted((p["number"], p["head"]["sha"]) for p in prs
                   if b.trusted(p) and re.search(r"#(?:450|451|457)\b", p.get("body") or ""))
    for key, (n, signature) in PINS.items():
        c = next((x for x in entries[n] if x["id"] == key), None)
        if not c or not b.trusted(c) or c["issue_url"] != issues[n]["url"] or (
                hashlib.sha256(c["body"].encode()).hexdigest() != signature):
            raise Stop("untrusted-or-changed-receipt")
    table, _ = b.rows(issues[491])
    result = {}
    for scope in SCOPES:
        n = int(scope[-3:])
        matches = [row for row in table if row[0].startswith(f"#457 / #{n} ")]
        if any(issues[k]["state"] != "open" for k in (457, n, 516, 491)):
            print(scope, "closed")
            continue
        if len(matches) == 1 and matches[0][1] == "待部署授权":
            print(scope, "awaiting-authorization")
            continue
        if len(matches) == 1 and any(str(i) in matches[0][4] for i in (7892360651, 7896065284, 7902158427)):
            print(scope, "historical-manual-takeover")
            continue
        if len(matches) != 1 or matches[0][1:4] != ("待部署复验", ROLE, VERSION):
            print(scope, "inactive-or-ambiguous")
            continue
        row = matches[0]
        authorization = authorized_event(row, entries[457], scope)
        if not authorization or re.search("撤销|取消|已接管|暂停|禁止投递|停止催办", row[5]):
            print(scope, "authority-changed")
            continue
        event, original = authorization
        task = Task(scope, VERSION, event, "handover", original)
        changes = receipts(entries[457]+entries[n]+entries[516]+entries[491], scope, original, event)
        result[scope] = (task, changes, b.digest([row, heads]))
    return result


def database():
    ROOT.mkdir(mode=0o700, exist_ok=True)
    if ROOT.is_symlink() or ROOT.stat().st_uid != os.getuid() or ROOT.stat().st_mode & 0o077:
        raise Stop("unsafe-local-directory")
    path = ROOT / "private.sqlite"
    if path.is_symlink():
        raise Stop("unsafe-local-file")
    if path.exists() and (path.stat().st_mode & 0o077 or path.stat().st_uid != os.getuid()):
        raise Stop("unsafe-local-file")
    db = sqlite3.connect(path, timeout=5)
    db.executescript("""
        CREATE TABLE IF NOT EXISTS local (key TEXT PRIMARY KEY,value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS records (id TEXT PRIMARY KEY, data TEXT NOT NULL);
    """)
    return db


def set_local(db, key, value):
    db.execute("INSERT OR REPLACE INTO local VALUES (?,?)", (key, json.dumps(value)))


def local(db, key):
    row = db.execute("SELECT value FROM local WHERE key=?", (key,)).fetchone()
    return json.loads(row[0]) if row else None


def binding(db):
    targets = local(db, "bindings") or []
    if len(targets) != 1:
        raise Stop("missing-or-ambiguous-binding")
    item = targets[0]
    if item["expires"] <= utc() or item["revoked"]:
        raise Stop("expired-or-revoked")
    if (item["repo"], item["role"], item["scopes"], item["policy"]) != (b.REPO, ROLE, list(SCOPES), "v1.5"):
        raise Stop("incorrect-binding")
    if str(uuid.UUID(item["thread"])) != item["thread"]:
        raise Stop("invalid-thread")
    return item


def stage(db):
    # Selection only. Approval happens later in a private terminal outside Codex.
    thread = str(uuid.UUID(os.environ["CODEX_THREAD_ID"]))
    previous = local(db, "selection")
    if previous and previous["expires"] > utc() and previous["thread"] != thread:
        raise Stop("multiple-selections-revoke-first")
    set_local(db, "selection", dict(thread=thread, expires=utc()+600))


def verify_local(thread):
    home = Path(os.getenv("CODEX_HOME", str(Path.home()/".codex")))
    files = list((home/"sessions").rglob(f"rollout-*-{thread}.jsonl"))
    if len(files) != 1 or files[0].is_symlink() or not files[0].is_file() or files[0].stat().st_uid != os.getuid():
        raise Stop("existing-local-thread-not-verified")


def bind(db, hours):
    if not sys.stdin.isatty() or not 1 <= hours <= 24 or os.getenv("CODEX_THREAD_ID"):
        raise Stop("interactive-authorization-required")
    if any(not t["revoked"] and t["expires"] > utc() for t in local(db, "bindings") or []):
        raise Stop("revoke-previous-binding-first")
    selection = local(db, "selection")
    if selection:
        if selection["expires"] <= utc():
            raise Stop("selection-expired")
        thread = selection["thread"]
    else:
        thread = str(uuid.UUID(getpass.getpass("原操作员本人输入已有本地 Codex 会话 UUID（隐藏） ")))
    verify_local(thread)
    if input(f"只读通知 #457 两个 S3 范围（含有效期内后续同范围受信事件），有效 {hours} 小时。原操作员输入 accept516-A 确认 ") != "accept516-A":
        raise Stop("authorization-declined")
    set_local(db, "selection", None)
    set_local(db, "bindings", [dict(thread=thread, repo=b.REPO, role=ROLE, scopes=SCOPES,
                                    policy="v1.5", expires=utc()+hours*3600, revoked=False)])


def notification(tasks):
    # Only fixed fields and constrained numeric event numbers cross into a session.
    selected = [s for s in SCOPES if any(t.scope == s for t in tasks)]
    if not selected or len(selected) != len(tasks):
        raise Stop("no-allowlisted-scope")
    if any(not re.fullmatch(r"S3-457-[1-9][0-9]{0,11}", t.event) for t in tasks):
        raise Stop("invalid-event")
    ids = " ".join(f"{t.scope} 事件 {t.event} {b.WEB}/issues/457#issuecomment-{t.event.split('-')[-1]}"
                   for t in tasks)
    return (f"MOM-MCP #457 {ids} 版本 {VERSION} {b.WEB}/issues/457 "
               "仅限只读核对现有证据，禁止操作现场。请按范围在原单确认接管并记录首项动作。")


def claim_in_thread(item, tasks):
    if os.getenv("CODEX_THREAD_ID") != item["thread"]:
        raise Stop("wrong-session")
    print(notification(tasks), flush=True)
    return "claimed-in-thread"


def queue(item, tasks):
    verify_local(item["thread"])
    message = notification(tasks)
    help_text = subprocess.check_output(["codex", "queue", "--help"], text=True,
                                        stderr=subprocess.DEVNULL, timeout=15)
    if not all(opt in help_text for opt in ("--thread", "--message")):
        raise Stop("queue-unavailable")
    args = ["codex", "queue", "--thread", item["thread"], "--message", message]
    # The CLI does not prove the original session is idle. Never resume it.
    result = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, timeout=60)
    if result.returncode or result.stderr:
        return "delivery-uncertain"
    return "queued-no-wake"


def record(db, task):
    row = db.execute("SELECT data FROM records WHERE id=?", (task.key,)).fetchone()
    return json.loads(row[0]) if row else {"original_time": task.original_time}


def save(db, task, status):
    db.execute("INSERT OR REPLACE INTO records VALUES (?,?)", (task.key, json.dumps(status)))


def tick(db, mode, fetch=snapshot, send=queue):
    started = utc()
    first = fetch()
    print("source=github-outbound", "candidates=", len(first), "mode=", mode)
    if mode == "preview":
        for name, (_, changes, _) in first.items():
            print(name, "already-handled" if changes else "preview-only")
        return
    # Both regular polling and event-triggered polling use this exact path.
    # Commit a reservation BEFORE invoking the non-idempotent CLI. An uncertain
    # outcome must be reconciled with the original operator, not blindly retried.
    with db:
        db.execute("BEGIN IMMEDIATE")
        route = binding(db)
        if send is claim_in_thread:
            if os.getenv("CODEX_THREAD_ID") != route["thread"]:
                raise Stop("wrong-session")
        elif os.getenv("CODEX_THREAD_ID"):
            raise Stop("cannot-resume-from-agent")
        if send is queue:
            verify_local(route["thread"])
        confirmed = fetch()
        if utc() - started > 180:
            raise Stop("stale-read")
        todo = []
        for scope, candidate in first.items():
            task, _, _ = candidate
            if (candidate != confirmed.get(scope) or task.repo != route["repo"] or task.role != route["role"]
                    or task.scope not in route["scopes"] or task.issue != 457 or task.version != VERSION
                    or not re.fullmatch(r"S3-457-[1-9][0-9]{0,11}", task.event)
                    or int(task.event.split("-")[-1]) <= 7902158427 or task.scope != scope):
                print(scope, "changed-or-unauthorized")
                continue
            state = record(db, task)
            state.update(candidate[1])
            state["scope"] = scope
            state["event"] = task.event
            if candidate[1] or "manual" in state or "ack" in state:
                print(scope, "acknowledged-or-manual", sorted(candidate[1]))
            elif "reserved" in state:
                age = utc() - state["reserved"]
                print(scope, "already-reserved", "age_s=", age, "check-with-planning" if age >= 3600 else "")
            else:
                state["reserved"] = utc()
                todo.append(task)
            save(db, task, state)
        set_local(db, "last_scan", utc())
    if todo:
        with db:
            db.execute("BEGIN IMMEDIATE")
            if binding(db) != route:
                raise Stop("binding-changed")
            outcome = send(route, todo)
            for task in todo:
                state = record(db, task)
                state[outcome] = utc()
                save(db, task, state)
                print(task.scope, outcome, "awaiting-ack")
            if outcome == "delivery-uncertain":
                return False
    print("elapsed_s=", utc()-started, "processed=", len(todo))
    return True


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("mode", choices=["preview", "prepare", "bind", "once", "claim", "listen", "revoke", "status"],
                        nargs="?", default="preview")
    parser.add_argument("--hours", type=int, default=8)
    args = parser.parse_args()
    if args.mode == "preview":
        tick(None, args.mode)
        return
    if not hasattr(os, "getuid") or os.getenv("GITHUB_ACTIONS"):
        raise Stop("local-posix-only")
    os.umask(0o077)
    db = database()
    if args.mode in ("prepare", "bind", "revoke"):
        with db:
            db.execute("BEGIN IMMEDIATE")
            if args.mode == "prepare":
                stage(db)
            elif args.mode == "bind":
                bind(db, args.hours)
            else:
                set_local(db, "selection", None)
                set_local(db, "bindings", [])
        print(args.mode, "OK")
    elif args.mode == "status":
        print("last_scan", local(db, "last_scan"))
        for entry, in db.execute("SELECT data FROM records"):
            print(json.loads(entry))
    else:
        while True:
            start = time.monotonic()
            try:
                if not tick(db, args.mode, send=claim_in_thread if args.mode == "claim" else queue):
                    raise Stop("confirm-queue-with-operator")
            except (subprocess.SubprocessError, sqlite3.OperationalError):
                if args.mode != "listen":
                    raise
                print("offline-or-busy; retained previous state", flush=True)
            if args.mode != "listen":
                return
            sys.stdout.flush()
            time.sleep(max(1, 3600 - (time.monotonic() - start)))


if __name__ == "__main__":
    try:
        main()
    except Stop as exc:
        sys.exit(str(exc))
    except Exception:
        sys.exit("检查受信端连接、权限和绑定；未确认接管。")
