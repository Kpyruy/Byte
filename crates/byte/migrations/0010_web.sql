CREATE TABLE web_replay (
    scope TEXT NOT NULL,
    nonce TEXT NOT NULL,
    expires INTEGER NOT NULL,
    PRIMARY KEY (scope, nonce)
) STRICT;

CREATE TABLE helper_cursor (
    bot INTEGER PRIMARY KEY,
    offset INTEGER NOT NULL
) STRICT;

CREATE TABLE helper_callbacks (
    bot INTEGER NOT NULL,
    token TEXT NOT NULL,
    actor INTEGER NOT NULL,
    action TEXT NOT NULL,
    expires INTEGER NOT NULL,
    PRIMARY KEY (bot, token)
) STRICT;

CREATE TABLE web_errors (
    id INTEGER PRIMARY KEY,
    category TEXT NOT NULL
) STRICT;
