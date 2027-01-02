use super::{Connection, ModuleCall, Result, Storage, web::WebOwner, workflows::Draft};
use byte_protocol::{abi::MAX_TEXT, host_abi as wire};
use rusqlite::{OptionalExtension, TransactionBehavior::Immediate};

const NOW: &str = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";
const GRANT: &str = "SELECT 1 FROM live_module_grants g JOIN module_pins p ON p.name=g.name
    JOIN local_modules m ON m.name=g.name JOIN module_publishers k ON k.key=p.publisher
    JOIN session s ON s.id=1 AND s.nonce=g.nonce
    WHERE p.generation=g.generation AND m.enabled=1 AND k.revoked=0";

pub struct Job {
    pub session: WebOwner,
    pub message_id: i32,
    pub name: String,
    pub generation: i64,
    pub rights: u8,
    pub args: String,
    pub event: Option<(u8, String, String)>,
}

pub struct Button {
    pub token: String,
    pub prompt: String,
    pub label: String,
}

pub struct Reply {
    pub session: WebOwner,
    pub message_id: i32,
    pub name: String,
    pub generation: i64,
    pub random_id: i64,
    pub body: String,
}

fn available(db: &Connection) -> Result<bool> {
    Ok(db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))? >= 12)
}

pub(super) fn enqueue(
    db: &Connection,
    account: i64,
    id: i32,
    prefix: char,
    text: &str,
) -> Result<()> {
    let Some(command) = text.strip_prefix(prefix) else {
        return Ok(());
    };
    let (name, args) = command.split_once(' ').unwrap_or((command, ""));
    if !crate::modules::valid_name(name) || args.len() > MAX_TEXT || !available(db)? {
        return Ok(());
    }
    db.execute(
        &format!(
            "INSERT INTO live_module_jobs(account,message_id,name,generation,args)
          SELECT ?1,?2,name,generation,?4 FROM live_module_grants WHERE name=?3 AND ?2>start_after
          AND EXISTS({GRANT} AND g.account=?1 AND g.name=?3)
          AND (SELECT count(*) FROM live_module_jobs)<128"
        ),
        (account, id, name, args),
    )?;
    Ok(())
}

impl Storage {
    pub fn set_live_module(
        &self,
        owner: WebOwner,
        name: String,
        grant: Option<(String, u8, Option<i64>)>,
    ) -> Result<()> {
        let call = match &grant {
            Some((digest, rights, bot)) => {
                let call = self
                    .local_module(name.clone())?
                    .ok_or("module is not active")?;
                if call.package().abi() != wire::VERSION
                    || call.package().digest() != *digest
                    || *rights == 0
                    || rights & !200 != 0
                    || [
                        wire::RIGHT_WORKFLOW,
                        wire::RIGHT_COPY,
                        wire::RIGHT_MEDIA_READ,
                    ]
                    .into_iter()
                    .any(|bit| rights & bit != 0 && !call.package().rights().permits(bit))
                    || (rights & wire::RIGHT_WORKFLOW != 0) != bot.is_some()
                {
                    return Err(
                        "live permission, publisher package digest, or helper binding mismatch"
                            .into(),
                    );
                }
                Some((call.generation, *rights, *bot))
            }
            None => None,
        };
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            if !owner.current(&tx)? {
                return Err("saved owner changed".into());
            }
            tx.execute("DELETE FROM live_module_grants WHERE name=?1", [&name])?;
            if let Some((generation, rights, bot)) = call {
                if !super::workflows::live(&tx, &name, generation)? {
                    return Err("module generation changed".into());
                }
                tx.execute(
                    "INSERT INTO live_module_grants(name,account,nonce,generation,rights,bot) VALUES(?1,?2,?3,?4,?5,?6)",
                    (name, owner.id, owner.nonce, generation, rights, bot),
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn live_module_current(
        &self,
        session: WebOwner,
        name: String,
        generation: i64,
        rights: u8,
    ) -> Result<bool> {
        self.call(move |db| current(db, session, &name, generation, rights))
    }

    pub fn start_live_modules(&self, account: i64, latest: i32) -> Result<bool> {
        self.call(move |db| {
            db.execute("UPDATE live_module_grants SET start_after=?2 WHERE account=?1 AND start_after IS NULL", (account, latest))?;
            Ok(db.query_row(&format!("SELECT EXISTS({GRANT} AND g.account=?1)"), [account], |r| r.get(0))?)
        })
    }

    pub fn claim_live_job(&self, account: i64) -> Result<Option<Job>> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            tx.execute(&format!("DELETE FROM live_module_grants AS x WHERE NOT EXISTS ({GRANT} AND g.name=x.name)"), [])?;
            let button = tx.query_row(&format!(
                "DELETE FROM live_module_buttons WHERE token=(
                    SELECT token FROM live_module_buttons WHERE account=?1 AND (state='pressed' OR expires<={NOW}) ORDER BY expires LIMIT 1
                 ) RETURNING message_id,name,generation,token,state,label,prompt,
                    (SELECT nonce FROM session WHERE id=1)"), [account], |r| {
                let pressed = r.get::<_, String>(4)? == "pressed";
                Ok(Job { session: WebOwner { id: account, nonce: r.get(7)? }, message_id: r.get(0)?, name: r.get(1)?, generation: r.get(2)?, rights: 0,
                    args: String::new(), event: Some((if pressed { 2 } else { 3 }, r.get(3)?, r.get(if pressed { 5 } else { 6 })?)) })
            }).optional()?;
            let mut job = match button {
                Some(job) => Some(job),
                None => tx.query_row(
                    "DELETE FROM live_module_jobs WHERE account=?1 AND message_id=(
                       SELECT min(message_id) FROM live_module_jobs WHERE account=?1)
                     RETURNING message_id,name,generation,args,
                        (SELECT nonce FROM session WHERE id=1)", [account], |r| {
                     Ok(Job { session: WebOwner { id: account, nonce: r.get(4)? }, message_id: r.get(0)?, name: r.get(1)?, generation: r.get(2)?,
                         rights: 0, args: r.get(3)?, event: None })
                    }).optional()?,
            };
            if let Some(job) = &mut job {
                job.rights = tx.query_row(
                    "SELECT rights FROM live_module_grants WHERE name=?1 AND generation=?2",
                    (&job.name, job.generation), |r| r.get(0),
                ).optional()?.unwrap_or(0);
            }
            tx.commit()?;
            Ok(job)
        })
    }

    pub fn complete_live_job(
        &self,
        account: i64,
        job: Job,
        call: ModuleCall,
        reply: String,
        button: Option<(String, Draft)>,
    ) -> Result<()> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            if call.generation != job.generation || call.package().name() != job.name
                || job.session.id != account || !current(&tx, job.session, &job.name, job.generation, job.rights)? {
                return Ok(());
            }
            if let Some((token, draft)) = button {
                let label = draft.button_label.ok_or("expected a button")?;
                if job.rights & wire::RIGHT_WORKFLOW != 0 {
                    tx.execute(
                        "INSERT INTO live_module_buttons(token,account,message_id,name,generation,bot,expires,prompt,label)
                         SELECT ?1,?2,?3,name,generation,bot,?5,?6,?7 FROM live_module_grants WHERE name=?4
                           AND (SELECT count(*) FROM live_module_buttons) < 128
                           AND (SELECT count(*) FROM live_module_buttons b WHERE b.name=?4) < 8",
                        (token, account, job.message_id, &job.name, draft.deadline, draft.body, label),
                    )?;
                }
            }
            if !reply.is_empty() {
                tx.execute(
                    "INSERT INTO live_module_replies(account,message_id,name,generation,random_id,body)
                     SELECT ?1,?2,?3,?4,random(),?5 WHERE (SELECT count(*) FROM live_module_replies)<128",
                    (account, job.message_id, &job.name, job.generation, reply),
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn claim_live_reply(&self, account: i64) -> Result<Option<Reply>> {
        self.call(move |db| Ok(db.query_row(&format!(
            "DELETE FROM live_module_replies WHERE id=(
                SELECT id FROM live_module_replies AS x WHERE account=?1 AND retry_at<={NOW}
                AND EXISTS({GRANT} AND g.name=x.name AND g.account=x.account AND g.generation=x.generation)
                ORDER BY id LIMIT 1)
             RETURNING message_id,name,generation,random_id,body,(SELECT nonce FROM session WHERE id=1)"), [account], |r| {
            Ok(Reply { session: WebOwner { id: account, nonce: r.get(5)? }, message_id: r.get(0)?, name: r.get(1)?, generation: r.get(2)?,
                random_id: r.get(3)?, body: r.get(4)? })
        }).optional()?))
    }

    pub fn live_wait(&self, helper: bool, identity: i64, seconds: u32) -> Result<()> {
        self.call(move |db| {
            db.execute(&format!(
                "INSERT INTO live_module_waits VALUES(?1,?2,{NOW}+?3*1000)
                 ON CONFLICT(transport,identity) DO UPDATE SET retry_at=max(retry_at,excluded.retry_at)"),
                (if helper { "helper" } else { "saved" }, identity, seconds),
            )?;
            Ok(())
        })
    }

    pub fn live_wait_remaining(&self, helper: bool, identity: i64) -> Result<u64> {
        self.call(move |db| {
            if !available(db)? { return Ok(0) }
            Ok(db.query_row(&format!(
                "SELECT max(0,retry_at-{NOW}) FROM live_module_waits WHERE transport=?1 AND identity=?2"),
                (if helper { "helper" } else { "saved" }, identity), |r| r.get::<_, i64>(0)
            ).optional()?.unwrap_or(0) as u64)
        })
    }

    pub fn requeue_live_reply(&self, account: i64, reply: Reply, seconds: u32) -> Result<()> {
        self.call(move |db| {
            db.execute(&format!(
                "INSERT INTO live_module_replies(account,message_id,name,generation,random_id,body,retry_at)
                 SELECT ?1,?2,?3,?4,?5,?6,{NOW}+?7*1000
                 WHERE EXISTS({GRANT} AND g.account=?1 AND g.name=?3 AND g.generation=?4 AND g.nonce=?8 AND g.account=?9)"),
                (account, reply.message_id, reply.name, reply.generation, reply.random_id, reply.body, seconds, reply.session.nonce, reply.session.id),
            )?;
            Ok(())
        })
    }

    pub fn claim_live_button(&self, owner: WebOwner, bot: i64) -> Result<Option<Button>> {
        self.call(move |db| {
            if !available(db)? || !owner.current(db)? { return Ok(None) }
            Ok(db.query_row(&format!(
                "UPDATE live_module_buttons AS x SET state='unknown' WHERE token=(
                    SELECT token FROM live_module_buttons AS b WHERE account=?1 AND bot=?2 AND state='pending'
                    AND expires>{NOW} AND retry_at<={NOW} AND EXISTS (
                        {GRANT} AND g.name=b.name AND g.account=b.account AND g.generation=b.generation AND g.bot=b.bot
                    ) ORDER BY expires LIMIT 1
                 ) RETURNING token,prompt,label"), (owner.id, bot), |r| {
                let id = r.get(0)?;
                Ok(Button { token: id, prompt: r.get(1)?, label: r.get(2)? })
            }).optional()?)
        })
    }

    pub fn live_button_result(
        &self,
        owner: WebOwner,
        bot: i64,
        token: String,
        message: Option<i64>,
        retry: Option<u32>,
    ) -> Result<()> {
        self.call(move |db| {
            if owner.current(db)? && (message.is_some_and(|id| id > 0) || retry.is_some()) {
                db.execute(&format!(
                    "UPDATE live_module_buttons AS b SET state=?4,bot_message=?5,retry_at={NOW}+?6*1000
                     WHERE account=?1 AND bot=?2 AND token=?3 AND state='unknown' AND expires>{NOW}
                       AND EXISTS({GRANT} AND g.name=b.name AND g.generation=b.generation AND g.bot=b.bot)"),
                    (owner.id, bot, token, if retry.is_some() { "pending" } else { "sent" }, message, retry.unwrap_or(0)),
                )?;
            }
            Ok(())
        })
    }

    pub fn press_live_button(
        &self,
        owner: WebOwner,
        bot: i64,
        token: String,
        message: i64,
        update: i64,
    ) -> Result<bool> {
        let offset = update
            .checked_add(1)
            .filter(|_| update >= 0)
            .ok_or("invalid helper update")?;
        self.call(move |db| {
            if !available(db)? { return Ok(false) }
            let tx = db.transaction_with_behavior(Immediate)?;
            if !owner.current(&tx)? { return Ok(false) }
            let accepted = tx.execute(&format!(
                "UPDATE live_module_buttons AS b SET state='pressed'
                 WHERE account=?1 AND bot=?2 AND token=?3 AND bot_message=?4 AND state='sent' AND expires>{NOW}
                   AND NOT EXISTS(SELECT 1 FROM helper_cursor WHERE bot=?2 AND offset>=?5)
                   AND EXISTS({GRANT} AND g.name=b.name AND g.account=b.account AND g.generation=b.generation AND g.bot=b.bot)"),
                (owner.id, bot, token, message, offset),
            )? == 1;
            if accepted {
                tx.execute("INSERT INTO helper_cursor VALUES(?1,?2)
                     ON CONFLICT(bot) DO UPDATE SET offset=excluded.offset", (bot, offset))?;
            }
            tx.commit()?;
            Ok(accepted)
        })
    }
}

fn current(
    db: &Connection,
    session: WebOwner,
    name: &str,
    generation: i64,
    rights: u8,
) -> Result<bool> {
    Ok(db.query_row(&format!(
        "SELECT EXISTS({GRANT} AND g.account=?1 AND g.name=?2 AND g.generation=?3 AND g.rights & ?4=?4 AND g.nonce=?5)"),
        (session.id, name, generation, rights, session.nonce), |r| r.get(0))?)
}
