use super::{
    DENIED, Result, asset, bearer, equal, loopback, miniapp_asset, protect, runtime, token,
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use byte::{
    profile::Profile,
    storage::{
        Storage,
        web::{WebModule, WebOwner},
    },
};
use openssl::{hash::MessageDigest, pkey::PKey, sign::Signer};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

const INIT_TTL: i64 = 120;
const SESSION_TTL: i64 = 300;
type Reply<T> = std::result::Result<Json<T>, StatusCode>;
const FAILED: StatusCode = StatusCode::INTERNAL_SERVER_ERROR;

#[derive(Clone)]
struct App {
    db: Arc<Storage>,
    owner: WebOwner,
    bot: Arc<Zeroizing<String>>,
    sessions: Arc<Mutex<BTreeMap<String, Session>>>,
    process: Arc<ProcessStats>,
}

struct Session {
    expires: i64,
    action: String,
}

struct ProcessStats {
    started: Instant,
    ticks_per_second: f64,
    page_kib: Option<u64>,
    previous: Mutex<Option<(Instant, u64)>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Stats {
    cpu_percent: Option<f64>,
    #[serde(rename = "rssKiB")]
    rss_kib: Option<u64>,
    uptime_seconds: u64,
}

impl ProcessStats {
    fn new() -> Self {
        // These POSIX queries return positive values or -1 on failure.
        let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        Self {
            started: Instant::now(),
            ticks_per_second,
            page_kib: u64::try_from(page_size).ok().map(|bytes| bytes / 1024),
            previous: Mutex::default(),
        }
    }

    fn read(&self) -> Stats {
        let mut stats = Stats {
            cpu_percent: None,
            rss_kib: None,
            uptime_seconds: self.started.elapsed().as_secs(),
        };
        let sampled = Instant::now();
        let Ok(raw) = std::fs::read("/proc/self/stat") else {
            return stats;
        };
        let Some((ticks, start, pages)) = process_fields(&raw) else {
            return stats;
        };
        stats.rss_kib = self.page_kib.and_then(|kib| pages.checked_mul(kib));
        if self.ticks_per_second > 0.0 {
            stats.cpu_percent = self.cpu(sampled, ticks);
            let mut boot = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // Linux reports the process start tick relative to boot.
            if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut boot) } == 0 {
                let uptime = boot.tv_sec as f64 + boot.tv_nsec as f64 / 1e9
                    - start as f64 / self.ticks_per_second;
                stats.uptime_seconds = uptime.max(0.0) as u64;
            }
        }
        stats
    }

    fn cpu(&self, now: Instant, ticks: u64) -> Option<f64> {
        let mut sample = self.previous.lock().ok()?;
        let Some((previous, before)) = *sample else {
            *sample = Some((now, ticks));
            return None;
        };
        let elapsed = now.checked_duration_since(previous)?;
        if elapsed < Duration::from_millis(100) {
            return None;
        }
        let delta = ticks.checked_sub(before)?;
        *sample = Some((now, ticks));
        Some(100.0 * delta as f64 / self.ticks_per_second / elapsed.as_secs_f64())
    }
}

fn process_fields(stat: &[u8]) -> Option<(u64, u64, u64)> {
    // comm can contain spaces, parentheses and non-UTF-8 bytes.
    let end = stat.iter().rposition(|byte| *byte == b')')?;
    let tail = std::str::from_utf8(&stat[end + 1..]).ok()?;
    let mut fields = tail.split_ascii_whitespace(); // starts at field 3 (state)
    let user: u64 = fields.nth(11)?.parse().ok()?;
    let system = fields.next()?.parse().ok()?;
    let start = fields.nth(6)?.parse().ok()?;
    let pages = fields.nth(1)?.parse().ok()?;
    Some((user.checked_add(system)?, start, pages))
}

struct InitData {
    replay: String,
    expires: i64,
}

fn hmac(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let key = PKey::hmac(key)?;
    let mut signer = Signer::new(MessageDigest::sha256(), &key)?;
    Ok(signer.sign_oneshot_to_vec(data)?)
}

fn verify(input: &str, bot: &str, owner: i64, now: i64) -> Result<InitData> {
    let mut values = BTreeMap::new();
    let mut hash = None;
    for (key, value) in form_urlencoded::parse(input.as_bytes()) {
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            || value.contains(['\n', '\r', '\0', '\u{fffd}'])
        {
            return Err("invalid init data".into());
        }
        if key == "hash" {
            if hash.replace(value).is_some() {
                return Err("duplicate init hash".into());
            }
        } else if values.insert(key, value).is_some() {
            return Err("duplicate init field".into());
        }
    }
    let hash = hash.ok_or("missing init hash")?;
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid init hash".into());
    }
    let mut payload = String::new();
    for (key, value) in &values {
        if !payload.is_empty() {
            payload.push('\n');
        }
        payload.push_str(key);
        payload.push('=');
        payload.push_str(value);
    }
    let signing_key = Zeroizing::new(hmac(b"WebAppData", bot.as_bytes())?);
    let digest = hmac(&signing_key, payload.as_bytes())?;
    let expected = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    if !equal(&expected, &hash.to_ascii_lowercase()) {
        return Err("invalid init signature".into());
    }
    #[derive(Deserialize)]
    struct User {
        id: i64,
    }
    let user: User = serde_json::from_str(values.get("user").ok_or("missing init user")?)?;
    let issued: i64 = values
        .get("auth_date")
        .ok_or("missing init date")?
        .parse()?;
    let age = now.checked_sub(issued).ok_or("invalid init date")?;
    if user.id != owner || !(0..INIT_TTL).contains(&age) {
        return Err("init authorization denied".into());
    }
    let expires = issued.checked_add(INIT_TTL).ok_or("invalid init date")?;
    Ok(InitData {
        replay: expected,
        expires,
    })
}

pub(crate) fn now() -> Result<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )?)
}

#[derive(Serialize)]
struct Snapshot {
    connected: bool,
    prefix: char,
    language: &'static str,
    modules: Vec<WebModule>,
    errors: Vec<String>,
    action: String,
}

fn snapshot(db: &Storage, action: String) -> Result<Snapshot> {
    let (prefix, language) = db.command_settings()?;
    Ok(Snapshot {
        connected: db.has_session()?,
        prefix,
        language,
        modules: db.web_modules()?,
        errors: db.web_errors()?,
        action,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ticket {
    init_data: String,
}
#[derive(Serialize)]
struct Started {
    #[serde(rename = "token")]
    session_bearer: String,
    snapshot: Snapshot,
}

async fn start(State(app): State<App>, Json(input): Json<Ticket>) -> Reply<Started> {
    let now = now().map_err(|_| FAILED)?;
    let init = verify(&input.init_data, &app.bot, app.owner.id, now).map_err(|_| DENIED)?;
    let mut sessions = app.sessions.lock().map_err(|_| FAILED)?;
    sessions.retain(|_, session| session.expires > now);
    if sessions.len() >= 16 {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let session_bearer = token().map_err(|_| FAILED)?;
    let action = super::token().map_err(|_| FAILED)?;
    let snapshot = snapshot(&app.db, action.clone()).map_err(|_| FAILED)?;
    if !app
        .db
        .claim_web_ticket(app.owner, init.replay, now, init.expires)
        .map_err(|_| FAILED)?
    {
        return Err(DENIED);
    }
    sessions.insert(
        session_bearer.clone(),
        Session {
            expires: now + SESSION_TTL,
            action,
        },
    );
    Ok(Json(Started {
        session_bearer,
        snapshot,
    }))
}

#[derive(Deserialize)]
struct Change {
    prefix: String,
    language: String,
    action: String,
}
async fn change(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Change>,
) -> Reply<Snapshot> {
    let bearer = bearer(&headers).ok_or(DENIED)?;
    let now = now().map_err(|_| FAILED)?;
    let mut sessions = app.sessions.lock().map_err(|_| FAILED)?;
    let session = sessions
        .get_mut(bearer)
        .filter(|session| session.expires > now)
        .ok_or(DENIED)?;
    if !equal(&session.action, &input.action) {
        return Err(StatusCode::CONFLICT);
    }
    if !matches!(input.prefix.as_str(), "." | "!" | "/")
        || !matches!(input.language.as_str(), "en" | "uk")
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let action = token().map_err(|_| FAILED)?;
    if !app
        .db
        .apply_web_settings(
            app.owner,
            (input.prefix, input.language),
            input.action,
            now,
            session.expires,
        )
        .map_err(|_| FAILED)?
    {
        return Err(StatusCode::CONFLICT);
    }
    session.action = action.clone();
    Ok(Json(snapshot(&app.db, action).map_err(|_| FAILED)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatsRequest {}

async fn stats(
    State(app): State<App>,
    headers: HeaderMap,
    Json(_): Json<StatsRequest>,
) -> Reply<Stats> {
    let bearer = bearer(&headers).ok_or(DENIED)?;
    let now = now().map_err(|_| FAILED)?;
    if !app
        .sessions
        .lock()
        .map_err(|_| FAILED)?
        .get(bearer)
        .is_some_and(|session| session.expires > now)
        || !app.db.web_owner_current(app.owner).map_err(|_| FAILED)?
    {
        return Err(DENIED);
    }
    Ok(Json(app.process.read()))
}

fn router(app: App) -> Router {
    Router::new()
        .route("/", get(|| async { asset("/miniapp/index.html") }))
        .route("/assets/{name}", get(miniapp_asset))
        .route("/api/app/session", post(start))
        .route("/api/app/settings", post(change))
        .route("/api/app/stats", post(stats))
        .with_state(app)
}

pub(crate) fn run(port: u16, origin: &str) -> Result<()> {
    let process = Arc::new(ProcessStats::new());
    let address = reqwest::Url::parse(origin)?;
    if address.scheme() != "https" || address.origin().ascii_serialization() != origin {
        return Err("Mini App requires one exact HTTPS origin".into());
    }
    let host = origin
        .strip_prefix("https://")
        .ok_or("invalid HTTPS origin")?
        .to_owned();
    let profile = Profile::from_env()?;
    let db = profile.open()?;
    let owner = db.web_owner(&profile.session_key(false)?)?;
    let bot = crate::helper::read_bot_credential(&profile)?;
    let app = App {
        db: Arc::new(db),
        owner,
        bot: Arc::new(bot),
        sessions: Arc::default(),
        process,
    };
    runtime()?.block_on(async move {
        let listener = loopback(port).await?;
        eprintln!("Mini App listening on {}", listener.local_addr()?);
        axum::serve(listener, protect(router(app), host, origin.into()))
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await?;
        Ok(())
    })
}

#[cfg(all(test, byte_local_tests))]
#[path = "../../tests/unit/miniapp.rs"]
mod tests;
