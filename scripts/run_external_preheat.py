"""Run a single-machine W-A DES profile against a registered external simulation source."""

from contextlib import contextmanager, ExitStack
from datetime import datetime, timedelta
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import time
from tempfile import TemporaryDirectory

from preheat_evidence import external_metrics
from run_weekly_des import advance_minute, configure_shifts, mcp, open_run, require, scenario, successful

START = datetime.fromisoformat("2030-01-01T14:00:00+00:00")
SCENARIO = "wa-odoo-preheat"
BUSINESS_EVENTS = {
    "work_order_arrival", "cnc_equipment_stopped", "cnc_repair_completed",
    "machining_operations_completed", "inspection_operations_completed",
}


class ReceiptUnavailable(RuntimeError):
    """The source might have committed without delivering the response."""


def definition():
    value = scenario()
    value.update(scenario_id=SCENARIO, title="W-A 单机预热")
    value["event_rules"] = [{
        "event": "work_order_arrival", "repeat": False,
        "delay": {"distribution": "uniform", "min_minutes": 1.1, "max_minutes": 1.2},
    }]
    value["model_parameters"].update(
        alarm_delay={"distribution": "uniform", "min_minutes": 39.1, "max_minutes": 39.2},
        repair_delay={"distribution": "uniform", "min_minutes": 5.1, "max_minutes": 5.2},
    )
    flow = value["production_flow"]
    flow["devices"] = [row for row in flow["devices"]
                       if row["id"] in ("VMC-01", "ASM-FIXTURE-01", "QA-BENCH-01")]
    flow["work_centers"] = [row for row in flow["work_centers"]
                            if row["id"] in value["manufacturing"]["work_centers"]]
    value["manufacturing"].update(initial_stock=10)
    return value


def odoo_command():
    container = os.environ["MOM_ODOO_PREHEAT_CONTAINER"]
    database = os.environ["MOM_ODOO_PREHEAT_DATABASE"]
    require(re.fullmatch(r"mom-sw06-[a-z0-9-]+-odoo-1", container)
            and re.fullmatch(r"sw06_[a-z0-9_]+", database), "Expected a registered local Odoo simulation")
    endpoint = subprocess.check_output(
        ["docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"], text=True)
    require(endpoint.startswith("unix:///") and not os.environ.get("DOCKER_HOST"),
            "Odoo preheat requires the local Docker context")
    identity = subprocess.check_output(
        ["docker", "inspect", "--type", "container", "--format", "{{.Id}}", container],
        text=True).strip()
    require(re.fullmatch(r"[a-f0-9]{64}", identity), "Cannot identify the registered Odoo container")
    server = Path(__file__).with_name("odoo_preheat_server.py").read_text()
    command = ["docker", "exec", "-i", "-e", f"MOM_PREHEAT_DB={database}", identity,
            "bash", "-c", 'exec 3<&0; exec runuser -u odoo -- odoo shell -c /run/sw06/odoo.conf '
            '-d "$MOM_PREHEAT_DB" --no-http <<<"$1"', "odoo-preheat", server]
    return command, identity


@contextmanager
def bridge(folder, source="odoo", *, approved=None, inspect=False):
    container_identity = None
    if source == "openmes":
        command = [os.environ.get("MOM_OPENMES_PREHEAT_PHP", "php"),
                   str(Path(__file__).with_name("openmes_preheat_server.php"))]
    else:
        command, container_identity = odoo_command()
    with (folder / f"{source}-worker.log").open("a") as log, subprocess.Popen(
        command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log, text=True, encoding="utf-8",
    ) as process:
        def reply():
            for line in process.stdout:
                if line.startswith("MOM="):
                    return json.loads(line[4:])
                log.write(line)
                log.flush()
            raise ReceiptUnavailable(f"{source} preheat stopped. See the local worker log.")

        try:
            ready = reply()
            require(ready.get("ready") is True and ready.get("identity"), f"{source} rejected the simulation database")
            identity = hashlib.sha256(
                json.dumps([source, container_identity, ready["identity"]]).encode()
            ).hexdigest()
            require(approved is None or approved == identity, "The verified isolation target changed")
            if inspect:
                yield identity
                return
            def exchange(message, on_written):
                process.stdin.write(json.dumps(message) + "\n")
                process.stdin.flush()
                require(reply().get("written") == message["minute"], f"Unexpected {source} write receipt")
                on_written()
                return reply()
            yield exchange
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def check_target(source):
    with TemporaryDirectory(prefix="mom-target-") as folder:
        with bridge(Path(folder), source, inspect=True) as identity:
            return identity


@contextmanager
def source_session(connect):
    """Replay a committed source minute after losing its acknowledgement."""
    with ExitStack() as connection:
        exchange = connection.enter_context(connect())

        def write(message, on_written, *, drop_receipt=False):
            nonlocal exchange

            def acknowledge():
                if drop_receipt:
                    raise ReceiptUnavailable("Acceptance test dropped the committed response")
                on_written()

            try:
                return exchange(message, acknowledge), False
            except (ReceiptUnavailable, BrokenPipeError):
                connection.close()
                exchange = connection.enter_context(connect())
                receipt = exchange(message, on_written)
                require(not drop_receipt or receipt["replayed"], "The committed receipt did not replay")
                return receipt, True

        yield write


def prepare(binary, folder, publish):
    db = folder / "runs.sqlite"
    settings = folder / "settings.sqlite"
    value = definition()
    path = folder / "scenario.json"
    publish(path, value)
    subprocess.run([str(binary), "register-scenario", "--db", str(db), "--file", str(path)], check=True)
    configure_shifts(binary, settings, value)
    return db, ["--production-site", "SITE-A", "--production-settings-db", str(settings),
                "--production-start", START.isoformat()]


def production_state(db, run, opening, *, need_start):
    with sqlite3.connect(db.as_uri() + "?mode=ro", uri=True) as connection:
        row = connection.execute("SELECT state FROM mes_runs WHERE run=?", (run,)).fetchone()
    if row is None:
        return opening, None
    state = json.loads(row[0])
    # The DES starts machining before consumption is posted at operation completion.
    start = next((entry for entry in state["ledger"] if entry["kind"] == "operation_start"), None) if need_start else None
    return state["stock"], start


def execute(folder, binary, minutes, seed, publish, *, lose_receipt=False, source="odoo", approved=None):
    job = folder.name
    require(re.fullmatch(r"[a-f0-9]{32}", job), "Expected workbench job identifier")
    opening = 10
    raw = opening
    produced = 0
    cursor = 0
    faults = []
    arrival = None
    flow = []
    retries = 0
    started = time.monotonic()
    source_label = {"openmes": "OpenMES", "odoo": "Odoo"}[source]

    def progress(minute, audited, phase, *, written=None):
        publish(folder / "progress.json", {
            "phase": phase, "minute": minute, "audited_minute": audited,
            "written_minute": audited if written is None else written,
        })

    progress(0, 0, "preparing")
    db, scope = prepare(binary, folder, publish)
    init = {"job": job, "minute": 0, "events": [], "raw": opening,
            "consumed": 0, "finished": 0}
    def connect():
        return bridge(folder, source, approved=approved) if approved else bridge(folder, source)

    with source_session(connect) as send, \
            mcp(binary, "stdio", "--db", str(db), "--world-execute", *scope) as (call, _):
        def write(message, drop_receipt=False):
            nonlocal retries
            minute = message["minute"]

            def publish_write():
                if minute:
                    progress(minute, minute - 1, "reading", written=minute)

            receipt, retried = send(message, publish_write, drop_receipt=drop_receipt)
            retries += int(retried)
            return receipt

        first = write(init)
        require(first["observed"]["raw"] == opening and first["observed"]["orders"] == 0,
                f"{source_label} opening stock or run isolation does not match the profile")
        run = open_run(call, SCENARIO, seed, "odoo-preheat")
        receipt = first
        for minute in range(1, minutes + 1):
            result, all_events = advance_minute(call, run, minute, cursor)
            progress(minute, minute - 1, "writing")
            events = [event for event in all_events if event["kind"] in BUSINESS_EVENTS]
            cursor = result["event_cursor"]
            current_raw, start = production_state(db, run, opening, need_start=not flow)
            require(current_raw in (opening, 0) and current_raw <= raw, "Unsupported source stock movement")
            produced_before = produced
            for event in events:
                kind = event["kind"]
                if kind == "work_order_arrival":
                    require(arrival is None, "Unexpected extra order")
                    arrival = minute
                elif kind == "inspection_operations_completed":
                    produced += sum(row["quantity"] for row in event["payload"]["completions"] if row["result"] == "pass")
                elif kind == "cnc_equipment_stopped":
                    faults.append({"ref": f"FAULT-{event['cursor']}", "asset": event["payload"]["asset"],
                                   "minute": minute, "end": None})
                elif kind == "cnc_repair_completed":
                    faults[-1]["end"] = minute
            if start:
                require(arrival is not None and start["minute"] == minute, "Machining start is outside its order minute")
                flow.append({"ref": start["work_order"], "arrival": arrival, "minute": minute,
                             "minutes": minute - arrival})
            message = {"job": job, "minute": minute, "events": events, "raw": current_raw,
                       "consumed": raw - current_raw, "finished": produced, "start": start is not None}
            receipt = write(message, drop_receipt=lose_receipt and produced_before < produced)
            observed = receipt["observed"]
            if source == "odoo":
                require(observed["staged"] == opening - current_raw - produced
                        and observed["posted_moves"] == int(produced > 0)
                        and observed["lots"] == int(produced > 0), f"Odoo movement differs at minute {minute}")
            else:
                require(observed["completed_batches"] == int(produced > 0),
                        f"OpenMES completed batches differ at minute {minute}")
            require(receipt["minute"] == minute and observed["raw"] == current_raw
                    and observed["finished"] == produced and observed["orders"] == int(arrival is not None)
                    and observed["stops"] == len(faults)
                    and observed["repairs"] == sum(fault["end"] is not None for fault in faults)
                    and observed["stop_open"] == bool(faults and faults[-1]["end"] is None),
                    f"{source_label} readback differs at minute {minute}")
            raw = current_raw
            progress(minute, minute, "advancing")
            # Authorize only the repair of each stop in this fixed simulation profile.
            for event in events:
                if event["kind"] == "cnc_equipment_stopped":
                    successful(call, "call_tool", run_id=run, name="request_maintenance",
                               authorization_ref=f"odoo-repair-{event['cursor']}",
                               arguments={"asset": "VMC-01", "expected_cursor": result["business_cursor"],
                                          "idempotency_key": f"repair-{event['cursor']}"})
        progress(minutes, minutes, "reconciling")
        status = successful(call, "get_run", run_id=run)
        snap = successful(call, "save_snapshot", run_id=run, idempotency_key="odoo-snapshot",
                          expected_committed_minute=minutes, expected_event_cursor=status["event_cursor"],
                          expected_business_cursor=status["cursor"])
    if lose_receipt:
        require(retries == 1 and produced == 10, "Replay test requires one completed order")
    context = {
        "environment": "isolated", "source": source_label, "site": "W-A",
        "historical": True, "clock": {"kind": "virtual_minute", "minute": minutes},
    }
    publish(folder / f"{source}-evidence.json", {
        "minutes": minutes, "seconds": round(time.monotonic() - started, 2), "lost_receipt_replays": retries,
        source: receipt["observed"], "faults": faults, "context": context,
    })
    totals, metrics = external_metrics(first["observed"]["raw"], receipt["observed"], flow, faults, minutes)
    publish(folder / "evidence.json", {
        "snapshot": snap["snapshot_id"], "source": f"{source_label} · 隔离模拟", "site": context["site"],
        "context": context,
        "from": START.isoformat(), "until": (START + timedelta(minutes=minutes)).isoformat(),
        "minutes": minutes, "totals": totals, "metrics": metrics,
        "details": {"flow": flow, "equipment": faults, "stock": None, "quality": None},
        "checks": [f"DES 与 {source_label} 已逐分钟读回对账",
                   "制造单、领料、成品批次与入库移动一致" if source == "odoo"
                   else "工单、原料批次领用与完工批量一致",
                   "停机与维修记录已读回"],
    })
