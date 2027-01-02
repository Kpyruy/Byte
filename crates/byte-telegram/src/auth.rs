//! Interactive user authorization. Only the home DC is needed to resume login.
pub mod helper;
mod limits;
mod login;
mod saved;
mod saved_events;
pub mod web;
pub(crate) use limits::wait;
pub use login::{login, relogin};
pub(crate) use saved::reply_request;
pub use saved::{ListenMode, listen, listen_with_modules, reconcile};
pub use saved_events::{
    Delivery, Dialog, Outcome, PAGE, RECOVERY_GAP, SavedEvent, SavedRecovery, SavedRevision,
    SendIntent,
};

use grammers_client::{
    Client, InvocationError, SenderPool,
    sender::{ConnectionParams, NoRetries, SenderPoolHandle},
    session::{Session, SessionData, storages::MemorySession},
    tl::{
        RemoteCall,
        enums::{InputUser, User, User::User as FullUser},
        functions::users::GetUsers,
    },
};
use std::{sync::Arc, time::Duration};
use tokio::{runtime::Builder, time::timeout};
use zeroize::Zeroizing;

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "invalid session data";
const REVOKED: &str = "Telegram session is no longer authorized";
const WAIT: Duration = Duration::from_secs(45);

fn error(err: InvocationError) -> &'static str {
    match err {
        InvocationError::Rpc(e) if e.code == 420 => {
            "Telegram rate limit reached. Wait before retrying"
        }
        InvocationError::Rpc(e) if e.code == 401 => REVOKED,
        e if e.is("API_ID_INVALID") => "invalid Telegram API credentials",
        e if e.is("PHONE_NUMBER_INVALID") => "invalid phone number",
        e if e.is("PHONE_CODE_EXPIRED") => {
            "expired login code. Run byte login to request a new code"
        }
        e if e.is("PHONE_CODE_*") => "invalid or expired login code",
        e if e.is("PASSWORD_HASH_INVALID") => "invalid 2FA password",
        e if e.is("SRP_ID_INVALID") => "2FA challenge expired. Run byte login again",
        _ => "Telegram request failed",
    }
}

async fn timed<T, E>(
    request: impl Future<Output = std::result::Result<T, E>>,
) -> Result<std::result::Result<T, E>> {
    timeout(WAIT, request)
        .await
        .map_err(|_| "Telegram timed out. Check active sessions before retrying")
}

fn encode(session: &MemorySession, api_id: i32, owner: i64) -> Result<Zeroizing<Vec<u8>>> {
    let dc = session.home_dc_id().map_err(|_| INVALID)?;
    let option = session.dc_option(dc).map_err(|_| INVALID)?.ok_or(INVALID)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(273));
    bytes.push(1);
    bytes.extend(api_id.to_le_bytes());
    bytes.extend(owner.to_le_bytes());
    bytes.extend(dc.to_le_bytes());
    bytes.extend_from_slice(option.auth_key.as_ref().ok_or(INVALID)?);
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Result<(i32, i64, MemorySession)> {
    if bytes.len() != 273 || bytes[0] != 1 {
        return Err(INVALID);
    }
    let api_id = i32::from_le_bytes(bytes[1..5].try_into().map_err(|_| INVALID)?);
    let owner = i64::from_le_bytes(bytes[5..13].try_into().map_err(|_| INVALID)?);
    let dc = i32::from_le_bytes(bytes[13..17].try_into().map_err(|_| INVALID)?);
    if api_id <= 0 || owner <= 0 {
        return Err(INVALID);
    }
    let mut data = SessionData {
        home_dc: dc,
        ..Default::default()
    };
    data.dc_options.get_mut(&dc).ok_or(INVALID)?.auth_key =
        Some(bytes[17..].try_into().map_err(|_| INVALID)?);
    Ok((api_id, owner, data.into()))
}

pub fn saved_owner(bytes: &[u8]) -> Result<i64> {
    decode(bytes).map(|(_, owner, _)| owner)
}

type Updates = tokio::sync::mpsc::Receiver<grammers_client::session::updates::UpdatesLike>;

struct Connection {
    session: Arc<MemorySession>,
    client: Client,
    handle: SenderPoolHandle,
    updates: Updates,
    runner: tokio::task::JoinSet<()>,
}

impl Connection {
    fn new(api_id: i32, session: MemorySession) -> Self {
        let session = Arc::new(session);
        let pool = SenderPool::with_configuration(
            session.clone(),
            api_id,
            ConnectionParams {
                retry_policy: Box::new(NoRetries),
                device_model: "Byte CLI".into(),
                ..Default::default()
            },
        );
        let handle = pool.handle.thin.clone();
        let client = Client::new(pool.handle);
        let mut runner = tokio::task::JoinSet::new();
        runner.spawn(pool.runner.run());
        Self {
            session,
            client,
            handle,
            updates: pool.updates,
            runner,
        }
    }

    async fn run<T>(
        self,
        action: impl AsyncFnOnce(&Client, &MemorySession, SenderPoolHandle, Updates) -> Result<T>,
    ) -> Result<T> {
        let Self {
            session,
            client,
            handle,
            updates,
            mut runner,
        } = self;
        let result = action(&client, &session, handle, updates).await;
        client.disconnect();
        if let Ok(Some(Err(_))) = timeout(Duration::from_secs(3), runner.join_next()).await {
            return Err("Telegram transport stopped unexpectedly. Check session status");
        }
        result
    }
}

fn connected<T>(
    api_id: i32,
    session: MemorySession,
    action: impl AsyncFnOnce(&Client, &MemorySession, SenderPoolHandle, Updates) -> Result<T>,
) -> Result<T> {
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "cannot start Telegram runtime")?;
    runtime.block_on(async { Connection::new(api_id, session).run(action).await })
}

#[derive(Clone, Copy)]
pub enum LoginField<'a> {
    ApiId,
    ApiHash,
    Phone,
    Code,
    Password(Option<&'a str>),
}

impl LoginField<'_> {
    pub fn valid(self, value: &str) -> bool {
        match self {
            Self::ApiId => {
                value.bytes().all(|b| b.is_ascii_digit())
                    && value.parse::<i32>().is_ok_and(|id| id > 0)
            }
            Self::ApiHash => value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit()),
            Self::Phone => {
                let digits = value.strip_prefix('+').unwrap_or(value);
                (2..=15).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
            }
            Self::Code | Self::Password(_) => !value.is_empty(),
        }
    }
}

trait Requests {
    async fn request<R: RemoteCall>(&self, request: &R) -> grammers_client::Result<R::Return>;
}

impl Requests for Client {
    async fn request<R: RemoteCall>(&self, request: &R) -> grammers_client::Result<R::Return> {
        self.invoke(request).await
    }
}

fn owner_id(user: &User) -> Result<i64> {
    match user {
        FullUser(user) if user.is_self && !user.bot && user.id > 0 => Ok(user.id),
        _ => Err("unexpected Telegram account"),
    }
}

async fn get_owner(requests: &impl Requests) -> grammers_client::Result<Option<i64>> {
    let users = requests
        .request(&GetUsers {
            id: vec![InputUser::UserSelf],
        })
        .await?;
    Ok(match users.as_slice() {
        [user] => owner_id(user).ok(),
        _ => None,
    })
}

fn verify_owner(me: Option<i64>, owner: i64) -> Result<()> {
    if me != Some(owner) {
        return Err("Telegram owner mismatch");
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessionStatus {
    Authorized,
    Revoked,
    SignedOut,
}

fn revoked(err: &InvocationError) -> bool {
    matches!(
        err,
        InvocationError::Rpc(e) if e.code == 401 && matches!(
            e.name.as_str(),
            "AUTH_KEY_UNREGISTERED" | "SESSION_REVOKED" | "SESSION_EXPIRED"
        )
    )
}

async fn check_session(
    requests: &impl Requests,
    owner: i64,
    logout: bool,
) -> Result<SessionStatus> {
    let me = match timed(get_owner(requests)).await? {
        Ok(me) => me,
        Err(err) if revoked(&err) => return Ok(SessionStatus::Revoked),
        Err(err) => return Err(error(err)),
    };
    verify_owner(me, owner)?;
    if !logout {
        return Ok(SessionStatus::Authorized);
    }
    match timed(requests.request(&grammers_client::tl::functions::auth::LogOut {})).await? {
        Ok(_) => Ok(SessionStatus::SignedOut),
        Err(err) if revoked(&err) => Ok(SessionStatus::Revoked),
        Err(err) => Err(error(err)),
    }
}

pub fn check(bytes: &[u8], logout: bool) -> Result<SessionStatus> {
    let (api_id, owner, session) = decode(bytes)?;
    connected(api_id, session, async move |client, _, _, _| {
        check_session(client, owner, logout).await
    })
}

#[cfg(all(test, byte_local_tests))]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/unit/auth.rs"));
