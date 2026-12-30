use super::{Result, Storage};
use rusqlite::OptionalExtension;

#[derive(Clone, Copy)]
pub struct Stream {
    pub account_id: i64,
    pub source: &'static str,
}

impl Storage {
    pub fn advance(&self, stream: Stream, event_id: u64) -> Result<()> {
        let event_id = i64::try_from(event_id)?;
        if event_id == 0 {
            return Err("event numbering starts at one".into());
        }
        self.call(move |db| {
            let params = (stream.account_id, stream.source, event_id);
            let changed = if event_id == 1 {
                db.execute(
                    "INSERT INTO cursors(account_id,source,position) VALUES(?1,?2,?3)
                       ON CONFLICT(account_id,source) DO NOTHING",
                    params,
                )?
            } else {
                db.execute(
                    "UPDATE cursors SET position=?3
                        WHERE account_id=?1 AND source=?2 AND position=?3-1",
                    params,
                )?
            };
            if changed != 1 {
                return Err("duplicate or non-contiguous event".into());
            }
            Ok(())
        })
    }

    pub fn cursor(&self, stream: Stream) -> Result<u64> {
        self.call(move |db| {
            if db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))? < 3 {
                return Err("run byte init to upgrade the database".into());
            }
            let value = db
                .query_row(
                    "SELECT position FROM cursors WHERE account_id=?1 AND source=?2",
                    (stream.account_id, stream.source),
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .unwrap_or(0);
            Ok(u64::try_from(value)?)
        })
    }

    pub fn with_cursor_writer(mut self, work: impl FnOnce(&Storage) -> Result<()>) -> Result<()> {
        let result = work(&self);
        self.shutdown()?;
        result
    }
}
