use super::{Result, Storage, Stream, cursor::advance};
use crate::{
    app::{Owner, normalize},
    builtin::{self, Settings},
    dispatch::{self, Command},
};
use byte_telegram::{IncomingText, Origin, fake};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

pub(super) fn settings(db: &Connection) -> Result<Settings> {
    let get = |key| -> rusqlite::Result<Option<String>> {
        db.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
            r.get(0)
        })
        .optional()
    };
    let prefix = match get("command-prefix")?.as_deref().unwrap_or(".") {
        "." => '.',
        "!" => '!',
        "/" => '/',
        _ => return Err("invalid stored command prefix".into()),
    };
    let ukrainian = match get("command-language")?.as_deref().unwrap_or("en") {
        "en" => false,
        "uk" => true,
        _ => return Err("invalid stored command language".into()),
    };
    Ok(Settings { prefix, ukrainian })
}

pub(super) fn command_key(name: &str, value: &str) -> Result<&'static str> {
    Ok(match (name, value) {
        ("prefix", "." | "!" | "/") => "command-prefix",
        ("language", "en" | "uk") => "command-language",
        _ => return Err("expected prefix . ! / or language en uk".into()),
    })
}

impl Storage {
    pub fn command_settings(&self) -> Result<(char, &'static str)> {
        self.call(|db| {
            let config = settings(db)?;
            Ok((config.prefix, config.text("en", "uk")))
        })
    }

    pub fn set_command_setting(&self, name: &str, value: &str) -> Result<()> {
        let key = command_key(name, value)?;
        self.set(key, value)
    }

    pub fn set_dialog_access(&self, account: i64, peer: i64, allowed: bool) -> Result<()> {
        if account <= 0 || peer <= 0 || peer == account {
            return Err("expected another private Telegram user".into());
        }
        self.call(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO dialog_acl(account,peer_id,allowed) VALUES(?1,?2,?3)
                 ON CONFLICT(account,peer_id) DO UPDATE SET allowed=excluded.allowed",
                (account, peer, allowed),
            )?;
            if !allowed {
                tx.execute(
                    "UPDATE saved_ping AS p SET state='failed',completed_at=unixepoch()
                     WHERE account=?1 AND state='pending' AND EXISTS (
                         SELECT 1 FROM saved_reply r WHERE r.account=p.account
                         AND r.message_id=p.message_id AND r.peer_id=?2
                     )",
                    (account, peer),
                )?;
                tx.execute(
                    "UPDATE saved_reply AS r SET body=NULL WHERE account=?1 AND peer_id=?2 AND EXISTS (
                         SELECT 1 FROM saved_ping p WHERE p.account=r.account
                         AND p.message_id=r.message_id AND p.state='failed'
                     )",
                    (account, peer),
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn apply_stdin(&self, id: u64, text: String) -> Result<Option<String>> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let stream = Stream {
                account_id: fake::ACCOUNT_ID,
                source: "stdin",
            };
            advance(&tx, stream, id)?;
            let config = settings(&tx)?;
            let input = normalize(fake::incoming(text));
            let owner = Owner {
                account_id: fake::ACCOUNT_ID,
                author_id: fake::OWNER_ID,
            };
            let reply = dispatch::route(&owner, &input, config.prefix, fake::CHAT_ID, false)
                .map(|(_, command)| execute(&tx, "stdin", stream.account_id, command, config))
                .transpose()?;
            tx.commit()?;
            Ok(reply)
        })
    }
}

pub(super) fn authorized<'a>(
    input: &'a byte_protocol::v1::Message,
    owner: i64,
    config: Settings,
    allowed: bool,
) -> Option<(&'a str, Command<'a>)> {
    dispatch::route(
        &Owner {
            account_id: owner,
            author_id: owner,
        },
        input,
        config.prefix,
        owner,
        allowed,
    )
}

pub(super) fn saved_input(owner: i64, id: i32, text: String) -> byte_protocol::v1::Message {
    normalize(IncomingText {
        account_id: owner,
        author_id: owner,
        chat_id: owner,
        origin: Origin::User,
        event_id: id as u64,
        text,
    })
}

pub(super) fn execute(
    db: &Connection,
    scope: &str,
    account: i64,
    command: Command<'_>,
    config: Settings,
) -> Result<String> {
    if let Some(reply) = builtin::basic(command, config, true) {
        return Ok(reply);
    }
    let missing = config.text("No matching note.", "Нотатку не знайдено.");
    Ok(match command {
        Command::Add(body) => {
            let id: Option<i64> = db.query_row(
                "INSERT INTO notes(scope,account,body)
                 SELECT ?1,?2,?3 WHERE (SELECT count(*) FROM notes WHERE scope=?1 AND account=?2)<1024
                 RETURNING id",
                (scope, account, body), |r| r.get(0)
            ).optional()?;
            match id {
                Some(id) => format!("{} {id}", config.text("Note added", "Нотатку додано")),
                None => config
                    .text("Note limit reached.", "Досягнуто ліміту нотаток.")
                    .into(),
            }
        }
        Command::Find(query) => {
            let mut stmt = db.prepare(
                "SELECT id FROM notes WHERE scope=?1 AND account=?2 AND instr(body,?3)>0
                 ORDER BY id LIMIT 20",
            )?;
            let ids = stmt
                .query_map((scope, account, query), |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if ids.is_empty() {
                missing.into()
            } else {
                let ids: Vec<_> = ids.into_iter().map(|id| id.to_string()).collect();
                format!("{} {}", config.text("Notes", "Нотатки"), ids.join(", "))
            }
        }
        Command::Read(id) => {
            match db
                .query_row(
                    "SELECT body FROM notes WHERE scope=?1 AND account=?2 AND id=?3",
                    (scope, account, id),
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                Some(body) => format!("{} {id}\n{body}", config.text("Note", "Нотатка")),
                None => missing.into(),
            }
        }
        Command::Delete(id) => {
            if db.execute(
                "DELETE FROM notes WHERE scope=?1 AND account=?2 AND id=?3",
                (scope, account, id),
            )? == 1
            {
                config.text("Note deleted.", "Нотатку видалено.").into()
            } else {
                missing.into()
            }
        }
        Command::Queue => {
            let (pending, unknown, failed): (i64, i64, i64) = db.query_row(
                "SELECT count(*) FILTER(WHERE state='pending'),
                        count(*) FILTER(WHERE state='unknown'),
                        count(*) FILTER(WHERE state='failed')
                 FROM saved_ping WHERE account=?1 AND ?2='saved'",
                (account, scope),
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let title = config.text(
                "Pending / unconfirmed / rejected",
                "Очікують / непідтверджені / відхилені",
            );
            format!("{title} — {pending} / {unknown} / {failed}")
        }
        Command::Ping | Command::Help | Command::Version => unreachable!(),
    })
}
