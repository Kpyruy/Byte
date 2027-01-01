use super::{
    Result, Storage, Stream,
    cursor::advance,
    workflows::{self, Draft},
};
use crate::modules::{MAX_BINDINGS, Package, Rights, valid_name};
use byte_telegram::fake;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate};
use std::sync::Arc;

const STDIN: Stream = Stream {
    account_id: fake::ACCOUNT_ID,
    source: "stdin",
};

pub enum ModuleAction {
    Activate(String),
    Reject(String),
    Rollback,
    Disable,
    Enable,
    Remove,
    Purge,
    Status,
}

pub struct ModuleCall {
    package: Package,
    record: Option<String>,
    pub generation: i64,
}

impl ModuleCall {
    pub fn package(&self) -> &Package {
        &self.package
    }

    pub fn readable_record(&self) -> &str {
        if self.package.rights().read() {
            self.record.as_deref().unwrap_or("")
        } else {
            ""
        }
    }
}

fn available(db: &Connection) -> Result<bool> {
    Ok(db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))? >= 8)
}

fn check_name(db: &Connection, name: &str) -> Result<()> {
    if !valid_name(name) {
        return Err("invalid or reserved module command name".into());
    }
    if !available(db)? {
        return Err("run byte init to upgrade the database for local modules".into());
    }
    Ok(())
}

fn pin(db: &Connection, name: &str) -> Result<([u8; 32], bool)> {
    db.query_row(
        "SELECT publisher, revoked FROM module_pins JOIN module_publishers
         ON key=publisher WHERE name=?1",
        [name],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?
    .ok_or_else(|| "no publisher pinned for this module".into())
}

fn trusted(pkg: &Package, (key, revoked): ([u8; 32], bool)) -> Result<()> {
    if pkg.publisher() != &key {
        return Err("module publisher conflicts with pinned key".into());
    }
    if revoked {
        return Err("module publisher is revoked".into());
    }
    Ok(())
}

struct Installed {
    active: Option<Vec<u8>>,
    schema: Option<u16>,
    enabled: bool,
}

fn installed(db: &Connection, name: &str) -> Result<Installed> {
    Ok(db
        .query_row(
            "SELECT active, schema, enabled FROM local_modules WHERE name=?1",
            [name],
            |r| {
                Ok(Installed {
                    active: r.get(0)?,
                    schema: r.get(1)?,
                    enabled: r.get(2)?,
                })
            },
        )
        .optional()?
        .unwrap_or(Installed {
            active: None,
            schema: None,
            enabled: false,
        }))
}

fn selected(db: &Connection, name: &str, column: &str) -> Result<Vec<u8>> {
    let query = match column {
        "staged" => "SELECT staged FROM local_modules WHERE name=?1",
        "prior" => "SELECT prior FROM local_modules WHERE name=?1",
        _ => unreachable!(),
    };
    db.query_row(query, [name], |r| r.get::<_, Option<Vec<u8>>>(0))
        .optional()?
        .flatten()
        .ok_or_else(|| format!("no {column} package").into())
}

pub(super) fn checked(bytes: Vec<u8>, name: &str) -> Result<Package> {
    let package = Package::verify(bytes)?;
    if package.name() != name {
        return Err("module package name does not match its stored owner".into());
    }
    Ok(package)
}

fn check_contract(db: &Connection, package: &Package) -> Result<()> {
    if package.abi() == byte_protocol::host_abi::VERSION && !workflows::available(db)? {
        return Err("run byte init to upgrade the database for ABI v3".into());
    }
    Ok(())
}

fn check_update(package: &Package, state: &Installed) -> Result<Rights> {
    if state
        .schema
        .is_some_and(|schema| schema != package.schema())
    {
        return Err("incompatible module state schema".into());
    }
    let Some(bytes) = &state.active else {
        return Ok(Rights::NONE);
    };
    let active = checked(bytes.clone(), package.name())?;
    if active.publisher() != package.publisher() || active.version() >= package.version() {
        return Err("update requires the pinned publisher and a newer version".into());
    }
    Ok(active.rights())
}

impl Storage {
    pub fn trust_module(&self, name: String, key: [u8; 32]) -> Result<()> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            check_name(&tx, &name)?;
            let previous: Option<[u8; 32]> = tx
                .query_row(
                    "SELECT publisher FROM module_pins WHERE name=?1",
                    [&name],
                    |r| r.get(0),
                )
                .optional()?;
            if previous.is_some_and(|old| old != key) {
                return Err("module publisher conflicts with pinned key".into());
            }
            if previous.is_none()
                && tx.query_row("SELECT count(*) FROM module_pins", [], |r| {
                    r.get::<_, u32>(0)
                })? as usize
                    >= MAX_BINDINGS
            {
                return Err("module binding limit reached".into());
            }
            tx.execute(
                "INSERT OR IGNORE INTO module_publishers(key) VALUES(?1)",
                [key],
            )?;
            if tx.query_row(
                "SELECT revoked FROM module_publishers WHERE key=?1",
                [key],
                |r| r.get::<_, bool>(0),
            )? {
                return Err("module publisher is revoked".into());
            }
            tx.execute(
                "INSERT OR IGNORE INTO module_pins(name,publisher) VALUES(?1,?2)",
                (&name, key),
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn revoke_publisher(&self, key: [u8; 32]) -> Result<()> {
        self.call(move |db| {
            if !available(db)? {
                return Err("run byte init to upgrade the database for local modules".into());
            }
            if db.execute("UPDATE module_publishers SET revoked=1 WHERE key=?1", [key])? != 1 {
                return Err("unknown module publisher".into());
            }
            Ok(())
        })
    }

    pub fn check_module_candidate(&self, package: Package) -> Result<Package> {
        self.call(move |db| {
            check_name(db, package.name())?;
            trusted(&package, pin(db, package.name())?)?;
            check_contract(db, &package)?;
            check_update(&package, &installed(db, package.name())?)?;
            Ok(package)
        })
    }

    pub fn stage_module(&self, package: Package) -> Result<String> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            let name = package.name();
            check_name(&tx, name)?;
            trusted(&package, pin(&tx, name)?)?;
            check_contract(&tx, &package)?;
            let old = check_update(&package, &installed(&tx, name)?)?;
            let report = format!(
                "Staged {name} v{} | rights {} | approve {}",
                package.version(),
                old.diff(package.rights()),
                package.digest()
            );
            tx.execute(
                "INSERT INTO local_modules(name,staged) VALUES(?1,?2)
                 ON CONFLICT(name) DO UPDATE SET staged=excluded.staged",
                (name, package.bytes()),
            )?;
            tx.commit()?;
            Ok(report)
        })
    }

    pub fn manage_module(&self, name: String, action: ModuleAction) -> Result<String> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            check_name(&tx, &name)?;
            let binding = pin(&tx, &name)?;
            let state = installed(&tx, &name)?;
            let report = match action {
                ModuleAction::Activate(digest) => {
                    let package = checked(selected(&tx, &name, "staged")?, &name)?;
                    if package.digest() != digest {
                        return Err("approval does not match the staged package".into());
                    }
                    trusted(&package, binding)?;
                    check_contract(&tx, &package)?;
                    check_update(&package, &state)?;
                    tx.execute(
                        "UPDATE local_modules SET prior=active, prior_record=CASE WHEN active IS NOT NULL THEN record END,
                         enabled=CASE WHEN active IS NULL THEN 1 ELSE enabled END,
                         active=staged, staged=NULL, schema=?2 WHERE name=?1",
                        (&name, package.schema()),
                    )?;
                    format!("Activated {name} v{}", package.version())
                }
                ModuleAction::Reject(digest) => {
                    let package = checked(selected(&tx, &name, "staged")?, &name)?;
                    if package.digest() != digest {
                        return Err("rejection does not match the staged package".into());
                    }
                    tx.execute("UPDATE local_modules SET staged=NULL WHERE name=?1", [&name])?;
                    format!("Rejected staged {name}")
                }
                ModuleAction::Rollback => {
                    let package = checked(selected(&tx, &name, "prior")?, &name)?;
                    trusted(&package, binding)?;
                    if state.schema != Some(package.schema()) {
                        return Err("incompatible module rollback schema".into());
                    }
                    tx.execute(
                        "UPDATE local_modules SET active=prior, record=prior_record,
                         prior=NULL, prior_record=NULL, staged=NULL WHERE name=?1",
                        [&name],
                    )?;
                    format!("Rolled back {name} to v{}", package.version())
                }
                ModuleAction::Enable | ModuleAction::Disable => {
                    let enable = matches!(action, ModuleAction::Enable);
                    let active = state.active.ok_or("no installed module package")?;
                    if enable {
                        trusted(&checked(active, &name)?, binding)?;
                    }
                    tx.execute("UPDATE local_modules SET enabled=?2 WHERE name=?1", (&name, enable))?;
                    let verb = if enable { "Enabled" } else { "Disabled" };
                    format!("{verb} {name}")
                }
                ModuleAction::Remove => {
                    tx.execute("UPDATE local_modules SET enabled=0, active=NULL, prior=NULL,
                                prior_record=NULL, staged=NULL WHERE name=?1", [&name])?;
                    format!("Removed {name}")
                }
                ModuleAction::Purge => {
                    tx.execute("DELETE FROM local_modules WHERE name=?1", [&name])?;
                    format!("Purged {name}")
                }
                ModuleAction::Status => {
                    let status = match state.active {
                        Some(bytes) => {
                            let package = checked(bytes, &name)?;
                            let mode = if binding.1 { "revoked" } else if state.enabled { "enabled" } else { "disabled" };
                            format!("v{} {mode} | rights {}", package.version(), package.rights().diff(package.rights()))
                        }
                        None if binding.1 => "revoked, no active package".into(),
                        None => "no active package".into(),
                    };
                    format!("{name} {status}")
                }
            };
            tx.commit()?;
            Ok(report)
        })
    }

    pub fn local_module(&self, name: String) -> Result<Option<ModuleCall>> {
        self.call(move |db| {
            if !valid_name(&name) || !available(db)? {
                return Ok(None);
            }
            let active = db
                .query_row(
                    "SELECT active, record, publisher FROM local_modules
                 JOIN module_pins USING(name) JOIN module_publishers ON key=publisher
                 WHERE name=?1 AND enabled=1 AND revoked=0",
                    [&name],
                    |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((bytes, record, key)) = active else {
                return Ok(None);
            };
            let package = checked(bytes, &name)?;
            trusted(&package, (key, false))?;
            let generation = if workflows::available(db)? {
                db.query_row(
                    "SELECT generation FROM module_pins WHERE name=?1",
                    [&name],
                    |r| r.get(0),
                )?
            } else {
                0
            };
            Ok(Some(ModuleCall {
                package,
                record,
                generation,
            }))
        })
    }

    pub fn complete_module_call(
        &self,
        position: u64,
        call: ModuleCall,
        record: Option<String>,
    ) -> Result<()> {
        self.complete_module_step(Some(position), call, record, None, None)
    }

    pub fn complete_module_step(
        &self,
        position: Option<u64>,
        call: impl Into<Arc<ModuleCall>>,
        record: Option<String>,
        resume: Option<String>,
        draft: Option<Draft>,
    ) -> Result<()> {
        let call = call.into();
        self.call(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            if workflows::available(&tx)?
                && !workflows::live(&tx, call.package.name(), call.generation)?
            {
                return Err("module invocation generation changed".into());
            }
            if let Some(record) = record {
                if !call.package.rights().write() {
                    return Err("module record.write denied".into());
                }
                if tx.execute(
                    "UPDATE local_modules SET record=?2 WHERE name=?1 AND active=?3 AND record IS ?4
                     AND enabled=1 AND EXISTS(SELECT 1 FROM module_pins
                     JOIN module_publishers ON key=publisher WHERE name=?1 AND revoked=0)",
                    (call.package.name(), record, call.package.bytes(), &call.record),
                )? != 1 {
                    return Err("module invocation state changed".into());
                }
            }
            if let Some(id) = resume
                && tx.execute(
                    "DELETE FROM module_workflows WHERE id=?1 AND module=?2
                    AND generation=?3 AND version=?4 AND step<>0",
                    (
                        id,
                        call.package.name(),
                        call.generation,
                        call.package.version(),
                    ),
                )? != 1
            {
                return Err("workflow invocation state changed".into());
            }
            if let Some(draft) = draft {
                workflows::insert(&tx, &call, draft)?;
            }
            if let Some(position) = position {
                advance(&tx, STDIN, position)?;
            }
            tx.commit()?;
            Ok(())
        })
    }
}
