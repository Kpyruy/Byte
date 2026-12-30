use super::{ModuleCall, Result, Storage, Stream, cursor::advance};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ACCOUNT: i64 = byte_telegram::fake::ACCOUNT_ID;
const CHAT: i64 = byte_telegram::fake::CHAT_ID;
pub const MAX_RESPONSE: usize = 2048;

#[derive(Debug)]
pub struct Full;
impl std::fmt::Display for Full {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("workflow limit reached")
    }
}
impl std::error::Error for Full {}

pub struct Draft {
    deadline: i64,
    dialog: bool,
    body: String,
}

impl Draft {
    pub fn new(dialog: bool, delay: Duration, body: String) -> Result<Self> {
        if delay.is_zero()
            || delay > Duration::from_secs(30 * 24 * 3600)
            || !(1..=2048).contains(&body.len())
            || body.chars().any(char::is_control)
        {
            return Err("invalid workflow deadline or body".into());
        }
        Ok(Self {
            deadline: now()? + i64::try_from(delay.as_millis())?,
            dialog,
            body,
        })
    }
}

pub enum Wake {
    Send {
        id: String,
        body: String,
        module: String,
        generation: i64,
        version: u32,
    },
    Resume {
        id: String,
        module: String,
        generation: i64,
        version: u32,
        kind: u8,
        body: String,
    },
}

fn now() -> Result<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

pub(super) fn available(db: &Connection) -> Result<bool> {
    Ok(db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))? >= 9)
}

pub(super) fn live(db: &Connection, module: &str, generation: i64) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_modules JOIN module_pins USING(name)
         JOIN module_publishers ON key=publisher WHERE name=?1 AND generation=?2
         AND enabled=1 AND revoked=0)",
        (module, generation),
        |row| row.get(0),
    )?)
}

pub(super) fn insert(db: &Connection, call: &ModuleCall, draft: Draft) -> Result<()> {
    let package = call.package();
    if !package
        .rights()
        .permits(byte_protocol::host_abi::RIGHT_WORKFLOW)
    {
        return Err("module workflow denied".into());
    }
    if db.execute(
        "INSERT INTO module_workflows(module,generation,version,account,chat,deadline,kind,body)
         SELECT ?1,?2,?3,?4,?5,?6,?7,?8
         WHERE (SELECT count(*) FROM module_workflows) < 128
           AND (SELECT count(*) FROM module_workflows WHERE module=?1 AND account=?4) < 8",
        (
            package.name(),
            call.generation,
            package.version(),
            ACCOUNT,
            CHAT,
            draft.deadline,
            draft.dialog,
            draft.body,
        ),
    )? != 1
    {
        return Err(Full.into());
    }
    Ok(())
}

impl Storage {
    pub fn module_generation_live(&self, module: String, generation: i64) -> Result<bool> {
        self.call(move |db| live(db, &module, generation))
    }

    pub fn workflow_wake(&self) -> Result<(Option<Wake>, Option<Duration>)> {
        self.call(|db| {
            if !available(db)? {
                return Ok((None, None));
            }
            let tx = db.transaction_with_behavior(Immediate)?;
            let now = now()?;
            tx.execute("DELETE FROM module_workflows AS w WHERE NOT EXISTS(
                SELECT 1 FROM local_modules AS m JOIN module_pins AS p USING(name)
                JOIN module_publishers AS k ON k.key=p.publisher WHERE m.name=w.module
                AND m.enabled=1 AND k.revoked=0 AND p.generation=w.generation)", [])?;
            tx.execute("UPDATE module_workflows SET step=2 WHERE step=0 AND deadline<=?1", [now])?;
            let wake = tx.query_row(
                "SELECT id, module, kind, step, body, response, generation, version FROM module_workflows
                 WHERE step<>0 OR (kind=1 AND send=0)
                 ORDER BY deadline,id LIMIT 1", [], |r| {
                    let id = r.get(0)?;
                    let kind: u8 = r.get(2)?;
                    let step: u8 = r.get(3)?;
                    if step == 0 {
                        Ok(Wake::Send { id, body: r.get(4)?, module: r.get(1)?, generation: r.get(6)?, version: r.get(7)? })
                    } else {
                        Ok(Wake::Resume {
                            id, module: r.get(1)?, generation: r.get(6)?, version: r.get(7)?,
                            kind: if kind == 0 { 1 } else if step == 1 { 2 } else { 3 },
                            body: if step == 1 { r.get(5)? } else { r.get(4)? },
                        })
                    }
                },
            ).optional()?;
            if let Some(Wake::Send { id, .. }) = &wake {
                tx.execute("UPDATE module_workflows SET send=1 WHERE id=?1", [id])?;
            }
            let deadline: Option<i64> = tx.query_row(
                "SELECT min(deadline) FROM module_workflows WHERE step=0", [], |r| r.get(0),
            )?;
            tx.commit()?;
            Ok((wake, deadline.map(|at| Duration::from_millis(at.saturating_sub(now).max(0) as u64))))
        })
    }

    pub fn discard_workflow(
        &self,
        id: String,
        module: String,
        generation: i64,
        version: u32,
    ) -> Result<()> {
        self.call(move |db| {
            db.execute("DELETE FROM module_workflows WHERE id=?1 AND module=?2 AND generation=?3 AND version=?4",
                (id, module, generation, version))?;
            Ok(())
        })
    }

    pub fn workflow_sent(&self, id: String) -> Result<()> {
        self.call(move |db| {
            db.execute(
                "UPDATE module_workflows SET send=2 WHERE id=?1 AND send=1",
                [id],
            )?;
            Ok(())
        })
    }

    pub fn workflow_response(
        &self,
        stream: Stream,
        position: u64,
        id: String,
        body: String,
    ) -> Result<bool> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            let accepted = available(&tx)?
                && stream.account_id == ACCOUNT
                && stream.source == "stdin"
                && id.len() == 32
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && (1..=MAX_RESPONSE).contains(&body.len())
                && !body.chars().any(char::is_control)
                && tx.execute(
                    "UPDATE module_workflows SET step=1,response=?2 WHERE id=?1 AND kind=1
                     AND step=0 AND send<>0 AND deadline>?3 AND account=?4 AND chat=?5",
                    (id, body, now()?, stream.account_id, CHAT),
                )? == 1;
            advance(&tx, stream, position)?;
            tx.commit()?;
            Ok(accepted)
        })
    }
}
