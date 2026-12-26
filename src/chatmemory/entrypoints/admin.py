"""The admin console service: the API, the interface, and nothing else.

This process holds **database credentials**, and -- when CyberdyneAuth sign-in
is configured -- the OIDC client secret and the key its sessions are encrypted
under. It has no Discord token, no model key and no platform access, and that
is the point of the whole change: a console that could redeploy would need
platform credentials, which is a far larger authority than configuring the
agent requires -- and is exactly why stored configuration exists instead of
the console writing environment variables. Neither sign-in secret reaches the
corpus or the bot's accounts: one lets this process act as the `cyberfriend`
client at CyberdyneAuth, the other decrypts the tokens in `admin_session`.
Both are in `admin.oidc.config.SECRET_VARS` and are never logged or shown.

With `LANGFUSE_HOST` and the Langfuse key pair set it also holds those keys,
for the usage view's live reads (`GET /api/public/metrics` and
`/api/public/traces`). The pair is project-wide -- Langfuse has no read-only
key -- so it is used server-side only and never reaches a browser.

Its only outbound HTTP is to CyberdyneAuth (discovery, keys, token, userinfo,
revocation) and to Langfuse's read APIs, through the transport `build` is
given, like the bot's `Edges.http_transport`.

With sign-in configured and `ACCOUNT_PROVISIONING_ENABLED`, it also serves the
web user area (`admin.user`): `/link`, where a person redeems the code the bot
DMed them, and `/me`, their own privacy dashboard, "delete everything" and
suggestions. For `/link` it holds `PROVISIONING_EMAIL_KEY`, the same HMAC key
the bot stores consented emails under, to compare the signed-in email with.

Two consequences shape this file:

*   **It never loads `Settings`.** That class requires the Discord token, the
    guild id and the model key, so importing the application settings here
    would couple starting the console to holding the credentials it is built
    not to hold. The baseline it needs -- what the *environment* says each
    editable setting is -- is read from `os.environ` through the same parsers
    the resolver uses, with the field defaults taken from `Settings` without
    instantiating it. Migrations make the same argument for the same reason.

*   **It re-reads stored configuration on a cadence, like every other
    service.** The console shows what is in force, not what was in force when
    it started, and an operator who edits a setting and sees the old value
    concludes the edit did not save.

The compose file gives this service the editable settings as well as the
database URL. Without them its environment baseline would be all defaults, and
every setting an operator has configured in the platform would be reported as
"default" on the one screen built to explain where values come from.
"""

from __future__ import annotations

import asyncio
import os
from collections.abc import Mapping
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import httpx
import structlog
import uvicorn
from pydantic import PositiveInt, TypeAdapter, ValidationError
from sqlalchemy.ext.asyncio import AsyncEngine, create_async_engine
from starlette.applications import Starlette

from chatmemory import logging as log_setup
from chatmemory.adapters.documents.store import PostgresDocumentStore
from chatmemory.adapters.store.accounts_postgres import PostgresAccountStore
from chatmemory.adapters.store.admin_postgres import (
    PostgresChangeRecord,
    PostgresOperatorTokens,
)
from chatmemory.adapters.store.admin_session_postgres import (
    PostgresLoginStore,
    PostgresSessionStore,
)
from chatmemory.adapters.store.config_postgres import PostgresConfigurationStore
from chatmemory.adapters.store.erasure_postgres import PostgresErasureStore
from chatmemory.adapters.store.feature_requests_postgres import (
    PostgresFeatureRequestStore,
    PostgresFeatureRequestTriage,
)
from chatmemory.adapters.store.privacy_postgres import PostgresPrivacyStore
from chatmemory.adapters.store.retention_sql import PostgresRetentionStore
from chatmemory.adapters.store.trace_postgres import PostgresTraceIndex
from chatmemory.adapters.store.usage_postgres import PostgresUsageDirectory
from chatmemory.adapters.store.user_session_postgres import PostgresUserSessionStore
from chatmemory.adapters.tracing.langfuse import warn_unless_supported
from chatmemory.adapters.tracing.langfuse_usage import (
    LangfuseUsageSource,
    UnconfiguredUsageSource,
)
from chatmemory.admin.handlers.federation import make_probe
from chatmemory.admin.handlers.queries import (
    PostgresChannelDirectory,
    PostgresCorpusStatus,
    PostgresOptOutDirectory,
)
from chatmemory.admin.handlers.services import AdminServices
from chatmemory.admin.oidc.config import (
    ISSUER_VAR,
    SignInSettings,
    sign_in_settings,
)
from chatmemory.admin.oidc.provider import OIDCProvider, ProviderUnavailable
from chatmemory.admin.oidc.service import SignIn
from chatmemory.admin.server import build_app
from chatmemory.admin.user.routes import UserArea
from chatmemory.admin.user.service import UserSignIn
from chatmemory.app.accounts import AccountLinking
from chatmemory.app.configuration import (
    SETTINGS,
    ConfigurationEditor,
    RuntimeConfiguration,
)
from chatmemory.app.erasure import ErasureService
from chatmemory.app.feature_requests import FeatureRequestService
from chatmemory.app.optout import OptOutService
from chatmemory.app.privacy import PrivacyService, RetentionFacts
from chatmemory.app.usage import UsageService
from chatmemory.config import MIN_EMAIL_KEY_CHARS, Settings
from chatmemory.mcp.auth import PostgresTokenStore
from chatmemory.ports.configuration import ResolvedValue, SettingSource
from chatmemory.ports.usage import UsageSource

log = structlog.get_logger()

DEFAULT_PORT = 8083
"""Its own port, and in the compose file its own domain.

Read from the environment rather than from `Settings`, like the MCP service's
host allowlist: how a service is published is a property of the deployment,
not of the corpus.
"""

CONSOLE_DIR_VAR = "ADMIN_CONSOLE_DIR"
PORT_VAR = "ADMIN_PORT"
DATABASE_URL_VAR = "DATABASE_URL"
OIDC_ISSUER_VAR = ISSUER_VAR
"""The CyberdyneAuth issuer. Unset: `cfa_` tokens are admin, as before roles.

Set (with the client id, secret, session key and public URL, see
`admin.oidc.config`): people sign in with CyberdyneAuth, tokens are operator
(read-only), and admin rights come only from the identity provider's role.
Unsetting it again is the break-glass rollback; the other four may stay set.
"""

LANGFUSE_VARS = ("LANGFUSE_HOST", "LANGFUSE_PUBLIC_KEY", "LANGFUSE_SECRET_KEY")
"""The trace store the usage view reads. All three, or usage is unavailable.

The key pair is project-wide (ingest, read, delete): Langfuse has no read-only
key. It is used server-side only and never sent to a browser.
"""
LANGFUSE_ENVIRONMENT_VAR = "LANGFUSE_ENVIRONMENT"
TRACE_RETENTION_VAR = "TRACE_RETENTION_DAYS"
DEFAULT_TRACE_RETENTION_DAYS = 90
"""What the usage screen states as the trace retention period. It is the
period the ingest sweep enforces and the bot's `/privacy` states, so it is the
same variable with the same default, never a number of the console's own."""
_RETENTION_DAYS: TypeAdapter[int] = TypeAdapter(PositiveInt)

FORBIDDEN_CREDENTIALS = ("DISCORD_TOKEN", "LLM_API_KEY", "SERPAPI_KEY")
"""Credentials this service must not be given.

Checked at startup and reported, not enforced -- the deployment decides what
is in the environment, and a console that refused to start because somebody
exported a variable would be an outage caused by a warning. What it must not
do is hold one silently: a console with the bot token can impersonate the bot
everywhere it is installed.
"""


USER_AREA_VAR = "ACCOUNT_PROVISIONING_ENABLED"
EMAIL_KEY_VAR = "PROVISIONING_EMAIL_KEY"

RETENTION_VARS = {
    "tracing_enabled": "TRACING_ENABLED",
    "langfuse_host": "LANGFUSE_HOST",
    "trace_retention_days": "TRACE_RETENTION_DAYS",
    "memory_retention_days": "MEMORY_RETENTION_DAYS",
    "backup_retention_days": "BACKUP_RETENTION_DAYS",
}
"""What `/me/privacy` states about keeping data, read as the bot reads them."""


class MissingDatabase(RuntimeError):
    """The one credential this service does need is absent."""


class MisconfiguredUserArea(RuntimeError):
    """The user area is switched on without the key `/link` compares with."""


def environment_baseline(environ: Mapping[str, str]) -> dict[str, ResolvedValue]:
    """What the environment says each editable setting is, without `Settings`.

    `app.configuration.environment_snapshot` does this from a loaded
    `Settings`, which cannot be built without the Discord and model
    credentials. This service holds neither, so it reads the same variables
    through the same per-setting parsers and takes the defaults from the field
    definitions -- `model_fields` is class data, so nothing is validated and no
    credential is required.

    A value the environment sets but cannot be parsed falls back to the
    default and is reported. The alternative is a console that will not start
    because of one bad variable, which is the least useful moment for it to be
    unavailable.
    """
    resolved: dict[str, ResolvedValue] = {}
    for key, spec in SETTINGS.items():
        default = Settings.model_fields[key].get_default(call_default_factory=True)
        raw = environ.get(spec.env_var, "").strip()
        if not raw:
            resolved[key] = ResolvedValue(default, SettingSource.DEFAULT)
            continue
        try:
            resolved[key] = ResolvedValue(spec.parse(raw), SettingSource.ENVIRONMENT)
        except (ValueError, TypeError):
            # The spec's wording rather than the parse failure's: a variable
            # holding something that was never meant to be one -- a key pasted
            # into the wrong line of a deployment -- must not be copied into
            # the log by the line that reports it.
            log.warning(
                "admin.environment_value_rejected", setting=key, detail=f"expected {spec.expects}"
            )
            resolved[key] = ResolvedValue(default, SettingSource.DEFAULT)
    return resolved


def console_dir(environ: Mapping[str, str]) -> Path | None:
    raw = environ.get(CONSOLE_DIR_VAR, "").strip()
    return Path(raw) if raw else None


def port(environ: Mapping[str, str]) -> int:
    raw = environ.get(PORT_VAR, "").strip()
    return int(raw) if raw.isdigit() else DEFAULT_PORT


def oidc_issuer(environ: Mapping[str, str]) -> str | None:
    return environ.get(OIDC_ISSUER_VAR, "").strip() or None


def sign_in(
    settings: SignInSettings | None,
    engine: AsyncEngine,
    transport: httpx.AsyncBaseTransport | None,
) -> SignIn | None:
    """CyberdyneAuth sign-in over Postgres, or None when it is not configured."""
    if settings is None:
        return None
    provider = OIDCProvider(settings, transport=transport)
    return SignIn(settings, provider, PostgresLoginStore(engine), PostgresSessionStore(engine))


def _setting(environ: Mapping[str, str], field: str) -> Any:
    """One `Settings` field from its variable, or its default, without `Settings`."""
    info = Settings.model_fields[field]
    raw = environ.get(RETENTION_VARS[field], "").strip()
    default = info.get_default(call_default_factory=True)
    if not raw:
        return default
    # Declared optional by pydantic, but every `Settings` field has one.
    annotation: Any = info.annotation
    try:
        return TypeAdapter(annotation).validate_python(raw)
    except ValidationError:
        log.warning("admin.environment_value_rejected", setting=field)
        return default


def retention_facts(environ: Mapping[str, str]) -> RetentionFacts:
    """What `/privacy` states, from the variables that enforce it (see
    `composition.build_privacy`). An unset BACKUP_RETENTION_DAYS says no
    backups are kept."""
    backup = _setting(environ, "backup_retention_days")
    return RetentionFacts(
        tracing=bool(_setting(environ, "tracing_enabled"))
        and bool(_setting(environ, "langfuse_host")),
        trace_retention_days=int(_setting(environ, "trace_retention_days")),
        memory_retention_days=int(_setting(environ, "memory_retention_days")),
        backup_retention_days=backup if isinstance(backup, int) and backup > 0 else None,
    )


def user_area_enabled(environ: Mapping[str, str]) -> bool:
    return environ.get(USER_AREA_VAR, "").strip().lower() in {"1", "true", "yes", "on"}


def email_key(environ: Mapping[str, str]) -> bytes:
    key = environ.get(EMAIL_KEY_VAR, "").strip()
    if len(key) < MIN_EMAIL_KEY_CHARS:
        raise MisconfiguredUserArea(
            f"{USER_AREA_VAR} needs {EMAIL_KEY_VAR}, the bot's key, of at least "
            f"{MIN_EMAIL_KEY_CHARS} characters"
        )
    return key.encode()


def user_area(
    environ: Mapping[str, str],
    signing_in: SignIn | None,
    engine: AsyncEngine,
    optouts: OptOutService,
) -> UserArea | None:
    """The web user area, or None when it is off.

    On with `ACCOUNT_PROVISIONING_ENABLED`, like `/account` in the bot, and
    only where CyberdyneAuth sign-in is configured: the user area signs in
    through the same client. Erasure goes through the same opt-out steps the
    console's opt-out takes, and the ingest sweep resumes it if this process
    stops half way.
    """
    if not user_area_enabled(environ):
        return None
    if signing_in is None:
        log.warning("admin.user_area_without_sign_in", hint="set the ADMIN_OIDC_* variables")
        return None
    linking = AccountLinking(PostgresAccountStore(engine), email_key=email_key(environ))
    privacy = PrivacyService(
        PostgresPrivacyStore(engine),
        retention_facts(environ),
        # No channel listing: which archived channels a person can read is
        # the Discord ACL, which this process cannot ask. Fails closed: no
        # channel is named or counted here, and `/privacy` in Discord shows them.
        channels=None,
        erasure=ErasureService(PostgresErasureStore(engine), optouts),
    )
    return UserArea(
        sign_in=UserSignIn(
            signing_in, PostgresUserSessionStore(engine), linking, clock=_now
        ),
        privacy=privacy,
        suggestions=FeatureRequestService(PostgresFeatureRequestStore(engine)),
    )


def _now() -> datetime:
    return datetime.now(UTC)


def usage_source(
    environ: Mapping[str, str], transport: httpx.AsyncBaseTransport | None
) -> UsageSource:
    """Langfuse's read APIs when all three variables are set; otherwise unavailable."""
    host, public_key, secret_key = (environ.get(n, "").strip() for n in LANGFUSE_VARS)
    if not (host and public_key and secret_key):
        log.info("admin.usage_unavailable", reason="LANGFUSE_HOST and keys are not all set")
        return UnconfiguredUsageSource()
    return LangfuseUsageSource(
        host,
        public_key,
        secret_key,
        environment=environ.get(LANGFUSE_ENVIRONMENT_VAR, "").strip() or "production",
        transport=transport,
    )


def trace_retention_days(environ: Mapping[str, str]) -> int | None:
    """`TRACE_RETENTION_DAYS` as the bot and ingest read it; None when unreadable.

    Parsed as `Settings` parses it (pydantic's lax int, then positive), so
    '+30' or '1_000' state the period the sweep enforces. Unreadable does not
    stop the console (a mistyped variable is the worst moment for it to be
    down), but it states no period rather than a default the sweep is not
    enforcing: bot and ingest refuse to start on that value.
    """
    raw = environ.get(TRACE_RETENTION_VAR, "").strip()
    if not raw:
        return DEFAULT_TRACE_RETENTION_DAYS
    try:
        return _RETENTION_DAYS.validate_python(raw)
    except ValidationError:
        log.warning("admin.trace_retention_unreadable", variable=TRACE_RETENTION_VAR)
        return None


def database_url(environ: Mapping[str, str]) -> str:
    url = environ.get(DATABASE_URL_VAR, "").strip()
    if not url:
        raise MissingDatabase(
            f"{DATABASE_URL_VAR} is required; the console holds database credentials "
            "and no others"
        )
    return url


def warn_about_credentials(environ: Mapping[str, str]) -> None:
    held = [name for name in FORBIDDEN_CREDENTIALS if environ.get(name, "").strip()]
    if held:
        log.error(
            "admin.holds_credentials_it_should_not",
            credentials=held,
            hint="the console needs only DATABASE_URL; remove these from its environment",
        )


@dataclass(frozen=True, slots=True)
class ConsoleProcess:
    """The assembled service, before anything starts serving.

    Returned as one value so the wiring can be built and inspected without
    binding a port -- which is what lets a test assert that the running
    process reaches the Postgres adapters, rather than asserting that a
    function exists which would have.
    """

    app: Starlette
    #: The ports the running process holds. Carried so a test can assert that
    #: the service reaches the Postgres adapters rather than asserting that a
    #: function exists which would have built them.
    services: AdminServices
    configuration: RuntimeConfiguration
    engine: AsyncEngine
    port: int
    #: CyberdyneAuth sign-in, or None when it is not configured.
    sign_in: SignIn | None = None
    #: The web user area, or None when it is off.
    user_area: UserArea | None = None


def build(
    environ: Mapping[str, str], *, transport: httpx.AsyncBaseTransport | None = None
) -> ConsoleProcess:
    """Wire the console from the environment. Connects to nothing yet.

    `create_async_engine` is lazy, so this does no I/O: the first connection
    happens on the first request or the first refresh, and CyberdyneAuth's
    discovery on the first sign-in (or `main`'s warm-up). `transport` carries
    every outbound call, to CyberdyneAuth and to Langfuse's read APIs; None
    is the real network.

    An issuer without the other sign-in settings raises `MisconfiguredSignIn`,
    naming what is missing: the issuer alone would downscope every token to
    operator with no way left to sign in as admin. No issuer is sign-in off,
    whatever else is set -- the break-glass rollback.
    """
    warn_about_credentials(environ)
    settings = sign_in_settings(environ)

    # No schema creation here: `app_setting`, `admin_token` and `config_audit`
    # belong to migrations 0011 and 0012. A service that creates its own tables
    # hides an unmigrated database until the first query against a table it did
    # not think to create.
    engine = create_async_engine(database_url(environ), pool_pre_ping=True)
    store = PostgresConfigurationStore(engine)
    configuration = RuntimeConfiguration(store, environment_baseline(environ))
    retention = PostgresRetentionStore(engine)

    services = AdminServices(
        configuration=configuration,
        editor=ConfigurationEditor(store),
        changes=PostgresChangeRecord(engine),
        status=PostgresCorpusStatus(engine),
        channels=PostgresChannelDirectory(engine),
        optout_directory=PostgresOptOutDirectory(engine),
        # With the document store, not without it: an opt-out that covers
        # messages and leaves the PDF somebody attached fully searchable has
        # withdrawn the index entry and kept the content. With the trace
        # index too: the opt-out marks the person's exported runs, and ingest,
        # which holds the Langfuse keys, deletes them.
        optouts=OptOutService(
            retention, PostgresDocumentStore(engine), PostgresTraceIndex(engine)
        ),
        mcp_tokens=PostgresTokenStore(engine),
        probe=make_probe(),
        feature_requests=PostgresFeatureRequestTriage(engine),
        usage=UsageService(
            usage_source(environ, transport),
            PostgresUsageDirectory(engine),
            retention_days=trace_retention_days(environ),
        ),
    )
    signing_in = sign_in(settings, engine, transport)
    area = user_area(environ, signing_in, engine, services.optouts)
    return ConsoleProcess(
        app=build_app(
            services,
            PostgresOperatorTokens(engine),
            console_dir(environ),
            oidc_configured=settings is not None,
            sign_in=signing_in,
            user_area=area,
        ),
        services=services,
        configuration=configuration,
        engine=engine,
        port=port(environ),
        sign_in=signing_in,
        user_area=area,
    )


async def warm_up(signing_in: SignIn | None) -> None:
    """Fetch discovery at startup, so a bad issuer shows in the log at once.

    Best effort: CyberdyneAuth being down must not stop the console, whose
    bearer tokens keep working without it. Sessions do not: discovery and the
    key set are cached in memory only, so a process started during an outage
    refuses every session request until CyberdyneAuth answers.
    """
    if signing_in is None:
        return
    try:
        await signing_in.provider.discovery()
    except ProviderUnavailable as exc:
        log.error("admin.oidc.discovery_failed", error=str(exc))


async def main() -> None:
    log_setup.configure()
    built = build(os.environ)
    log.info(
        "admin.starting",
        port=built.port,
        console=str(console_dir(os.environ) or "not configured"),
        settings=len(SETTINGS),
        token_role="operator" if built.sign_in else "admin",
        sign_in="cyberdyneauth" if built.sign_in else "off",
        user_area="on" if built.user_area else "off",
    )
    await warm_up(built.sign_in)
    if langfuse_host := os.environ.get("LANGFUSE_HOST"):
        await warn_unless_supported(langfuse_host)
    config = uvicorn.Config(
        built.app, host="0.0.0.0", port=built.port, log_level="warning"
    )
    await asyncio.gather(
        # The same bounded refresh every long-running process runs. Without it
        # the console would report the configuration it started with, which is
        # the one thing an operator must never be shown here.
        built.configuration.run_forever(),
        uvicorn.Server(config).serve(),
    )


if __name__ == "__main__":
    asyncio.run(main())
