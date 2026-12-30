CREATE TABLE saved_inbox(
    account INTEGER NOT NULL,
    source TEXT NOT NULL CHECK(source IN ('saved-history','saved-live-edit')),
    message_id INTEGER NOT NULL CHECK(message_id>0),
    revision INTEGER NOT NULL CHECK(revision>0 OR (revision=0 AND source='saved-history')),
    kind TEXT CHECK(kind IS NULL OR (kind IN ('.ping','.help','.version') AND revision=0)),
    completed_at INTEGER,
    PRIMARY KEY(account,source,message_id,revision)
) STRICT;

CREATE TABLE saved_recovery(
    account INTEGER PRIMARY KEY,
    required_id INTEGER NOT NULL CHECK(required_id>=0),
    target_id INTEGER NOT NULL CHECK(target_id>=0),
    blocked INTEGER NOT NULL CHECK(blocked IN (0,1))
) STRICT;

ALTER TABLE saved_ping ADD COLUMN completed_at INTEGER;
UPDATE saved_ping SET completed_at=unixepoch() WHERE state IN ('sent','failed');
