use super::{Result, Storage};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, OsRng, rand_core::RngCore},
};
use rusqlite::OptionalExtension;
use rustix::fs::{Mode, OFlags, open};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct SessionKey(XChaCha20Poly1305);

impl SessionKey {
    pub(crate) fn generate(path: &Path) -> Result<Self> {
        let dir = path.parent().ok_or("missing configuration directory")?;
        let mut bytes = Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(bytes.as_mut())
            .map_err(|_| "randomness unavailable")?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(bytes.as_ref())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
        File::open(dir)?.sync_all()?;
        Self::read(path)
    }

    pub fn read(path: &Path) -> Result<Self> {
        let mut file = File::from(open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let meta = file.metadata()?;
        if !meta.is_file()
            || !matches!(meta.permissions().mode() & 0o777, 0o400 | 0o600)
            || meta.len() != 32
        {
            return Err("expected a private 32-byte session key".into());
        }
        let mut bytes = Zeroizing::new([0u8; 32]);
        file.read_exact(bytes.as_mut())?;
        if file.read(&mut [0])? != 0 {
            return Err("invalid key length".into());
        }
        Ok(Self(XChaCha20Poly1305::new((&*bytes).into())))
    }
}

impl Storage {
    pub fn has_session(&self) -> Result<bool> {
        self.call(move |db| {
            Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM session)", [], |row| row.get(0))?)
        })
    }

    pub fn remove_session(&mut self, key: &SessionKey, expected: &[u8]) -> Result<()> {
        let key = key.clone();
        let expected = Zeroizing::new(expected.to_vec());
        self.call(move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current = read(&tx, &key)?.ok_or("missing session")?;
            if current.as_slice() != expected.as_slice() {
                return Err("session changed during logout".into());
            }
            tx.execute("DELETE FROM session WHERE id=1", [])?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn load_session(&self, key: &SessionKey) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let key = key.clone();
        self.call(move |db| read(db, &key))
    }
    pub fn rotate_session_key(&mut self, old: &SessionKey, new: &SessionKey) -> Result<()> {
        let (old, new) = (old.clone(), new.clone());
        self.call(move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let bytes = read(&tx, &old)?.ok_or("no session to rotate")?;
            write(&tx, &new, &bytes)?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn save_session(&mut self, key: &SessionKey, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() || bytes.len() > 1048576 {
            return Err("invalid session size".into());
        }
        let key = key.clone();
        let bytes = Zeroizing::new(bytes.to_vec());
        self.call(move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            read(&tx, &key)?;
            write(&tx, &key, &bytes)?;
            tx.commit()?;
            Ok(())
        })
    }
}

pub(super) fn read(
    db: &rusqlite::Connection,
    key: &SessionKey,
) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let row = db
        .query_row(
            "SELECT nonce, ciphertext FROM session WHERE id=1",
            [],
            |row| Ok((row.get::<_, [u8; 24]>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let Some((nonce, data)) = row else {
        return Ok(None);
    };
    let bytes = key
        .0
        .decrypt((&nonce).into(), data.as_slice())
        .map_err(|_| "session authentication failed")?;
    Ok(Some(Zeroizing::new(bytes)))
}

fn write(db: &rusqlite::Connection, key: &SessionKey, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() || bytes.len() > 1048576 {
        return Err("invalid session size".into());
    }
    let mut nonce = XNonce::default();
    OsRng
        .try_fill_bytes(&mut nonce)
        .map_err(|_| "randomness unavailable")?;
    let data = key
        .0
        .encrypt(&nonce, bytes)
        .map_err(|_| "session encryption failed")?;
    db.execute(
        "INSERT INTO session(id,nonce,ciphertext) VALUES(1,?1,?2)
        ON CONFLICT(id) DO UPDATE SET nonce=excluded.nonce,ciphertext=excluded.ciphertext",
        (nonce.as_slice(), data),
    )?;
    Ok(())
}
