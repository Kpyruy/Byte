CREATE TABLE session(
    id INTEGER PRIMARY KEY CHECK(id=1),
    nonce BLOB NOT NULL CHECK(length(nonce)=24),
    ciphertext BLOB NOT NULL CHECK(length(ciphertext) BETWEEN 17 AND 1048592)
) STRICT;
