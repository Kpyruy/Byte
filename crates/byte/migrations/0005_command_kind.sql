ALTER TABLE saved_ping ADD COLUMN kind TEXT NOT NULL DEFAULT '.ping'
    CHECK(kind IN ('.ping','.help','.version'));
