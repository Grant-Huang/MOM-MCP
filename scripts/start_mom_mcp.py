#!/usr/bin/env python3
"""Start the local workbench and its separate authorized MCP listener."""

import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import time
from tempfile import TemporaryDirectory

from world_diagnostics import inspect_listener

ROOT = Path(__file__).resolve().parent.parent


def stop_children(children):
    # Stop both listeners before waiting, including when either one fails to start.
    for child in children:
        if child.poll() is None:
            child.terminate()
    for child in children:
        try:
            child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--snapshot", type=Path, help="Authorized work-order projection")
    source.add_argument("--binding", type=Path, help="Deployment-owned World Adapter binding")
    parser.add_argument("--environment", choices=["isolated", "production"], default="isolated",
                        help="Deployment environment label for an external source")
    parser.add_argument("--token-file", type=Path, required=True, help="Private integration token file")
    parser.add_argument("--erp-binding", type=Path, help="Separate deployment-owned Odoo ERP binding")
    parser.add_argument("--erp-token-file", type=Path, help="Private ERP integration token file")
    parser.add_argument("--erp-port", default=0, type=int)
    parser.add_argument("--mcp-host", help="Additional Host allowed from the MCP TLS proxy")
    card = parser.add_mutually_exclusive_group()
    card.add_argument("--world-card-v1-2", action="store_true", help="Enable the default v1.2 world card")
    card.add_argument("--no-world-card-v1-2", action="store_true", help="Publish only ordinary MCP tools")
    parser.add_argument("--db", default=ROOT / "target/mom-mcp/acceptance.sqlite", type=Path)
    parser.add_argument("--preheat-dir", type=Path, help="Override workbench job storage")
    parser.add_argument("--preheat-worker", type=Path, default=ROOT / "scripts/run_workbench_preheat.py")
    parser.add_argument("--web-port", default=4173, type=int)
    parser.add_argument("--mcp-port", default=4181, type=int)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/debug")
    args = parser.parse_args()
    if bool(args.erp_binding) != bool(args.erp_token_file):
        parser.error("--erp-binding and --erp-token-file must be supplied together")
    if args.erp_binding and args.erp_port and args.erp_port in (args.web_port, args.mcp_port):
        parser.error("The ERP listener needs a distinct port")
    for port in (args.web_port, args.mcp_port, args.erp_port):
        if not 0 <= port <= 65535:
            parser.error("Ports must be between 0 and 65535")
    if args.web_port and args.web_port == args.mcp_port:
        parser.error("The workbench and MCP listener need distinct ports")

    bin_dir = args.bin_dir.resolve()
    web = [bin_dir / "mom-mcp", "web", "--db", args.db, "--port", str(args.web_port),
           "--preheat-worker", args.preheat_worker]
    if args.preheat_dir is not None:
        web.extend(["--preheat-dir", args.preheat_dir])
    if args.binding:
        if args.world_card_v1_2 or args.no_world_card_v1_2:
            parser.error("Snapshot card flags require --snapshot")
        mcp = [bin_dir / "mom-mcp", "world-adapter", "--binding", args.binding]
        kind = json.loads(args.binding.read_text())["mes"]["kind"]
    else:
        mcp = [bin_dir / "examples/analysis_snapshot", args.snapshot]
        kind = "snapshot"
    environment = {"snapshot": "historical", "run": "simulated"}.get(kind, args.environment)
    mcp.extend(["--http-listen", f"127.0.0.1:{args.mcp_port}", "--http-token-file", args.token_file])
    if args.mcp_host:
        mcp.extend(["--http-host", args.mcp_host])
    if args.world_card_v1_2:
        mcp.append("--world-card-v1-2")
    elif args.no_world_card_v1_2:
        mcp.append("--no-world-card-v1-2")

    erp = None
    if args.erp_binding:
        if set(json.loads(args.erp_binding.read_text())) != {"erp"}:
            parser.error("--erp-binding requires a single erp entry")
        erp = [bin_dir / "mom-mcp", "world-adapter", "--binding", args.erp_binding,
               "--http-listen", f"127.0.0.1:{args.erp_port}", "--http-token-file", args.erp_token_file]

    stopping = False

    def stop(_signal, _frame):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    children = []
    with TemporaryDirectory(prefix="mom-world-") as scratch:
        report = Path(scratch) / "world.json"
        checks = {}
        previous = {}

        def start_listener(domain, command, token_path, label, snapshot=False):
            publisher = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                         env={**os.environ, "MOM_EMIT_PUBLICATION": "1",
                                              "MOM_EMIT_LISTENER": "1"}, text=True)
            children.append(publisher)
            port = publisher.stdout.readline(8).strip()
            if not port.isascii() or not port.isdigit() or not 0 < int(port) <= 65535:
                raise RuntimeError(f"{domain.upper()} listener did not start")
            receipt = publisher.stdout.readline(1024).strip() if snapshot else ""
            legacy = json.loads(receipt) if receipt else None
            with token_path.open(encoding="ascii") as token_file:
                token = token_file.read(67).strip()
            checks[domain] = (int(port), token, legacy, label)
            return receipt

        try:
            receipt = start_listener("mes", mcp, args.token_file, environment, bool(args.snapshot))
            if erp:
                start_listener("erp", erp, args.erp_token_file, args.environment)
            workbench_env = {**os.environ, "MOM_PUBLICATION": receipt, "MOM_WORLD_REPORT": str(report)}
            if args.binding:
                workbench_env["MOM_WORLD_BINDING"] = str(args.binding.resolve())
            else:
                workbench_env.pop("MOM_WORLD_BINDING", None)
            if erp:
                workbench_env["MOM_WORLD_HAS_ERP"] = "1"
            else:
                workbench_env.pop("MOM_WORLD_HAS_ERP", None)
            children.append(subprocess.Popen(web, stdin=subprocess.DEVNULL, env=workbench_env))
            next_check = 0
            while not stopping:
                for child in children:
                    result = child.poll()
                    if result is not None:
                        print(f"Paired process exited with status {result}", flush=True)
                        return result if result > 0 else 1
                if time.monotonic() >= next_check:
                    previous = {domain: inspect_listener(*arguments, previous.get(domain), domain=domain)
                                for domain, arguments in checks.items()}
                    staging = report.with_suffix(".tmp")
                    staging.write_text(json.dumps(previous))
                    staging.chmod(0o600)
                    staging.replace(report)
                    next_check = time.monotonic() + 2
                time.sleep(0.2)
            return 0
        finally:
            stop_children(children)


if __name__ == "__main__":
    raise SystemExit(main())
