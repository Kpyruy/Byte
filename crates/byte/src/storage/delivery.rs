use super::{Storage, commands};
use crate::{app::normalize, builtin, dispatch};

use byte_telegram::IncomingText;
use byte_telegram::auth::{
    Delivery, Dialog, Outcome, PAGE, RECOVERY_GAP, SavedEvent, SavedRecovery, SavedRevision,
    SendIntent,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

const DB_ERROR: &str = "cannot update the Saved Messages queue";
const QUEUE_LIMIT: i64 = 64;
const INBOX_LIMIT: i64 = 8192;
const OUTBOX_LIMIT: i64 = 8192;
const FULL: &str = "Saved Messages queue full. Check byte queue";

pub struct QueueStatus {
    pub pending: i64,
    pub uncertain: i64,
    pub rejected: i64,
    pub wait_seconds: i64,
    pub recovery_gaps: i64,
    pub inbox: i64,
}

impl Storage {
    pub fn queue_status(&self) -> super::Result<QueueStatus> {
        self.call(move |db| {
            let version = db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?;
            if version < 4 {
                return Err("run byte init to upgrade the database".into());
            }
            let (recovery_gaps, inbox) = if version >= 6 {
                (
                    db.query_row(
                        "SELECT count(*) FROM saved_recovery WHERE blocked=1",
                        [],
                        |r| r.get(0),
                    )?,
                    db.query_row(
                        "SELECT count(*) FROM saved_inbox WHERE completed_at IS NULL",
                        [],
                        |r| r.get(0),
                    )?,
                )
            } else {
                (0, 0)
            };
            Ok(db.query_row(
                "SELECT count(*) FILTER (WHERE state='pending'),
                    count(*) FILTER (WHERE state='unknown'),
                    count(*) FILTER (WHERE state='failed'),
                    coalesce(max(retry_at-unixepoch()) FILTER
                        (WHERE state='pending' AND retry_at>unixepoch()),0)
             FROM saved_ping",
                [],
                |r| {
                    Ok(QueueStatus {
                        pending: r.get(0)?,
                        uncertain: r.get(1)?,
                        rejected: r.get(2)?,
                        wait_seconds: r.get(3)?,
                        recovery_gaps,
                        inbox,
                    })
                },
            )?)
        })
    }
}

impl Delivery for Storage {
    fn start(&self, account: i64, latest: i32) -> Result<i32, &'static str> {
        self.call(move |db| {
            db.execute(
                "INSERT INTO saved_stream VALUES(?1,?2) ON CONFLICT DO NOTHING",
                (account, latest),
            )
            .map_err(|_| DB_ERROR)?;
            db.query_row(
                "SELECT position FROM saved_stream WHERE account=?1",
                [account],
                |r| r.get(0),
            )
            .map_err(|_| DB_ERROR)
        })
    }

    fn recovery(&self, account: i64) -> Result<SavedRecovery, &'static str> {
        self.call(move |db| recovery(db, account).map_err(|_| DB_ERROR))
    }

    fn require(&self, account: i64, id: i32, blocked: bool) -> Result<(), &'static str> {
        self.call(move |db| {
            db.execute(
                "INSERT INTO saved_recovery VALUES(?1,?2,0,?3)
                 ON CONFLICT(account) DO UPDATE SET
                    required_id=CASE WHEN required_id=0 THEN excluded.required_id ELSE required_id END,
                    blocked=max(blocked,excluded.blocked)",
                (account, id, blocked),
            )
            .map(|_| ())
            .map_err(|_| DB_ERROR)
        })
    }

    fn observe(&self, account: i64, target: i32) -> Result<(), &'static str> {
        self.call(move |db| {
            db.execute(
                "INSERT INTO saved_recovery VALUES(?1,0,?2,0)
                 ON CONFLICT(account) DO UPDATE SET target_id=excluded.target_id
                 WHERE target_id=0",
                (account, target),
            )
            .map(|_| ())
            .map_err(|_| DB_ERROR)
        })
    }

    fn edit(&self, account: i64, id: i32, pts: i32) -> Result<(), &'static str> {
        if id <= 0 || pts <= 0 {
            return Err("invalid Saved Messages edit");
        }
        self.call(move |db| {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| DB_ERROR)?;
            unblocked(&tx, account)?;
            cleanup(&tx, account).map_err(|_| DB_ERROR)?;
            tx.execute(
                "INSERT INTO saved_inbox(account,source,message_id,revision,completed_at)
                 VALUES(?1,'saved-live-edit',?2,?3,unixepoch())
                 ON CONFLICT(account,source,message_id,revision) DO NOTHING",
                (account, id, pts),
            )
            .map_err(|_| DB_ERROR)?;
            if make_room(&tx, "saved_inbox", INBOX_LIMIT).map_err(|_| DB_ERROR)? > INBOX_LIMIT {
                return Err(FULL);
            }
            tx.commit().map_err(|_| DB_ERROR)
        })
    }

    fn ingest(
        &self,
        account: i64,
        previous: i32,
        events: &[SavedEvent],
        repair: bool,
        latest: i32,
    ) -> Result<(), &'static str> {
        if events.len() > PAGE as usize
            || events.first().is_some_and(|event| event.id <= previous)
            || events.windows(2).any(|p| p[0].id >= p[1].id)
        {
            return Err("invalid Saved Messages block");
        }
        let events = events.to_vec();
        self.call(move |db| {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| DB_ERROR)?;
            let state = recovery(&tx, account).map_err(|_| DB_ERROR)?;
            if state.blocked && !repair {
                return Err(RECOVERY_GAP);
            }
            let current = position(&tx, account).map_err(|_| DB_ERROR)?;
            let end = events.last().map_or(previous, |event| event.id);
            if current != previous {
                return Err("stale Saved Messages position");
            }
            let anchors = [state.required_id, state.target_id, latest];
            if anchors.into_iter().any(|id| {
                id > previous
                    && (events.is_empty() || (id <= end && !events.iter().any(|e| e.id == id)))
            }) {
                return Err(RECOVERY_GAP);
            }
            cleanup(&tx, account).map_err(|_| DB_ERROR)?;
            let config = commands::settings(&tx).map_err(|_| DB_ERROR)?;
            for event in events {
                if insert_event(&tx, account, &event).map_err(|_| DB_ERROR)?
                    && event.revision == SavedRevision::New
                    && let Some(text) = event.input
                {
                    if !repair {
                        super::live_modules::enqueue(&tx, account, event.id, config.prefix, &text)
                            .map_err(|_| DB_ERROR)?;
                    }
                    let input = commands::saved_input(account, event.id, text);
                    if let Some((command, _)) = commands::authorized(&input, account, config, false)
                    {
                        tx.execute(
                            "INSERT INTO saved_command SELECT ?1,?2,?3 WHERE NOT EXISTS (
                               SELECT 1 FROM saved_ping WHERE account=?1 AND message_id=?2
                             )",
                            (account, event.id, command),
                        )
                        .map_err(|_| DB_ERROR)?;
                    }
                }
            }
            if make_room(&tx, "saved_inbox", INBOX_LIMIT).map_err(|_| DB_ERROR)? > INBOX_LIMIT {
                return Err(FULL);
            }
            if end != previous
                && tx
                    .execute(
                        "UPDATE saved_stream SET position=?2 WHERE account=?1",
                        (account, end),
                    )
                    .map_err(|_| DB_ERROR)?
                    != 1
            {
                return Err("missing Saved Messages position");
            }
            // Only replace an outstanding history bound once this page proves it.
            tx.execute(
                "UPDATE saved_recovery SET
                 blocked=CASE WHEN max(required_id,target_id,?3)<=?2 THEN 0 ELSE blocked END,
                 target_id=CASE WHEN target_id>?2 THEN target_id WHEN ?3>?2 THEN ?3 ELSE 0 END,
                 required_id=CASE WHEN required_id<=?2 THEN 0 ELSE required_id END
                 WHERE account=?1",
                (account, end, latest),
            )
            .map_err(|_| DB_ERROR)?;
            tx.commit().map_err(|_| DB_ERROR)
        })
    }

    fn once(&self, account: i64, event: SavedEvent) -> Result<(), &'static str> {
        if event.revision != SavedRevision::New || event.command != Some(".ping") {
            return Err("invalid one-shot event");
        }
        self.call(move |db| {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| DB_ERROR)?;
            unblocked(&tx, account)?;
            let previous = position(&tx, account).map_err(|_| DB_ERROR)?;
            if event.id <= previous {
                return Err("no pong sent. That command was already processed");
            }
            cleanup(&tx, account).map_err(|_| DB_ERROR)?;
            insert_event(&tx, account, &event).map_err(|_| DB_ERROR)?;
            if make_room(&tx, "saved_inbox", INBOX_LIMIT).map_err(|_| DB_ERROR)? > INBOX_LIMIT {
                return Err(FULL);
            }
            process_events(&tx, account, Some(event.id))?;
            tx.commit().map_err(|_| DB_ERROR)
        })
    }

    fn dialog_allowed(&self, account: i64, peer: i64) -> Result<bool, &'static str> {
        self.call(move |db| {
            db.query_row(
            "SELECT EXISTS(SELECT 1 FROM dialog_acl WHERE account=?1 AND peer_id=?2 AND allowed=1)",
            (account, peer), |r| r.get(0),
        ).map_err(|_| DB_ERROR)
        })
    }

    fn dialog(
        &self,
        account: i64,
        peer: Dialog,
        input: IncomingText,
    ) -> Result<bool, &'static str> {
        if input.chat_id != peer.id || peer.id <= 0 || peer.id == account || peer.access_hash == 0 {
            return Ok(false);
        }
        let id = i32::try_from(input.event_id).map_err(|_| DB_ERROR)?;
        let input = normalize(input);
        self.call(move |db| {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| DB_ERROR)?;
            unblocked(&tx, account)?;
            let allowed = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM dialog_acl
                   WHERE account=?1 AND peer_id=?2 AND allowed=1 AND last_id<?3)",
                    (account, peer.id, id),
                    |r| r.get(0),
                )
                .map_err(|_| DB_ERROR)?;
            let config = commands::settings(&tx).map_err(|_| DB_ERROR)?;
            let Some((_, command)) = commands::authorized(&input, account, config, allowed) else {
                return Ok(false);
            };
            let body = builtin::basic(command, config, false).ok_or(DB_ERROR)?;
            cleanup(&tx, account).map_err(|_| DB_ERROR)?;
            if available(&tx, account, 1)? == 0 {
                return Err(FULL);
            }
            if tx
                .execute(
                    "INSERT INTO saved_ping(account,message_id,random_id,state)
                 VALUES(?1,?2,random(),'pending') ON CONFLICT(account,message_id) DO NOTHING",
                    (account, id),
                )
                .map_err(|_| DB_ERROR)?
                == 0
            {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO saved_reply(account,message_id,body,peer_id,peer_hash)
                 VALUES(?1,?2,?3,?4,?5)",
                (account, id, body, peer.id, peer.access_hash),
            )
            .map_err(|_| DB_ERROR)?;
            tx.execute(
                "UPDATE dialog_acl SET last_id=?3 WHERE account=?1 AND peer_id=?2",
                (account, peer.id, id),
            )
            .map_err(|_| DB_ERROR)?;
            tx.commit().map_err(|_| DB_ERROR)?;
            Ok(true)
        })
    }

    fn process(&self, account: i64) -> Result<(), &'static str> {
        self.call(move |db| {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| DB_ERROR)?;
            unblocked(&tx, account)?;
            cleanup(&tx, account).map_err(|_| DB_ERROR)?;
            process_events(&tx, account, None)?;
            tx.commit().map_err(|_| DB_ERROR)
        })
    }

    fn pending(&self, account: i64) -> Result<Vec<i32>, &'static str> {
        self.call(move |db| {
            unblocked(db, account)?;
            let mut stmt = db
                .prepare(
                    "SELECT message_id FROM saved_ping WHERE account=?1 AND state='pending'
             ORDER BY message_id LIMIT 64",
                )
                .map_err(|_| DB_ERROR)?;
            stmt.query_map([account], |r| r.get(0))
                .map_err(|_| DB_ERROR)?
                .collect::<rusqlite::Result<_>>()
                .map_err(|_| DB_ERROR)
        })
    }

    fn claim(&self, account: i64, id: i32) -> Result<Option<SendIntent>, &'static str> {
        self.call(move |db| {
            // A crash from here until confirmation leaves an uncertain send, never a blind retry.
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| DB_ERROR)?;
            unblocked(&tx, account)?;
            let remaining: i64 = tx
                .query_row(
                    "SELECT coalesce(max(retry_at)-unixepoch(),0) FROM saved_ping
            WHERE account=?1 AND state='pending'",
                    [account],
                    |r| r.get(0),
                )
                .map_err(|_| DB_ERROR)?;
            if remaining > 0 {
                eprintln!("Telegram · Reply send paused for {remaining}s.");
                return Err("Telegram wait still active. Retry listen later");
            }
            let claimed = tx
                .query_row(
                    &format!("UPDATE saved_ping AS p SET state='unknown'
            WHERE account=?1 AND message_id=?2 AND state='pending'
              AND NOT EXISTS ({REVOKED_DIALOG})
            RETURNING random_id,kind"),
                    (account, id),
                    |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(|_| DB_ERROR)?;
            let result = claimed.map(|(random_id, name)| {
                let delivery = tx.query_row(
                    "SELECT body,peer_id,peer_hash FROM saved_reply WHERE account=?1 AND message_id=?2",
                    (account, id), |r| Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<i64>>(1)?.zip(r.get::<_, Option<i64>>(2)?),
                    )),
                ).optional().map_err(|_| DB_ERROR)?;
                let (text, peer) = match delivery {
                    Some((text, peer)) => (
                        text, peer.map(|(id, access_hash)| Dialog { id, access_hash })
                    ),
                    None => (builtin::reply(&name).ok_or("unsupported saved reply")?.into(), None),
                };
                Ok::<_, &'static str>(SendIntent { random_id, text, peer })
            }).transpose()?;
            tx.commit().map_err(|_| DB_ERROR)?;
            Ok(result)
        })
    }

    fn confirm(&self, account: i64, id: i32, text: &str) -> Result<bool, &'static str> {
        let kind = builtin::kind(text);
        let text = text.to_owned();
        self.call(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| DB_ERROR)?;
            let changed = tx.execute(
                "UPDATE saved_ping AS p SET state='sent',completed_at=unixepoch()
                 WHERE account=?1 AND message_id=?2 AND state='unknown' AND (
                    EXISTS(SELECT 1 FROM saved_reply r WHERE r.account=p.account AND r.message_id=p.message_id
                        AND r.body=?3 AND r.peer_id IS NULL)
                    OR (kind=?4 AND NOT EXISTS(SELECT 1 FROM saved_reply r
                        WHERE r.account=p.account AND r.message_id=p.message_id))
                 )",
                (account, id, text, kind),
            ).map_err(|_| DB_ERROR)? == 1;
            if changed {
                clear_body(&tx, account, id).map_err(|_| DB_ERROR)?;
            }
            tx.commit().map_err(|_| DB_ERROR)?;
            Ok(changed)
        })
    }

    fn finish(&self, account: i64, id: i32, outcome: Outcome) -> Result<(), &'static str> {
        self.call(move |db| {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| DB_ERROR)?;
            let (state, delay) = match outcome {
                Outcome::Sent => ("sent", 0),
                Outcome::Rejected => ("failed", 0),
                Outcome::Wait(seconds) => {
                    let revoked: bool = tx
                        .query_row(
                            &format!(
                                "SELECT EXISTS(SELECT 1 FROM saved_ping p
                         WHERE p.account=?1 AND p.message_id=?2 AND EXISTS ({REVOKED_DIALOG}))"
                            ),
                            (account, id),
                            |row| row.get(0),
                        )
                        .map_err(|_| DB_ERROR)?;
                    if revoked {
                        ("failed", 0)
                    } else {
                        ("pending", seconds)
                    }
                }
            };
            let changed = tx
                .execute(
                    "UPDATE saved_ping SET state=?3,retry_at=unixepoch()+?4,
                completed_at=CASE WHEN ?3='pending' THEN NULL ELSE unixepoch() END
            WHERE account=?1 AND message_id=?2 AND state='unknown'",
                    (account, id, state, delay),
                )
                .map_err(|_| DB_ERROR)?;
            if changed != 1 {
                return Err("missing send claim");
            }
            if state != "pending" {
                clear_body(&tx, account, id).map_err(|_| DB_ERROR)?;
            }
            tx.commit().map_err(|_| DB_ERROR)
        })
    }
}

fn clear_body(db: &Connection, account: i64, id: i32) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE saved_reply SET body=NULL WHERE account=?1 AND message_id=?2",
        (account, id),
    )?;
    Ok(())
}

fn position(db: &Connection, account: i64) -> rusqlite::Result<i32> {
    Ok(db
        .query_row(
            "SELECT position FROM saved_stream WHERE account=?1",
            [account],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn recovery(db: &Connection, account: i64) -> rusqlite::Result<SavedRecovery> {
    Ok(db
        .query_row(
            "SELECT required_id,target_id,blocked FROM saved_recovery WHERE account=?1",
            [account],
            |r| {
                Ok(SavedRecovery {
                    required_id: r.get(0)?,
                    target_id: r.get(1)?,
                    blocked: r.get(2)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

fn unblocked(db: &Connection, account: i64) -> Result<(), &'static str> {
    if recovery(db, account).map_err(|_| DB_ERROR)?.blocked {
        return Err(RECOVERY_GAP);
    }
    Ok(())
}

const REVOKED_DIALOG: &str =
    "SELECT 1 FROM saved_reply r WHERE r.account=p.account AND r.message_id=p.message_id
     AND r.peer_id IS NOT NULL AND NOT EXISTS (
         SELECT 1 FROM dialog_acl acl WHERE acl.account=r.account AND acl.peer_id=r.peer_id
         AND acl.allowed=1)";

fn cleanup(db: &Connection, account: i64) -> rusqlite::Result<()> {
    for table in ["saved_inbox", "saved_ping"] {
        let checkpoint = checkpoint(table);
        db.execute(
            &format!(
                "DELETE FROM {table} AS item WHERE item.account=?1
                 AND item.completed_at<unixepoch()-604800 AND ({checkpoint}) AND {PURGEABLE}"
            ),
            [account],
        )?;
    }
    Ok(())
}

const PURGEABLE: &str =
    "NOT EXISTS (SELECT 1 FROM saved_inbox event WHERE event.account=item.account
                 AND event.source='saved-history' AND event.message_id=item.message_id
                 AND event.completed_at IS NULL)";

fn checkpoint(table: &str) -> &'static str {
    if table == "saved_ping" {
        "CASE WHEN EXISTS (SELECT 1 FROM saved_reply r WHERE r.account=item.account
                           AND r.message_id=item.message_id AND r.peer_id IS NOT NULL)
           THEN EXISTS (SELECT 1 FROM saved_reply r JOIN dialog_acl acl USING(account,peer_id)
                        WHERE r.account=item.account AND r.message_id=item.message_id
                        AND item.message_id<=acl.last_id)
           ELSE item.message_id<=(SELECT position FROM saved_stream WHERE account=item.account)
         END"
    } else {
        "item.message_id<=(SELECT position FROM saved_stream WHERE account=item.account)"
    }
}

fn make_room(db: &Connection, table: &str, limit: i64) -> rusqlite::Result<i64> {
    let count = db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
        r.get::<_, i64>(0)
    })?;
    if count > limit {
        let checkpoint = checkpoint(table);
        db.execute(
            &format!(
                "DELETE FROM {table} WHERE rowid IN (
                SELECT item.rowid FROM {table} item
                WHERE item.completed_at IS NOT NULL AND ({checkpoint}) AND {PURGEABLE}
                ORDER BY item.completed_at, item.rowid LIMIT ?1)"
            ),
            [count - limit],
        )?;
    }
    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
}

fn insert_event(db: &Connection, account: i64, event: &SavedEvent) -> rusqlite::Result<bool> {
    let revision = match event.revision {
        SavedRevision::New => 0,
        SavedRevision::Edit(value) if value > 0 => value,
        SavedRevision::Edit(_) => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(db.execute(
        "INSERT INTO saved_inbox(account,source,message_id,revision,kind)
         VALUES(?1,'saved-history',?2,?3,?4)
         ON CONFLICT(account,source,message_id,revision) DO NOTHING",
        (account, event.id, revision, event.command),
    )? == 1)
}

fn available(db: &Connection, account: i64, needed: i64) -> Result<i64, &'static str> {
    let mut available = QUEUE_LIMIT
        - db.query_row(
            "SELECT count(*) FROM saved_ping WHERE account=?1 AND state='pending'",
            [account],
            |r| r.get::<_, i64>(0),
        )
        .map_err(|_| DB_ERROR)?;
    available = available.clamp(0, QUEUE_LIMIT).min(needed);
    if available > 0 {
        let count = make_room(db, "saved_ping", OUTBOX_LIMIT - available).map_err(|_| DB_ERROR)?;
        available = available.min((OUTBOX_LIMIT - count).max(0));
    }
    Ok(available)
}

fn process_events(db: &Connection, account: i64, only: Option<i32>) -> Result<(), &'static str> {
    const READY: &str = "FROM saved_inbox event LEFT JOIN saved_command cmd
          ON cmd.account=event.account AND cmd.message_id=event.message_id
        WHERE event.account=?1 AND (?2 IS NULL OR event.message_id=?2)
          AND event.source='saved-history' AND event.revision=0 AND event.completed_at IS NULL
          AND (event.kind IS NOT NULL OR cmd.command IS NOT NULL)
          AND NOT EXISTS (SELECT 1 FROM saved_ping p
                        WHERE p.account=event.account AND p.message_id=event.message_id)";
    let needed = db
        .query_row(&format!("SELECT count(*) {READY}"), (account, only), |r| {
            r.get(0)
        })
        .map_err(|_| DB_ERROR)?;
    let available = available(db, account, needed)?;
    let mut ready = db.prepare(
        &format!("SELECT event.message_id,event.kind,cmd.command {READY} ORDER BY event.message_id LIMIT ?3")
    ).map_err(|_| DB_ERROR)?;
    let rows = ready
        .query_map((account, only, available), |r| {
            Ok((
                r.get::<_, i32>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|_| DB_ERROR)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| DB_ERROR)?;
    let config = commands::settings(db).map_err(|_| DB_ERROR)?;
    for (id, kind, command) in rows {
        let body = command
            .as_deref()
            .map(|command| {
                let command = dispatch::parse(command).ok_or(DB_ERROR)?;
                commands::execute(db, "saved", account, command, config).map_err(|_| DB_ERROR)
            })
            .transpose()?;
        db.execute(
            "INSERT INTO saved_ping(account,message_id,random_id,state,kind)
             VALUES(?1,?2,random(),'pending',coalesce(?3,'.ping'))",
            (account, id, kind),
        )
        .map_err(|_| DB_ERROR)?;
        if let Some(body) = body {
            db.execute(
                "INSERT INTO saved_reply(account,message_id,body) VALUES(?1,?2,?3)",
                (account, id, body),
            )
            .map_err(|_| DB_ERROR)?;
            db.execute(
                "DELETE FROM saved_command WHERE account=?1 AND message_id=?2",
                (account, id),
            )
            .map_err(|_| DB_ERROR)?;
        }
    }
    db.execute(
        "UPDATE saved_inbox AS e SET completed_at=unixepoch()
         WHERE account=?1 AND source='saved-history' AND (?2 IS NULL OR message_id=?2) AND completed_at IS NULL
           AND ((kind IS NULL AND (revision<>0 OR NOT EXISTS (SELECT 1 FROM saved_command c
                     WHERE c.account=e.account AND c.message_id=e.message_id)))
                 OR EXISTS (SELECT 1 FROM saved_ping p
                     WHERE p.account=e.account AND p.message_id=e.message_id))",
        (account, only),
    ).map_err(|_| DB_ERROR)?;
    if available == 0
        && needed > 0
        && (only.is_some()
            || !db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM saved_ping WHERE account=?1 AND state='pending')",
                    [account],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(|_| DB_ERROR)?)
    {
        return Err(FULL);
    }
    Ok(())
}
