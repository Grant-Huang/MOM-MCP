"""Read a published world in run minutes, so acceptance scripts can name exact commits.

The Python twin of tests/support/minute_view.rs. It relies only on the start stated in each
reply, so a check that passes through it also proves the published instants.
"""
from datetime import datetime, timedelta

SPECIAL = {"minute": "at", "committed_minute": "snapshot_time",
           "at_committed_minute": "at_snapshot_time", "deadline_minute": "deadline"}
BARE = ("from", "to", "after", "until", "as_of")


def _start(reply):
    return datetime.fromisoformat(reply["time_context"]["anchor"]["start_utc"])


def _shift(operation, name):
    """Stock windows are kept as (from, to], cycle counts as [from, to]."""
    if name == "from_minute" and operation.endswith("cycle_count"):
        return 0
    bounds = ("from_minute", "to_minute", "requested_to_minute", "covered_to_minute")
    return int(name in bounds and operation.startswith("mes.warehouse."))


def published(operation, arguments, observed):
    """Published arguments for arguments written in minutes."""
    result = {}
    for name, value in arguments.items():
        if name.endswith("_minute"):
            if type(value) is int:
                moment = _start(observed) + timedelta(minutes=value + _shift(operation, name))
                value = moment.isoformat()
            name = "at" if name == "at_minute" else SPECIAL.get(name, name.removesuffix("_minute"))
        result[name] = value
    return result


def view(reply):
    """Adds the minute view of a query reply. What was published stays under `published`."""
    if reply.get("ok") is not True or reply.get("time_base") != "rfc3339":
        return reply
    start, operation = _start(reply), reply["operation"]
    context = dict(reply["time_context"])
    context["coverage"] = _rewrite(context.get("coverage"), operation, start)
    return {**reply, "data": _rewrite(reply["data"], operation, start),
            "time_context": context, "published": reply["data"]}


def _minute(value, start):
    try:
        moment = datetime.fromisoformat(value)
    except (TypeError, ValueError):
        return None
    if moment.tzinfo is None:
        return None
    seconds = (moment - start).total_seconds()
    assert seconds % 60 == 0, f"{value} is not the instant of a commit"
    return int(seconds // 60)


def _minute_name(name):
    for minute, public in SPECIAL.items():
        if public == name:
            return minute
    if name in BARE or name.endswith(tuple("_" + word for word in BARE)):
        return name + "_minute"
    return name.removesuffix("_at") + "_minute" if name.endswith("_at") else None


def _rewrite(value, operation, start):
    if isinstance(value, list):
        return [_rewrite(item, operation, start) for item in value]
    if not isinstance(value, dict):
        return value
    result = {}
    for name, item in value.items():
        assert not name.endswith("_minute"), f"{operation} published {name}"
        minute, renamed = _minute(item, start), _minute_name(name)
        if name == "current_due" and minute is not None:
            result[name] = minute
        elif renamed and (item is None or minute is not None):
            result[renamed] = None if item is None else minute - _shift(operation, renamed)
        elif name == "points" and all(isinstance(point, list) for point in item):
            result[name] = [[_minute(at, start), number] for at, number in item]
        else:
            result[name] = _rewrite(item, operation, start)
    return result
