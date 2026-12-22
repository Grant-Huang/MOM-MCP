"""Read the paired loopback MCP listener and retain only deployment evidence."""

from datetime import datetime, timezone
from http.client import HTTPConnection, HTTPException
import json
import re

MAX_RESPONSE = 256 * 1024
# The full MES card is encoded in both structuredContent and text.
MAX_DESCRIBE_RESPONSE = 512 * 1024
BUSINESS_ID = re.compile(r"[a-zA-Z0-9_.-]{1,120}\Z")
SOURCES = {"mom-mcp": "MOM-MCP", "odoo": "Odoo", "openmes": "OpenMES", "carbon": "Carbon"}
TOOL_BY_KIND = {"observe": "world.observe", "query": "world.query", "subscribe": "world.subscribe"}
ORDINARY_TOOLS = {"find_work_order", "read_work_order_delay"}


class ListenerError(Exception):
    def __init__(self, status):
        self.status = status


def request(port, token, method, params):
    connection = HTTPConnection("127.0.0.1", port, timeout=3)
    try:
        connection.request("POST", "/MCP", json.dumps({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }), {
            "Authorization": "Bearer " + token,
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": "2025-11-25",
        })
        response = connection.getresponse()
        if response.status in (401, 403):
            raise ListenerError("unauthorized")
        if response.status != 200:
            raise ListenerError("unverified")
        describe = method == "tools/call" and params.get("name") == "world.describe"
        limit = MAX_DESCRIBE_RESPONSE if describe else MAX_RESPONSE
        payload = response.read(limit + 1)
        if len(payload) > limit:
            raise ListenerError("unverified")
        return json.loads(payload)["result"]
    finally:
        connection.close()


def identifier(value):
    return value if isinstance(value, str) and BUSINESS_ID.fullmatch(value) else None


def inspect_listener(port, token, legacy, environment, previous, *, domain):
    checked = datetime.now(timezone.utc).isoformat(timespec="seconds")
    result = {
        "domain": domain, "environment": environment,
        "status": "unverified", "checked_at": checked,
        "binding": None, "source": None, "mapping_version": None, "card_revision": None,
        "operations": [], "published": False, "audit": [],
    }
    try:
        tools = {row["name"] for row in request(port, token, "tools/list", {})["tools"]}
        if "world.describe" not in tools:
            if not legacy:
                result["status"] = "missing_mapping"
            else:
                result.update(binding=bytes(legacy["id"]).hex(), source=legacy["source"],
                              published=True, status="ready")
                result["operations"] = [
                    {"id": name, "tool": name, "status": "enabled", "fields": []}
                    for name in sorted(ORDINARY_TOOLS & tools)
                ]
        else:
            def call(name, arguments):
                return request(port, token, "tools/call", {"name": name, "arguments": arguments})["structuredContent"]

            card = call("world.describe", {})["capabilities"]
            if card["domain"]["id"] != domain:
                raise ListenerError("unverified")
            source = card["source"]
            clock = card.get("binding", {}).get("time_basis", {})
            mode = clock.get("mode")
            if mode in ("run_virtual_minute", "snapshot", "per_request"):
                result["clock"] = mode
            if mode == "snapshot":
                try:
                    observed = datetime.fromisoformat(clock.get("as_of", ""))
                    if observed.tzinfo:
                        result["observed_at"] = observed.isoformat()
                except (TypeError, ValueError):
                    pass
            result.update(
                binding=identifier(card.get("binding", {}).get("id")) or
                (bytes(legacy["id"]).hex() if legacy else None),
                source=SOURCES.get(source["system"]), mapping_version=identifier(source.get("mapping_version")),
                card_revision=identifier(card.get("card_revision")), published=True,
            )
            for operation in card["operations"]:
                name = identifier(operation.get("id"))
                tool = TOOL_BY_KIND.get(operation["kind"])
                if name and tool:
                    enabled = operation["status"] == "enabled" and tool in tools
                    result["operations"].append({
                        "id": name, "tool": tool,
                        "status": "enabled" if enabled else "missing_mapping",
                        "fields": [row["name"] for row in operation.get("fields", []) if identifier(row.get("name"))],
                    })
            result["status"] = "ready" if any(op["status"] == "enabled" for op in result["operations"]) else "missing_mapping"
            if any(op["tool"] == "world.observe" and op["status"] == "enabled" for op in result["operations"]):
                # Discard all business rows. Discovery alone cannot establish source health.
                observed = call("world.observe", {"selection": {"type": "work_order"}, "limit": 1})
                if observed["ok"] is not True:
                    result["status"] = {
                        "ACCESS_DENIED": "unauthorized", "WORLD_UNAVAILABLE": "offline",
                    }.get(observed.get("code"), "unverified")
    except ListenerError as error:
        result["status"] = error.status
    except (OSError, HTTPException):
        result["status"] = "offline"
    except (ValueError, KeyError, TypeError, AttributeError):
        result["status"] = "unverified"

    if previous:
        result["audit"] = previous["audit"]
    if previous is None or any(result[key] != previous[key] for key in ("status", "binding", "card_revision")):
        result["audit"] = ([{"status": result["status"], "checked_at": checked}] + result["audit"])[:10]
    return result
