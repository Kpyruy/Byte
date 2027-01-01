use super::{Bot, Result, read_credential};
use byte::{profile::Profile, storage::Storage};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const MANUAL: &str = "Provisioning was already attempted. Check @BotFather and install the verified helper credential file manually";

pub(super) fn configured_path(profile: &Profile) -> Result<(PathBuf, bool)> {
    match std::env::var_os("BYTE_BOT_TOKEN_FILE") {
        Some(path) => Ok((path.into(), true)),
        None => Ok((profile.helper_path()?, false)),
    }
}

fn reserve(path: &Path) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| MANUAL)?;
    file.write_all(b"attempted\n")?;
    file.sync_all()?;
    File::open(path.parent().ok_or(MANUAL)?)?.sync_all()?;
    Ok(())
}

pub(super) fn open_or_create(profile: &Profile, db: &Storage) -> Result<Bot> {
    let (path, explicit) = configured_path(profile)?;
    if let Some(value) = read_credential(&path)? {
        return Bot::new(value);
    }
    if explicit {
        return Err("Configured helper credential file is missing".into());
    }
    let _lock = profile.lock()?;
    if let Some(value) = read_credential(&path)? {
        return Bot::new(value);
    }
    let marker = path.with_file_name("helper-provisioning-attempted");
    match marker.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(MANUAL.into()),
    }
    let saved = db
        .load_session(&profile.session_key(false)?)?
        .ok_or("No saved owner session")?;
    let mut suffix = [0; 8];
    openssl::rand::rand_bytes(&mut suffix)?;
    let hex = suffix
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let username = format!("Byte_{hex}_bot");
    let value = byte_telegram::auth::helper::provision(&saved, &username, || {
        if read_credential(&path).map_err(|_| MANUAL)?.is_some() {
            return Err(MANUAL);
        }
        reserve(&marker).map_err(|_| MANUAL)
    })?;
    let bot = Bot::new(value)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let owner = runtime
        .block_on(bot.call::<BotIdentity>("getMe", json!({})))
        .map_err(|_| MANUAL)?;
    if !owner.is_bot || owner.id != bot.id || !owner.username.eq_ignore_ascii_case(&username) {
        return Err(MANUAL.into());
    }
    publish(&path, bot.credential.as_bytes())?;
    Ok(bot)
}

#[derive(Deserialize)]
struct BotIdentity {
    id: i64,
    is_bot: bool,
    username: String,
}

fn publish(path: &Path, credential: &[u8]) -> Result<()> {
    let directory = path.parent().ok_or(MANUAL)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(credential)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|_| MANUAL)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

#[cfg(all(test, byte_local_tests))]
#[path = "../../tests/unit/helper_provision.rs"]
mod tests;
