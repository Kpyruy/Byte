CREATE TABLE notes(
    scope TEXT NOT NULL CHECK(scope IN ('stdin','saved')),
    account INTEGER NOT NULL,
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    body TEXT NOT NULL
) STRICT;
CREATE INDEX notes_owner ON notes(scope,account,id);

CREATE TABLE dialog_acl(
    account INTEGER NOT NULL CHECK(account>0),
    peer_id INTEGER NOT NULL CHECK(peer_id>0 AND peer_id<>account),
    allowed INTEGER NOT NULL CHECK(allowed IN (0,1)),
    last_id INTEGER NOT NULL DEFAULT 0 CHECK(last_id>=0),
    PRIMARY KEY(account,peer_id)
) STRICT;

CREATE TABLE saved_command(
    account INTEGER NOT NULL,
    message_id INTEGER NOT NULL CHECK(message_id>0),
    command TEXT NOT NULL,
    PRIMARY KEY(account,message_id)
) STRICT;

CREATE TABLE saved_reply(
    account INTEGER NOT NULL,
    message_id INTEGER NOT NULL CHECK(message_id>0),
    body TEXT,
    peer_id INTEGER CHECK(peer_id>0 AND peer_id<>account),
    peer_hash INTEGER CHECK(peer_hash<>0),
    CHECK((peer_id IS NULL) = (peer_hash IS NULL)),
    PRIMARY KEY(account,message_id),
    FOREIGN KEY(account,message_id) REFERENCES saved_ping(account,message_id) ON DELETE CASCADE
) STRICT;
