"""Exercise two disposable World bindings without changing deployed settings."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from check_analysis_read_contract import (
    BINARY, MINUTES, SELECTION, SHIFT, build_run, card_operations, check_descriptor,
    QUALITY, template,
)
from check_read_reliability import cursor_of
from run_weekly_des import mcp, require, successful

ORDERS = "mes.planning.read_orders"


def evidence(response):
    require(response.get("ok") is True, "read rejected")
    context = response["time_context"]
    require(context["anchor"]["rules_status"] == "frozen", "missing frozen rules")
    token = context["coverage"]["consistency_token"]
    require(token and context["watermark"]["kind"] == "run_commit", "missing watermark")
    return context["timeline_version"], context["business_as_of"], token


def read_pages(call, stamp):
    scope = {"view": "work_in_process"}

    def page(limit, offset):
        response = call("world.query", operation=ORDERS, arguments={
            **scope, "limit": limit, "offset": offset,
        })
        require(evidence(response) == stamp, "page scope changed")
        return response["data"]

    baseline = page(100, 0)
    require(not baseline.get("next_offset") and len(baseline["items"]) > 1, "fixture too small or truncated")
    scope.update(at_business_cursor=baseline["business_cursor"],
                 at_committed_minute=baseline["committed_minute"])
    stale = call("world.query", operation=ORDERS, arguments={
        **scope, "offset": 1, "limit": 1, "at_committed_minute": baseline["committed_minute"] - 1,
    })
    require(stale.get("code") == "INVALID_CURSOR", "stale offset accepted")
    rows = []
    offset = 0
    while True:
        current = page(1, offset)
        require(len(current["items"]) == 1, "empty or oversized page")
        rows.extend(current["items"])
        offset = current.get("next_offset")
        if offset is None:
            break
        require(offset == len(rows) and 0 < offset < len(baseline["items"]), "invalid offset")
    require(rows == baseline["items"], "missing or reordered rows")
    require(len({row["work_order"] for row in rows}) == len(rows), "duplicate order")
    return len(rows)


def inspect(binding, previous=None):
    config = json.loads(binding.read_text())["mes"]
    before = cursor_of(config["db"], config["run"])
    with mcp(BINARY, "world-adapter", "--binding", str(binding)) as (call, _):
        operations = card_operations(call)
        check_descriptor(operations[SHIFT])
        response = call("world.query", operation=SHIFT, arguments=SELECTION)
        stamp = evidence(response)
        quality = call("world.query", operation=QUALITY, arguments={"from_minute": 0})
        require(evidence(quality) == stamp, "quality scope changed")
        require(quality["data"]["rework"]["attempts"] > 0, "missing rework")
        count = read_pages(call, stamp)
        observed = successful(call, "world.observe", selection={"type": "work_order"}, limit=1)
        cursor = observed["cursor"]
        successful(call, "world.subscribe", cursor=cursor, limit=1)
        if previous:
            require(previous[0][0] != stamp[0], "binding timeline reused")
            result = call("world.subscribe", cursor=previous[1], limit=1)
            require(result.get("ok") is False and not result.get("events"), "foreign cursor accepted")
        repeated = call("world.query", operation=SHIFT, arguments=SELECTION)
        require(evidence(repeated) == stamp, "read advanced simulation")
        require(repeated["data"] == response["data"], "shift result changed")
    require(cursor_of(config["db"], config["run"]) == before, "business cursor changed")
    return stamp, cursor, count


def main():
    with TemporaryDirectory() as tmp:
        a = build_run(Path(tmp), "a", template(), MINUTES)
        b = build_run(Path(tmp), "b", template(), MINUTES + 1)
        first = inspect(a)
        second = inspect(b, first)
        require(inspect(a, second) == first, "original binding did not recover")
        print(json.dumps({"local_only": True, "orders": [first[2], second[2]],
                          "business_as_of": [first[0][1], second[0][1]],
                          "foreign_cursor_rejected": True, "deployment_verified": False}))


if __name__ == "__main__":
    main()
