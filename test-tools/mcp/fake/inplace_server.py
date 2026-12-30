"""Fake MCP server for the B70 in-place catalog refresh tests.

Line-delimited JSON-RPC over stdio (same wire shape as the Go
``test-tools/mcp/server``). Shared fixture: embedded at compile time by
``crates/nemesis-mcp/tests/b70_inplace_refresh.rs`` and
``crates/nemesis-agent/src/loop/tools_trait_cov_tests.rs`` (``include_str!``).

argv = ``<catalog> <starts> <die>``

catalog  tool-name file, re-read on **every** ``tools/list`` (``#`` comments
         and blank lines skipped). A ``tools/call`` for a name that is not in
         the file is answered with a JSON-RPC error ("Unknown tool: x").
starts   start counter file: one line appended per **process start**, including
         starts that come up dead (``die`` already present). Tests use it to
         prove both "catalog refreshed in place, server not restarted" and
         "no automatic retry after a failed refresh".
die      switch file. Present at startup = the server cannot come up
         (exit 1). Present when a request arrives = the server exits
         mid-session (exit 0) without answering that request.
"""

import json
import os
import sys

CATALOG, STARTS, DIE = sys.argv[1], sys.argv[2], sys.argv[3]


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    try:
        return json.loads(line)
    except Exception:
        return {}


def catalog():
    names = []
    try:
        with open(CATALOG, "r", encoding="utf-8") as f:
            for line in f:
                name = line.strip()
                if name and not name.startswith("#"):
                    names.append(name)
    except OSError:
        pass
    return names


with open(STARTS, "a", encoding="utf-8") as f:
    f.write("start\n")
if os.path.exists(DIE):
    sys.exit(1)

req = read()
send({"jsonrpc": "2.0", "id": req.get("id"), "result": {
    "protocolVersion": "2025-06-18",
    "capabilities": {"tools": {}},
    "serverInfo": {"name": "b70-inplace", "version": "1.0.0"}}})

while True:
    r = read()
    if os.path.exists(DIE):
        sys.exit(0)
    method = r.get("method", "")
    if "id" not in r:
        continue
    rid = r.get("id")
    if method == "tools/list":
        send({"jsonrpc": "2.0", "id": rid, "result": {"tools": [
            {"name": n, "description": "tool " + n,
             "inputSchema": {"type": "object", "properties": {}}}
            for n in catalog()]}})
    elif method == "tools/call":
        name = r.get("params", {}).get("name", "")
        if name in catalog():
            send({"jsonrpc": "2.0", "id": rid, "result": {
                "content": [{"type": "text", "text": "pong:" + name}],
                "isError": False}})
        else:
            send({"jsonrpc": "2.0", "id": rid, "error": {
                "code": -32602, "message": "Unknown tool: " + name}})
    else:
        send({"jsonrpc": "2.0", "id": rid, "error": {
            "code": -32601, "message": "Method not found: " + method}})
