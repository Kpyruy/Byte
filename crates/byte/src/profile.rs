use crate::storage::{Result, SessionKey, Storage, private_dir};
use std::{
    env,
    fs::{self, DirBuilder, File},
    io,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
};

fn limit(name: &str, default: usize, max: usize) -> Result<usize> {
    let Some(value) = env::var_os(name) else {
        return Ok(default);
    };
    value
        .to_str()
        .and_then(|v| v.parse().ok())
        .filter(|n| (1..=max).contains(n))
        .ok_or_else(|| format!("{name} must be between 1 and {max}").into())
}

pub struct Profile {
    pub max_line_bytes: usize,
    writer_capacity: usize,
    config: PathBuf,
    data: PathBuf,
    state: PathBuf,
    cache: PathBuf,
}

fn home(var: &str, fallback: &str) -> Result<PathBuf> {
    let base = env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(fallback))
        })
        .ok_or("missing absolute home directory")?;
    Ok(base.join("byte"))
}

impl Profile {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            max_line_bytes: limit("BYTE_MAX_LINE_BYTES", 65536, 65536)?,
            writer_capacity: limit("BYTE_WRITER_CAPACITY", 16, 256)?,
            config: home("XDG_CONFIG_HOME", ".config")?,
            data: home("XDG_DATA_HOME", ".local/share")?,
            state: home("XDG_STATE_HOME", ".local/state")?,
            cache: home("XDG_CACHE_HOME", ".cache")?,
        })
    }
    pub fn init(&self) -> Result<()> {
        for dir in [&self.config, &self.state, &self.cache, &self.data] {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        self.check_dirs(true)?;
        Storage::init(&self.data)
    }
    fn check_dirs(&self, cache_present: bool) -> Result<()> {
        let mut paths = std::collections::HashSet::new();
        let cache = cache_present.then_some(&self.cache);
        for dir in [&self.config, &self.state, &self.data]
            .into_iter()
            .chain(cache)
        {
            private_dir(dir)?;
            if !paths.insert(dir.canonicalize()?) {
                return Err("separate XDG profile directories required".into());
            }
        }
        Ok(())
    }
    pub fn open(&self) -> Result<Storage> {
        // Cache contents may be evicted between runs.
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.cache)?;
        self.check_dirs(true)?;
        Storage::open_with_capacity(&self.data, self.writer_capacity)
    }

    pub fn inspect(&self) -> Result<(crate::storage::DatabaseStatus, bool)> {
        let cache = match fs::symlink_metadata(&self.cache) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        self.check_dirs(cache)?;
        let key = self.session_key(false).ok();
        Ok((Storage::inspect(&self.data, key.as_ref())?, cache))
    }
    pub fn helper_path(&self) -> Result<PathBuf> {
        private_dir(&self.config)?;
        Ok(self.config.join("helper.token"))
    }

    pub fn session_key(&self, create: bool) -> Result<SessionKey> {
        private_dir(&self.config)?;
        if self.config.canonicalize()? == self.data.canonicalize()? {
            return Err("separate config and data directories required".into());
        }
        let path = self.config.join("session.key");
        if create && !path.try_exists()? {
            SessionKey::generate(&path)
        } else {
            SessionKey::read(&path)
        }
    }

    pub fn lock(&self) -> Result<File> {
        crate::storage::lock(&self.data)
    }
}
