CREATE TABLE module_publishers (
    key BLOB PRIMARY KEY CHECK(length(key) = 32),
    revoked INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0,1))
) STRICT;

CREATE TABLE module_pins (
    name TEXT PRIMARY KEY,
    publisher BLOB NOT NULL REFERENCES module_publishers(key)
) STRICT;

CREATE TABLE local_modules (
    name TEXT PRIMARY KEY REFERENCES module_pins(name),
    staged BLOB,
    active BLOB,
    enabled INTEGER NOT NULL DEFAULT 0 CHECK(enabled IN (0,1) AND (enabled=0 OR active IS NOT NULL)),
    schema INTEGER,
    record TEXT CHECK(length(CAST(record AS BLOB)) BETWEEN 1 AND 2048),
    prior BLOB,
    prior_record TEXT CHECK(length(CAST(prior_record AS BLOB)) BETWEEN 1 AND 2048)
) STRICT;
