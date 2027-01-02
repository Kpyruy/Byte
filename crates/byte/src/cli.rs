use byte::{
    app::{Owner, handle},
    profile::Profile,
    storage::Storage,
};
use byte_telegram::{auth::ListenMode, fake};
use std::{
    env,
    ffi::OsString,
    fs::File,
    io::{self, BufRead, Read, Write},
    path::Path,
    process::ExitCode,
    time::Duration,
};
use tokio::signal::unix::{SignalKind, signal};

mod doctor;
mod echo;
mod login;
pub(crate) mod modules;

const USAGE: &str = "Usage: byte offline <message>
       byte offline --echo [message]
       byte module help
       byte module live-enable NAME SHA256 RIGHTS [BOT_ID] | live-disable NAME
       byte init [data-dir]
       byte doctor [--details] [data-dir]
       byte doctor --worker [--details]
       byte queue [reconcile]
       byte config [prefix <. | ! | /> | language <en | uk>]
       byte acl <allow | deny> <private-user-id>
       byte run
       byte ping-once | listen
       byte login [--preview | --web | --qr] | status | logout
       byte helper
       byte miniapp <loopback-port> <https-origin>
       byte backup <data-dir> <backup-dir>
       byte restore <backup-dir> <data-dir>";

pub fn run() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    let args: Vec<OsString> = args.collect();
    let result = match (command.as_deref().and_then(|s| s.to_str()), args.as_slice()) {
        (Some("-h" | "--help"), []) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        (Some("offline"), [flag]) if flag == "--echo" => echo::stream(),
        (Some("offline"), [text]) => {
            let Some(text) = text.to_str() else {
                eprintln!("Expected a UTF-8 message");
                return ExitCode::from(2);
            };
            if let Some(text) = offline_reply(text.into(), 1) {
                println!("{text}");
            }
            return ExitCode::SUCCESS;
        }
        (Some("offline"), [flag, text]) if flag == "--echo" => text
            .to_str()
            .ok_or_else(|| "Expected a UTF-8 message".into())
            .and_then(echo::one)
            .map(|reply| {
                if let Some(text) = reply {
                    println!("{text}");
                }
            }),
        (Some("module"), [action, ..]) if action == "live-enable" || action == "live-disable" => {
            modules::live::configure(&args)
        }
        (Some("module"), args) => modules::develop::run(args),
        (Some("init"), []) => Profile::from_env().and_then(|p| p.init()),
        (Some("doctor"), []) => doctor::profile(false),
        (Some("doctor"), [flag]) if flag == "--details" => doctor::profile(true),
        (Some("login"), [flag]) if flag == "--web" => crate::web::run_auth(),
        (Some("login"), [flag]) if flag == "--qr" => login::telegram_qr(),
        (Some("helper"), []) => crate::helper::run(),
        (Some("miniapp"), [port, origin]) => match (
            port.to_str().and_then(|port| port.parse::<u16>().ok()),
            origin.to_str(),
        ) {
            (Some(port), Some(origin)) if port != 0 => crate::web::run_miniapp(port, origin),
            _ => Err("expected loopback port and HTTPS origin".into()),
        },
        (Some("login"), [flag]) if flag == "--preview" => {
            login::preview();
            return ExitCode::SUCCESS;
        }
        (Some(cmd @ ("login" | "status" | "logout")), []) => login::telegram(cmd),
        (Some("queue"), []) => queue_status(),
        (Some("config"), []) => configure(None),
        (Some("config"), [name, value]) => configure(Some((name, value))),
        (Some("acl"), [action, peer]) if action == "allow" || action == "deny" => {
            change_acl(action == "allow", peer)
        }
        (Some("queue"), [action]) if action == "reconcile" => reconcile(),
        (Some("ping-once"), []) => listen(ListenMode::Once),
        (Some("listen"), []) => listen(ListenMode::Continuous),
        (Some("run"), []) => run_offline(),
        (Some("init"), [dir]) => Storage::init(Path::new(dir)),
        (Some("worker"), []) if crate::worker::check_process().is_ok() => crate::worker::serve(),
        (Some("worker-supervisor"), []) => crate::worker::serve_supervisor(),
        (Some("worker-template"), [name, abi]) => match (name.to_str(), abi.to_str()) {
            (Some(name), Some(abi)) => crate::worker::serve_template(name, abi),
            _ => Err("Invalid worker template parameters".into()),
        },

        (Some("doctor"), [flag]) if flag == "--worker" => doctor::worker(false),
        (Some("doctor"), [worker, flag]) if worker == "--worker" && flag == "--details" => {
            doctor::worker(true)
        }
        (Some("doctor"), [flag, dir]) if flag == "--details" => doctor::data(Path::new(dir), true),
        (Some("doctor"), [dir]) => doctor::data(Path::new(dir), false),
        (Some("backup"), [dir, dest]) => {
            Storage::open(Path::new(dir)).and_then(|db| db.backup(Path::new(dest)))
        }
        (Some("restore"), [src, dir]) => Storage::restore(Path::new(src), Path::new(dir)),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    if let Err(err) = result {
        if let Some(sql) = err.downcast_ref::<rusqlite::Error>() {
            match sql.sqlite_error_code() {
                Some(rusqlite::ErrorCode::DiskFull) => {
                    eprintln!("Byte error: database or disk full")
                }
                Some(code) => eprintln!("Byte error: SQLite operation failed ({code:?})"),
                None => eprintln!("Byte error: invalid database operation"),
            }
        } else {
            eprintln!("Byte error: {err}");
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn offline_reply(text: String, event_id: u64) -> Option<String> {
    let owner = Owner {
        account_id: fake::ACCOUNT_ID,
        author_id: fake::OWNER_ID,
    };
    let mut event = fake::incoming(text);
    event.event_id = event_id;
    handle(&owner, event).map(|r| r.text)
}

fn run_offline() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let profile = Profile::from_env()?;
    let lock = profile.lock()?;
    let disk = RunDisk(&lock);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let work = async {
            let db = disk.retry(|| profile.open()).await?;
            let position = disk.retry(|| db.cursor(modules::STDIN)).await?;
            let result = process_lines(&db, &disk, position, profile.max_line_bytes).await;
            db.with_cursor_writer(|_| result)
        };
        tokio::select! {
            biased;
            _ = interrupt.recv() => Ok(()),
            _ = terminate.recv() => Ok(()),
            result = work => result,
        }
    })
}

struct RunDisk<'a>(&'a File);

impl RunDisk<'_> {
    async fn retry<T>(&self, mut work: impl FnMut() -> modules::Result<T>) -> modules::Result<T> {
        let mut delay = Duration::from_millis(250);
        let mut paused = false;
        loop {
            match work() {
                Err(error) if self.is_full(error.as_ref()) => {
                    if !paused {
                        eprintln!("Byte: database full, waiting for space");
                        paused = true;
                    }
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(2));
                }
                result => {
                    if paused && result.is_ok() {
                        eprintln!("Byte: database write path recovered");
                    }
                    return result;
                }
            }
        }
    }

    fn is_full(&self, error: &(dyn std::error::Error + 'static)) -> bool {
        let Some(code) = error
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error)
        else {
            return false;
        };
        // SQLite reports WAL-index allocation failures as SHMSIZE, including
        // ENOSPC. Only treat that code as capacity pressure on a full volume.
        code.code == rusqlite::ErrorCode::DiskFull
            || (code.extended_code == rusqlite::ffi::SQLITE_IOERR_SHMSIZE
                && rustix::fs::fstatvfs(self.0).is_ok_and(|stats| stats.f_bavail == 0))
    }
}

fn read_line(input: &mut impl BufRead, limit: usize) -> io::Result<Option<String>> {
    let mut line = String::new();
    let size = input.take(limit as u64 + 1).read_line(&mut line)?;
    if size > limit {
        return Err(io::Error::other("input line too long"));
    }
    Ok((size != 0).then_some(line))
}

fn strip_line_ending(line: &mut String) {
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
}

async fn process_lines(
    writer: &Storage,
    disk: &RunDisk<'_>,
    mut position: u64,
    limit: usize,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (tx, mut lines) = tokio::sync::mpsc::channel(1);
    // A partial stdin line can block indefinitely. Only the CLI input thread
    // may outlive shutdown, with no profile lock or database handle.
    std::thread::Builder::new().spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let line = read_line(&mut input, limit);
            let done = !matches!(line, Ok(Some(_)));
            if tx.blocking_send(line).is_err() || done {
                break;
            }
        }
    })?;
    let mut out = io::stdout().lock();
    let mut runtime = modules::Runtime::default();
    loop {
        runtime.operations.collect().await;
        let (wake, delay) = disk.retry(|| writer.workflow_wake()).await?;
        let waking = wake.is_some();
        if let Some(wake) = wake {
            modules::wake(writer, disk, &mut runtime, &mut out, wake).await?;
        }
        let wake_at = async {
            let delay = delay
                .into_iter()
                .chain(runtime.operations.maintenance_in())
                .min();
            match delay {
                Some(delay) => tokio::time::sleep(delay).await,
                None => std::future::pending::<()>().await,
            }
        };
        let next = tokio::select! {
            biased;
            line = lines.recv() => line.ok_or("input reader stopped")??,
            _ = async { if !waking { wake_at.await } } => continue,
        };
        let Some(mut line) = next else { return Ok(()) };
        strip_line_ending(&mut line);
        position = position.checked_add(1).ok_or("event sequence exhausted")?;
        let reply = modules::apply(writer, disk, &mut runtime, position, line).await?;
        if let Some(reply) = reply {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
}

fn listen(mode: ListenMode) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let profile = Profile::from_env()?;
    let _lock = profile.lock()?;
    let mut db = profile.open()?;
    if !db.has_session()? {
        return Err("sign in with byte login first".into());
    }
    let bytes = db
        .load_session(&profile.session_key(false)?)?
        .ok_or("missing session")?;
    db.upgrade()?;
    let account = byte_telegram::auth::saved_owner(&bytes)?;
    let wait = db.live_wait_remaining(false, account)?;
    if wait > 0 {
        return Err(format!(
            "Telegram wait still active for {}s. Retry listen later",
            wait.div_ceil(1000)
        )
        .into());
    }
    let (prefix, _) = db.command_settings()?;
    let mut modules = modules::Runtime::default();
    byte_telegram::auth::listen_with_modules(
        &bytes,
        &db,
        mode,
        || match mode {
            ListenMode::Once => {
                eprintln!("Byte · Send .ping to Saved Messages within two minutes.")
            }
            ListenMode::Continuous => {
                eprintln!(
                    "Byte · Listening. Send {prefix}help in Saved Messages. Press Ctrl+C to stop."
                )
            }
        },
        prefix,
        |account, latest| {
            db.start_live_modules(account, latest)
                .map_err(|_| "cannot start Saved Messages modules")
        },
        async |transport| match modules::live::tick(&db, &mut modules, transport).await {
            Err(_)
                if db
                    .live_wait_remaining(false, account)
                    .is_ok_and(|wait| wait > 0) =>
            {
                Err("Telegram wait still active. Retry listen later")
            }
            other => other.map_err(|_| "Saved Messages module processing failed"),
        },
    )?;
    match mode {
        ListenMode::Once => println!("Byte · Sent pong to Saved Messages."),
        ListenMode::Continuous => println!("Byte · Listener stopped."),
    }
    Ok(())
}

fn configure(
    change: Option<(&OsString, &OsString)>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let profile = Profile::from_env()?;
    if let Some((name, value)) = change {
        let name = name.to_str().ok_or("expected a UTF-8 setting")?;
        let value = value.to_str().ok_or("expected a UTF-8 value")?;
        let _lock = profile.lock()?;
        profile.open()?.set_command_setting(name, value)?;
        println!("Updated command settings.");
    } else {
        let (prefix, language) = profile.open()?.command_settings()?;
        println!("Prefix {prefix}  Language {language}");
    }
    Ok(())
}

fn change_acl(
    allowed: bool,
    peer: &OsString,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let peer = peer
        .to_str()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|&peer| peer > 0)
        .ok_or("expected a positive private user ID")?;
    let profile = Profile::from_env()?;
    let _lock = profile.lock()?;
    let db = profile.open()?;
    if !db.has_session()? {
        return Err("sign in with byte login first".into());
    }
    let bytes = db
        .load_session(&profile.session_key(false)?)?
        .ok_or("missing session")?;
    let owner = byte_telegram::auth::saved_owner(&bytes)?;
    db.set_dialog_access(owner, peer, allowed)?;
    println!("Updated private dialog access.");
    Ok(())
}

fn queue_status() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let status = Profile::from_env()?.open()?.queue_status()?;
    println!("Byte {} · Reply queue", env!("CARGO_PKG_VERSION"));
    println!(
        "Pending: {}  Unconfirmed: {}  Rejected: {}",
        status.pending, status.uncertain, status.rejected
    );
    if status.recovery_gaps > 0 {
        println!(
            "RecoveryGap: {}  Run byte queue reconcile.",
            status.recovery_gaps
        );
    }
    if status.inbox > 0 {
        println!("Inbox events awaiting processing: {}", status.inbox);
    }
    if status.wait_seconds > 0 {
        println!("Longest send wait: {}s", status.wait_seconds);
    }
    if status.uncertain > 0 {
        println!(
            "Stop the listener and run byte queue reconcile. Unconfirmed sends are not retried."
        );
    }
    Ok(())
}

fn reconcile() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let profile = Profile::from_env()?;
    let _lock = profile.lock()?;
    let mut db = profile.open()?;
    let status = db.queue_status()?;
    if status.uncertain == 0 && status.recovery_gaps == 0 {
        println!("No unconfirmed replies.");
        return Ok(());
    }
    if !db.has_session()? {
        return Err("sign in with byte login first".into());
    }
    let bytes = db
        .load_session(&profile.session_key(false)?)?
        .ok_or("missing session")?;
    db.upgrade()?;
    let matched = byte_telegram::auth::reconcile(&bytes, &db)?;
    let after = db.queue_status()?;
    if status.recovery_gaps > after.recovery_gaps {
        println!("Saved Messages history verified from the last checkpoint.");
    }
    println!("Matched: {matched}  Unconfirmed: {}", after.uncertain);
    Ok(())
}
