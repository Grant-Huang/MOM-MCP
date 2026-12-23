"""Single local opt-in for the combined S1/S4 safety check. No deployment."""
import argparse
import getpass
import os
import sqlite3
import subprocess
import sys
import uuid

import role_claim as r

EVENT = "J-S14-01-SAFE"
END = r.epoch("2026-12-24T21:36:00Z")
PINS = {
    8009542085: "5447bb416703c57bf26e10f01548af58c904dabde4c4624d42b70f2e43526222",
    8009756716: "7b23ff693070051d6d3578afe74303455a362a2c29688fe02bf9a458a34e3833",
    8011143322: "f70d35d1f826545aef4f1ecefab156819f128a175abb658e0adc872425f4503a",
}
MESSAGE = ("J-S14-01-SAFE 原 accept516-A 核对 S1、S4 共用安全前置。"
           "限本机存档与配置只读核对 #271，禁止主动探测、任何现场变更或部署。"
           "禁止生产写入、外部业务库写入及对外发布。截止 2026-12-24 21:36 UTC，过期停止。"
           "请在 MOM-MCP #542 分行回填事件、接管 UTC、来源、首项动作和脱敏结果。"
           "https://github.com/Grant-Huang/MOM-MCP/issues/542#issuecomment-8011143322")


def check():
    for number in (491, 542):
        issue = r.gh(f"issues/{number}")
        if issue["state"] != "open" or "pull_request" in issue:
            raise r.Stop("closed-or-invalid")
    if str(max(PINS)) not in issue["body"]:
        raise r.Stop("event-not-indexed")
    entries = r.gh("issues/542/comments", pages=True)
    for c in entries:
        if c["id"] in PINS:
            if (not r.b.trusted(c) or c["created_at"] != c["updated_at"]
                    or r.b.digest(c["body"]) != PINS[c["id"]]):
                raise r.Stop("changed-authority")
        elif c["created_at"] >= "2026-12-23T22:23:09Z":
            raise r.Stop("new-activity-reconcile-first")
    if not PINS.keys() <= {c["id"] for c in entries} or r.utc() >= END:
        raise r.Stop("missing-or-expired")


def deliver(db, thread):
    with db:
        db.execute("BEGIN IMMEDIATE")
        if r.local(db, EVENT):
            raise r.Stop("already-reserved")
        if any(not t["revoked"] and t["expires"] > r.utc()
               for t in r.local(db, "bindings") or []):
            raise r.Stop("active-binding")
        check()
        r.verify_local(thread)
        r.set_local(db, EVENT, {"reserved": r.utc()})
    if r.utc() >= END:
        raise r.Stop("expired")
    result = subprocess.run(["codex", "queue", "--thread", thread, "--message", MESSAGE, "--resume"],
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=60)
    if result.returncode or result.stderr:
        raise r.Stop("uncertain-do-not-retry")
    print("resume-requested-awaiting-receipt")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--wake", action="store_true")
    args = parser.parse_args()
    check()
    if not args.wake:
        print(EVENT, "S1 S4 preview-only")
        return
    if (not hasattr(os, "getuid") or not sys.stdin.isatty() or os.getenv("GITHUB_ACTIONS")
            or os.getenv("CODEX_THREAD_ID")):
        raise r.Stop("private-local-terminal-only")
    help_text = subprocess.check_output(["codex", "queue", "--help"], text=True,
                                        stderr=subprocess.DEVNULL, timeout=15)
    if not all(x in help_text for x in ("--resume", "--thread", "--message")):
        raise r.Stop("unsupported")
    os.umask(0o077)
    db = r.database()
    selection = r.local(db, "selection")
    if selection and selection["expires"] > r.utc():
        raise r.Stop("pending-selection")
    thread = str(uuid.UUID(getpass.getpass("原本机会话 UUID（隐藏） ")))
    print(MESSAGE)
    if input("确认本人独占原空闲会话、无并行领取，授权一次唤醒。输入 accept516-A ") != "accept516-A":
        raise r.Stop("declined")
    deliver(db, thread)


if __name__ == "__main__":
    try:
        main()
    except r.Stop as exc:
        sys.exit(str(exc))
    except (OSError, ValueError, KeyError, sqlite3.Error, subprocess.SubprocessError):
        sys.exit("check-local-state-before-retry")
