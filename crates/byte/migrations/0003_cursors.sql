CREATE TABLE cursors(
    account_id INTEGER NOT NULL,
    source TEXT NOT NULL CHECK(length(source) BETWEEN 1 AND 64),
    position INTEGER NOT NULL CHECK(position>0),
    PRIMARY KEY(account_id,source)
) STRICT;
