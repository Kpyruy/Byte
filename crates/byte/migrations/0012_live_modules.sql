CREATE TABLE live_module_grants(
    name TEXT PRIMARY KEY REFERENCES module_pins(name) ON DELETE CASCADE,
    account INTEGER NOT NULL CHECK(account>0),
    nonce BLOB NOT NULL CHECK(length(nonce)=24),
    generation INTEGER NOT NULL,
    rights INTEGER NOT NULL CHECK(rights>0 AND (rights & ~200)=0),
    bot INTEGER CHECK(bot>0),
    start_after INTEGER CHECK(start_after>=0),
    CHECK((rights & 8 = 0) = (bot IS NULL))
) STRICT;
CREATE TABLE live_module_jobs(
    account INTEGER NOT NULL,
    message_id INTEGER NOT NULL CHECK(message_id>0),
    name TEXT NOT NULL REFERENCES live_module_grants(name) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    args TEXT NOT NULL CHECK(length(CAST(args AS BLOB))<=2048),
    PRIMARY KEY(account,message_id)
) STRICT;
CREATE TABLE live_module_buttons(
    token TEXT PRIMARY KEY,
    account INTEGER NOT NULL,
    message_id INTEGER NOT NULL CHECK(message_id>0),
    name TEXT NOT NULL REFERENCES live_module_grants(name) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    bot INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    prompt TEXT NOT NULL,
    label TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','unknown','sent','pressed')),
    bot_message INTEGER,
    retry_at INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE live_module_replies(
    id INTEGER PRIMARY KEY,
    account INTEGER NOT NULL,
    message_id INTEGER NOT NULL CHECK(message_id>0),
    name TEXT NOT NULL REFERENCES live_module_grants(name) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    random_id INTEGER NOT NULL,
    body TEXT NOT NULL,
    retry_at INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE live_module_waits(
    transport TEXT NOT NULL CHECK(transport IN ('saved','helper')),
    identity INTEGER NOT NULL CHECK(identity>0),
    retry_at INTEGER NOT NULL,
    PRIMARY KEY(transport,identity)
) STRICT;
