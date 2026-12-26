#!/usr/bin/env python3
"""Run the MCP server of the Python release and the Rust one side by side, and compare every answer.

Both serve a database with the rows of `mcp_seed.sql` and get the same requests: raw HTTP, and the
official Python MCP client in both of its protocol eras. Between requests the script changes what a
person may read, revokes tokens and breaks the database, on both sides. Needs the Python release
installed, a PostgreSQL server in TEST_DATABASE_URL, and the Rust programs:

    cargo build -p cyberfriend-server --bins --examples
    parity/compare_mcp.py                 exit status 1 on a difference
    parity/compare_mcp.py --record        also writes Python's answers for the Rust tests to replay
"""

import asyncio
import base64
import contextlib
import json
import os
import random
import socket
import struct
import sys
import time
import tomllib
from datetime import UTC
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.metadata import version
from itertools import zip_longest
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from typing import Any

SERVER = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(SERVER.parent / "src")]

import asyncpg
import httpx2

FIXTURES = SERVER / "crates/server/tests/fixtures"
SEED = FIXTURES / "mcp_seed.sql"
RECORDED = FIXTURES / "mcp_exchanges.json"
VALUES = FIXTURES / "mcp_values.json"
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", SERVER / "target")) / "debug"
GUILD = 7000
VISIBLE = {"1001": [100, 500], "1002": [100, 300, 500]}
ALLOWED_HOSTS = "mcp.example.com localhost:*"
MODERN = "2026-07-28"
LEGACY = ("2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25")
BOTH = "application/json, text/event-stream"
META = "io.modelcontextprotocol/"
SHOWN_HEADERS = ("content-type", "www-authenticate", "allow", "location", "mcp-session-id")


# Differences that stay, and why. The Rust tests know the first two by the same names.
KNOWN = {
    "body: NaN": "Python's JSON has NaN. Ours does not, so it is a parse error instead of a wrong message.",
    ''''search_messages' {"query": "deployment", "limit": 1e+300}''': "Python reads it as an integer with too many digits. "
    "Ours is a number like any other beyond the limit of 50.",
}


# --- what is asked ------------------------------------------------------------------------------


def post(name: str, body: Any, token: str | None = "ana", path: str = "/mcp", **headers: str | None) -> dict:
    """A POST as a client sends it. A header given as None is left out."""
    sent = {"accept": BOTH, "content-type": "application/json"}
    if token is not None:
        sent["authorization"] = f"Bearer cfm_{token}"
    sent |= {key.replace("_", "-"): value for key, value in headers.items()}
    text = body if isinstance(body, str) else json.dumps(body)
    return {
        "name": name, "method": "POST", "path": path, "body": text,
        "headers": [[k, v] for k, v in sent.items() if v is not None],
    }


def request(method: str, params: Any = None, id_: Any = 1) -> dict:
    body = {"jsonrpc": "2.0", "id": id_, "method": method}
    return body if params is None else body | {"params": params}


def call(tool: str, arguments: Any = None) -> dict:
    params = {"name": tool}
    return request("tools/call", params if arguments is None else params | {"arguments": arguments})


def modern(name: str, method: str, params: dict | None = None, *, meta: Any = None, **headers: str | None) -> dict:
    """A request of protocol 2026-07-28: everything in one POST, repeated in the headers."""
    params = dict(params or {})
    params["_meta"] = {
        f"{META}protocolVersion": MODERN,
        f"{META}clientInfo": {"name": "probe", "version": "1"},
        f"{META}clientCapabilities": {},
    } if meta is None else meta
    named = params.get("name") or params.get("uri")
    sent = {"mcp_protocol_version": MODERN, "mcp_method": method}
    if isinstance(named, str):
        sent["mcp_name"] = named
    return post(name, request(method, params), **(sent | headers))


def get(name: str, path: str, method: str = "GET", token: str | None = None, **headers: str) -> dict:
    sent = {key.replace("_", "-"): value for key, value in headers.items()}
    if token is not None:
        sent["authorization"] = f"Bearer cfm_{token}"
    return {"name": name, "method": method, "path": path, "body": "", "headers": [list(h) for h in sent.items()]}


def sql(statement: str) -> dict:
    return {"sql": statement}


def visible(channels: dict[str, list[int]]) -> dict:
    return {"visible": channels}


def handshake() -> list[dict]:
    client = {"capabilities": {}, "clientInfo": {"name": "probe", "version": "1"}}
    versions = [*LEGACY, MODERN, "1999-01-01", "zzz", ""]
    probes = [
        post(f"initialize {version!r}", request("initialize", client | {"protocolVersion": version}))
        for version in versions
    ]
    ok = client | {"protocolVersion": "2025-11-25"}
    probes += [
        post("initialize with an older header", request("initialize", ok), mcp_protocol_version="2025-03-26"),
        post("initialize with a session", request("initialize", ok), mcp_session_id="abc"),
        post("initialize without parameters", request("initialize")),
        post("initialize without client info", request("initialize", {"protocolVersion": "2025-11-25", "capabilities": {}})),
        post("initialize with a numeric version", request("initialize", client | {"protocolVersion": 5})),
        post("initialize with capabilities", request("initialize", ok | {
            "capabilities": {"roots": {"listChanged": True}, "sampling": {}, "elicitation": {}, "experimental": {"x": {}}}
        })),
        post("initialized", {"jsonrpc": "2.0", "method": "notifications/initialized"}),
        post("cancelled", {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}}),
        post("an unknown notification", {"jsonrpc": "2.0", "method": "notifications/x"}),
        post("a malformed notification", {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": {}}}),
    ]
    return probes


def methods() -> list[dict]:
    probes = []
    names = [
        "ping", "tools/list", "resources/list", "resources/templates/list", "prompts/list", "server/discover",
        "logging/setLevel", "completion/complete", "resources/read", "resources/subscribe", "resources/unsubscribe",
        "prompts/get", "tools/call", "subscriptions/listen", "tasks/list", "tasks/get", "nope", "",
        "notifications/initialized",
    ]
    for method in names:
        probes.append(post(f"{method!r} without parameters", request(method)))
        probes.append(post(f"{method!r} with empty parameters", request(method, {})))
    probes += [
        post("resources/read", request("resources/read", {"uri": "x://y"})),
        post("resources/read of no URI", request("resources/read", {"uri": "not a uri"})),
        post("prompts/get", request("prompts/get", {"name": "x"})),
        post("prompts/get with arguments", request("prompts/get", {"name": "x", "arguments": {"a": 1}})),
        post("logging/setLevel info", request("logging/setLevel", {"level": "info"})),
        post("resources/subscribe a URI", request("resources/subscribe", {"uri": "x://y"})),
        post("completion/complete a prompt", request("completion/complete", {
            "ref": {"type": "ref/prompt", "name": "x"}, "argument": {"name": "a", "value": "b"}})),
        post("tools/list with a cursor", request("tools/list", {"cursor": "abc"})),
        post("tools/list with a numeric cursor", request("tools/list", {"cursor": 5})),
        post("tools/list with a null cursor", request("tools/list", {"cursor": None})),
        post("tools/list with extra parameters", request("tools/list", {"viewer": 1002})),
        post("tools/list with a progress token", request("tools/list", {"_meta": {"progressToken": 7}})),
        post("tools/list with a bad _meta", request("tools/list", {"_meta": 5})),
        post("tools/list with a bad progress token", request("tools/list", {"_meta": {"progressToken": []}})),
    ]
    for version in LEGACY:
        for method in ("tools/list", "ping", "resources/templates/list", "tasks/list"):
            probes.append(post(f"{method} at {version}", request(method), mcp_protocol_version=version))
        probes.append(post(f"tools/call at {version}", call("list_channels"), mcp_protocol_version=version))
    return probes


def tools() -> list[dict]:
    search, context = "search_messages", "thread_context"
    arguments = {
        search: [
            {"query": "deployment"}, {"query": "deployment", "limit": 2}, {"query": "compensation"},
            {"query": "quetzalcoatl"}, {"query": ""}, {"query": "ação 🚀"}, {"query": "de\u0000ploy"},
            {"query": "deployment", "limit": 0}, {"query": "deployment", "limit": -5},
            {"query": "deployment", "limit": 1000}, {"query": "deployment", "limit": 10**30},
            {"query": "deployment", "limit": "2"}, {"query": "deployment", "limit": " 2 "},
            {"query": "deployment", "limit": "2.0"}, {"query": "deployment", "limit": "1_0"},
            {"query": "deployment", "limit": "+3"}, {"query": "deployment", "limit": "x"},
            {"query": "deployment", "limit": ""}, {"query": "deployment", "limit": 2.0},
            {"query": "deployment", "limit": 2.5}, {"query": "deployment", "limit": True},
            {"query": "deployment", "limit": 1e300}, {"query": "deployment", "limit": None},
            {"query": "deployment", "limit": []}, {"query": "deployment", "limit": {}},
            {"query": "deployment", "limit": "null"}, {"query": "deployment", "limit": "[2]"},
            {"query": "deployment", "limit": "true"}, {"query": "deployment", "limit": "2.5"},
            {"query": "deployment", "limit": "1e2"}, {"query": "deployment", "limit": "9" * 30},
            {"query": "deployment", "limit": "9" * 5000}, {"query": "deployment", "limit": "0x10"},
            {"query": "deployment", "limit": "٣"}, {"query": "deployment", "limit": "007"},
            {"query": "deployment", "limit": "-0"}, {"query": "deployment", "limit": "2."},
            {"query": 5}, {"query": None}, {"query": ["a"]}, {"query": True}, {"query": '{"a": 1}'}, {"query": "null"},
            {}, {"limit": "x"}, {"query": 5, "channel_id": 5, "since": 5, "until": [], "limit": "x"},
            {"query": "deployment", "channel_id": "100"}, {"query": "deployment", "channel_id": " 100 "},
            {"query": "deployment", "channel_id": "1_00"}, {"query": "deployment", "channel_id": "+100"},
            {"query": "deployment", "channel_id": "١٠٠"}, {"query": "deployment", "channel_id": "100.0"},
            {"query": "deployment", "channel_id": 100}, {"query": "deployment", "channel_id": None},
            {"query": "deployment", "channel_id": "null"}, {"query": "deployment", "channel_id": ""},
            {"query": "deployment", "channel_id": "general"}, {"query": "deployment", "channel_id": "9" * 40},
            {"query": "compensation", "channel_id": "300"}, {"query": "compensation", "channel_id": "999999999999"},
            {"query": "deployment", "channel_id": "-1"}, {"query": "deployment", "channel_id": "1__00"},
            {"query": "deployment", "channel_id": "9" * 5000},
            *({"query": "deployment", "since": since} for since in (
                "2026-09-13T03:00:00Z", "2026-09-13T03:00:00", "2026-09-13", "2026-09-13 03:00", "20260913T030000Z",
                "2026-09-13T03", "2026-09-13T00:00:00-03:00", "2026-09-13T00:00:00.123456789+00:00", "2026-W37-7",
                "2026-09-13T03:00:00,5Z", "2026-09-13T24:00:00Z", "2026-09-13t03:00z", "2026-09-13T03:00:00+0000",
                "2026-256", "2026-09-13x03:00:00", "2026-09-13T03:00:00+25:00", "2026-09-13T03:00:60Z",
                "yesterday", "", "2026-02-30", " 2026-09-13", "2026-09-13T03:00:00 Z", "0001-01-01T00:00:00+14:00",
                "9999-12-31T23:59:59-12:00", "2026-9-13", "2026-09-13T", "2026-W37", "2026-09-13T03:00:00.5+01:30:15",
                "2026-09-13T0300", "2026-09-13T03:00:00.", "0000-01-01", "２０２６-09-13", "2026-09-13T03:00:00+01",
            )),
            {"query": "deployment", "until": "2026-09-13T03:00:00Z"}, {"query": "deployment", "until": "soon"},
            {"query": "deployment", "since": "x", "until": "y"},
            {"query": "deployment", "channel_id": "x", "since": "x"},
            {"query": "deployment", "since": "2026-09-14T00:00Z", "until": "2026-09-13T00:00Z"},
            *({"query": "compensation", key: value} for key, value in {
                "viewer": "discord:1002", "viewer_id": 1002, "person": "discord:1002", "person_id": 1002, "user_id": 1002,
                "on_behalf_of": 1002, "channel_ids": [300], "visible_channels": [300], "acl": {"channels": [300]},
            }.items()),
        ],
        context: [
            {"message_id": "500001"}, {"message_id": "500003", "radius": 1}, {"message_id": "500003", "radius": 0},
            {"message_id": "500003", "radius": 500}, {"message_id": "500003", "radius": "1"},
            {"message_id": "500003", "radius": "x"}, {"message_id": "700001"}, {"message_id": "424242"},
            {"message_id": "x"}, {"message_id": ""}, {"message_id": 500001}, {"message_id": None}, {},
            {"message_id": "9" * 40}, {"message_id": " 500001 "}, {"message_id": "500003", "radius": -(10**30)},
        ],
        "list_channels": [None, {}, {"viewer": 1002}],
        "nope": [None, {"a": 1}],
        "": [None],
        "search_messages\n%s 🚀": [{}],
    }
    probes = []
    for tool, given in arguments.items():
        for one in given:
            name = f"{tool!r} {json.dumps(one, ensure_ascii=False)}"
            probes.append(post(name if len(name) < 200 else f"{name[:200]}…", call(tool, one)))
    for token in ("bruno", "bruno-2", "stranger"):
        for tool, one in ((search, {"query": "compensation"}), (context, {"message_id": "700001"}), ("list_channels", {})):
            probes.append(post(f"{tool} as {token}", call(tool, one), token))
    probes += [
        post("tools/call with a numeric name", request("tools/call", {"name": 5})),
        post("tools/call with listed arguments", request("tools/call", {"name": "list_channels", "arguments": []})),
        post("tools/call with null arguments", request("tools/call", {"name": "list_channels", "arguments": None})),
        post("tools/call with a bad _meta", request("tools/call", {"name": "list_channels", "_meta": []})),
        post("tools/call with a progress token", request("tools/call", {"name": "list_channels", "_meta": {"progressToken": "p"}})),
        post("tools/call with a task", request("tools/call", {"name": "list_channels", "task": {"ttl": 5}})),
        post("tools/call with a bad task", request("tools/call", {"name": "list_channels", "task": 5})),
    ]
    return probes


def envelopes() -> list[dict]:
    listing = request("tools/list")
    raw = {
        "no body": "", "no JSON": "{", "text": "hello", "a number": "5", "null": "null", "a batch": json.dumps([listing]),
        "an empty batch": "[]", "an empty object": "{}", "two values": "{} {}", "NaN": '{"jsonrpc":"2.0","id":NaN,"method":"ping"}',
        "a trailing comma": '{"jsonrpc":"2.0","id":7,"method":"ping",}', "a byte order mark": "\ufeff" + json.dumps(listing),
        "a repeated key": '{"jsonrpc":"2.0","id":1,"id":2,"method":"ping"}',
        "a lone surrogate": '{"jsonrpc":"2.0","id":3,"method":"ping","params":{"x":"\\ud800"}}',
        "a lone surrogate as id": '{"jsonrpc":"2.0","id":"\\ud800","method":"ping"}',
        "a cut-off request": '{"jsonrpc":"2.0","id":9,"method":"ping"',
        "deep nesting": '{"jsonrpc":"2.0","id":4,"method":"ping","params":{"x":' + "[" * 300 + "]" * 300 + "}}",
        "space around": f"\n\t {json.dumps(listing)} \n", "a vertical tab": "\v" + json.dumps(listing),
    }
    bodies = {
        "id null": {"id": None}, "id true": {"id": True}, "id 1.0": {"id": 1.0}, "id 1.5": {"id": 1.5}, "id text": {"id": "abc"},
        "id empty": {"id": ""}, "id object": {"id": {}}, "id huge": {"id": 10**30}, "id negative": {"id": -1}, "id zero": {"id": 0},
        "id 2^53": {"id": 2**53 + 1}, "id 2^63": {"id": 2**63}, "id a number as text": {"id": "7"}, "id unicode": {"id": "é🚀"},
        "jsonrpc 1.0": {"jsonrpc": "1.0"}, "jsonrpc 2": {"jsonrpc": 2}, "method 5": {"method": 5}, "method null": {"method": None},
        "params a list": {"params": []}, "params null": {"params": None}, "params text": {"params": "x"}, "an extra key": {"extra": 1},
        "a result as well": {"result": {}},
    }
    without = {
        "jsonrpc": {"id": 1, "method": "ping"}, "method": {"jsonrpc": "2.0", "id": 1},
    }
    probes = [post(f"body: {name}", body) for name, body in raw.items()]
    probes += [post(f"envelope: {name}", request("ping") | change) for name, change in bodies.items()]
    probes += [post(f"envelope without {name}", body) for name, body in without.items()]
    probes += [
        post("a response", {"jsonrpc": "2.0", "id": 1, "result": {}}),
        post("a response without id", {"jsonrpc": "2.0", "result": {}}),
        post("an error", {"jsonrpc": "2.0", "id": 1, "error": {"code": 1, "message": "x"}}),
        post("an error with id null", {"jsonrpc": "2.0", "id": None, "error": {"code": 1, "message": "x"}}),
        post("a notification with id null", {"jsonrpc": "2.0", "id": None, "method": "notifications/initialized"}),
        post("a notification with an id", {"jsonrpc": "2.0", "id": 1, "method": "notifications/initialized"}),
        post("a notification with id object", {"jsonrpc": "2.0", "id": {}, "method": "notifications/x"}),
        post("a method without id", {"jsonrpc": "2.0", "method": "tools/list"}),
        post("exactly 4 MiB", json.dumps(request("ping", {"x": ""})).replace('""', '"' + "a" * (4 * 2**20 - 70) + '"')),
        post("more than 4 MiB", "a" * (4 * 2**20 + 1)),
    ]
    return probes


def transport() -> list[dict]:
    listing = request("ping")
    probes = [
        post(f"Accept: {accept}", listing, accept=accept) for accept in (
            None, "", "*/*", "application/json", "text/event-stream", "application/*", "text/*", "text/html",
            "application/json;q=0", "APPLICATION/JSON", "application/json; charset=utf-8, text/event-stream",
            "application/jsonx", "text/html,application/json",
        )
    ]
    probes += [
        post(f"Content-Type: {kind}", listing, content_type=kind) for kind in (
            None, "", "application/json; charset=utf-8", "APPLICATION/JSON", "application/jsonx", "text/plain",
            "application/json, text/plain", " application/json", "application/x-www-form-urlencoded",
        )
    ]
    probes += [
        post(f"MCP-Protocol-Version: {version}", listing, mcp_protocol_version=version)
        for version in ("", "nope", "2025-11-26", "2099-01-01", " 2025-11-25", "2025-11-25, 2025-06-18")
    ]
    probes += [
        post("a session", listing, mcp_session_id="abc"), post("a last event", listing, last_event_id="1"),
        post("a foreign host", listing, host="evil.example"), post("the public host", listing, host="mcp.example.com"),
        post("the public host in capitals", listing, host="MCP.Example.com"),
        post("the public host with a port", listing, host="mcp.example.com:443"),
        post("another port", listing, host="localhost:1"), post("no port", listing, host="localhost"),
        post("a port in letters", listing, host="localhost:http"),
        post("an origin", listing, origin="https://mcp.example.com"), post("an empty origin", listing, origin=""),
        post("the origin null", listing, origin="null"),
        post("a foreign host and no content type", listing, host="evil.example", content_type="text/plain"),
        post("a foreign host for 2026", listing, host="evil.example", mcp_protocol_version=MODERN),
        post("a slash at the end", listing, path="/mcp/"), post("a query", listing, path="/mcp?viewer=1002&token=cfm_bruno"),
        post("below the path", listing, path="/mcp/x"), post("beside the path", listing, path="/mcpx"),
        post("a slash at the end and no token", listing, None, path="/mcp/"),
        post("below the path without a token", listing, None, path="/mcp/x"),
        post("beside the path without a token", listing, None, path="/mcpx"),
        post("elsewhere", listing, path="/"), post("elsewhere without a token", listing, None, path="/"),
        post("health with POST", listing, None, path="/health"), post("MCP in capitals", listing, None, path="/MCP"),
    ]
    for method in ("GET", "DELETE", "PUT", "PATCH", "OPTIONS", "HEAD"):
        probes += [
            get(f"{method} /mcp without a token", "/mcp", method),
            get(f"{method} /mcp", "/mcp", method, "ana", accept="text/event-stream"),
            get(f"{method} /mcp for 2026", "/mcp", method, "ana", mcp_protocol_version=MODERN),
            get(f"{method} /mcp from a foreign host", "/mcp", method, "ana", host="evil.example"),
            get(f"{method} /health", "/health", method),
        ]
    probes += [
        get("ready", "/ready"), get("health with a slash", "/health/"), get("health from a foreign host", "/health", host="evil"),
        get("ready with a token", "/ready", token="ana"), get("nothing here", "/nope"),
    ]
    return probes


def credentials() -> list[dict]:
    listing = request("ping")
    probes = [post(f"token: {token}", listing, token) for token in ("revoked", "unknown", "", "bruno-2", "stranger")]
    probes += [
        post(f"Authorization: {value}", listing, None, authorization=value) for value in (
            "", "Bearer", "Bearer ", "bearer cfm_ana", "BEARER   cfm_ana  ", "Basic hunter2", "Token cfm_ana", "cfm_ana",
            "Bearer cfm_ana cfm_bruno", "Bearer\tcfm_ana", "Bearer CFM_ANA", "Bearer cfm_ana,", "Bearer é",
        )
    ]
    twice = post("two tokens", listing)
    twice["headers"].append(["authorization", "Bearer cfm_bruno"])
    same = post("the same token twice", listing)
    same["headers"].append(["authorization", "Bearer cfm_ana"])
    probes += [
        twice, same, post("no token", listing, None), post("a token in the query", listing, None, path="/mcp?token=cfm_ana"),
        post("no token and no JSON", "{", None), post("no token and too much", "a" * (4 * 2**20 + 1), None),
        post("no token and a foreign host", listing, None, host="evil.example"),
    ]
    named = ("x_viewer", "x_viewer_id", "x_on_behalf_of", "x_person_id", "x_discord_user_id", "x_forwarded_user", "x_impersonate")
    probes += [post(f"{name} names somebody else", call("list_channels"), **{name: "1002"}) for name in named]
    return probes


def modern_era() -> list[dict]:
    whole = {f"{META}protocolVersion": MODERN, f"{META}clientInfo": {"name": "p", "version": "1"}, f"{META}clientCapabilities": {}}
    probes = [modern(f"2026 {method}", method) for method in (
        "server/discover", "tools/list", "ping", "initialize", "resources/list", "resources/templates/list", "prompts/list",
        "logging/setLevel", "nope", "completion/complete", "resources/read", "prompts/get", "tools/call", "tasks/list", "tasks/get",
        "resources/subscribe",
    )]
    probes += [
        modern(f"2026 {tool} {arguments}", "tools/call", {"name": tool, "arguments": arguments}) for tool, arguments in (
            ("search_messages", {"query": "deployment", "limit": 2}), ("search_messages", {}), ("list_channels", {}),
            ("thread_context", {"message_id": "700001"}), ("thread_context", {"message_id": "500001"}), ("nope", {}),
        )
    ]
    probes += [
        modern("2026 resources/read a URI", "resources/read", {"uri": "x://y"}), modern("2026 prompts/get x", "prompts/get", {"name": "x"}),
        modern("2026 tools/list with a cursor", "tools/list", {"cursor": 5}),
        modern("2026 tools/call with listed arguments", "tools/call", {"name": "list_channels", "arguments": []}),
        modern("2026 no Mcp-Method", "tools/list", mcp_method=None), modern("2026 another Mcp-Method", "tools/list", mcp_method="ping"),
        modern("2026 no Mcp-Name", "tools/call", {"name": "list_channels"}, mcp_name=None),
        modern("2026 another Mcp-Name", "tools/call", {"name": "list_channels"}, mcp_name="x"),
        modern("2026 an encoded Mcp-Name", "tools/call", {"name": "list_channels"}, mcp_name=f"=?base64?{base64.b64encode(b'list_channels').decode()}?="),
        modern("2026 a badly encoded Mcp-Name", "tools/call", {"name": "list_channels"}, mcp_name="=?base64?!?="),
        modern("2026 a needless Mcp-Name", "tools/list", mcp_name="x"), modern("2026 a parameter header", "tools/call", {"name": "list_channels"}, mcp_param_x="1"),
        modern("2026 a header of 2025", "tools/list", mcp_protocol_version="2025-11-25"), modern("2026 no version header", "tools/list", mcp_protocol_version=None),
        modern("2026 a header of 2099", "tools/list", mcp_protocol_version="2099-01-01"),
        modern("2099 in both", "tools/list", meta=whole | {f"{META}protocolVersion": "2099-01-01"}, mcp_protocol_version="2099-01-01"),
        modern("2026 accepts JSON only", "tools/list", accept="application/json"), modern("2026 accepts events only", "tools/list", accept="text/event-stream"),
        modern("2026 no JSON content", "tools/list", content_type="text/plain"),
        modern("2026 without a token", "tools/list", token=None),
        post("2026 no _meta", request("tools/list"), mcp_protocol_version=MODERN, mcp_method="tools/list"),
        post("2026 empty _meta", request("tools/list", {"_meta": {}}), mcp_protocol_version=MODERN, mcp_method="tools/list"),
        post("2026 params a list", request("tools/list") | {"params": []}, mcp_protocol_version=MODERN, mcp_method="tools/list"),
        post("2026 no JSON", '{"jsonrpc":"2.0","id":5,', mcp_protocol_version=MODERN), post("2026 a batch", [request("ping")], mcp_protocol_version=MODERN),
        post("2026 id null", request("ping", id_=None), mcp_protocol_version=MODERN), post("2026 a response", {"jsonrpc": "2.0", "id": 1, "result": {}}, mcp_protocol_version=MODERN),
        post("2026 a notification", {"jsonrpc": "2.0", "method": "notifications/initialized"}, mcp_protocol_version=MODERN),
        post("2099 a notification", {"jsonrpc": "2.0", "method": "notifications/initialized"}, mcp_protocol_version="2099-01-01"),
        post("2026 a malformed notification", {"jsonrpc": "2.0", "method": 5}, mcp_protocol_version=MODERN),
        post("2026 a body that is a number", "5", mcp_protocol_version=MODERN),
        post("2026 too much", "a" * (4 * 2**20 + 1), mcp_protocol_version=MODERN),
    ]
    for name, meta in {
        "a version that is a number": whole | {f"{META}protocolVersion": 5}, "capabilities that are a list": whole | {f"{META}clientCapabilities": []},
        "no client info": {k: v for k, v in whole.items() if "Info" not in k}, "null client info": whole | {f"{META}clientInfo": None},
        "client info that is text": whole | {f"{META}clientInfo": "x"}, "no capabilities": {k: v for k, v in whole.items() if "Cap" not in k},
        "null capabilities": whole | {f"{META}clientCapabilities": None}, "a list": [], "a progress token": whole | {"progressToken": 3},
        "a bad progress token": whole | {"progressToken": []}, "a log level": whole | {f"{META}logLevel": "info"},
        "a bad log level": whole | {f"{META}logLevel": "loud"}, "something of its own": whole | {"x/y": 1},
    }.items():
        probes.append(modern(f"2026 _meta: {name}", "tools/list", meta=meta))
    for value in ("tools/list", "ping"):
        repeated = modern(f"2026 Mcp-Method twice, then {value}", "tools/list")
        repeated["headers"].append(["mcp-method", value])
        probes.append(repeated)
    return probes


def changes() -> list[dict]:
    """What takes effect on the next call: nothing about a person is remembered between two."""
    asked = [
        post("list_channels", call("list_channels")), post("search_messages", call("search_messages", {"query": "deployment"})),
        post("thread_context", call("thread_context", {"message_id": "500001"})),
    ]
    named = lambda when: [probe | {"name": f"{when}: {probe['name']}"} for probe in asked]  # noqa: E731
    as_bruno = lambda when, token: post(f"{when}: {token}", call("list_channels"), token)  # noqa: E731
    broken = [post("search", call("search_messages", {"query": "deployment"})), post("list", call("list_channels"))]
    return [
        visible({"1001": [500], "1002": [100, 300, 500]}), *named("a channel is lost"),
        visible({"1002": [100, 300, 500]}), *named("every channel is lost"),
        visible({"1001": [100, 300], "1002": [100, 300, 500]}), *named("a channel is gained"),
        sql("UPDATE mcp_token SET revoked_at = now() WHERE label = 'bruno'"), as_bruno("one token is revoked", "bruno"), as_bruno("one token is revoked", "bruno-2"),
        sql("INSERT INTO person_opt_out (person_id, reason) VALUES (2, 'test')"), as_bruno("he opts out", "bruno-2"),
        sql("INSERT INTO mcp_token (token_hash, platform, platform_user_id) "
            "VALUES (encode(sha256('cfm_late'::bytea), 'hex'), 'discord', 1002)"), as_bruno("a token after the opt-out", "late"),
        sql("UPDATE conversation_window SET deleted_at = now() WHERE id = 11; UPDATE message SET deleted_at = now() WHERE id = 500001"), *named("a message is deleted"),
        sql("ALTER TABLE conversation_window RENAME TO gone; ALTER TABLE channel RENAME TO gone_too"), *[p | {"name": f"the store fails: {p['name']}"} for p in broken],
        sql("ALTER TABLE gone RENAME TO conversation_window; ALTER TABLE gone_too RENAME TO channel"), *named("the store is back"),
        sql("ALTER TABLE mcp_token RENAME TO gone"), *named("tokens cannot be read"), get("tokens cannot be read: health", "/health"),
        sql("ALTER TABLE gone RENAME TO mcp_token"), *named("tokens can be read again"),
    ]


def everything() -> list[dict]:
    return [*handshake(), *methods(), *tools(), *envelopes(), *transport(), *credentials(), *modern_era(), *changes()]


# --- the two servers ----------------------------------------------------------------------------


class Embeddings(BaseHTTPRequestHandler):
    """One vector for every text: the vector search must run, not find anything clever."""

    VECTOR = base64.b64encode(struct.pack("<1536f", *(0.001 * (i % 7) for i in range(1536)))).decode()

    def do_POST(self) -> None:
        asked = json.loads(self.rfile.read(int(self.headers["content-length"])))
        texts = [asked["input"]] if isinstance(asked["input"], str) else asked["input"]
        rows = [{"object": "embedding", "index": i, "embedding": self.VECTOR} for i, _ in enumerate(texts)]
        body = json.dumps({"object": "list", "data": rows, "model": asked["model"], "usage": {"prompt_tokens": 1, "total_tokens": 1}}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_: Any) -> None:
        pass


async def serve_python() -> None:
    """The application of the Python release, with permissions from a file in place of Discord."""
    import uvicorn
    from sqlalchemy.ext.asyncio import create_async_engine

    from chatmemory import logging as log_setup
    from chatmemory.adapters.llm.embeddings import OpenAICompatibleEmbeddings
    from chatmemory.adapters.store.postgres import HybridSearch
    from chatmemory.domain.identity import ChannelRef, PersonRef, Viewer
    from chatmemory.entrypoints.mcp_server import allowed_hosts
    from chatmemory.mcp.auth import Authenticator, PostgresTokenStore
    from chatmemory.mcp.server import build_app

    class FileAcl:
        async def resolve_viewer(self, person: PersonRef) -> Viewer:
            ids = json.loads(Path(os.environ["VISIBLE_CHANNELS_FILE"]).read_text()).get(str(person.platform_user_id), [])
            return Viewer(person=person, visible_channels=frozenset(ChannelRef("discord", i) for i in ids))

    log_setup.configure()
    engine = create_async_engine(os.environ["DATABASE_URL"])
    embeddings = OpenAICompatibleEmbeddings(
        api_key="k", base_url=os.environ["LLM_BASE_URL"], model="text-embedding-3-small", dimensions=1536
    )
    app = build_app(
        search=HybridSearch(engine, embeddings), authenticator=Authenticator(tokens=PostgresTokenStore(engine), acl=FileAcl()),
        guild_id=GUILD, allowed_hosts=allowed_hosts(),
    )
    await uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=int(os.environ["MCP_PORT"]), log_level="warning")).serve()


def free_port() -> int:
    with socket.socket() as found:
        found.bind(("127.0.0.1", 0))
        return found.getsockname()[1]


class Release:
    """One running server with its own database and permissions."""

    def __init__(self, name: str, command: list[str], url: str, embeddings: str, directory: Path) -> None:
        self.name, self.port = name, free_port()
        self.base = f"http://127.0.0.1:{self.port}"
        base, _, database = url.replace("+asyncpg", "").rpartition("/")
        self.server, self.database = f"{base}/{database}", f"{database}_mcp_parity_{name}"
        self.url = f"{base}/{self.database}"
        self.visible, self.log = directory / f"{name}.json", directory / f"{name}.log"
        self.command = command
        self.environ = os.environ | {
            "DATABASE_URL": self.url.replace("postgresql://", "postgresql+asyncpg://"), "MCP_PORT": str(self.port),
            "LLM_BASE_URL": embeddings, "VISIBLE_CHANNELS_FILE": str(self.visible), "DISCORD_GUILD_ID": str(GUILD),
            "MCP_ALLOWED_HOSTS": f"{ALLOWED_HOSTS} 127.0.0.1:*",
        }

    async def recreate(self) -> None:
        connection = await asyncpg.connect(self.server)
        await connection.execute(f"DROP DATABASE IF EXISTS {self.database} WITH (FORCE)")
        await connection.execute(f"CREATE DATABASE {self.database}")
        await connection.close()
        migrate = await asyncio.create_subprocess_exec(str(TARGET / "cyberfriend"), "migrate", env=self.environ, stdout=-3, stderr=-3)
        assert await migrate.wait() == 0, "the schema was not created"
        self.connection = await asyncpg.connect(self.url)
        await self.apply({"sql": SEED.read_text(), "visible": VISIBLE})

    async def apply(self, change: dict) -> None:
        if "visible" in change:
            self.visible.write_text(json.dumps(change["visible"]))
        if "sql" in change:
            await self.connection.execute(change["sql"])

    @contextlib.asynccontextmanager
    async def running(self):
        await self.recreate()
        with self.log.open("wb") as log:
            process = await asyncio.create_subprocess_exec(*self.command, env=self.environ, stdout=log, stderr=log)
        try:
            await self.wait(process)
            yield self
        finally:
            with contextlib.suppress(ProcessLookupError):
                process.terminate()
            try:
                await asyncio.wait_for(process.wait(), 2)
            except TimeoutError:  # the Python server waits for open streams
                process.kill()
                await process.wait()
            await self.connection.close()
            connection = await asyncpg.connect(self.server)
            await connection.execute(f"DROP DATABASE {self.database} WITH (FORCE)")
            await connection.close()

    async def wait(self, process: asyncio.subprocess.Process) -> None:
        for _ in range(200):
            if process.returncode is not None:
                break
            with contextlib.suppress(OSError):
                socket.create_connection(("127.0.0.1", self.port), 1).close()
                return
            await asyncio.sleep(0.1)
        raise SystemExit(f"{self.name} did not start:\n{self.log.read_text()[-3000:]}")


def spellings(seeds: list[str], alphabet: str, count: int) -> list[str]:
    """The seeds, and variations of them that are mostly slightly wrong."""
    chosen = random.Random(7)
    found = dict.fromkeys(seeds)
    while len(found) < count:
        text = list(chosen.choice(seeds))
        for _ in range(chosen.choice((1, 1, 2, 3))):
            at = chosen.randrange(len(text) + 1)
            text[at : at + chosen.randrange(2)] = chosen.choice(("", chosen.choice(alphabet), chosen.choice(alphabet)))
        found["".join(text)] = None
    return list(found)


def outcome(read, *arguments: Any) -> Any:
    """What a function of the Python release answers. null stands for a failure it does not expect."""
    from mcp.server.mcpserver.exceptions import ToolError
    from pydantic import ValidationError

    try:
        return {"value": read(*arguments)}
    except ValidationError as error:
        return error.errors()[0]["type"]
    except (ToolError, ValueError) as error:
        return str(error)
    except OverflowError:
        return None


def record_values() -> None:
    """How the Python release reads the spellings of a time, an id and a number."""
    from chatmemory.mcp import tools
    from pydantic import TypeAdapter

    seeds = """2026-09-13 20260913 2026-W37-7 2026W377 2026-W37 2026W37 2026-09-13T03:04:05 2026-09-13T03:04:05.123456789Z
        2026-09-13T03:04:05,5+02:00 20260913T030405Z 20260913T0304 2026W377T03 2026-W37-7T03:04-0330 2026W37T0304 2026-W37T03:04
        2026-09-13T03:04:05-23:59:59.999999 0001-01-01T00:00+01:00 9999-12-31T23:59-01:00 2024-02-29T03Z 2023-02-29 2020-W53-7
        2026-09-13T24:00 2026-09-13T23:59:60 2026-09-13T03:04:05+24:00 0001-W01-1 9999-W53-7 2026-09-13T""".split()
    times = spellings([*seeds, "", "2026-09-13 03:04:05"], "0123456789:.,-+ZWTz /é", 6000)
    ids = spellings(["500001", " 42 ", "+7", "-7", "1_000", "9223372036854775807", "9223372036854775808", "٤٢", ""], "0189_+- .xé٣\n", 800)
    numbers = [5, 5.0, 5.5, -0.0, True, None, [], {}, 2**70, *spellings(["5", " 5 ", "+5", "-5", "1_000", "5.0", "5.00", "5.5", "99999999999999999999", "null", "[]", "{}", "true"], "0189_+- .eE\t\u00a0", 800)]

    def limit(value: Any) -> int:
        if isinstance(value, str):
            with contextlib.suppress(ValueError):
                parsed = json.loads(value)
                if parsed is None or isinstance(parsed, list | dict):
                    value = parsed
        return max(-(2**63), min(2**63 - 1, TypeAdapter(int).validate_python(value)))

    def moment(text: str) -> str:
        return tools._parse_instant(text, "since").astimezone(UTC).isoformat(timespec="microseconds")

    def identifier(text: str) -> int:
        return tools._parse_id(text, "channel_id")

    cases = {
        "times": [[text, outcome(moment, text)] for text in times],
        "ids": [[text, outcome(identifier, text)] for text in ids],
        "numbers": [[value, outcome(limit, value)] for value in numbers],
    }
    lines = (f'"{kind}": [\n' + ",\n".join(json.dumps(case, ensure_ascii=False) for case in each) + "\n]" for kind, each in cases.items())
    VALUES.write_text("{\n" + ",\n".join(lines) + "\n}\n")


# --- asking and comparing -----------------------------------------------------------------------


async def exchange(release: Release, probe: dict) -> dict:
    """The answer to one request, sent as written: no client library adds or corrects a header."""
    reader, writer = await asyncio.open_connection("127.0.0.1", release.port, limit=2**24)
    body = probe["body"].encode("utf-8", "surrogatepass")
    headers = [(name, value) for name, value in probe["headers"]]
    if not any(name == "host" for name, _ in headers):
        headers.append(("host", "mcp.example.com"))
    if probe["method"] not in ("GET", "HEAD") or body:
        headers.append(("content-length", str(len(body))))
    headers.append(("connection", "close"))
    head = f"{probe['method']} {probe['path']} HTTP/1.1\r\n" + "".join(f"{n}: {v}\r\n" for n, v in headers) + "\r\n"
    writer.write(head.encode("utf-8") + body)
    answer = b""
    # A server that refuses a long body answers before it has read it, and may reset the connection.
    with contextlib.suppress(ConnectionError):
        while part := await asyncio.wait_for(reader.read(2**16), 20):
            answer += part
    writer.close()
    return parsed(answer) if answer else {"status": None}


def parsed(answer: bytes) -> dict:
    head, _, body = answer.partition(b"\r\n\r\n")
    status, *lines = head.decode("latin-1").split("\r\n")
    headers = {name.lower(): value.strip() for name, _, value in (line.partition(":") for line in lines)}
    if headers.get("transfer-encoding") == "chunked":
        body = dechunked(body)
    shown = {name: headers[name] for name in SHOWN_HEADERS if name in headers}
    text = body.decode("utf-8")
    result: dict[str, Any] = {"status": int(status.split()[1]), "headers": shown}
    if text and shown.get("content-type", "").startswith("application/json"):
        return result | {"json": json.loads(text)}
    return result | {"text": text}


def dechunked(body: bytes) -> bytes:
    whole = b""
    while body:
        size, _, body = body.partition(b"\r\n")
        whole, body = whole + body[: int(size, 16)], body[int(size, 16) + 2 :]
    return whole


async def client_session(release: Release, mode: str, token: str) -> list[Any]:
    """What the official client sees, in its own types."""
    from mcp.client import Client
    from mcp.client.streamable_http import streamable_http_client

    seen: list[Any] = []
    headers = {"Authorization": f"Bearer cfm_{token}"}
    async with httpx2.AsyncClient(headers=headers, timeout=20) as http:
        async with Client(streamable_http_client(f"{release.base}/mcp", http_client=http), mode=mode) as client:
            seen += [client.server_info, client.server_capabilities, client.instructions, client.protocol_version]
            seen.append(await client.list_tools())
            for tool, arguments in (
                ("search_messages", {"query": "deployment"}), ("search_messages", {"query": "compensation", "limit": "x"}),
                ("thread_context", {"message_id": "500001"}), ("thread_context", {"message_id": "700001"}), ("list_channels", {}), ("nope", {}),
            ):
                seen.append(await client.call_tool(tool, arguments))
    return [each.model_dump(mode="json", by_alias=True) if hasattr(each, "model_dump") else each for each in seen]


async def first_events(release: Release, seconds: float) -> list[Any]:
    """What a subscription sends in its first seconds, and under which headers. The stream stays open."""
    filters = {"toolsListChanged": True, "resourceSubscriptions": ["x://y"]}
    probe = modern("", "subscriptions/listen", {"notifications": filters})
    headers = {name: value for name, value in probe["headers"]} | {"host": "mcp.example.com"}
    seen: list[Any] = []
    async with httpx2.AsyncClient(timeout=20) as http, http.stream("POST", f"{release.base}/mcp", content=probe["body"], headers=headers) as answer:
        seen += [answer.status_code, *(answer.headers.get(name) for name in ("content-type", "cache-control", "x-accel-buffering"))]
        with contextlib.suppress(TimeoutError):
            async with asyncio.timeout(seconds):
                async for line in answer.aiter_lines():
                    field, _, value = line.partition(":")
                    # Python names the event "message", which is what one without a name is, and
                    # writes "ping" into the comments that keep the stream open.
                    if line and field != "event":
                        seen.append(json.loads(value) if field == "data" else "a comment" if not field else line)
    return seen


def differences(name: str, python: Any, rust: Any) -> list[str]:
    if python == rust:
        return []
    show = lambda value: json.dumps(value, ensure_ascii=False)[:1500]  # noqa: E731
    return [f"{name}\n    python {show(python)}\n    rust   {show(rust)}"]


async def compare(python: Release, rust: Release, record: bool) -> int:
    found: list[str] = []
    recorded: list[dict] = []
    count = 0
    for mode in ("legacy", "2026-07-28", "auto"):
        for token in ("ana", "bruno"):
            count += 1
            sessions = []
            for release in (python, rust):
                try:
                    sessions.append(await client_session(release, mode, token))
                except Exception as error:  # noqa: BLE001 - a difference like any other
                    sessions.append([f"failed: {error!r}"])
            for theirs, ours in zip_longest(*sessions):
                found += differences(f"client {mode} as {token}", theirs, ours)
    count += 1
    streams = await asyncio.gather(first_events(python, 17), first_events(rust, 17))
    found += differences("2026 subscriptions/listen, 17 seconds of it", *streams)
    for probe in everything():
        if "method" not in probe:
            await asyncio.gather(python.apply(probe), rust.apply(probe))
            recorded.append(probe)
            continue
        count += 1
        theirs, ours = await asyncio.gather(exchange(python, probe), exchange(rust, probe))
        recorded.append(probe | {"answer": theirs})
        found += differences(probe["name"], theirs, ours)
    unexpected = [each for each in found if each.partition("\n")[0] not in KNOWN]
    for difference in unexpected:
        print(difference)
    print(f"{count} sessions and requests, {len(unexpected)} differences, {len(found) - len(unexpected)} known ones")
    if record:
        # The very long bodies are only sent live.
        kept = [step for step in recorded if len(step.get("body", "")) < 20_000]
        record_values()
        RECORDED.write_text("[\n" + ",\n".join(json.dumps(step, ensure_ascii=False) for step in kept) + "\n]\n")
    return int(bool(unexpected))


def report_versions() -> None:
    """The comparison holds for the versions installed here, which need not be those of the lock file."""
    locked = {each["name"]: each["version"] for each in tomllib.loads(((SERVER.parent / "src").resolve().parent / "uv.lock").read_text())["package"]}
    for name in ("mcp", "mcp-types", "pydantic", "pydantic-core", "starlette", "uvicorn"):
        if (here := version(name)) != locked.get(name):
            print(f"compared with {name} {here}, while uv.lock has {locked.get(name)}")


async def main() -> int:
    report_versions()
    url = os.environ["TEST_DATABASE_URL"]
    stub = ThreadingHTTPServer(("127.0.0.1", 0), Embeddings)
    Thread(target=stub.serve_forever, daemon=True).start()
    embeddings = f"http://127.0.0.1:{stub.server_port}/v1"
    started = time.monotonic()
    with TemporaryDirectory() as directory:
        ours = str(TARGET / "examples/mcp_fixed_permissions")
        commands = {"python": [sys.executable, __file__, "--serve-python"], "rust": [ours]}
        if "--self" in sys.argv:
            commands["rust"] = commands["python"]
        python, rust = (Release(name, command, url, embeddings, Path(directory)) for name, command in commands.items())
        async with python.running(), rust.running():
            status = await compare(python, rust, "--record" in sys.argv)
            if "--logs" in sys.argv:
                print(rust.log.read_text()[-6000:])
    print(f"{time.monotonic() - started:.0f} s")
    return status


if __name__ == "__main__":
    if "--serve-python" in sys.argv:
        asyncio.run(serve_python())
    else:
        sys.exit(asyncio.run(main()))
