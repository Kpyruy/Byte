CREATE TABLE saved_stream(
    account INTEGER PRIMARY KEY,
    position INTEGER NOT NULL CHECK(position>=0)
) STRICT;
CREATE TABLE saved_ping(
    account INTEGER NOT NULL,
    message_id INTEGER NOT NULL CHECK(message_id>0),
    random_id INTEGER NOT NULL UNIQUE,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    state TEXT NOT NULL CHECK(state IN ('pending','unknown','sent','failed')),
    retry_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(account,message_id)
) STRICT;
