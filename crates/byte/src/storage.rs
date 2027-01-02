mod commands;
mod cursor;
mod delivery;
mod installed_modules;
pub mod live_modules;
pub(crate) mod module_kv;
mod session;
pub mod web;
pub mod workflows;
mod writer;
pub use cursor::Stream;
pub use delivery::QueueStatus;
pub use installed_modules::{ModuleAction, ModuleCall};
pub use session::SessionKey;
pub use writer::Storage;

use rusqlite::{
    Connection, OpenFlags, OptionalExtension,
    backup::{Backup, StepResult},
};
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
};

pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const DATABASE: &str = "byte.sqlite3";
const SNAPSHOT: &str = "backup.sqlite3";

pub(crate) fn lock(path: &Path) -> Result<fs::File> {
    private_dir(path)?;
    let dir = fs::File::open(path)?;
    dir.try_lock().map_err(|err| match err {
        std::fs::TryLockError::WouldBlock => std::io::Error::other("profile already running"),
        std::fs::TryLockError::Error(err) => err,
    })?;
    Ok(dir)
}

pub(crate) fn private_dir(dir: &Path) -> Result<()> {
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.permissions().mode() & 0o777 != 0o700 {
        return Err("expected a private directory (0700)".into());
    }
    Ok(())
}

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_settings.sql"),
    include_str!("../migrations/0002_session.sql"),
    include_str!("../migrations/0003_cursors.sql"),
    include_str!("../migrations/0004_delivery.sql"),
    include_str!("../migrations/0005_command_kind.sql"),
    include_str!("../migrations/0006_saved_inbox.sql"),
    include_str!("../migrations/0007_commands.sql"),
    include_str!("../migrations/0008_modules.sql"),
    include_str!("../migrations/0009_workflows.sql"),
    include_str!("../migrations/0010_web.sql"),
    include_str!("../migrations/0011_workflow_buttons.sql"),
    include_str!("../migrations/0012_live_modules.sql"),
];

fn migrate(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    let version: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", index as u32 + 1)?;
    }
    Ok(())
}

fn validate(db: &Connection) -> Result<()> {
    let id: i64 = db.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    let version: u32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if id != 0x42595445 || !(1..=MIGRATIONS.len()).contains(&(version as usize)) {
        return Err("unsupported Byte database or schema version".into());
    }
    db.prepare("SELECT key, value FROM settings")?;
    if version >= 2 {
        db.prepare("SELECT id,nonce,ciphertext FROM session")?;
    }
    if version >= 3 {
        db.prepare("SELECT account_id,source,position FROM cursors")?;
    }
    if version >= 4 {
        db.prepare("SELECT account,position FROM saved_stream")?;
        db.prepare(
            "SELECT account,message_id,random_id,state,retry_at,created_at FROM saved_ping",
        )?;
    }
    if version >= 5 {
        db.prepare("SELECT kind FROM saved_ping")?;
    }
    if version >= 6 {
        db.prepare("SELECT account,source,message_id,revision,kind,completed_at FROM saved_inbox")?;
        db.prepare("SELECT account,required_id,target_id,blocked FROM saved_recovery")?;
        db.prepare("SELECT completed_at FROM saved_ping")?;
    }
    if version >= 7 {
        db.prepare("SELECT scope, account, id, body FROM notes")?;
        db.prepare("SELECT account, peer_id, allowed, last_id FROM dialog_acl")?;
        db.prepare("SELECT account, message_id, command FROM saved_command")?;
        db.prepare("SELECT account, message_id, body, peer_id, peer_hash FROM saved_reply")?;
    }
    if version >= 8 {
        db.prepare("SELECT key, revoked FROM module_publishers")?;
        db.prepare("SELECT name, publisher FROM module_pins")?;
        db.prepare("SELECT name, staged, active, enabled, schema, record, prior, prior_record FROM local_modules")?;
    }
    if version >= 9 {
        db.prepare("SELECT generation FROM module_pins")?;
        db.prepare("SELECT id, module, generation, version, account, chat, deadline, kind, step, send, body, response FROM module_workflows")?;
    }
    if version >= 10 {
        db.prepare("SELECT scope,nonce,expires FROM web_replay")?;
        db.prepare("SELECT bot,offset FROM helper_cursor")?;
        db.prepare("SELECT bot,token,actor,action,expires FROM helper_callbacks")?;
        db.prepare("SELECT id,category FROM web_errors")?;
    }
    if version >= 11 {
        db.prepare("SELECT button_label FROM module_workflows")?;
    }
    if version >= 12 {
        db.prepare(
            "SELECT name,account,nonce,generation,rights,bot,start_after FROM live_module_grants",
        )?;
        db.prepare("SELECT account,message_id,name,generation,args FROM live_module_jobs")?;
        db.prepare("SELECT token,account,message_id,name,generation,bot,expires,prompt,label,state,bot_message,retry_at FROM live_module_buttons")?;
        db.prepare("SELECT id,account,message_id,name,generation,random_id,body,retry_at FROM live_module_replies")?;
        db.prepare("SELECT transport,identity,retry_at FROM live_module_waits")?;
    }
    let status: String = db.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if status != "ok" {
        return Err("database integrity check failed".into());
    }
    if db.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err("database foreign key check failed".into());
    }
    Ok(())
}

fn connect(dir: &Path, name: &str, access: OpenFlags) -> Result<Connection> {
    private_dir(dir)?;
    let path = dir.join(name);
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.permissions().mode() & 0o777 != 0o600 {
        return Err("expected a private database file (0600)".into());
    }
    let db = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.pragma_update(None, "foreign_keys", true)?;
    if !db.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, bool>(0))? {
        return Err("SQLite foreign keys unavailable".into());
    }
    validate(&db)?;
    Ok(db)
}

// Publish only a closed, verified database. Never replace an existing file.
fn create(dir: &Path, name: &str, source: Option<&Connection>) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err.into()),
        _ => {}
    }
    private_dir(dir)?;
    let _lock = lock(dir)?;
    if name == DATABASE && source.is_some() && fs::read_dir(dir)?.next().transpose()?.is_some() {
        return Err("restore destination must be empty".into());
    }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        match dir.join(format!("{name}{suffix}")).symlink_metadata() {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
            Ok(_) => return Err("destination database or journal already exists".into()),
        }
    }
    let file = tempfile::NamedTempFile::new_in(dir)?;
    let mut db = Connection::open(file.path())?;
    db.pragma_update(None, "foreign_keys", true)?;
    if let Some(src) = source {
        if Backup::new(src, &mut db)?.step(-1)? != StepResult::Done {
            return Err("database busy, snapshot incomplete".into());
        }
        if name == DATABASE
            && db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))? >= 12
        {
            db.execute("DELETE FROM live_module_grants", [])?;
        }
    } else {
        let tx = db.transaction()?;
        migrate(&tx)?;
        tx.commit()?;
    }
    let mode = if name == DATABASE { "wal" } else { "delete" };
    let actual: String = db.pragma_update_and_check(None, "journal_mode", mode, |r| r.get(0))?;
    if actual != mode {
        return Err("requested SQLite journal mode unavailable".into());
    }
    validate(&db)?;
    db.close().map_err(|(_, err)| err)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(dir.join(name))?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

impl Storage {
    pub fn init(dir: &Path) -> Result<()> {
        if dir.join(DATABASE).try_exists()? {
            let _lock = lock(dir)?;
            return Self::open(dir)?.upgrade();
        }
        create(dir, DATABASE, None)
    }

    pub fn upgrade(&mut self) -> Result<()> {
        self.call(move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            migrate(&tx)?;
            validate(&tx)?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_with_capacity(dir, 16)
    }

    pub(crate) fn open_with_capacity(dir: &Path, capacity: usize) -> Result<Self> {
        let db = connect(dir, DATABASE, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        require_mode(&db, "wal")?;
        Self::start_writer(db, capacity)
    }

    pub fn inspect(dir: &Path, key: Option<&SessionKey>) -> Result<DatabaseStatus> {
        let db = connect(dir, DATABASE, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        require_mode(&db, "wal")?;
        let schema = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let has_session = schema >= 2
            && db.query_row("SELECT EXISTS(SELECT 1 FROM session)", [], |row| row.get(0))?;
        let session_verified = match (has_session, key) {
            (true, Some(key)) => {
                Some(session::read(&db, key).is_ok_and(|session| session.is_some()))
            }
            _ => None,
        };
        Ok(DatabaseStatus {
            schema,
            latest: MIGRATIONS.len() as u32,
            has_session,
            session_verified,
        })
    }

    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        let (key, value) = (key.to_owned(), value.to_owned());
        self.call(move |db| {
            db.execute(
                "INSERT INTO settings(key,value) VALUES (?1,?2)
            ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [key, value],
            )?;
            Ok(())
        })
    }

    pub fn get(&self, key: &str) -> Result<Option<String>> {
        let key = key.to_owned();
        self.call(move |db| {
            Ok(db
                .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
                    r.get(0)
                })
                .optional()?)
        })
    }

    pub fn backup(&self, dir: &Path) -> Result<()> {
        let dir = dir.to_owned();
        self.call(move |db| create(&dir, SNAPSHOT, Some(db)))
    }

    pub fn restore(snapshot: &Path, dir: &Path) -> Result<()> {
        private_dir(snapshot)?;
        for suffix in ["-wal", "-shm", "-journal"] {
            match snapshot
                .join(format!("{SNAPSHOT}{suffix}"))
                .symlink_metadata()
            {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
                Ok(_) => return Err("backup must be standalone without SQLite sidecars".into()),
            }
        }
        let db = connect(snapshot, SNAPSHOT, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        require_mode(&db, "delete")?;
        create(dir, DATABASE, Some(&db))
    }
}

pub struct DatabaseStatus {
    pub schema: u32,
    pub latest: u32,
    pub has_session: bool,
    pub session_verified: Option<bool>,
}

fn require_mode(db: &Connection, expected: &str) -> Result<()> {
    let mode: String = db.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    if mode != expected {
        return Err("unexpected SQLite journal mode".into());
    }
    Ok(())
}
