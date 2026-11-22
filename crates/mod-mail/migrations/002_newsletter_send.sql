-- mod-mail 002: real newsletter sending. A campaign = one subject + body sent to the recipient list of the
-- moment; every recipient is one mail_send row (kind 'newsletter', ref 'nl-<content key>', recipient_key
-- 'nl:<lower-case address>'). The content key hashes identity + subject + body, so the UNIQUE claim keeps one
-- mail per address per newsletter: a stopped run started again with the same text only mails the rest.
-- mail_newsletter_log (001) stays as history of the old local-log-only "sends".
CREATE TABLE mail_nl_campaign (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at  TEXT NOT NULL,
    created_by  TEXT,
    identity    TEXT NOT NULL,
    content_key TEXT NOT NULL,             -- the ledger ref is 'nl-' || content_key
    subject     TEXT NOT NULL,
    body        TEXT NOT NULL,
    digest      TEXT NOT NULL,             -- the confirmed check (content, identity, recipient list)
    recipients  INTEGER NOT NULL DEFAULT 0, -- list size when the run started
    sent        INTEGER NOT NULL DEFAULT 0,
    failed      INTEGER NOT NULL DEFAULT 0,
    skipped     INTEGER NOT NULL DEFAULT 0, -- already mailed this newsletter (ledger)
    unknown     INTEGER NOT NULL DEFAULT 0, -- ambiguous transport outcome: claim stays pending, the run stops
    state       TEXT NOT NULL,             -- running · done · stopped · error
    finished_at TEXT,
    note        TEXT
);

-- Local opt-outs ("Abmelden" replies, entered on the Newsletter tab). Never mailed again by a campaign.
CREATE TABLE mail_nl_unsub (
    email      TEXT PRIMARY KEY,           -- lower case
    created_at TEXT NOT NULL,
    created_by TEXT,
    note       TEXT
);
