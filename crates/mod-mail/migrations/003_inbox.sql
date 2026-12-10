-- mod-mail 003 (ADR 0035): inbound mail. A read-only IMAP sync (EXAMINE + BODY.PEEK[] only) copies INBOX and
-- Sent Items here; the MCP read tools query these tables, never the server. Append-only: never edit, add 004_….

-- One row per message per folder. Keyed on (mailbox, uidvalidity, uid) — a UIDVALIDITY change re-syncs the
-- folder into new rows, never onto old ones. The raw .eml lives in tower-files under raw_sha.
CREATE TABLE mail_inbox (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    mailbox          TEXT NOT NULL,             -- INBOX · Sent Items
    uidvalidity      INTEGER NOT NULL,
    uid              INTEGER NOT NULL,
    message_id       TEXT,                      -- without <>
    in_reply_to      TEXT,                      -- space-separated ids, without <>
    refs             TEXT,                      -- References, space-separated ids, without <>
    date             TEXT NOT NULL,             -- UTC `YYYY-MM-DDTHH:MM:SSZ` (Date header, else INTERNALDATE)
    from_addr        TEXT,                      -- `Name <addr>` as sent
    real_from        TEXT,                      -- author pulled out of a forward block (forwards only)
    real_subject     TEXT,                      -- subject from the forward block (forwards only)
    is_forward       INTEGER NOT NULL DEFAULT 0, -- 1 = forward rules applied (Fwd: subject or a forwarder From)
    to_addr          TEXT,
    cc_addr          TEXT,
    subject          TEXT,
    account          TEXT NOT NULL,             -- zeitwerk · quintlabs · private (mail_accounts rules)
    body_text        TEXT,                      -- plain body (text/plain, else tag-stripped HTML)
    attachments_json TEXT NOT NULL DEFAULT '[]', -- [{index, name, mime, size}]
    raw_size         INTEGER NOT NULL DEFAULT 0,
    raw_sha          TEXT,                      -- tower-files sha256 of the raw .eml
    flags            TEXT,                      -- IMAP flags as seen at fetch (informational, never written back)
    fetched_at       TEXT NOT NULL,
    UNIQUE (mailbox, uidvalidity, uid)
);
CREATE INDEX ix_mail_inbox_date ON mail_inbox (date);
CREATE INDEX ix_mail_inbox_account ON mail_inbox (account, date);
CREATE INDEX ix_mail_inbox_msgid ON mail_inbox (message_id);

-- Sync state per folder (last UID seen under the current UIDVALIDITY) + the mail_brief cursor (kept on the
-- INBOX row: the time of the last unfiltered brief and the highest mail_inbox.id it covered).
CREATE TABLE mail_inbox_state (
    mailbox         TEXT PRIMARY KEY,
    uidvalidity     INTEGER,
    last_uid        INTEGER NOT NULL DEFAULT 0,
    synced_at       TEXT,
    last_result     TEXT,                       -- JSON of the last sync of this folder
    brief_cursor_at TEXT,                       -- UTC `YYYY-MM-DDTHH:MM:SSZ`
    brief_cursor_id INTEGER
);
