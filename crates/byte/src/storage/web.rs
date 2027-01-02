use super::{
    Connection, Result, SessionKey, Storage, commands::command_key, installed_modules::checked,
};
use rusqlite::{OptionalExtension, TransactionBehavior::Immediate};
use serde::Serialize;

#[derive(Serialize)]
pub struct WebModule {
    name: String,
    version: u32,
    status: &'static str,
    permissions: Vec<&'static str>,
}

fn claim(db: &Connection, scope: &str, nonce: &str, now: i64, expires: i64) -> Result<bool> {
    db.execute("DELETE FROM web_replay WHERE expires<=?1", [now])?;
    if expires <= now {
        return Ok(false);
    }
    Ok(db.execute(
        "INSERT INTO web_replay(scope,nonce,expires)
         SELECT ?1,?2,?3 WHERE (SELECT count(*) FROM web_replay) < 4096
         ON CONFLICT DO NOTHING",
        (scope, nonce, expires),
    )? == 1)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WebOwner {
    pub id: i64,
    pub(super) nonce: [u8; 24],
}

impl WebOwner {
    pub(super) fn current(self, db: &Connection) -> Result<bool> {
        Ok(db
            .query_row("SELECT nonce FROM session WHERE id=1", [], |row| {
                row.get::<_, [u8; 24]>(0)
            })
            .optional()?
            .is_some_and(|nonce| nonce == self.nonce))
    }
}

impl Storage {
    pub fn web_owner(&self, key: &SessionKey) -> Result<WebOwner> {
        let key = key.clone();
        self.call(move |db| {
            let tx = db.transaction()?;
            let bytes = super::session::read(&tx, &key)?.ok_or("no saved owner session")?;
            let id = byte_telegram::auth::saved_owner(&bytes)?;
            let nonce =
                tx.query_row("SELECT nonce FROM session WHERE id=1", [], |row| row.get(0))?;
            Ok(WebOwner { id, nonce })
        })
    }

    pub fn web_owner_current(&self, owner: WebOwner) -> Result<bool> {
        self.call(move |db| owner.current(db))
    }

    pub fn claim_web_ticket(
        &self,
        owner: WebOwner,
        nonce: String,
        now: i64,
        expires: i64,
    ) -> Result<bool> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            let changed = owner.current(&tx)? && claim(&tx, "init", &nonce, now, expires)?;
            tx.commit()?;
            Ok(changed)
        })
    }

    pub fn apply_web_settings(
        &self,
        owner: WebOwner,
        settings: (String, String),
        nonce: String,
        now: i64,
        expires: i64,
    ) -> Result<bool> {
        let (prefix, language) = settings;
        let prefix_key = command_key("prefix", &prefix)?;
        let language_key = command_key("language", &language)?;
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            if !owner.current(&tx)? || !claim(&tx, "settings", &nonce, now, expires)? {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO settings(key,value) VALUES (?1,?2), (?3,?4)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                (prefix_key, prefix, language_key, language),
            )?;
            tx.commit()?;
            Ok(true)
        })
    }

    pub fn web_modules(&self) -> Result<Vec<WebModule>> {
        self.call(|db| {
            let mut query = db.prepare(
                "SELECT name,active,enabled,revoked FROM local_modules
                JOIN module_pins USING(name) JOIN module_publishers ON key=publisher
                WHERE active IS NOT NULL ORDER BY name LIMIT 64",
            )?;
            let mut rows = query.query([])?;
            let mut modules = Vec::new();
            while let Some(row) = rows.next()? {
                let name: String = row.get(0)?;
                let package = checked(row.get(1)?, &name)?;
                let enabled: bool = row.get(2)?;
                let revoked: bool = row.get(3)?;
                modules.push(WebModule {
                    name,
                    version: package.version(),
                    status: if revoked {
                        "revoked"
                    } else if enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    permissions: package.rights().names(),
                });
            }
            Ok(modules)
        })
    }

    pub fn web_errors(&self) -> Result<Vec<String>> {
        self.call(|db| {
            let mut query =
                db.prepare("SELECT category FROM web_errors ORDER BY id DESC LIMIT 8")?;
            Ok(query
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn log_web_error(&self, category: &'static str) -> Result<()> {
        self.call(move |db| {
            if db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))? < 10 {
                return Ok(());
            }
            let tx = db.transaction_with_behavior(Immediate)?;
            tx.execute("INSERT INTO web_errors(category) VALUES (?1)", [category])?;
            tx.execute(
                "DELETE FROM web_errors WHERE id NOT IN
                (SELECT id FROM web_errors ORDER BY id DESC LIMIT 8)",
                [],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn helper_offset(&self, bot: i64) -> Result<i64> {
        self.call(move |db| {
            Ok(db
                .query_row(
                    "SELECT offset FROM helper_cursor WHERE bot=?1",
                    [bot],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or(0))
        })
    }

    pub fn helper_advance(&self, bot: i64, id: i64) -> Result<bool> {
        let offset = id
            .checked_add(1)
            .filter(|_| id >= 0)
            .ok_or("invalid helper update")?;
        self.call(move |db| {
            Ok(db.execute(
                "INSERT INTO helper_cursor(bot,offset) VALUES(?1,?2)
             ON CONFLICT(bot) DO UPDATE SET offset=excluded.offset WHERE offset<excluded.offset",
                (bot, offset),
            )? == 1)
        })
    }

    pub fn issue_callback(
        &self,
        bot: i64,
        token: String,
        actor: i64,
        now: i64,
        expires: i64,
    ) -> Result<bool> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            tx.execute("DELETE FROM helper_callbacks WHERE expires<=?1", [now])?;
            let changed = tx.execute(
                "INSERT INTO helper_callbacks(bot,token,actor,action,expires)
                 SELECT ?1,?2,?3,'status',?4 WHERE (SELECT count(*) FROM helper_callbacks) < 128",
                (bot, token, actor, expires),
            )? == 1;
            tx.commit()?;
            Ok(changed)
        })
    }

    pub fn bind_status_message(
        &self,
        bot: i64,
        nonce: String,
        actor: i64,
        message: i64,
    ) -> Result<bool> {
        self.call(move |db| {
            Ok(db.execute(
                "UPDATE helper_callbacks SET action=?4 WHERE bot=?1 AND token=?2 AND actor=?3
                 AND action='status'",
                (bot, nonce, actor, format!("status:{message}")),
            )? == 1)
        })
    }

    pub fn take_callback(
        &self,
        bot: i64,
        token: String,
        owner: WebOwner,
        message: i64,
        now: i64,
    ) -> Result<bool> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            let claimed = owner.current(&tx)?
                && tx.execute(
                    "DELETE FROM helper_callbacks WHERE bot=?1 AND token=?2 AND actor=?3
                 AND expires>?4 AND action=?5",
                    (bot, token, owner.id, now, format!("status:{message}")),
                )? == 1;
            tx.commit()?;
            Ok(claimed)
        })
    }
}
