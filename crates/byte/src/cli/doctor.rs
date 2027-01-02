use byte::{
    profile::Profile,
    storage::{DatabaseStatus, Storage},
};
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(super) fn profile(details: bool) -> Result<()> {
    let profile = Profile::from_env()?;
    let (db, cache) = profile.inspect()?;
    if details {
        println!("Profile config, data and state directories: private and distinct");
        println!(
            "Cache directory: {}",
            if cache {
                "private"
            } else {
                "created on startup"
            }
        );
        storage_details(&db);
        println!(
            "Saved session: {}",
            match db.session_verified {
                Some(true) => "key verified",
                Some(false) => "could not authenticate with the local key",
                None if db.has_session => "local key missing or invalid",
                None => "none",
            }
        );
        let helper = if db.schema < 10 {
            "requires database migration"
        } else if db.session_verified != Some(true) {
            "requires a usable owner session"
        } else if crate::helper::read_bot_credential(&profile).is_ok() {
            "credential file accepted locally"
        } else {
            "credential file missing or invalid"
        };
        println!("Helper: {helper}");
        println!("Telegram connectivity: not checked");
    }
    if db.has_session && db.session_verified != Some(true) {
        return Err("saved session has no usable local key".into());
    }
    println!("ok");
    Ok(())
}

pub(super) fn data(dir: &Path, details: bool) -> Result<()> {
    let db = Storage::inspect(dir, None)?;
    if details {
        storage_details(&db);
        println!("Profile directories and session key: not checked in data-only mode");
    }
    println!("ok");
    Ok(())
}

fn storage_details(db: &DatabaseStatus) {
    println!(
        "Database: private WAL, integrity and foreign keys verified, schema {}/{}",
        db.schema, db.latest
    );
    if db.schema == db.latest {
        println!("Migration: up to date");
    } else {
        println!("Migration: stop traffic, back up, then run byte init");
    }
    for (feature, minimum) in [
        ("Installed modules", 8),
        ("Workflows", 9),
        ("Buttons", 11),
        ("Saved Messages module grants", 12),
    ] {
        let status = if db.schema >= minimum {
            "schema ready"
        } else {
            "requires migration"
        };
        println!("{feature}: {status}");
    }
    let web = if option_env!("BYTE_WEB_ASSETS") == Some("embedded") {
        "embedded"
    } else {
        "missing from this build"
    };
    println!("Web assets: {web}");
    println!("Worker isolation: check with byte doctor --worker --details");
}

pub(super) fn worker(details: bool) -> Result<()> {
    crate::worker::doctor()?;
    if details {
        println!("Worker: systemd and Bubblewrap isolation verified");
        println!("Worker network: isolated, at most loopback");
        println!("Worker cgroup: memory 64 MiB, swap disabled, at most 8 tasks");
        println!("Worker process: UID/GID, mounts, environment and descriptor limits verified");
    }
    println!("ok");
    Ok(())
}
