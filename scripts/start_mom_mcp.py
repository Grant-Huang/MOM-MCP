#!/usr/bin/env python3
"""Start the local workbench and its separate authorized MCP listener."""

import argparse
import os
from pathlib import Path
import signal
import subprocess
import time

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
    parser.add_argument("--snapshot", type=Path, required=True, help="Authorized business snapshot")
    parser.add_argument("--token-file", type=Path, required=True, help="Private integration token file")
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
    for port in (args.web_port, args.mcp_port):
        if not 0 <= port <= 65535:
            parser.error("Ports must be between 0 and 65535")
    if args.web_port and args.web_port == args.mcp_port:
        parser.error("The workbench and MCP listener need distinct ports")

    bin_dir = args.bin_dir.resolve()
    web = [bin_dir / "mom-mcp", "web", "--db", args.db, "--port", str(args.web_port),
           "--preheat-worker", args.preheat_worker]
    if args.preheat_dir is not None:
        web.extend(["--preheat-dir", args.preheat_dir])
    mcp = [bin_dir / "examples/analysis_snapshot", args.snapshot,
           "--http-listen", f"127.0.0.1:{args.mcp_port}", "--http-token-file", args.token_file]
    if args.mcp_host:
        mcp.extend(["--http-host", args.mcp_host])
    if args.world_card_v1_2:
        mcp.append("--world-card-v1-2")
    elif args.no_world_card_v1_2:
        mcp.append("--no-world-card-v1-2")

    stopping = False

    def stop(_signal, _frame):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    children = []
    try:
        # Receive only the validated projection after the authenticated listener binds.
        publisher = subprocess.Popen(mcp, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                     env={**os.environ, "MOM_EMIT_PUBLICATION": "1"}, text=True)
        children.append(publisher)
        receipt = publisher.stdout.readline(1024)
        if not receipt.endswith("\n"):
            return 1
        children.append(subprocess.Popen(web, stdin=subprocess.DEVNULL,
                                         env={**os.environ, "MOM_PUBLICATION": receipt.strip()}))
        while not stopping:
            for child, name in zip(children, ("MCP", "workbench")):
                result = child.poll()
                if result is not None:
                    print(f"{name} exited with status {result}", flush=True)
                    return result if result > 0 else 1
            time.sleep(0.2)
        return 0
    finally:
        stop_children(children)


if __name__ == "__main__":
    raise SystemExit(main())
