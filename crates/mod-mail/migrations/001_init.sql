-- mod-mail (ADR 0022): the module's own tables, prefixed `mail_`. Append-only: never edit, add 002_….

-- The send ledger AND the Sent Out evidence in one row (old customers.db `sends` + resend_evidence.db).
-- UNIQUE(recipient_key, kind, ref) is the anti-duplicate gate: the row is claimed (status 'pending') BEFORE
-- the transport call. status: pending (claimed, outcome not proven) · sent (provider accepted, resend_id) ·
-- failed (definitive 4xx). Evidence columns are written only by verification (never regress a terminal event).
CREATE TABLE mail_send (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    recipient_key  TEXT NOT NULL,          -- custom:<queue id> · client:<id> · legacy Notion page id
    recipient_name TEXT,
    kind           TEXT NOT NULL,          -- custom · followup · newsletter · legacy kinds
    ref            TEXT NOT NULL,
    identity       TEXT,
    status         TEXT NOT NULL,
    to_email       TEXT,
    subject        TEXT,
    resend_id      TEXT,
    writeback_ok   INTEGER NOT NULL DEFAULT 1, -- 0 = sent but the host writeback (mail_sent) failed: repair chip
    error          TEXT,
    created_at     TEXT NOT NULL,
    sent_at        TEXT,
    last_event     TEXT,
    delivery       TEXT,
    checked_at     TEXT,
    check_error    TEXT,
    UNIQUE (recipient_key, kind, ref)
);
CREATE INDEX ix_mail_send_when ON mail_send (COALESCE(sent_at, created_at));
CREATE INDEX ix_mail_send_resend ON mail_send (resend_id);

-- The Custom queue (old custom_queue.db `custom_mails`). Import never sends; state ready · sent · error.
CREATE TABLE mail_queue (
    id           TEXT PRIMARY KEY,
    to_email     TEXT NOT NULL,
    cc           TEXT,
    bcc          TEXT,
    name         TEXT,
    subject      TEXT,
    body         TEXT,
    template     TEXT,
    placeholders TEXT,                     -- JSON object
    ref          TEXT,
    identity     TEXT,
    attachments  TEXT,                     -- JSON [{filename, path}]
    reply        TEXT,                     -- JSON {in_reply_to, references, quote_text, quote_attribution}
    state        TEXT NOT NULL,
    errors       TEXT,                     -- JSON [string]
    resend_id    TEXT,
    note         TEXT,
    created_at   TEXT NOT NULL,
    sent_at      TEXT
);
CREATE INDEX ix_mail_queue_state ON mail_queue (state);

-- Templates of every kind: custom (by name), followup (de / en / de.service), newsletter. prev_text keeps the
-- previous version (the old `.bak`).
CREATE TABLE mail_template (
    kind       TEXT NOT NULL,
    name       TEXT NOT NULL,
    text       TEXT NOT NULL,
    prev_text  TEXT,
    updated_at TEXT,
    PRIMARY KEY (kind, name)
);

-- Run lock + last-run result per run kind (custom, followup): replaces custom_run.lock / custom_run.json.
CREATE TABLE mail_run (
    kind        TEXT PRIMARY KEY,
    running     INTEGER NOT NULL DEFAULT 0,
    run_id      TEXT,
    started_at  TEXT,
    finished_at TEXT,
    result      TEXT                       -- JSON
);

-- Newsletter "send" = a local log only (the old tool never had a newsletter transport).
CREATE TABLE mail_newsletter_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at TEXT NOT NULL,
    subject    TEXT,
    body       TEXT,
    recipients INTEGER NOT NULL DEFAULT 0,
    transport  TEXT NOT NULL DEFAULT 'local-log-only'
);

-- Module settings (follow-up knobs, remembered test address, …).
CREATE TABLE mail_setting (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT
);
