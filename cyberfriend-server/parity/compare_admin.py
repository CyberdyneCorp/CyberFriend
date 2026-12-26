#!/usr/bin/env python3
"""Run the console of the Python release and the Rust one side by side, and compare every answer.

Both serve a database with the same rows and get the same requests: every route, signed out, as an
operator, as an admin and as a person in the user area, with valid and invalid input. The issuer, the
trace store and a federated MCP server are fakes on local ports that both sides share. Afterwards the
tables and the logs are compared too. Needs the Python release installed, its `tests` beside its
`src`, a PostgreSQL server in TEST_DATABASE_URL, and the Rust program:

    cargo build -p cyberfriend-server --bins
    parity/compare_admin.py               exit status 1 on a difference that is not in KNOWN
    parity/compare_admin.py --verbose     also prints the differences that are

Not compared: the headers in UNCOMPARED, and random values, which are masked by their shape. Moments
within an hour of now are masked too, digit by digit; those of the seeded rows must be equal.
"""

import asyncio
import base64
import contextlib
import hashlib
import hmac
import http.client
import json
import os
import re
import socket
import subprocess
import sys
import time
from collections.abc import Callable, Iterator
from datetime import UTC, datetime, timedelta
from email.utils import parsedate_to_datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from typing import Any

SERVER = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(SERVER.parent / "src"), str(SERVER.parent)]

import asyncpg
import httpx

from chatmemory.app.configuration import SECRETS, SETTINGS
from tests.e2e.harness.oidc import CLIENT_ID, CLIENT_SECRET, FakeOIDC
from tests.e2e.test_usage_api import FakeLangfuse

TARGET = Path(os.environ.get("CARGO_TARGET_DIR", SERVER / "target")) / "debug"
PUBLIC_URL = "https://admin.example.test"
EMAIL_KEY = "email-key-0123456789abcdef0123456789abcdef"
SESSION_KEY = base64.b64encode(bytes(range(32))).decode()
TOKENS = {"ana": "cfa_ana", "ben": "cfa_ben", "revoked": "cfa_revoked"}
CSRF = {"X-CyberFriend-Console": "1"}
PASTED = "ghp_REALTOKEN_abcdef123456"
SECRET_VALUES = (CLIENT_SECRET, EMAIL_KEY, SESSION_KEY, "sk-lf-parity", "discord-secret", PASTED)
# Set by the two HTTP servers themselves, or about files and connections only.
UNCOMPARED = {"date", "server", "connection", "transfer-encoding", "etag", "last-modified", "accept-ranges"}
RECENT = timedelta(hours=1)

# Differences that stay: the start of a probe's name, the parts of the answer, and why.
EVERY = ("status", "headers", "body")
KNOWN: dict[str, tuple[tuple[str, ...], str]] = {
    "GET / as": (("headers", "body"), "without a bundle the page names the command that issues a token, which is another one"),
    "HEAD / as": (("headers",), "the length of that page"),
    "without ": (("headers",), "a failure of ours carries the security headers too"),
    "64 bits: ": (EVERY, "an id or a count beyond 64 bits is refused, or read as the largest; Python stores it or fails"),
    "not finite: ": (EVERY, "Python stores it and then fails to write it as JSON, here and at every GET /api/settings"),
    "body: ": (EVERY, "not JSON by its standard, or longer than 2 MiB"),
    "digits: ": (EVERY, "Python takes these for digits and then fails"),
}
# Logged with other words for the same thing: Python names the type of the exception.
OTHER_WORDS = {"admin.probe_failed", "admin.status_unavailable"}
# What Python writes as a traceback, and what the MCP library logs by itself.
RUST_ONLY = ("admin.handler_failed", "worker quit with fatal")


# --- the fakes both sides share -----------------------------------------------------------------


def serve(answer: Callable[[httpx.Request], httpx.Response]) -> str:
    """Serves `answer` on a free local port until the script ends."""

    class Handler(BaseHTTPRequestHandler):
        def handle_any(self) -> None:
            body = self.rfile.read(int(self.headers.get("content-length", 0)))
            url = f"http://127.0.0.1:{self.server.server_port}{self.path}"
            response = answer(httpx.Request(self.command, url, headers=dict(self.headers), content=body))
            self.send_response(response.status_code)
            self.send_header("content-type", response.headers.get("content-type", "text/plain"))
            self.send_header("content-length", str(len(response.content)))
            self.end_headers()
            self.wfile.write(response.content)

        do_GET = do_POST = handle_any

        def log_message(self, *_: Any) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    Thread(target=server.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{server.server_port}"


def serve_mcp() -> str:
    """A federated server with a read-only tool, a mutating one and one that claims nothing."""
    import uvicorn
    from mcp.server.mcpserver import MCPServer
    from mcp_types import ToolAnnotations

    server = MCPServer(name="issues", version="1")
    for name, hints in {
        "search_issues": ToolAnnotations(readOnlyHint=True),
        "create_issue": ToolAnnotations(readOnlyHint=False, destructiveHint=True),
        "sync": None,
    }.items():
        server.tool(name=name, description="unused", annotations=hints)(lambda: "")
    port = free_port()
    config = uvicorn.Config(server.streamable_http_app(), host="127.0.0.1", port=port, log_level="error")
    Thread(target=uvicorn.Server(config).run, daemon=True).start()
    wait_for(port)
    return f"http://127.0.0.1:{port}/mcp"


def free_port() -> int:
    with socket.socket() as found:
        found.bind(("127.0.0.1", 0))
        return found.getsockname()[1]


def wait_for(port: int, process: subprocess.Popen | None = None) -> bool:
    for _ in range(300):
        if process is not None and process.poll() is not None:
            return False
        with contextlib.suppress(OSError):
            socket.create_connection(("127.0.0.1", port), 1).close()
            return True
        time.sleep(0.05)
    return False


# --- the rows both start with -------------------------------------------------------------------


def digest(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()


def seed(issuer: str) -> str:
    mail = hmac.new(EMAIL_KEY.encode(), b"ursula@example.test", hashlib.sha256).hexdigest()
    codes = {"good": "15 minutes", "late": "-1 minutes", "other": "15 minutes", "taken": "15 minutes", "a<b>&\"c'": "15 minutes"}
    codes_sql = ",".join(
        f"('\\x{digest(code)}', {2 if code == 'taken' else 1}, '\\x{mail}', now() + interval '{life}')" for code, life in codes.items()
    )
    return f"""
    INSERT INTO admin_token (token_hash, operator, label, revoked_at) VALUES
        ('{digest("cfa_ana")}', 'ana', 'laptop', NULL), ('{digest("cfa_ben")}', 'ben', '', NULL),
        ('{digest("cfa_revoked")}', 'ana', 'old', now());
    INSERT INTO person (id, display_name, tracing_notice_version, tracing_notice_at) VALUES
        (1, 'Ursula <b>', 1, now() - interval '5 days'), (2, 'Vítor "V" 🚀', NULL, NULL), (3, 'Olly', NULL, NULL),
        (4, 'Wanda', NULL, NULL);
    INSERT INTO person_platform_id (platform, platform_user_id, person_id) VALUES
        ('discord', 1001, 1), ('discord', 1002, 3), ('discord', 1003, 2), ('discord', 1004, 4);
    INSERT INTO person_opt_out (person_id, reason, opted_out_at) VALUES (3, 'asked', '2026-03-04T05:06:07.5Z');
    INSERT INTO person_account_link (person_id, issuer, sub, linked_at, email_hint) VALUES
        (4, '{issuer}', 'wanda-sub', '2026-03-04T05:06:07Z', 'w***@example.test');
    INSERT INTO account_link_code (code_sha256, person_id, email_hmac, expires_at) VALUES {codes_sql};
    INSERT INTO channel (id, platform, name, is_indexed) VALUES
        (100, 'discord', 'general', TRUE), (300, 'discord', 'segredos & cia 🚀', FALSE), (400, 'discord', '', TRUE);
    INSERT INTO message (id, channel_id, author_person_id, content, created_at) VALUES
        (9001, 100, 1, 'private words', '2026-01-02T03:04:05Z'), (9002, 100, 4, 'private words', '2026-01-02T03:04:06.789Z'),
        (9003, 300, 2, 'private words', '2026-01-03T00:00:00Z'), (9004, 100, 3, 'private words', '2026-01-04T00:00:00Z');
    INSERT INTO mcp_token (token_hash, platform, platform_user_id, label, issued_at, revoked_at) VALUES
        ('h1', 'discord', 1001, 'laptop', '2026-02-03T04:05:06.000007Z', NULL), ('h2', 'discord', 1001, '', '2026-02-03T04:05:07Z', NULL),
        ('h3', 'discord', 1004, 'Ação', '2026-02-04T04:05:06Z', NULL), ('h4', 'discord', 1003, 'gone', '2026-02-04T04:05:06Z', '2026-02-05T00:00:00Z');
    INSERT INTO person_fact (person_id, kind, value, updated_at) VALUES
        (4, 'preferred_name', 'Wanda "W"', '2026-02-03T04:05:06Z'), (4, 'email', 'wanda@example.test', '2026-02-03T04:05:07Z');
    INSERT INTO scheduled_task (person_id, question, interval_hours, created_at, next_run_at) VALUES
        (4, 'what is new?', 6, '2026-02-03T04:05:06Z', '2026-02-03T10:05:06Z');
    INSERT INTO trace_export (trace_id, created_at, asker_platform_user_id, deletion_requested_at) VALUES
        ('t1', now(), 1004, NULL), ('t2', now(), 1001, NULL), ('ana-pending', now(), 1001, now());
    INSERT INTO feature_request (person_id, text, normalized_hash, language, source_kind, platform, guild_id, channel_id, status,
                                 admin_note, duplicate_of, created_at, updated_at, updated_by)
        SELECT 1 + n % 4, 'suggestion ' || (n % 9) || ' é 🚀', sha256(('s' || n % 9)::bytea), CASE WHEN n % 2 = 0 THEN 'pt' END, 'command',
               'discord', 7000, 100, CASE WHEN n % 5 = 0 THEN 'planned' ELSE 'new' END, CASE WHEN n % 5 = 0 THEN 'a note' END,
               NULL, '2026-05-01T00:00:00Z'::timestamptz + n * interval '1.5 hour', '2026-05-02T00:00:00.25Z', CASE WHEN n % 5 = 0 THEN 'ben' END
        FROM generate_series(1, 30) n;
    INSERT INTO app_setting (key, value, updated_by, updated_at) VALUES
        ('ask_stale_after_days', '41', 'ben', '2026-02-03T04:05:06Z'), ('window_max_messages', 'broken', 'ben', '2026-02-03T04:05:06Z');
    INSERT INTO config_audit (recorded_at, operator, operator_display, setting, kind, before_value, after_value, reason) VALUES
        ('2026-02-03T04:05:06Z', 'ben', NULL, 'ask_stale_after_days', 'applied', '14', '41', NULL),
        ('2026-02-03T04:05:07.12Z', 'oidc:x', 'x@example.test', 'federation_servers', 'refused', NULL, NULL, 'não "deu" 🚀');
    SELECT setval(pg_get_serial_sequence('person', 'id'), 100);
    """


# What is read back at the end, in an order that does not depend on ids or moments.
TABLES = {
    "config_audit": "SELECT operator, operator_display, setting, kind, before_value, after_value, reason FROM config_audit ORDER BY id",
    "app_setting": "SELECT key, value, updated_by FROM app_setting ORDER BY key",
    "person_opt_out": "SELECT person_id, reason FROM person_opt_out ORDER BY person_id",
    "person": "SELECT id, display_name, erased_before IS NULL FROM person ORDER BY id",
    "message": "SELECT id, content FROM message ORDER BY id",
    "mcp_token": "SELECT token_hash, revoked_at IS NULL FROM mcp_token ORDER BY 1",
    "admin_token": "SELECT token_hash, revoked_at IS NULL FROM admin_token ORDER BY 1",
    "admin_login": "SELECT purpose, link_code_hash, max_age, used_at IS NULL, round(extract(epoch FROM expires_at - created_at)), count(*) FROM admin_login "
                   "GROUP BY 1, 2, 3, 4, 5 ORDER BY 1, 2, 3, 4, 5",
    "admin_session": "SELECT sub, email, roles, revoked_at IS NULL, round(extract(epoch FROM expires_at - created_at) / 60), "
                     "refresh_token_enc IS NULL, count(*) FROM admin_session GROUP BY 1, 2, 3, 4, 5, 6 ORDER BY 1, 2, 3, 4, 5, 6",
    "user_session": "SELECT sub, email, revoked_at IS NULL, fresh_auth_at IS NULL, round(extract(epoch FROM expires_at - created_at) / 60), "
                    "count(*) FROM user_session GROUP BY 1, 2, 3, 4, 5 ORDER BY 1, 2, 3, 4, 5",
    "person_account_link": "SELECT person_id, issuer, sub, email_hint, notified_at IS NULL FROM person_account_link ORDER BY 1",
    "account_link_code": "SELECT code_sha256, person_id, used_at IS NULL FROM account_link_code ORDER BY 1",
    "feature_request": "SELECT id, person_id, text, encode(normalized_hash, 'hex'), language, source_kind, platform, guild_id, channel_id, "
                       "status, admin_note, duplicate_of, notify_on_change, updated_by FROM feature_request ORDER BY id",
    "trace_export": "SELECT trace_id, deletion_requested_at IS NULL FROM trace_export ORDER BY 1",
    "trace_asker_search": "SELECT platform_user_id, count(*) FROM trace_asker_search GROUP BY 1 ORDER BY 1",
    "person_fact": "SELECT person_id, kind, value FROM person_fact ORDER BY 1, 2",
    "scheduled_task": "SELECT person_id, question FROM scheduled_task ORDER BY 1, 2",
    "erasure_request": "SELECT count(*) FROM erasure_request",
}


# --- the two servers ----------------------------------------------------------------------------


class Release:
    """One running console with its own database."""

    def __init__(self, name: str, command: list[str], environ: dict[str, str], rows: str, directory: Path) -> None:
        self.name, self.port, self.command, self.rows = name, free_port(), command, rows
        base, _, database = os.environ["TEST_DATABASE_URL"].replace("+asyncpg", "").rpartition("/")
        self.server, self.database = f"{base}/{database}", f"{database}_admin_parity_{name}"
        self.url = f"{base}/{self.database}"
        self.log = directory / f"{name}.log"
        self.cookies: dict[str, dict[str, str]] = {}
        kept = {key: os.environ[key] for key in ("PATH", "HOME") if key in os.environ}
        self.environ = kept | environ | {
            "DATABASE_URL": self.url.replace("postgresql://", "postgresql+asyncpg://"), "ADMIN_PORT": str(self.port),
            "PYTHONPATH": str(SERVER.parent / "src"), "PYTHONDONTWRITEBYTECODE": "1",
        }

    def execute(self, statement: str, *, server: bool = False) -> list[tuple]:
        async def run() -> list[tuple]:
            connection = await asyncpg.connect(self.server if server else self.url)
            try:
                if statement.startswith("SELECT"):
                    return [tuple(row) for row in await connection.fetch(statement)]
                await connection.execute(statement)
                return []
            finally:
                await connection.close()

        return asyncio.run(run())

    @contextlib.contextmanager
    def running(self) -> Iterator["Release"]:
        self.execute(f"DROP DATABASE IF EXISTS {self.database} WITH (FORCE)", server=True)
        self.execute(f"CREATE DATABASE {self.database}", server=True)
        required = {"DISCORD_TOKEN": "x", "DISCORD_GUILD_ID": "1", "LLM_API_KEY": "x"}
        subprocess.run([TARGET / "cyberfriend", "migrate"], env=self.environ | required, check=True, capture_output=True, cwd="/")
        self.execute(self.rows)
        with self.log.open("wb") as log:
            process = subprocess.Popen(self.command, env=self.environ, stdout=log, stderr=log, cwd="/")
        try:
            if not wait_for(self.port, process):
                raise SystemExit(f"{self.name} did not start:\n{self.log.read_text()[-3000:]}")
            yield self
        finally:
            process.terminate()
            try:
                process.wait(5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
            self.execute(f"DROP DATABASE {self.database} WITH (FORCE)", server=True)

    def ask(self, method: str, path: str, who: str | None, headers: list[tuple[str, str]], body: bytes) -> dict:
        """The answer to one request, with nothing added to it but `Host` and the length."""
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        connection.putrequest(method, path, skip_host=True, skip_accept_encoding=True)
        sent = list(headers)
        if who in TOKENS:
            sent.append(("Authorization", f"Bearer {TOKENS[who]}"))
        elif who is not None and (jar := self.cookies.get(who)):
            sent.append(("Cookie", "; ".join(f"{name}={value}" for name, value in jar.items())))
        if not any(name.lower() == "host" for name, _ in sent):
            sent.append(("Host", "admin.example.test"))
        if body or method in ("POST", "PUT", "PATCH"):
            sent.append(("Content-Length", str(len(body))))
        for name, value in sent:
            connection.putheader(name, value.encode("latin-1"))
        # A body that is refused for its size is refused before all of it was sent.
        with contextlib.suppress(BrokenPipeError, ConnectionResetError):
            connection.endheaders(body)
        response = connection.getresponse()
        answer = {"status": response.status, "headers": response.getheaders(), "body": response.read().decode("utf-8", "replace")}
        connection.close()
        if who is not None and who not in TOKENS:
            self.keep(self.cookies.setdefault(who, {}), answer["headers"])
        return answer

    @staticmethod
    def keep(jar: dict[str, str], headers: list[tuple[str, str]]) -> None:
        for name, value in headers:
            if name.lower() == "set-cookie":
                pair, _, attributes = value.partition(";")
                cookie, _, text = pair.partition("=")
                if "max-age=0" in attributes.lower():
                    jar.pop(cookie, None)
                else:
                    jar[cookie] = text


# --- comparing ----------------------------------------------------------------------------------

MOMENT = re.compile(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:?\d\d)?")
HTTP_DATE = re.compile(r"\w{3}, \d\d \w{3} \d{4} \d\d:\d\d:\d\d GMT")
JWT = re.compile(r"eyJ[\w-]+\.[\w-]+\.[\w-]+")
RANDOM = re.compile(r"(?<![\w-])[\w-]{43}(?![\w-])")


def masked(text: str) -> str:
    """`text` without what may differ: random values, and moments near now."""

    def moment(found: re.Match[str]) -> str:
        at = datetime.fromisoformat(found[0])
        at = at if at.tzinfo else at.replace(tzinfo=UTC)
        return re.sub(r"\d", "0", found[0]) if abs(datetime.now(UTC) - at) < RECENT else found[0]

    def date(found: re.Match[str]) -> str:
        return "<now>" if abs(datetime.now(UTC) - parsedate_to_datetime(found[0])) < RECENT else found[0]

    text = JWT.sub(lambda found: f"<jwt {len(found[0])}>", MOMENT.sub(moment, text))
    return RANDOM.sub("<random>", HTTP_DATE.sub(date, text))


def shown(answer: dict) -> dict[str, Any]:
    headers = sorted((name.lower(), masked(value)) for name, value in answer["headers"] if name.lower() not in UNCOMPARED)
    return {"status": answer["status"], "headers": headers, "body": masked(answer["body"])}


def events(log: Path) -> list[str]:
    """What a process logged, sorted. Rust logs a list as its text, and leaves out what is null."""
    found = []
    for line in log.read_text().splitlines():
        with contextlib.suppress(ValueError):
            entry = json.loads(line)
            event = entry["event"]
            if event.startswith(RUST_ONLY):
                continue
            own = {"timestamp", "port"} | ({"error"} if event in OTHER_WORDS else set())
            fields = {key: value for key, value in entry.items() if key not in own and value is not None}
            for key, value in fields.items():
                if isinstance(value, str) and value.startswith(("[", "{")):
                    with contextlib.suppress(ValueError):
                        fields[key] = json.loads(value)
            found.append(masked(json.dumps(fields, ensure_ascii=False, sort_keys=True)))
    return sorted(found)


class Comparison:
    def __init__(self, releases: list[Release], issuer: FakeOIDC) -> None:
        self.releases, self.issuer = releases, issuer
        self.asked = 0
        self.differences: list[tuple[str, str, Any, Any]] = []
        self.statuses: dict[int, int] = {}

    def ask(self, method: str, path: str, who: str | None = None, body: Any = None, headers: Any = None, name: str = "") -> None:
        """One request to both. A body that is not bytes is sent as JSON; writes carry the CSRF header."""
        raw = body if isinstance(body, bytes) else b"" if body is None else json.dumps(body, ensure_ascii=False).encode()
        if headers is None:
            headers = CSRF if method not in ("GET", "HEAD") else {}
        pairs = list(headers.items()) if isinstance(headers, dict) else list(headers)
        if raw and not any(key.lower() == "content-type" for key, _ in pairs):
            pairs.append(("Content-Type", "application/json"))
        label = name or f"{method} {path} as {who}" + (f" {raw.decode('utf-8', 'replace')[:120]}" if raw else "")
        answers = [shown(release.ask(method, path, who, pairs, raw)) for release in self.releases]
        self.asked += 1
        self.statuses[answers[0]["status"]] = self.statuses.get(answers[0]["status"], 0) + 1
        self.compare(label, *answers)

    def compare(self, name: str, python: dict, rust: dict) -> None:
        for part in python:
            if python[part] != rust[part]:
                self.differences.append((name, part, python[part], rust[part]))

    def both(self, statement: str) -> None:
        for release in self.releases:
            release.execute(statement)

    def sign_in(self, who: str, sub: str, start: str = "/auth/login", tamper: Callable[[str, str], str] | None = None) -> None:
        """The whole trip through the issuer, in a browser that keeps its cookies."""
        self.trip(who, sub, lambda release: release.ask("GET", start, who, [], b""), f"sign in {who} at {start}", tamper)

    def link(self, who: str, sub: str, code: str) -> None:
        body = f"code={code}".encode()
        headers = [("Origin", PUBLIC_URL), ("Content-Type", "application/x-www-form-urlencoded")]
        self.trip(who, sub, lambda release: release.ask("POST", "/link", who, headers, body), f"link {who} with {code}", None)

    def trip(self, who: str, sub: str, begin: Callable[[Release], dict], name: str, tamper: Callable[[str, str], str] | None) -> None:
        begun, ended = [], []
        for release in self.releases:
            first = begin(release)
            begun.append(shown(first))
            location = dict(first["headers"]).get("location") or dict(first["headers"]).get("Location")
            if location is None:
                continue
            code, state = self.issuer.authorize(location, sub)
            query = tamper(code, state) if tamper else f"code={code}&state={state}"
            ended.append(shown(release.ask("GET", f"/auth/callback?{query}", who, [], b"")))
        self.asked += 2
        self.compare(f"{name}: start", *begun)
        if len(ended) == 2:
            self.compare(f"{name}: callback", *ended)

    def finish(self) -> None:
        for table, statement in TABLES.items():
            rows = [[masked(str(row)) for row in release.execute(statement)] for release in self.releases]
            self.compare(f"table {table}", {"rows": rows[0]}, {"rows": rows[1]})
        logged = [events(release.log) for release in self.releases]
        self.compare("the log", {"events": logged[0]}, {"events": logged[1]})
        for release in self.releases:
            held = [secret for secret in SECRET_VALUES if secret in release.log.read_text()]
            self.compare(f"secrets in the log of {release.name}", {"held": []}, {"held": held})


# --- what is asked ------------------------------------------------------------------------------

READS = (
    "/api/session", "/api/status", "/api/audit", "/api/settings", "/api/federation/servers", "/api/federation/allowlist",
    "/api/channels", "/api/optouts", "/api/tokens", "/api/feature-requests", "/api/usage/summary?from=2026-01-01&to=2026-01-31",
    "/api/usage/people/1001/questions",
)
WRITES = (
    ("PUT", "/api/settings/ask_min_confidence"), ("POST", "/api/federation/servers"), ("DELETE", "/api/federation/servers/x"),
    ("POST", "/api/federation/allowlist"), ("DELETE", "/api/federation/allowlist/x/y"), ("POST", "/api/channels"),
    ("DELETE", "/api/channels/1"), ("POST", "/api/optouts"), ("DELETE", "/api/optouts/discord/1"), ("DELETE", "/api/tokens/discord:1"),
    ("PATCH", "/api/feature-requests/1"),
)
USER_ROUTES = (
    ("GET", "/me/session"), ("GET", "/me/privacy"), ("GET", "/me/feature-requests"), ("POST", "/me/feature-requests"),
    ("POST", "/me/unlink"), ("POST", "/me/erase"), ("POST", "/me/logout"),
)
OPEN = (
    "/health", "/ready", "/", "/auth/config", "/auth/login", "/auth/callback", "/auth/callback?code=x&state=y", "/link", "/link?code=nope",
    "/auth/user/login", "/auth/user/fresh", "/nope", "/index.html", "/assets/app.js", "/assets/style.css", "/assets/icon.svg",
    "/assets/nothing.js", "/assets", "/assets/", "/health/", "/api", "/api/", "/api/messages", "/api/messages/9001", "/api/status/",
    "/api//status", "/API/status", "/%61pi/status", "/..%2f..%2fetc/passwd", "/../etc/passwd", "/me", "/me/", "/me/nothing", "/auth",
    "/auth/nothing", "/auth/login/", "/api/tokens/", "/%00", "/%ff", "/favicon.ico",
)
BODIES = (
    b"", b"{", b"[]", b"5", b"null", b'"text"', b"{}", b"hello", b"\xff\xfe", b'{"value": "1"} x', b"\n {} \n", b'{"a": 1, "a": 2}',
)


def who_may_ask(c: Comparison, people: tuple[str | None, ...]) -> None:
    """Every route as everyone."""
    for who in people:
        for path in READS:
            c.ask("GET", path, who)
        for method, path in WRITES:
            c.ask(method, path, who)
        for method, path in USER_ROUTES:
            c.ask(method, path, who)
        for method in ("GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD"):
            for path in ("/api/messages", "/api/status", "/api/settings", "/health", "/", "/auth/config", "/auth/login", "/link", "/me/session", "/nope"):
                c.ask(method, path, who)


def credentials(c: Comparison) -> None:
    for value in (
        "", "Bearer", "Bearer ", "bearer cfa_ana", "BEARER   cfa_ana  ", "Basic cfa_ana", "cfa_ana", "Bearer cfa_ana cfa_ben", "Bearer\tcfa_ana",
        "Bearer CFA_ana", "Bearer cfa_ana,", "Bearer é", "Bearer cfa_revoked", "Bearer cfa_unknown", "Bearer cfm_ana", "Token cfa_ana",
    ):
        c.ask("GET", "/api/session", headers={"Authorization": value}, name=f"Authorization: {value}")
    two = [("Authorization", "Bearer cfa_ana"), ("Authorization", "Bearer cfa_ben")]
    c.ask("GET", "/api/session", headers=two, name="two credentials")
    c.ask("GET", "/api/session?token=cfa_ana&operator=ana", name="a credential in the query")
    for name in ("X-Operator", "X-Forwarded-User", "X-Remote-User"):
        c.ask("GET", "/api/session", "ben", headers={name: "ana"}, name=f"{name} names somebody else")
    for name in ("__Host-cf_admin", "__Host-cf_user", "__Host-cf_login"):
        for value in ("", "x", '"x"', "a b"):
            c.ask("GET", "/api/session", headers={"Cookie": f"{name}={value}"}, name=f"cookie {name}={value}")
            c.ask("GET", "/me/session", headers={"Cookie": f"{name}={value}"}, name=f"cookie {name}={value} at /me")


def origins(c: Comparison, who: str) -> None:
    """Writes from elsewhere. The write itself changes nothing."""
    cases = {
        "no header": {}, "the header": CSRF, "the header, empty": {"X-CyberFriend-Console": ""}, "the header, 0": {"X-CyberFriend-Console": "0"},
        "this origin": CSRF | {"Origin": PUBLIC_URL}, "this origin in capitals": CSRF | {"Origin": PUBLIC_URL.upper()},
        "this origin with a slash": CSRF | {"Origin": PUBLIC_URL + "/"}, "another origin": CSRF | {"Origin": "https://evil.test"},
        "the origin null": CSRF | {"Origin": "null"}, "an empty origin": CSRF | {"Origin": ""},
        "http in place of https": CSRF | {"Origin": PUBLIC_URL.replace("https", "http")}, "cross-site": CSRF | {"Sec-Fetch-Site": "cross-site"},
        "same-site": CSRF | {"Sec-Fetch-Site": "same-site"}, "same-origin": CSRF | {"Sec-Fetch-Site": "same-origin"},
        "fetched by nobody": CSRF | {"Sec-Fetch-Site": "none"}, "a fetch site that is empty": CSRF | {"Sec-Fetch-Site": ""},
        "this origin but cross-site": CSRF | {"Origin": PUBLIC_URL, "Sec-Fetch-Site": "cross-site"},
        "origin only": {"Origin": PUBLIC_URL}, "a referer from elsewhere": CSRF | {"Referer": "https://evil.test/x"},
        "two origins": [*CSRF.items(), ("Origin", PUBLIC_URL), ("Origin", "https://evil.test")],
    }
    for name, headers in cases.items():
        for method, path in (("DELETE", "/api/channels/1"), ("GET", "/api/session"), ("POST", "/me/feature-requests")):
            c.ask(method, path, who, headers=headers, name=f"{method} {path} as {who} with {name}")


def bodies(c: Comparison, admin: str) -> None:
    for method, path in WRITES:
        if method != "DELETE":
            for body in BODIES:
                c.ask(method, path, admin, body)
    for kind in ("", "text/plain", "application/x-www-form-urlencoded", "application/json; charset=utf-8"):
        c.ask("POST", "/api/channels", admin, b'{"id": "x"}', [*CSRF.items(), ("Content-Type", kind)], name=f"a body of type {kind!r}")


def settings(c: Comparison, admin: str) -> None:
    values: tuple[Any, ...] = (
        "0.5", "3", "-1", "0", "", "  ", "true", "yes", "banana", "1 2 3", "1,2", "1e3", "٣", "a=b", " 7 ", 5, 0.5, True, None,
        [1], {"a": 1},
    )
    for key in SETTINGS:
        for value in values:
            c.ask("PUT", f"/api/settings/{key}", admin, {"value": value})
    for key in sorted(SECRETS):
        c.ask("PUT", f"/api/settings/{key}", admin, {"value": PASTED})
    for key in ("nope", "ASK_MIN_CONFIDENCE", "ask%20min", "a/b", "%F0%9F%9A%80", "admin_session_key", "x" * 300):
        c.ask("PUT", f"/api/settings/{key}", admin, {"value": "1"})
    c.ask("PUT", "/api/settings/ask_min_confidence", admin, {"value": "0.7", "operator": "ben", "extra": 1})
    c.ask("GET", "/api/settings", admin)


def federation(c: Comparison, admin: str, issues: str) -> None:
    servers, allowlist = "/api/federation/servers", "/api/federation/allowlist"
    down = f"http://127.0.0.1:{free_port()}/mcp"
    for name, target in (
        ("wiki", issues), ("wiki", issues), ("issues", issues), ("Bad Name", issues), (PASTED, issues), ("a3f9c1b0d7e24f6890ab5c3d1e7f2048", "ftp://x"),
        ("docs", ""), ("docs", "nope"), ("docs", "https://user:pass@h.test/mcp"), ("docs", "http://h.test/mcp?key=" + PASTED), ("", issues),
        ("docs", "https://a b/"), (5, issues), (None, None), ("a=b", issues), ("a:b", issues), ("x" * 80, issues),
    ):
        c.ask("POST", servers, admin, {"name": name, "target": target})
    c.ask("POST", servers, admin, {"name": "docs", "target": down}, name="a server that is down")
    c.ask("GET", servers, admin)
    for entry in (
        {"server": "wiki", "tool": "search_issues", "read_only": True}, {"server": "wiki", "tool": "search_issues", "read_only": True},
        {"server": "wiki", "tool": "sync"}, {"server": "issues", "tool": "sync", "read_only": True}, {"server": "issues", "tool": "create_issue", "read_only": True},
        {"server": "issues", "tool": "create_issue"}, {"server": "issues", "tool": "create_issue", "read_only": False, "confirm_tool_name": "sync"},
        {"server": "issues", "tool": "create_issue", "read_only": False, "confirm_tool_name": "create_issue"},
        {"server": "wiki", "tool": "create_issue", "read_only": False, "confirm_tool_name": "create_issue"},
        {"server": "issues", "tool": PASTED, "read_only": True}, {"server": PASTED, "tool": "sync", "read_only": True},
        {"server": "issues", "tool": "sync", "read_only": "yes"}, {"server": "issues", "tool": "", "read_only": True}, {"server": "issues"},
        {"tool": "sync"}, {"server": 5, "tool": 5}, {"server": "issues", "tool": "sync", "confirm_tool_name": 5},
    ):
        c.ask("POST", allowlist, admin, entry)
    for path in (allowlist, servers):
        c.ask("GET", path, admin)
    for path in (
        "/wiki/nope", f"/issues/{PASTED}", "/wiki/search_issues", "/wiki/search_issues", "/issues/create_issue", "/issues/create%5Fissue", "/issues/a%2Fb", "/nope/sync",
    ):
        c.ask("DELETE", allowlist + path, admin)
    for name in ("issues", "wiki", "wiki", "nope", PASTED, "%20issues"):
        c.ask("DELETE", f"{servers}/{name}", admin)
    c.ask("GET", servers, admin)


def channels(c: Comparison, admin: str) -> None:
    for value in ("300", 300, "300", 100, "900", " 901 ", "+902", "-5", 0, "x", "", None, True, 1.5, 1.0, "1_000", "٣", "9" * 18, [], {}):
        c.ask("POST", "/api/channels", admin, {"id": value})
    c.ask("GET", "/api/channels", admin)
    for value in ("300", "300", "x", "%20900", "-5", "+902", "1_000", "%D9%A3", "0", "100", "a%2Fb"):
        c.ask("DELETE", f"/api/channels/{value}", admin)
    c.ask("GET", "/api/channels", admin)


def optouts(c: Comparison, admin: str) -> None:
    for platform, person in (
        ("discord", 1003), ("discord", "1003"), ("discord", 5555), ("slack", 1), ("", 1), ("Discord", 1003), (None, 1), (5, 1), ("discord", "x"),
        ("discord", None), ("discord", True), ("discord", -1), ("discord", 0), ("discord", 1.5), ("a:b", 1), ("a b", 1), (" discord ", 1003),
    ):
        c.ask("POST", "/api/optouts", admin, {"platform": platform, "platform_user_id": person})
    c.ask("GET", "/api/optouts", admin)
    for path in ("discord/1003", "discord/1003", "discord/x", "discord/-1", "slack/1", "a%3Ab/1", "%20/1", "discord/%201002", "discord/9999", "discord"):
        c.ask("DELETE", f"/api/optouts/{path}", admin)
    c.ask("GET", "/api/optouts", admin)


def tokens(c: Comparison, admin: str) -> None:
    c.ask("POST", "/api/tokens", admin, {"platform": "discord", "platform_user_id": 1, "label": "x"})
    for path in ("discord:1001", "discord:1001", "discord:1003", "discord:x", "discord", ":1", "discord:", "discord%3A1004", "a:b:1", "discord:-1", "x:1", "%F0%9F%9A%80:1"):
        c.ask("DELETE", f"/api/tokens/{path}", admin)
    c.ask("GET", "/api/tokens", admin)


def suggestions(c: Comparison, admin: str) -> None:
    for query in (
        "", "?page=1", "?page=2", "?page=3", "?page=99", "?page=0", "?page=-1", "?page=x", "?page=", "?page=%201", "?page=1.0", "?page=1&page=2", "?status=new",
        "?status=planned&page=1", "?status=nope", "?status=", "?status=NEW", "?status=new&status=done", "?page=+1", "?page=%2B1", "?page=1_0", "?page=%D9%A1",
    ):
        c.ask("GET", f"/api/feature-requests{query}", admin)
    changes: tuple[Any, ...] = (
        {"status": "triaged"}, {"status": "triaged"}, {"admin_note": "Q4 é 🚀"}, {"admin_note": None}, {"admin_note": ""}, {"admin_note": "   "}, {"admin_note": 5},
        {"admin_note": "x" * 1000}, {"admin_note": "x" * 1001}, {"admin_note": "x" * 2001}, {"status": "nope"}, {"status": None}, {"status": 5}, {"status": "duplicate"},
        {"status": "duplicate", "duplicate_of": 2}, {"duplicate_of": 1}, {"duplicate_of": 999}, {"duplicate_of": None}, {"duplicate_of": "2"}, {"duplicate_of": True},
        {"duplicate_of": 1.0}, {"duplicate_of": -1}, {"status": "planned", "admin_note": "both"}, {"extra": 1}, {"status": "done", "extra": 1}, {"text": "rewritten"},
    )
    for change in changes:
        c.ask("PATCH", "/api/feature-requests/1", admin, change)
    for number in ("999", "x", "-1", "0", "%201", "1.0", "+1", "٣".encode().hex()):
        c.ask("PATCH", f"/api/feature-requests/{number}", admin, {"status": "planned"})
    c.ask("GET", "/api/feature-requests", admin)


def usage(c: Comparison, who: str) -> None:
    today = datetime.now(UTC).date()
    window = f"from={today - timedelta(days=20)}&to={today}"
    for group in ("person", "feature", "model", "tool", "", "nope", "Person"):
        c.ask("GET", f"/api/usage/summary?{window}&group={group}", who)
    windows = (
        "", window, "from=2026-01-01", "to=2026-01-31", "from=2026-01-31&to=2026-01-01", "from=x&to=y", "from=2026-1-1&to=2026-01-02", "from=20260101&to=20260102",
        "from=2026-01-01T00:00&to=2026-01-02", "from=2020-01-01&to=2026-01-01", "from=2026-02-30&to=2026-03-01", "from=&to=", "from=2026-W01-1&to=2026-01-09",
        f"from={today}&to={today}", f"from={today}&to={today + timedelta(days=1)}", "from=2099-01-01&to=2099-01-02", "from=0001-01-01&to=0001-01-02",
    )
    for query in windows:
        c.ask("GET", f"/api/usage/summary?{query}", who)
        c.ask("GET", f"/api/usage/people/1001/questions?{query}", who)
    for person in ("1001", "1002", "1003", "9999", "x", "-1", "%201001", "0", "+1001", "1001.0"):
        c.ask("GET", f"/api/usage/people/{person}/questions?{window}", who)
    for page in ("1", "2", "0", "-1", "x", "", "99999", "1.5"):
        c.ask("GET", f"/api/usage/people/1001/questions?{window}&page={page}", who)


def audit(c: Comparison, who: str) -> None:
    for limit in ("1", "3", "0", "-1", "x", "", "99999", "1.5", "%201", "1_0"):
        c.ask("GET", f"/api/audit?limit={limit}", who)
    c.ask("GET", "/api/audit", who)


def signing_in(c: Comparison) -> None:
    """Trips that end without a session, each in its own browser."""
    issuer = c.issuer
    c.sign_in("nobody", "stranger")
    for name, change in {"no code": lambda _, state: f"state={state}", "a wrong code": lambda _, state: f"code=x&state={state}", "no state": lambda code, _: f"code={code}",
                         "a wrong state": lambda code, _: f"code={code}&state=x", "an error": lambda _, state: f"error=access_denied&state={state}"}.items():
        c.sign_in(f"tampered: {name}", "admin", tamper=change)
    c.ask("GET", "/auth/login?next=https://evil.test&redirect_uri=https://evil.test")
    c.ask("GET", "/auth/login", headers={"Host": "evil.test", "X-Forwarded-Host": "evil.test", "X-Forwarded-Proto": "http"}, name="a sign-in at another host")
    for knob, value, back in (("omit_nonce", True, False), ("id_overrides", {"nonce": "x"}, {}), ("access_overrides", {"aud": "x"}, {}), ("access_overrides", {"iss": "x"}, {}),
                              ("access_overrides", {"roles": "admin"}, {}), ("access_overrides", {"exp": 1}, {}), ("userinfo_sub", "x", None), ("token_type", "mac", "Bearer")):
        setattr(issuer, knob, value)
        c.sign_in(f"issuer: {knob} {value}", "admin")
        setattr(issuer, knob, back)


def user_area(c: Comparison) -> None:
    for code in ("good", "late", "a%3Cb%3E%26%22c%27", "", "x" * 129):
        c.ask("GET", f"/link?code={code}")
    form = [("Content-Type", "application/x-www-form-urlencoded")]
    for name, headers in {
        "no origin": form, "another origin": [*form, ("Origin", "https://evil.test")], "this origin, cross-site": [*form, ("Origin", PUBLIC_URL), ("Sec-Fetch-Site", "cross-site")],
        "this origin twice": [*form, ("Origin", PUBLIC_URL), ("Origin", PUBLIC_URL)],
    }.items():
        c.ask("POST", "/link", None, b"code=good", headers, name=f"the link form with {name}")
    here = [*form, ("Origin", PUBLIC_URL)]
    for body in (b"", b"code=", b"code=" + b"x" * 129, b"other=1", b"\xff"):
        c.ask("POST", "/link", None, body, here, name=f"the link form with {body[:20]!r}")
    c.link("linker", "ursula", "late")
    c.link("wrong mail", "vera", "good")
    c.link("unverified", "unverified", "other")
    c.link("already linked", "wanda-sub", "taken")
    c.link("ursula", "ursula", "good")
    c.link("again", "ursula", "good")
    c.sign_in("unlinked", "vera", "/auth/user/login")
    c.sign_in("wanda", "wanda-sub", "/auth/user/login")
    for who in ("ursula", "unlinked", "wanda"):
        for method, path in USER_ROUTES[:3]:
            c.ask(method, path, who)
        for path in ("/api/session", "/api/status"):
            c.ask("GET", path, who)
        for path in ("/me/session", "/me/feature-requests"):
            c.ask("HEAD", path, who)
        origins(c, who)
        for body in (*BODIES, *({"text": text} for text in ("dark mode é 🚀", "dark  MODE é 🚀", "", "  ", "x" * 1001, "mail me at a@b.test", 5, None, "two", "three", "four", "five", "six"))):
            c.ask("POST", "/me/feature-requests", who, body)
        c.ask("GET", "/me/feature-requests", who)
        for body in (*BODIES, {"mode": "erase"}, {"mode": "nope", "confirm": "DELETE"}, {"mode": "erase", "confirm": "delete"}, {"mode": 5, "confirm": "DELETE"}):
            c.ask("POST", "/me/erase", who, body)
    c.ask("POST", "/me/erase", "wanda", {"mode": "erase", "confirm": "DELETE"}, {}, name="an erasure without the header")
    c.both("UPDATE user_session SET fresh_auth_at = now() - interval '6 minutes'")
    c.ask("GET", "/me/session", "wanda")
    c.ask("POST", "/me/erase", "wanda", {"mode": "erase", "confirm": "DELETE"})
    c.sign_in("wanda", "wanda-sub", "/auth/user/fresh")
    c.ask("POST", "/me/erase", "wanda", {"mode": "erase_and_opt_out", "confirm": "DELETE"})
    c.ask("GET", "/me/session", "wanda")
    c.ask("POST", "/me/unlink", "ursula", headers={}, name="an unlink without the header")
    c.ask("POST", "/me/unlink", "ursula")
    c.ask("GET", "/me/session", "ursula")
    c.ask("POST", "/me/logout", "unlinked", headers={}, name="a user sign-out without the header")
    c.ask("POST", "/me/logout", "unlinked")
    c.ask("POST", "/me/logout", "unlinked")


def sessions_end(c: Comparison) -> None:
    c.both("UPDATE admin_session SET access_expires_at = now() + interval '5 seconds'")
    c.ask("GET", "/api/session", "admin", name="a refresh")
    c.issuer.users["admin"].roles = [c.issuer.role("operator")]
    c.both("UPDATE admin_session SET access_expires_at = now() - interval '5 seconds'")
    c.ask("GET", "/api/session", "admin", name="a refresh that lowers the role")
    c.issuer.users["admin"].roles = []
    c.both("UPDATE admin_session SET access_expires_at = now() - interval '5 seconds'")
    for name in ("a refresh without a role", "after a refresh without a role"):
        c.ask("GET", "/api/session", "admin", name=name)
    c.issuer.users["admin"].roles = [c.issuer.role("admin")]
    for column, name in (("last_seen_at = now() - interval '13 hours'", "idle"), ("expires_at = now() - interval '1 second'", "past its end")):
        c.sign_in("admin", "admin")
        c.both(f"UPDATE admin_session SET {column} WHERE sub = 'admin' AND revoked_at IS NULL")
        c.ask("GET", "/api/session", "admin", name=f"a session that is {name}")
    for headers in ({}, CSRF | {"Origin": "https://evil.test"}, CSRF):
        c.ask("POST", "/auth/logout", "operator", headers=headers, name=f"sign out with {headers}")
    c.ask("GET", "/api/session", "operator", name="after the sign-out")
    c.ask("POST", "/auth/logout", name="sign out without a session")
    c.sign_in("admin", "admin")


def broken(c: Comparison, who: str, tables: tuple[str, ...]) -> None:
    """What is answered while a table cannot be read."""
    for table in tables:
        c.both(f"ALTER TABLE {table} RENAME TO gone")
        for path in ("/api/status", "/api/session", "/ready", "/health"):
            c.ask("GET", path, who, name=f"without {table}: {path}")
        c.both(f"ALTER TABLE gone RENAME TO {table}")


def beyond(c: Comparison, admin: str) -> None:
    """What Python's numbers and text can hold and ours cannot. Asked last: what is stored differs from here on."""
    huge = 10**30
    for method, path, body in (
        ("POST", "/api/channels", {"id": huge}), ("POST", "/api/channels", {"id": str(huge)}), ("DELETE", f"/api/channels/{huge}", None),
        ("POST", "/api/optouts", {"platform": "discord", "platform_user_id": huge}), ("DELETE", f"/api/optouts/discord/{huge}", None),
        ("DELETE", f"/api/tokens/discord:{huge}", None), ("PATCH", f"/api/feature-requests/{huge}", {"status": "new"}),
        ("PATCH", "/api/feature-requests/1", {"duplicate_of": huge}), ("PUT", "/api/settings/window_max_messages", {"value": str(huge)}),
        ("GET", f"/api/audit?limit={huge}", None), ("GET", f"/api/feature-requests?page={huge}", None),
        ("GET", f"/api/usage/people/{huge}/questions", None), ("GET", f"/api/usage/people/1001/questions?page={huge}", None),
    ):
        c.ask(method, path, admin, body, name=f"64 bits: {method} {path} {json.dumps(body)}")
    for value in ("nan", "inf", "-inf"):
        c.ask("PUT", "/api/settings/web_timeout_seconds", admin, {"value": value}, name=f"not finite: {value}")
    c.ask("PUT", "/api/settings/web_timeout_seconds", admin, {"value": "7"})
    for name, body in {
        "NaN": b'{"id": NaN}', "Infinity": b'{"id": Infinity}', "a lone surrogate": b'{"id": "\\ud800"}', "a byte order mark": b'\xef\xbb\xbf{"id": "x"}',
        "UTF-16": '{"id": "x"}'.encode("utf-16"), "deep": b'{"id":' + b"[" * 300 + b"]" * 300 + b"}", "long": b'{"id": "' + b"a" * 3 * 2**20 + b'"}',
    }.items():
        c.ask("POST", "/api/channels", admin, body, name=f"body: {name}")
    for path in ("/api/channels/%C2%B2", "/api/channels/--5"):
        c.ask("DELETE", path, admin, name=f"digits: {path}")


def with_tokens_only(c: Comparison, issues: str) -> None:
    """No issuer: a token is an admin, and neither sign-in, the user area nor usage is there."""
    for path in OPEN:
        c.ask("GET", path)
        c.ask("GET", path, "ana")
    who_may_ask(c, (None, "ana"))
    credentials(c)
    origins(c, "ana")
    bodies(c, "ana")
    settings(c, "ana")
    federation(c, "ana", issues)
    channels(c, "ana")
    optouts(c, "ana")
    tokens(c, "ana")
    suggestions(c, "ana")
    usage(c, "ana")
    audit(c, "ana")
    broken(c, "ana", ("message", "admin_token"))


def with_sign_in(c: Comparison, issues: str) -> None:
    for path in OPEN:
        c.ask("GET", path)
        c.ask("HEAD", path)
    c.sign_in("admin", "admin")
    c.sign_in("operator", "operator")
    signing_in(c)
    who_may_ask(c, (None, "ana", "operator", "admin"))
    credentials(c)
    for who in ("ana", "operator", "admin"):
        origins(c, who)
    for who in ("operator", "admin"):
        usage(c, who)
    federation(c, "admin", issues)
    channels(c, "admin")
    optouts(c, "admin")
    user_area(c)
    audit(c, "admin")
    broken(c, "admin", ("admin_session", "message"))
    sessions_end(c)


# --- running it ---------------------------------------------------------------------------------


def people(issuer: FakeOIDC) -> None:
    for sub, roles in {"admin": ["admin"], "operator": ["operator"], "stranger": ["other"], "ursula": [], "vera": [], "wanda-sub": []}.items():
        issuer.add(sub, f"{sub.removesuffix('-sub')}@example.test", [issuer.role(role) for role in roles])
    issuer.add("unverified", "ursula@example.test", [], email_verified=False)


def bundle(directory: Path) -> str:
    files = {"index.html": "<!doctype html><title>console</title>", "assets/app.js": "let a = 1", "assets/style.css": "a{}", "assets/icon.svg": "<svg/>"}
    for name, text in files.items():
        path = directory / "bundle" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    return str(directory / "bundle")


def compare(directory: Path, issuer: FakeOIDC, environ: dict[str, str], admin: str, probes: Callable[[Comparison], None]) -> Comparison:
    rows = seed(issuer.issuer)
    commands = {"python": [sys.executable, "-m", "chatmemory.entrypoints.admin"], "rust": [str(TARGET / "cyberfriend"), "admin"]}
    python, rust = (Release(name, command, environ, rows, directory) for name, command in commands.items())
    with python.running(), rust.running():
        comparison = Comparison([python, rust], issuer)
        probes(comparison)
        comparison.finish()
        beyond(comparison, admin)
    return comparison


def report(part: str, comparison: Comparison, verbose: bool) -> int:
    unknown = 0
    for name, what, python, rust in comparison.differences:
        reason = next((why for start, (parts, why) in KNOWN.items() if name.startswith(start) and what in parts), None)
        unknown += reason is None
        if reason is None or verbose:
            print(f"\n{name}: {what}" + (f"  (known: {reason})" if reason else ""))
            if isinstance(python, list):
                print(*(f"  python only: {row}" for row in python if row not in rust), sep="\n")
                print(*(f"  rust only:   {row}" for row in rust if row not in python), sep="\n")
            else:
                print(f"  python: {str(python)[:1500]}\n  rust:   {str(rust)[:1500]}")
    statuses = ", ".join(f"{count}×{status}" for status, count in sorted(comparison.statuses.items()))
    print(f"{part}: {comparison.asked} requests ({statuses}), {len(comparison.differences) - unknown} known differences, {unknown} others")
    return unknown


def main() -> None:
    started = time.monotonic()
    issuer = FakeOIDC()
    issuer.issuer = serve(lambda request: asyncio.run(issuer.handle(request)))
    people(issuer)
    traces = FakeLangfuse()
    health = httpx.Response(200, json={"status": "OK", "version": "3.50.0"})
    langfuse = serve(lambda request: health if request.url.path.endswith("/health") else traces(request))
    issues = serve_mcp()
    federated = {
        "INDEXED_CHANNEL_IDS": "100 200", "FEDERATION_SERVERS": f"issues={issues}", "FEDERATION_TOOL_ALLOWLIST": "issues:search_issues:ro",
        "FEDERATION_CREDENTIAL_HOLDERS": "issues=discord:7", "DISCORD_TOKEN": "discord-secret",
    }
    signed_in = federated | {
        "ADMIN_OIDC_ISSUER": issuer.issuer, "ADMIN_OIDC_CLIENT_ID": CLIENT_ID, "ADMIN_OIDC_CLIENT_SECRET": CLIENT_SECRET, "ADMIN_SESSION_KEY": SESSION_KEY,
        "ADMIN_PUBLIC_URL": PUBLIC_URL, "ACCOUNT_PROVISIONING_ENABLED": "true", "PROVISIONING_EMAIL_KEY": EMAIL_KEY, "LANGFUSE_HOST": langfuse,
        "LANGFUSE_PUBLIC_KEY": "pk-lf-parity", "LANGFUSE_SECRET_KEY": "sk-lf-parity", "TRACE_RETENTION_DAYS": "30", "TRACING_ENABLED": "true",
    }
    unknown = 0
    with TemporaryDirectory(dir=os.environ.get("S")) as found:
        directory = Path(found)
        signed_in["ADMIN_CONSOLE_DIR"] = bundle(directory)
        for part, environ, admin, probes in (("tokens only", federated, "ana", with_tokens_only), ("with sign-in", signed_in, "admin", with_sign_in)):
            comparison = compare(directory, issuer, environ, admin, lambda c, probes=probes: probes(c, issues))
            unknown += report(part, comparison, "--verbose" in sys.argv)
    print(f"{time.monotonic() - started:.0f} s")
    sys.exit(unknown > 0)


if __name__ == "__main__":
    main()
