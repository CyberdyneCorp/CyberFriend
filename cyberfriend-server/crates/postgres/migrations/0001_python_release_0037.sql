-- The schema Alembic revision 0037 of the Python release produces (pg_dump of a migrated
-- database, without its session settings). Never edit: databases in use were created from it.
SET LOCAL check_function_bodies = false;

CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public;

COMMENT ON EXTENSION vector IS 'vector data type and ivfflat and hnsw access methods';

CREATE FUNCTION public.discord_snowflake_time(p_id bigint) RETURNS timestamp with time zone
    LANGUAGE sql IMMUTABLE
    AS $$
    SELECT to_timestamp(((p_id >> 22) + 1420070400000) / 1000.0)
$$;

CREATE FUNCTION public.purge_person_derived(p_person_id bigint) RETURNS void
    LANGUAGE plpgsql
    AS $$
BEGIN
    DELETE FROM conversation_turn WHERE person_id = p_person_id;
    DELETE FROM conversation_summary WHERE person_id = p_person_id;
    DELETE FROM person_fact WHERE person_id = p_person_id;
    DELETE FROM notification WHERE person_id = p_person_id;
    DELETE FROM position_alert WHERE person_id = p_person_id;
    DELETE FROM scheduled_task WHERE person_id = p_person_id;
    DELETE FROM mcp_token t
        USING person_platform_id p
        WHERE p.person_id = p_person_id
          AND t.platform = p.platform
          AND t.platform_user_id = p.platform_user_id;
    DELETE FROM feature_request WHERE person_id = p_person_id;
    DELETE FROM erasure_request WHERE person_id = p_person_id AND completed_at IS NOT NULL;
    DELETE FROM user_session s
        USING person_account_link l
        WHERE l.person_id = p_person_id
          AND s.sub = l.sub;
    DELETE FROM person_account_link WHERE person_id = p_person_id;
    DELETE FROM account_link_code WHERE person_id = p_person_id;
    DELETE FROM account_provisioning_request WHERE person_id = p_person_id;
    DELETE FROM account_consent WHERE person_id = p_person_id;
    DELETE FROM person_secret WHERE person_id = p_person_id;
END;
$$;

CREATE FUNCTION public.purge_person_derived_on_opt_out() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    PERFORM purge_person_derived(NEW.person_id);
    RETURN NULL;
END;
$$;

CREATE FUNCTION public.purge_position_alerts_on_wallet_forgotten() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND NEW.value = OLD.value THEN
        RETURN NULL;
    END IF;
    DELETE FROM position_alert
     WHERE person_id = OLD.person_id
       AND address_source = 'saved'
       AND address = lower(OLD.value);
    RETURN NULL;
END;
$$;

CREATE FUNCTION public.reject_config_audit_rewrite() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    RAISE EXCEPTION 'config_audit is append-only; % is not permitted', TG_OP
        USING ERRCODE = 'restrict_violation';
END;
$$;

CREATE FUNCTION public.reject_erased_mention() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM person p JOIN message m ON m.id = NEW.message_id
        WHERE p.id = NEW.person_id AND p.erased_before > m.created_at
    ) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION public.reject_opted_out_document_entry() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND NEW.deleted_at IS NOT NULL THEN
        RETURN NEW;
    END IF;
    IF NEW.uploader_person_id IS NOT NULL AND EXISTS (
        SELECT 1 FROM person_opt_out WHERE person_id = NEW.uploader_person_id
    ) THEN
        RETURN NULL;
    END IF;
    IF NEW.uploader_person_id IS NOT NULL AND EXISTS (
        SELECT 1 FROM person
        WHERE id = NEW.uploader_person_id
          AND erased_before > discord_snowflake_time(NEW.message_id)
    ) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION public.reject_opted_out_fact() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM person_opt_out WHERE person_id = NEW.person_id
    ) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION public.reject_opted_out_feature_request() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM person_opt_out WHERE person_id = NEW.person_id
    ) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION public.reject_opted_out_memory() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM person_opt_out WHERE person_id = NEW.person_id
    ) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION public.reject_opted_out_message() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND NEW.deleted_at IS NOT NULL THEN
        RETURN NEW;
    END IF;
    IF EXISTS (
        SELECT 1 FROM person_opt_out WHERE person_id = NEW.author_person_id
    ) THEN
        RETURN NULL;
    END IF;
    IF EXISTS (
        SELECT 1 FROM person
        WHERE id = NEW.author_person_id AND erased_before > NEW.created_at
    ) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION public.reject_opted_out_notification() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
        BEGIN
            IF EXISTS (
                SELECT 1 FROM person_opt_out WHERE person_id = NEW.person_id
            ) THEN
                RETURN NULL;
            END IF;
            RETURN NEW;
        END;
        $$;

CREATE FUNCTION public.reject_opted_out_person_secret() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM person_opt_out WHERE person_id = NEW.person_id
    ) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION public.reject_opted_out_position_alert() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM person_opt_out WHERE person_id = NEW.person_id
    ) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TABLE public.account_consent (
    id bigint NOT NULL,
    person_id bigint NOT NULL,
    consent_version smallint NOT NULL,
    email_hmac bytea NOT NULL,
    consented_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT ck_account_consent_email_hmac_length CHECK ((octet_length(email_hmac) = 32))
);

CREATE SEQUENCE public.account_consent_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.account_consent_id_seq OWNED BY public.account_consent.id;

CREATE TABLE public.account_link_code (
    code_sha256 bytea NOT NULL,
    person_id bigint NOT NULL,
    email_hmac bytea NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    used_at timestamp with time zone,
    CONSTRAINT ck_account_link_code_code_sha256_length CHECK ((octet_length(code_sha256) = 32)),
    CONSTRAINT ck_account_link_code_email_hmac_length CHECK ((octet_length(email_hmac) = 32))
);

CREATE TABLE public.account_provisioning_request (
    id bigint NOT NULL,
    person_id bigint NOT NULL,
    email_hmac bytea NOT NULL,
    requested_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT ck_account_provisioning_request_email_hmac_length CHECK ((octet_length(email_hmac) = 32))
);

CREATE SEQUENCE public.account_provisioning_request_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.account_provisioning_request_id_seq OWNED BY public.account_provisioning_request.id;

CREATE TABLE public.admin_login (
    state_hash text NOT NULL,
    nonce_hash text NOT NULL,
    verifier_enc bytea NOT NULL,
    binding_hash text NOT NULL,
    purpose text DEFAULT 'admin'::text NOT NULL,
    link_code_hash text,
    max_age integer,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    used_at timestamp with time zone
);

CREATE TABLE public.admin_session (
    id_hash text NOT NULL,
    sub text NOT NULL,
    email text,
    roles text[] DEFAULT '{}'::text[] NOT NULL,
    access_token_enc bytea NOT NULL,
    refresh_token_enc bytea,
    id_token_enc bytea NOT NULL,
    access_expires_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    last_seen_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    revoked_at timestamp with time zone
);

CREATE TABLE public.admin_token (
    token_hash text NOT NULL,
    operator text NOT NULL,
    label text DEFAULT ''::text NOT NULL,
    issued_at timestamp with time zone DEFAULT now() NOT NULL,
    revoked_at timestamp with time zone
);

CREATE TABLE public.app_setting (
    key text NOT NULL,
    value text NOT NULL,
    updated_by text NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE public.ask (
    id bigint NOT NULL,
    ask_key text NOT NULL,
    source_message_id bigint NOT NULL,
    channel_id bigint NOT NULL,
    thread_id bigint,
    requester_person_id bigint NOT NULL,
    addressee_kind text NOT NULL,
    addressee_person_id bigint,
    addressee_group text,
    kind text NOT NULL,
    text text NOT NULL,
    confidence double precision NOT NULL,
    status text DEFAULT 'open'::text NOT NULL,
    asked_at timestamp with time zone NOT NULL,
    closed_at timestamp with time zone,
    closed_by text,
    created_at timestamp with time zone DEFAULT now(),
    CONSTRAINT ck_ask_addressee_kind CHECK ((addressee_kind = ANY (ARRAY['person'::text, 'group'::text, 'unattributed'::text]))),
    CONSTRAINT ck_ask_confidence CHECK (((confidence >= (0)::double precision) AND (confidence <= (1)::double precision))),
    CONSTRAINT ck_ask_group_addressee CHECK (((addressee_kind = 'group'::text) = (addressee_group IS NOT NULL))),
    CONSTRAINT ck_ask_kind CHECK ((kind = ANY (ARRAY['request'::text, 'question'::text, 'commitment'::text]))),
    CONSTRAINT ck_ask_person_addressee CHECK (((addressee_kind = 'person'::text) = (addressee_person_id IS NOT NULL))),
    CONSTRAINT ck_ask_status CHECK ((status = ANY (ARRAY['open'::text, 'answered'::text, 'stale'::text])))
);

CREATE TABLE public.ask_correction (
    ask_key text NOT NULL,
    by_person_id bigint NOT NULL,
    resolution text NOT NULL,
    created_at timestamp with time zone DEFAULT now(),
    CONSTRAINT ck_correction_resolution CHECK ((resolution = ANY (ARRAY['done'::text, 'not_applicable'::text])))
);

CREATE SEQUENCE public.ask_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.ask_id_seq OWNED BY public.ask.id;

CREATE TABLE public.ask_reaction (
    message_id bigint NOT NULL,
    person_id bigint NOT NULL,
    emoji text NOT NULL,
    reacted_at timestamp with time zone NOT NULL
);

CREATE TABLE public.channel (
    id bigint NOT NULL,
    platform text NOT NULL,
    name text DEFAULT ''::text NOT NULL,
    is_indexed boolean DEFAULT true NOT NULL
);

CREATE TABLE public.config_audit (
    id bigint NOT NULL,
    recorded_at timestamp with time zone DEFAULT now() NOT NULL,
    operator text NOT NULL,
    setting text NOT NULL,
    kind text NOT NULL,
    before_value text,
    after_value text,
    reason text,
    operator_display text
);

CREATE SEQUENCE public.config_audit_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.config_audit_id_seq OWNED BY public.config_audit.id;

CREATE TABLE public.conversation_summary (
    id bigint NOT NULL,
    person_id bigint NOT NULL,
    location_platform text NOT NULL,
    location_id bigint NOT NULL,
    location_direct boolean NOT NULL,
    text text NOT NULL,
    covered_channel_ids bigint[] NOT NULL,
    through_turn_id bigint NOT NULL,
    starts_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT ck_conversation_summary_channels_known CHECK ((array_position(covered_channel_ids, NULL::bigint) IS NULL))
);

CREATE SEQUENCE public.conversation_summary_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.conversation_summary_id_seq OWNED BY public.conversation_summary.id;

CREATE TABLE public.conversation_turn (
    id bigint NOT NULL,
    person_id bigint NOT NULL,
    location_platform text NOT NULL,
    location_id bigint NOT NULL,
    location_direct boolean NOT NULL,
    question text NOT NULL,
    answer text NOT NULL,
    channel_ids bigint[] NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT ck_conversation_turn_channels_known CHECK ((array_position(channel_ids, NULL::bigint) IS NULL))
);

CREATE SEQUENCE public.conversation_turn_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.conversation_turn_id_seq OWNED BY public.conversation_turn.id;

CREATE TABLE public.conversation_window (
    id bigint NOT NULL,
    channel_id bigint NOT NULL,
    text text NOT NULL,
    starts_at timestamp with time zone NOT NULL,
    ends_at timestamp with time zone NOT NULL,
    thread_id bigint,
    embedding public.vector(1536),
    search_tsv tsvector,
    deleted_at timestamp with time zone
);

CREATE SEQUENCE public.conversation_window_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.conversation_window_id_seq OWNED BY public.conversation_window.id;

CREATE TABLE public.conversation_window_message (
    window_id bigint NOT NULL,
    message_id bigint NOT NULL,
    "position" integer NOT NULL
);

CREATE TABLE public.decision (
    id bigint NOT NULL,
    decision_key text NOT NULL,
    source_message_id bigint NOT NULL,
    channel_id bigint NOT NULL,
    thread_id bigint,
    author_person_id bigint NOT NULL,
    evidence_message_ids bigint[] DEFAULT ARRAY[]::bigint[] NOT NULL,
    summary text NOT NULL,
    topic text NOT NULL,
    confidence double precision NOT NULL,
    decided_at timestamp with time zone NOT NULL,
    embedding public.vector(1536),
    search_tsv tsvector GENERATED ALWAYS AS (to_tsvector('simple'::regconfig, ((topic || ' '::text) || summary))) STORED,
    created_at timestamp with time zone DEFAULT now(),
    CONSTRAINT ck_decision_confidence CHECK (((confidence >= (0)::double precision) AND (confidence <= (1)::double precision)))
);

CREATE SEQUENCE public.decision_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.decision_id_seq OWNED BY public.decision.id;

CREATE TABLE public.document (
    id bigint NOT NULL,
    identity_key text NOT NULL,
    content_hash text NOT NULL,
    origin text NOT NULL,
    media_type text NOT NULL,
    title text,
    byte_size bigint DEFAULT '0'::bigint NOT NULL,
    external_uri text,
    source_revision text,
    metadata jsonb DEFAULT '{}'::jsonb NOT NULL,
    fetched_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now(),
    deleted_at timestamp with time zone
);

CREATE TABLE public.document_chunk (
    id bigint NOT NULL,
    document_id bigint NOT NULL,
    ordinal integer NOT NULL,
    text text NOT NULL,
    location text DEFAULT ''::text NOT NULL,
    heading text,
    channel_ids bigint[] DEFAULT ARRAY[]::bigint[] NOT NULL,
    embedding public.vector(1536),
    search_tsv tsvector,
    deleted_at timestamp with time zone
);

CREATE SEQUENCE public.document_chunk_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.document_chunk_id_seq OWNED BY public.document_chunk.id;

CREATE TABLE public.document_entry (
    id bigint NOT NULL,
    document_id bigint NOT NULL,
    channel_id bigint NOT NULL,
    message_id bigint NOT NULL,
    uploader_person_id bigint,
    attachment_id bigint,
    source_url text DEFAULT ''::text NOT NULL,
    entered_at timestamp with time zone NOT NULL,
    deleted_at timestamp with time zone
);

CREATE SEQUENCE public.document_entry_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.document_entry_id_seq OWNED BY public.document_entry.id;

CREATE TABLE public.document_fetch (
    id bigint NOT NULL,
    target text NOT NULL,
    outcome text NOT NULL,
    channel_id bigint NOT NULL,
    message_id bigint NOT NULL,
    document_hash text,
    attempts integer DEFAULT 1 NOT NULL,
    fetched_at timestamp with time zone NOT NULL
);

CREATE SEQUENCE public.document_fetch_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.document_fetch_id_seq OWNED BY public.document_fetch.id;

CREATE SEQUENCE public.document_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.document_id_seq OWNED BY public.document.id;

CREATE TABLE public.erasure_request (
    id bigint NOT NULL,
    person_id bigint NOT NULL,
    mode text NOT NULL,
    requested_at timestamp with time zone DEFAULT now() NOT NULL,
    step smallint DEFAULT '1'::smallint NOT NULL,
    counts jsonb DEFAULT '{}'::jsonb NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    completed_at timestamp with time zone,
    CONSTRAINT ck_erasure_request_mode CHECK ((mode = ANY (ARRAY['erase'::text, 'erase_and_opt_out'::text]))),
    CONSTRAINT ck_erasure_request_step CHECK (((step >= 1) AND (step <= 8)))
);

CREATE SEQUENCE public.erasure_request_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.erasure_request_id_seq OWNED BY public.erasure_request.id;

CREATE TABLE public.feature_request (
    id bigint NOT NULL,
    person_id bigint NOT NULL,
    text text NOT NULL,
    normalized_hash bytea NOT NULL,
    language text,
    source_kind text NOT NULL,
    platform text NOT NULL,
    guild_id bigint,
    channel_id bigint,
    status text DEFAULT 'new'::text NOT NULL,
    admin_note text,
    duplicate_of bigint,
    notify_on_change boolean DEFAULT false NOT NULL,
    notified_status text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_by text,
    CONSTRAINT ck_feature_request_source CHECK ((source_kind = ANY (ARRAY['command'::text, 'dm'::text, 'channel'::text, 'web'::text]))),
    CONSTRAINT ck_feature_request_status CHECK ((status = ANY (ARRAY['new'::text, 'triaged'::text, 'planned'::text, 'done'::text, 'declined'::text, 'duplicate'::text]))),
    CONSTRAINT ck_feature_request_text_length CHECK (((char_length(text) >= 1) AND (char_length(text) <= 1000)))
);

CREATE SEQUENCE public.feature_request_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.feature_request_id_seq OWNED BY public.feature_request.id;

CREATE TABLE public.ingest_cursor (
    channel_id bigint NOT NULL,
    oldest_message_id bigint,
    backfill_complete boolean DEFAULT false NOT NULL,
    updated_at timestamp with time zone DEFAULT now(),
    windows_dirty_from timestamp with time zone,
    windows_dirty_seq bigint DEFAULT 0 NOT NULL
);

CREATE TABLE public.mcp_token (
    token_hash text NOT NULL,
    platform text NOT NULL,
    platform_user_id bigint NOT NULL,
    label text DEFAULT ''::text NOT NULL,
    issued_at timestamp with time zone DEFAULT now() NOT NULL,
    revoked_at timestamp with time zone
);

CREATE TABLE public.media_usage (
    person_id bigint NOT NULL,
    month date NOT NULL,
    purpose text NOT NULL,
    seconds integer DEFAULT 0 NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT ck_media_usage_purpose CHECK ((purpose = ANY (ARRAY['question'::text, 'channel'::text]))),
    CONSTRAINT ck_media_usage_seconds CHECK ((seconds >= 0))
);

CREATE TABLE public.media_usage_anonymous (
    month date NOT NULL,
    purpose text NOT NULL,
    seconds integer DEFAULT 0 NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT ck_media_usage_anonymous_purpose CHECK ((purpose = ANY (ARRAY['question'::text, 'channel'::text]))),
    CONSTRAINT ck_media_usage_anonymous_seconds CHECK ((seconds >= 0))
);

CREATE TABLE public.message (
    id bigint NOT NULL,
    channel_id bigint NOT NULL,
    author_person_id bigint NOT NULL,
    content text NOT NULL,
    created_at timestamp with time zone NOT NULL,
    edited_at timestamp with time zone,
    deleted_at timestamp with time zone,
    reply_to_id bigint,
    thread_id bigint,
    search_tsv tsvector,
    asks_extraction_seq bigint DEFAULT 0 NOT NULL,
    asks_extracted_seq bigint
);

CREATE TABLE public.message_media (
    id bigint NOT NULL,
    message_id bigint NOT NULL,
    attachment_id bigint NOT NULL,
    kind text NOT NULL,
    declared_type text NOT NULL,
    filename text DEFAULT ''::text NOT NULL,
    byte_size bigint NOT NULL,
    source_url text NOT NULL,
    duration_secs double precision,
    status text DEFAULT 'pending'::text NOT NULL,
    skip_reason text,
    attempts smallint DEFAULT '0'::smallint NOT NULL,
    next_attempt_at timestamp with time zone DEFAULT now() NOT NULL,
    text text,
    language text,
    model text,
    redactions smallint DEFAULT '0'::smallint NOT NULL,
    content_sha256 text,
    processed_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT ck_message_media_kind CHECK ((kind = ANY (ARRAY['voice'::text, 'audio'::text, 'image'::text]))),
    CONSTRAINT ck_message_media_status CHECK ((status = ANY (ARRAY['pending'::text, 'done'::text, 'failed'::text, 'skipped'::text, 'withheld'::text, 'withdrawn'::text]))),
    CONSTRAINT ck_message_media_text_only_when_done CHECK (((text IS NULL) OR (status = 'done'::text)))
);

CREATE SEQUENCE public.message_media_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.message_media_id_seq OWNED BY public.message_media.id;

CREATE TABLE public.message_mention (
    message_id bigint NOT NULL,
    person_id bigint NOT NULL
);

CREATE TABLE public.message_tombstone (
    message_id bigint NOT NULL,
    channel_id bigint,
    deleted_at timestamp with time zone NOT NULL,
    recorded_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE public.notification (
    ask_key text NOT NULL,
    person_id bigint NOT NULL,
    channel_id bigint NOT NULL,
    source_message_id bigint NOT NULL,
    queued_at timestamp with time zone DEFAULT now() NOT NULL,
    settled_at timestamp with time zone,
    outcome text,
    CONSTRAINT ck_notification_outcome CHECK (((outcome IS NULL) OR (outcome = ANY (ARRAY['sent'::text, 'unreadable'::text, 'withdrawn'::text, 'undeliverable'::text, 'expired'::text])))),
    CONSTRAINT ck_notification_settled CHECK (((settled_at IS NULL) = (outcome IS NULL)))
);

CREATE TABLE public.notification_preference (
    person_id bigint NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    first_notified_at timestamp with time zone,
    last_notified_at timestamp with time zone,
    last_attempt_at timestamp with time zone,
    undeliverable_at timestamp with time zone,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE public.person (
    id bigint NOT NULL,
    display_name text NOT NULL,
    created_at timestamp with time zone DEFAULT now(),
    erased_before timestamp with time zone,
    tracing_notice_version integer,
    tracing_notice_at timestamp with time zone
);

CREATE TABLE public.person_account_link (
    person_id bigint NOT NULL,
    issuer text NOT NULL,
    sub text NOT NULL,
    linked_at timestamp with time zone DEFAULT now() NOT NULL,
    email_hint text,
    notified_at timestamp with time zone
);

CREATE TABLE public.person_fact (
    id bigint NOT NULL,
    person_id bigint NOT NULL,
    kind text NOT NULL,
    value text NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT ck_person_fact_kind CHECK ((kind = ANY (ARRAY['preferred_name'::text, 'email'::text, 'preferred_language'::text, 'phone'::text, 'eth_wallet'::text, 'btc_wallet'::text, 'full_name'::text, 'home_address'::text, 'birth_date'::text, 'preferred_currency'::text]))),
    CONSTRAINT ck_person_fact_value_length CHECK (((char_length(value) >= 1) AND (char_length(value) <= 254)))
);

CREATE SEQUENCE public.person_fact_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.person_fact_id_seq OWNED BY public.person_fact.id;

CREATE SEQUENCE public.person_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.person_id_seq OWNED BY public.person.id;

CREATE TABLE public.person_opt_out (
    person_id bigint NOT NULL,
    reason text DEFAULT ''::text NOT NULL,
    opted_out_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE public.person_platform_id (
    platform text NOT NULL,
    platform_user_id bigint NOT NULL,
    person_id bigint NOT NULL
);

CREATE TABLE public.person_secret (
    person_id bigint NOT NULL,
    kind text NOT NULL,
    ciphertext bytea NOT NULL,
    last4 text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT ck_person_secret_kind CHECK ((kind = 'cyberwealth'::text)),
    CONSTRAINT ck_person_secret_last4 CHECK ((char_length(last4) = 4))
);

CREATE TABLE public.position_alert (
    id bigint NOT NULL,
    person_id bigint NOT NULL,
    kind text NOT NULL,
    chain text,
    address text,
    address_source text,
    protocol text,
    token_id numeric(78,0),
    pool_ref text,
    token0_symbol text,
    token1_symbol text,
    token0_decimals smallint,
    token1_decimals smallint,
    fee integer,
    threshold numeric(6,3),
    notify_return boolean DEFAULT true NOT NULL,
    language text NOT NULL,
    state text DEFAULT 'unknown'::text NOT NULL,
    state_since timestamp with time zone DEFAULT now() NOT NULL,
    pending_state text,
    pending_count smallint DEFAULT '0'::smallint NOT NULL,
    last_value numeric,
    consecutive_failures integer DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    next_check_at timestamp with time zone NOT NULL,
    last_checked_at timestamp with time zone,
    last_fired_at timestamp with time zone,
    disabled_at timestamp with time zone,
    disabled_reason text,
    asset text,
    direction text,
    price_level numeric(24,8),
    edge_percent numeric(4,1),
    CONSTRAINT ck_position_alert_address CHECK ((address ~ '^0x[0-9a-f]{40}$'::text)),
    CONSTRAINT ck_position_alert_address_source CHECK ((address_source = ANY (ARRAY['saved'::text, 'typed'::text]))),
    CONSTRAINT ck_position_alert_chain CHECK ((chain = ANY (ARRAY['ethereum'::text, 'base'::text, 'arbitrum'::text]))),
    CONSTRAINT ck_position_alert_edge CHECK (((edge_percent IS NULL) OR ((edge_percent >= (1)::numeric) AND (edge_percent <= (50)::numeric)))),
    CONSTRAINT ck_position_alert_kind CHECK ((kind = ANY (ARRAY['lp_range'::text, 'aave_health'::text, 'price'::text]))),
    CONSTRAINT ck_position_alert_language CHECK ((language = ANY (ARRAY['en'::text, 'pt'::text]))),
    CONSTRAINT ck_position_alert_pending_state CHECK (((pending_state IS NULL) OR (pending_state = ANY (ARRAY['unknown'::text, 'in_range'::text, 'out_of_range'::text, 'closed'::text, 'ok'::text, 'below'::text, 'no_debt'::text, 'near_edge'::text, 'above'::text])))),
    CONSTRAINT ck_position_alert_price CHECK (((price_level IS NULL) OR (price_level > (0)::numeric))),
    CONSTRAINT ck_position_alert_state CHECK ((state = ANY (ARRAY['unknown'::text, 'in_range'::text, 'out_of_range'::text, 'closed'::text, 'ok'::text, 'below'::text, 'no_debt'::text, 'near_edge'::text, 'above'::text]))),
    CONSTRAINT ck_position_alert_target CHECK ((((kind = 'lp_range'::text) AND (protocol = ANY (ARRAY['uniswap_v3'::text, 'uniswap_v4'::text])) AND (token_id IS NOT NULL) AND (pool_ref IS NOT NULL) AND (token0_symbol IS NOT NULL) AND (token1_symbol IS NOT NULL) AND (token0_decimals IS NOT NULL) AND (token1_decimals IS NOT NULL) AND (fee IS NOT NULL) AND (threshold IS NULL) AND (chain IS NOT NULL) AND (address IS NOT NULL) AND (address_source IS NOT NULL) AND (asset IS NULL) AND (direction IS NULL) AND (price_level IS NULL)) OR ((kind = 'aave_health'::text) AND (threshold IS NOT NULL) AND (protocol IS NULL) AND (token_id IS NULL) AND (pool_ref IS NULL) AND (chain IS NOT NULL) AND (address IS NOT NULL) AND (address_source IS NOT NULL) AND (asset IS NULL) AND (direction IS NULL) AND (price_level IS NULL) AND (edge_percent IS NULL)) OR ((kind = 'price'::text) AND (chain IS NULL) AND (address IS NULL) AND (address_source IS NULL) AND (asset = ANY (ARRAY['BTC'::text, 'ETH'::text])) AND (direction = ANY (ARRAY['above'::text, 'below'::text])) AND (price_level IS NOT NULL) AND (threshold IS NULL) AND (edge_percent IS NULL) AND (protocol IS NULL) AND (token_id IS NULL) AND (pool_ref IS NULL)))),
    CONSTRAINT ck_position_alert_threshold CHECK (((threshold IS NULL) OR ((threshold >= 1.05) AND (threshold <= 5.0))))
);

CREATE SEQUENCE public.position_alert_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.position_alert_id_seq OWNED BY public.position_alert.id;

CREATE TABLE public.scheduled_task (
    id bigint NOT NULL,
    person_id bigint NOT NULL,
    question text NOT NULL,
    interval_hours integer NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    next_run_at timestamp with time zone NOT NULL,
    last_run_at timestamp with time zone,
    last_outcome text,
    disabled_at timestamp with time zone,
    disabled_reason text,
    CONSTRAINT ck_scheduled_task_interval CHECK (((interval_hours >= 1) AND (interval_hours <= 24))),
    CONSTRAINT ck_scheduled_task_outcome CHECK (((last_outcome IS NULL) OR (last_outcome = ANY (ARRAY['reported'::text, 'nothing'::text, 'failed'::text, 'closed'::text]))))
);

CREATE SEQUENCE public.scheduled_task_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.scheduled_task_id_seq OWNED BY public.scheduled_task.id;

CREATE TABLE public.trace_asker_search (
    platform_user_id bigint NOT NULL,
    requested_at timestamp with time zone DEFAULT now() NOT NULL,
    completed_at timestamp with time zone
);

CREATE SEQUENCE public.trace_asker_search_platform_user_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.trace_asker_search_platform_user_id_seq OWNED BY public.trace_asker_search.platform_user_id;

CREATE TABLE public.trace_export (
    trace_id text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    deletion_requested_at timestamp with time zone,
    deleted_at timestamp with time zone,
    asker_platform_user_id bigint
);

CREATE TABLE public.trace_export_message (
    trace_id text NOT NULL,
    platform_message_id bigint NOT NULL
);

CREATE TABLE public.user_session (
    id_hash text NOT NULL,
    sub text NOT NULL,
    email text,
    access_token_enc bytea NOT NULL,
    refresh_token_enc bytea,
    id_token_enc bytea NOT NULL,
    access_expires_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    last_seen_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    fresh_auth_at timestamp with time zone,
    revoked_at timestamp with time zone
);

ALTER TABLE ONLY public.account_consent ALTER COLUMN id SET DEFAULT nextval('public.account_consent_id_seq'::regclass);

ALTER TABLE ONLY public.account_provisioning_request ALTER COLUMN id SET DEFAULT nextval('public.account_provisioning_request_id_seq'::regclass);

ALTER TABLE ONLY public.ask ALTER COLUMN id SET DEFAULT nextval('public.ask_id_seq'::regclass);

ALTER TABLE ONLY public.config_audit ALTER COLUMN id SET DEFAULT nextval('public.config_audit_id_seq'::regclass);

ALTER TABLE ONLY public.conversation_summary ALTER COLUMN id SET DEFAULT nextval('public.conversation_summary_id_seq'::regclass);

ALTER TABLE ONLY public.conversation_turn ALTER COLUMN id SET DEFAULT nextval('public.conversation_turn_id_seq'::regclass);

ALTER TABLE ONLY public.conversation_window ALTER COLUMN id SET DEFAULT nextval('public.conversation_window_id_seq'::regclass);

ALTER TABLE ONLY public.decision ALTER COLUMN id SET DEFAULT nextval('public.decision_id_seq'::regclass);

ALTER TABLE ONLY public.document ALTER COLUMN id SET DEFAULT nextval('public.document_id_seq'::regclass);

ALTER TABLE ONLY public.document_chunk ALTER COLUMN id SET DEFAULT nextval('public.document_chunk_id_seq'::regclass);

ALTER TABLE ONLY public.document_entry ALTER COLUMN id SET DEFAULT nextval('public.document_entry_id_seq'::regclass);

ALTER TABLE ONLY public.document_fetch ALTER COLUMN id SET DEFAULT nextval('public.document_fetch_id_seq'::regclass);

ALTER TABLE ONLY public.erasure_request ALTER COLUMN id SET DEFAULT nextval('public.erasure_request_id_seq'::regclass);

ALTER TABLE ONLY public.feature_request ALTER COLUMN id SET DEFAULT nextval('public.feature_request_id_seq'::regclass);

ALTER TABLE ONLY public.message_media ALTER COLUMN id SET DEFAULT nextval('public.message_media_id_seq'::regclass);

ALTER TABLE ONLY public.person ALTER COLUMN id SET DEFAULT nextval('public.person_id_seq'::regclass);

ALTER TABLE ONLY public.person_fact ALTER COLUMN id SET DEFAULT nextval('public.person_fact_id_seq'::regclass);

ALTER TABLE ONLY public.position_alert ALTER COLUMN id SET DEFAULT nextval('public.position_alert_id_seq'::regclass);

ALTER TABLE ONLY public.scheduled_task ALTER COLUMN id SET DEFAULT nextval('public.scheduled_task_id_seq'::regclass);

ALTER TABLE ONLY public.trace_asker_search ALTER COLUMN platform_user_id SET DEFAULT nextval('public.trace_asker_search_platform_user_id_seq'::regclass);

ALTER TABLE ONLY public.account_consent
    ADD CONSTRAINT account_consent_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.account_link_code
    ADD CONSTRAINT account_link_code_pkey PRIMARY KEY (code_sha256);

ALTER TABLE ONLY public.account_provisioning_request
    ADD CONSTRAINT account_provisioning_request_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.admin_login
    ADD CONSTRAINT admin_login_pkey PRIMARY KEY (state_hash);

ALTER TABLE ONLY public.admin_session
    ADD CONSTRAINT admin_session_pkey PRIMARY KEY (id_hash);

ALTER TABLE ONLY public.admin_token
    ADD CONSTRAINT admin_token_pkey PRIMARY KEY (token_hash);

ALTER TABLE ONLY public.app_setting
    ADD CONSTRAINT app_setting_pkey PRIMARY KEY (key);

ALTER TABLE ONLY public.ask
    ADD CONSTRAINT ask_ask_key_key UNIQUE (ask_key);

ALTER TABLE ONLY public.ask_correction
    ADD CONSTRAINT ask_correction_pkey PRIMARY KEY (ask_key);

ALTER TABLE ONLY public.ask
    ADD CONSTRAINT ask_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.ask_reaction
    ADD CONSTRAINT ask_reaction_pkey PRIMARY KEY (message_id, person_id, emoji);

ALTER TABLE ONLY public.channel
    ADD CONSTRAINT channel_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.config_audit
    ADD CONSTRAINT config_audit_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.conversation_summary
    ADD CONSTRAINT conversation_summary_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.conversation_turn
    ADD CONSTRAINT conversation_turn_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.conversation_window_message
    ADD CONSTRAINT conversation_window_message_pkey PRIMARY KEY (window_id, message_id);

ALTER TABLE ONLY public.conversation_window
    ADD CONSTRAINT conversation_window_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.decision
    ADD CONSTRAINT decision_decision_key_key UNIQUE (decision_key);

ALTER TABLE ONLY public.decision
    ADD CONSTRAINT decision_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.document_chunk
    ADD CONSTRAINT document_chunk_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.document_entry
    ADD CONSTRAINT document_entry_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.document_fetch
    ADD CONSTRAINT document_fetch_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.document
    ADD CONSTRAINT document_identity_key_key UNIQUE (identity_key);

ALTER TABLE ONLY public.document
    ADD CONSTRAINT document_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.erasure_request
    ADD CONSTRAINT erasure_request_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.feature_request
    ADD CONSTRAINT feature_request_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.ingest_cursor
    ADD CONSTRAINT ingest_cursor_pkey PRIMARY KEY (channel_id);

ALTER TABLE ONLY public.mcp_token
    ADD CONSTRAINT mcp_token_pkey PRIMARY KEY (token_hash);

ALTER TABLE ONLY public.media_usage_anonymous
    ADD CONSTRAINT media_usage_anonymous_pkey PRIMARY KEY (month, purpose);

ALTER TABLE ONLY public.media_usage
    ADD CONSTRAINT media_usage_pkey PRIMARY KEY (person_id, month, purpose);

ALTER TABLE ONLY public.message_media
    ADD CONSTRAINT message_media_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.message_mention
    ADD CONSTRAINT message_mention_pkey PRIMARY KEY (message_id, person_id);

ALTER TABLE ONLY public.message
    ADD CONSTRAINT message_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.message_tombstone
    ADD CONSTRAINT message_tombstone_pkey PRIMARY KEY (message_id);

ALTER TABLE ONLY public.notification
    ADD CONSTRAINT notification_pkey PRIMARY KEY (ask_key);

ALTER TABLE ONLY public.notification_preference
    ADD CONSTRAINT notification_preference_pkey PRIMARY KEY (person_id);

ALTER TABLE ONLY public.person_account_link
    ADD CONSTRAINT person_account_link_pkey PRIMARY KEY (person_id);

ALTER TABLE ONLY public.person_account_link
    ADD CONSTRAINT person_account_link_sub_key UNIQUE (sub);

ALTER TABLE ONLY public.person_fact
    ADD CONSTRAINT person_fact_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.person_opt_out
    ADD CONSTRAINT person_opt_out_pkey PRIMARY KEY (person_id);

ALTER TABLE ONLY public.person
    ADD CONSTRAINT person_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.person_platform_id
    ADD CONSTRAINT person_platform_id_pkey PRIMARY KEY (platform, platform_user_id);

ALTER TABLE ONLY public.person_secret
    ADD CONSTRAINT person_secret_pkey PRIMARY KEY (person_id, kind);

ALTER TABLE ONLY public.position_alert
    ADD CONSTRAINT position_alert_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.scheduled_task
    ADD CONSTRAINT scheduled_task_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.trace_asker_search
    ADD CONSTRAINT trace_asker_search_pkey PRIMARY KEY (platform_user_id);

ALTER TABLE ONLY public.trace_export_message
    ADD CONSTRAINT trace_export_message_pkey PRIMARY KEY (trace_id, platform_message_id);

ALTER TABLE ONLY public.trace_export
    ADD CONSTRAINT trace_export_pkey PRIMARY KEY (trace_id);

ALTER TABLE ONLY public.document_chunk
    ADD CONSTRAINT uq_document_chunk_ordinal UNIQUE (document_id, ordinal);

ALTER TABLE ONLY public.document_entry
    ADD CONSTRAINT uq_document_entry_share UNIQUE (document_id, message_id, source_url);

ALTER TABLE ONLY public.feature_request
    ADD CONSTRAINT uq_feature_request_person_hash UNIQUE (person_id, normalized_hash);

ALTER TABLE ONLY public.message_media
    ADD CONSTRAINT uq_message_media_attachment UNIQUE (message_id, attachment_id);

ALTER TABLE ONLY public.user_session
    ADD CONSTRAINT user_session_pkey PRIMARY KEY (id_hash);

CREATE INDEX ix_account_consent_person ON public.account_consent USING btree (person_id, consented_at);

CREATE INDEX ix_account_link_code_created ON public.account_link_code USING btree (created_at);

CREATE INDEX ix_account_link_code_person ON public.account_link_code USING btree (person_id, created_at);

CREATE INDEX ix_account_provisioning_request_at ON public.account_provisioning_request USING btree (requested_at);

CREATE INDEX ix_account_provisioning_request_person ON public.account_provisioning_request USING btree (person_id, requested_at);

CREATE INDEX ix_admin_login_expires_at ON public.admin_login USING btree (expires_at);

CREATE INDEX ix_admin_session_sub ON public.admin_session USING btree (sub);

CREATE INDEX ix_admin_token_operator ON public.admin_token USING btree (operator) WHERE (revoked_at IS NULL);

CREATE INDEX ix_ask_addressee_time ON public.ask USING btree (addressee_person_id, asked_at);

CREATE INDEX ix_ask_channel_time ON public.ask USING btree (channel_id, asked_at);

CREATE INDEX ix_ask_requester_time ON public.ask USING btree (requester_person_id, asked_at);

CREATE INDEX ix_ask_source_message ON public.ask USING btree (source_message_id);

CREATE INDEX ix_config_audit_recorded_at ON public.config_audit USING btree (recorded_at DESC);

CREATE INDEX ix_config_audit_setting ON public.config_audit USING btree (setting, recorded_at DESC);

CREATE INDEX ix_conversation_summary_key ON public.conversation_summary USING btree (person_id, location_direct, location_platform, location_id);

CREATE INDEX ix_conversation_summary_starts ON public.conversation_summary USING btree (starts_at);

CREATE INDEX ix_conversation_turn_created ON public.conversation_turn USING btree (created_at);

CREATE INDEX ix_conversation_turn_key ON public.conversation_turn USING btree (person_id, location_direct, location_platform, location_id, id);

CREATE INDEX ix_decision_channel_time ON public.decision USING btree (channel_id, decided_at);

CREATE INDEX ix_decision_evidence ON public.decision USING gin (evidence_message_ids);

CREATE INDEX ix_decision_source ON public.decision USING btree (source_message_id);

CREATE INDEX ix_decision_tsv ON public.decision USING gin (search_tsv);

CREATE INDEX ix_document_chunk_channels ON public.document_chunk USING gin (channel_ids) WHERE (deleted_at IS NULL);

CREATE INDEX ix_document_chunk_embedding ON public.document_chunk USING hnsw (embedding public.vector_cosine_ops) WHERE (deleted_at IS NULL);

CREATE INDEX ix_document_chunk_tsv ON public.document_chunk USING gin (search_tsv) WHERE (deleted_at IS NULL);

CREATE INDEX ix_document_entry_channel ON public.document_entry USING btree (channel_id) WHERE (deleted_at IS NULL);

CREATE INDEX ix_document_entry_message ON public.document_entry USING btree (message_id);

CREATE INDEX ix_document_entry_uploader ON public.document_entry USING btree (uploader_person_id) WHERE (uploader_person_id IS NOT NULL);

CREATE INDEX ix_document_external ON public.document USING btree (external_uri) WHERE ((external_uri IS NOT NULL) AND (deleted_at IS NULL));

CREATE INDEX ix_document_fetch_target ON public.document_fetch USING btree (target);

CREATE INDEX ix_feature_request_person_created ON public.feature_request USING btree (person_id, created_at);

CREATE INDEX ix_feature_request_status ON public.feature_request USING btree (status);

CREATE INDEX ix_ingest_cursor_dirty ON public.ingest_cursor USING btree (windows_dirty_from) WHERE (windows_dirty_from IS NOT NULL);

CREATE INDEX ix_mcp_token_person ON public.mcp_token USING btree (platform, platform_user_id) WHERE (revoked_at IS NULL);

CREATE INDEX ix_media_usage_month ON public.media_usage USING btree (month);

CREATE INDEX ix_mention_person ON public.message_mention USING btree (person_id);

CREATE INDEX ix_message_asks_pending ON public.message USING btree (created_at DESC) WHERE ((deleted_at IS NULL) AND (asks_extracted_seq IS DISTINCT FROM asks_extraction_seq));

CREATE INDEX ix_message_author_time ON public.message USING btree (author_person_id, created_at) WHERE (deleted_at IS NULL);

CREATE INDEX ix_message_channel_time ON public.message USING btree (channel_id, created_at) WHERE (deleted_at IS NULL);

CREATE INDEX ix_message_media_pending ON public.message_media USING btree (next_attempt_at) WHERE (status = 'pending'::text);

CREATE INDEX ix_message_media_processed ON public.message_media USING btree (processed_at) WHERE (status = 'done'::text);

CREATE INDEX ix_message_thread ON public.message USING btree (thread_id) WHERE ((thread_id IS NOT NULL) AND (deleted_at IS NULL));

CREATE INDEX ix_message_tombstone_channel ON public.message_tombstone USING btree (channel_id) WHERE (channel_id IS NOT NULL);

CREATE INDEX ix_message_tsv ON public.message USING gin (search_tsv) WHERE (deleted_at IS NULL);

CREATE INDEX ix_notification_pending ON public.notification USING btree (person_id, queued_at) WHERE (settled_at IS NULL);

CREATE INDEX ix_person_account_link_unnotified ON public.person_account_link USING btree (linked_at) WHERE (notified_at IS NULL);

CREATE INDEX ix_person_platform_person ON public.person_platform_id USING btree (person_id);

CREATE INDEX ix_position_alert_due ON public.position_alert USING btree (next_check_at) WHERE (disabled_at IS NULL);

CREATE INDEX ix_position_alert_person ON public.position_alert USING btree (person_id);

CREATE INDEX ix_scheduled_task_due ON public.scheduled_task USING btree (next_run_at) WHERE (disabled_at IS NULL);

CREATE INDEX ix_scheduled_task_person ON public.scheduled_task USING btree (person_id);

CREATE INDEX ix_trace_asker_search_open ON public.trace_asker_search USING btree (requested_at) WHERE (completed_at IS NULL);

CREATE INDEX ix_trace_export_asker ON public.trace_export USING btree (asker_platform_user_id) WHERE (asker_platform_user_id IS NOT NULL);

CREATE INDEX ix_trace_export_message_message ON public.trace_export_message USING btree (platform_message_id);

CREATE INDEX ix_trace_export_pending_deletion ON public.trace_export USING btree (deletion_requested_at) WHERE ((deletion_requested_at IS NOT NULL) AND (deleted_at IS NULL));

CREATE INDEX ix_user_session_sub ON public.user_session USING btree (sub);

CREATE INDEX ix_window_channel_time ON public.conversation_window USING btree (channel_id, starts_at) WHERE (deleted_at IS NULL);

CREATE INDEX ix_window_embedding ON public.conversation_window USING hnsw (embedding public.vector_cosine_ops) WHERE (deleted_at IS NULL);

CREATE INDEX ix_window_message_message ON public.conversation_window_message USING btree (message_id);

CREATE INDEX ix_window_tsv ON public.conversation_window USING gin (search_tsv) WHERE (deleted_at IS NULL);

CREATE UNIQUE INDEX ux_erasure_request_open ON public.erasure_request USING btree (person_id) WHERE (completed_at IS NULL);

CREATE UNIQUE INDEX ux_person_fact_single ON public.person_fact USING btree (person_id, kind) WHERE (kind <> ALL (ARRAY['eth_wallet'::text, 'btc_wallet'::text]));

CREATE UNIQUE INDEX ux_person_fact_wallet ON public.person_fact USING btree (person_id, kind, value) WHERE (kind = ANY (ARRAY['eth_wallet'::text, 'btc_wallet'::text]));

CREATE UNIQUE INDEX ux_position_alert_target ON public.position_alert USING btree (person_id, kind, COALESCE(chain, ''::text), COALESCE(address, ''::text), COALESCE(token_id, ('-1'::integer)::numeric), COALESCE(threshold, (0)::numeric), COALESCE(asset, ''::text), COALESCE(direction, ''::text), COALESCE(price_level, (0)::numeric)) WHERE (disabled_at IS NULL);

CREATE TRIGGER trg_config_audit_append_only BEFORE DELETE OR UPDATE ON public.config_audit FOR EACH ROW EXECUTE FUNCTION public.reject_config_audit_rewrite();

CREATE TRIGGER trg_conversation_summary_opt_out BEFORE INSERT OR UPDATE ON public.conversation_summary FOR EACH ROW EXECUTE FUNCTION public.reject_opted_out_memory();

CREATE TRIGGER trg_conversation_turn_opt_out BEFORE INSERT OR UPDATE ON public.conversation_turn FOR EACH ROW EXECUTE FUNCTION public.reject_opted_out_memory();

CREATE TRIGGER trg_document_entry_opt_out BEFORE INSERT OR UPDATE ON public.document_entry FOR EACH ROW EXECUTE FUNCTION public.reject_opted_out_document_entry();

CREATE TRIGGER trg_feature_request_opt_out BEFORE INSERT OR UPDATE ON public.feature_request FOR EACH ROW EXECUTE FUNCTION public.reject_opted_out_feature_request();

CREATE TRIGGER trg_message_mention_erased BEFORE INSERT ON public.message_mention FOR EACH ROW EXECUTE FUNCTION public.reject_erased_mention();

CREATE TRIGGER trg_message_opt_out BEFORE INSERT OR UPDATE ON public.message FOR EACH ROW EXECUTE FUNCTION public.reject_opted_out_message();

CREATE TRIGGER trg_notification_opt_out BEFORE INSERT OR UPDATE ON public.notification FOR EACH ROW EXECUTE FUNCTION public.reject_opted_out_notification();

CREATE TRIGGER trg_person_fact_opt_out BEFORE INSERT OR UPDATE ON public.person_fact FOR EACH ROW EXECUTE FUNCTION public.reject_opted_out_fact();

CREATE TRIGGER trg_person_fact_wallet_purges_position_alerts AFTER DELETE OR UPDATE OF value ON public.person_fact FOR EACH ROW WHEN ((old.kind = 'eth_wallet'::text)) EXECUTE FUNCTION public.purge_position_alerts_on_wallet_forgotten();

CREATE TRIGGER trg_person_opt_out_purges_derived AFTER INSERT OR UPDATE ON public.person_opt_out FOR EACH ROW EXECUTE FUNCTION public.purge_person_derived_on_opt_out();

CREATE TRIGGER trg_person_secret_opt_out BEFORE INSERT ON public.person_secret FOR EACH ROW EXECUTE FUNCTION public.reject_opted_out_person_secret();

CREATE TRIGGER trg_position_alert_opt_out BEFORE INSERT OR UPDATE ON public.position_alert FOR EACH ROW EXECUTE FUNCTION public.reject_opted_out_position_alert();

ALTER TABLE ONLY public.account_consent
    ADD CONSTRAINT account_consent_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.account_link_code
    ADD CONSTRAINT account_link_code_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.account_provisioning_request
    ADD CONSTRAINT account_provisioning_request_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.ask
    ADD CONSTRAINT ask_addressee_person_id_fkey FOREIGN KEY (addressee_person_id) REFERENCES public.person(id);

ALTER TABLE ONLY public.ask
    ADD CONSTRAINT ask_channel_id_fkey FOREIGN KEY (channel_id) REFERENCES public.channel(id);

ALTER TABLE ONLY public.ask_correction
    ADD CONSTRAINT ask_correction_ask_key_fkey FOREIGN KEY (ask_key) REFERENCES public.ask(ask_key) ON DELETE CASCADE;

ALTER TABLE ONLY public.ask_correction
    ADD CONSTRAINT ask_correction_by_person_id_fkey FOREIGN KEY (by_person_id) REFERENCES public.person(id);

ALTER TABLE ONLY public.ask_reaction
    ADD CONSTRAINT ask_reaction_message_id_fkey FOREIGN KEY (message_id) REFERENCES public.message(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.ask_reaction
    ADD CONSTRAINT ask_reaction_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id);

ALTER TABLE ONLY public.ask
    ADD CONSTRAINT ask_requester_person_id_fkey FOREIGN KEY (requester_person_id) REFERENCES public.person(id);

ALTER TABLE ONLY public.ask
    ADD CONSTRAINT ask_source_message_id_fkey FOREIGN KEY (source_message_id) REFERENCES public.message(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.conversation_summary
    ADD CONSTRAINT conversation_summary_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.conversation_turn
    ADD CONSTRAINT conversation_turn_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.conversation_window
    ADD CONSTRAINT conversation_window_channel_id_fkey FOREIGN KEY (channel_id) REFERENCES public.channel(id);

ALTER TABLE ONLY public.conversation_window_message
    ADD CONSTRAINT conversation_window_message_message_id_fkey FOREIGN KEY (message_id) REFERENCES public.message(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.conversation_window_message
    ADD CONSTRAINT conversation_window_message_window_id_fkey FOREIGN KEY (window_id) REFERENCES public.conversation_window(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.decision
    ADD CONSTRAINT decision_author_person_id_fkey FOREIGN KEY (author_person_id) REFERENCES public.person(id);

ALTER TABLE ONLY public.decision
    ADD CONSTRAINT decision_channel_id_fkey FOREIGN KEY (channel_id) REFERENCES public.channel(id);

ALTER TABLE ONLY public.decision
    ADD CONSTRAINT decision_source_message_id_fkey FOREIGN KEY (source_message_id) REFERENCES public.message(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.document_chunk
    ADD CONSTRAINT document_chunk_document_id_fkey FOREIGN KEY (document_id) REFERENCES public.document(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.document_entry
    ADD CONSTRAINT document_entry_channel_id_fkey FOREIGN KEY (channel_id) REFERENCES public.channel(id);

ALTER TABLE ONLY public.document_entry
    ADD CONSTRAINT document_entry_document_id_fkey FOREIGN KEY (document_id) REFERENCES public.document(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.document_entry
    ADD CONSTRAINT document_entry_uploader_person_id_fkey FOREIGN KEY (uploader_person_id) REFERENCES public.person(id);

ALTER TABLE ONLY public.erasure_request
    ADD CONSTRAINT erasure_request_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.feature_request
    ADD CONSTRAINT feature_request_duplicate_of_fkey FOREIGN KEY (duplicate_of) REFERENCES public.feature_request(id) ON DELETE SET NULL;

ALTER TABLE ONLY public.feature_request
    ADD CONSTRAINT feature_request_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.ingest_cursor
    ADD CONSTRAINT ingest_cursor_channel_id_fkey FOREIGN KEY (channel_id) REFERENCES public.channel(id);

ALTER TABLE ONLY public.media_usage
    ADD CONSTRAINT media_usage_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.message
    ADD CONSTRAINT message_author_person_id_fkey FOREIGN KEY (author_person_id) REFERENCES public.person(id);

ALTER TABLE ONLY public.message
    ADD CONSTRAINT message_channel_id_fkey FOREIGN KEY (channel_id) REFERENCES public.channel(id);

ALTER TABLE ONLY public.message_media
    ADD CONSTRAINT message_media_message_id_fkey FOREIGN KEY (message_id) REFERENCES public.message(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.message_mention
    ADD CONSTRAINT message_mention_message_id_fkey FOREIGN KEY (message_id) REFERENCES public.message(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.message_mention
    ADD CONSTRAINT message_mention_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id);

ALTER TABLE ONLY public.message_tombstone
    ADD CONSTRAINT message_tombstone_channel_id_fkey FOREIGN KEY (channel_id) REFERENCES public.channel(id);

ALTER TABLE ONLY public.notification
    ADD CONSTRAINT notification_ask_key_fkey FOREIGN KEY (ask_key) REFERENCES public.ask(ask_key) ON DELETE CASCADE;

ALTER TABLE ONLY public.notification
    ADD CONSTRAINT notification_channel_id_fkey FOREIGN KEY (channel_id) REFERENCES public.channel(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.notification
    ADD CONSTRAINT notification_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.notification_preference
    ADD CONSTRAINT notification_preference_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.notification
    ADD CONSTRAINT notification_source_message_id_fkey FOREIGN KEY (source_message_id) REFERENCES public.message(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.person_account_link
    ADD CONSTRAINT person_account_link_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.person_fact
    ADD CONSTRAINT person_fact_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.person_opt_out
    ADD CONSTRAINT person_opt_out_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.person_platform_id
    ADD CONSTRAINT person_platform_id_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id);

ALTER TABLE ONLY public.person_secret
    ADD CONSTRAINT person_secret_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.position_alert
    ADD CONSTRAINT position_alert_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.scheduled_task
    ADD CONSTRAINT scheduled_task_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.trace_export_message
    ADD CONSTRAINT trace_export_message_trace_id_fkey FOREIGN KEY (trace_id) REFERENCES public.trace_export(trace_id) ON DELETE CASCADE;

