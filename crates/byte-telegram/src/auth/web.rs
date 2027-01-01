use super::{
    Connection, LoginField, Requests, Result, encode,
    login::{authorize_async, password, phone_request, store_authorization},
    saved_owner, timed,
};
use grammers_client::{
    InvocationError,
    session::{Session, storages::MemorySession, updates::UpdatesLike},
    tl::{
        enums::{Update, Updates, auth::LoginToken as QrResponse},
        functions::{
            auth::{ExportLoginToken, ImportLoginToken},
            help::GetNearestDc,
        },
    },
};
use std::{
    cell::Cell,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

pub enum Start {
    Phone(Zeroizing<String>),
    Qr,
}

pub enum Prompt<'a> {
    Field(LoginField<'a>, bool),
    Qr(&'a [u8], u64),
    QrRefresh,
    QrScanned,
    Saving,
}

pub(super) fn rpc_error(err: InvocationError) -> &'static str {
    match err {
        InvocationError::Rpc(ref rpc) if matches!(rpc.code, 420 | 429) => "limit",
        InvocationError::Rpc(ref rpc) if rpc.code == 303 => "network",
        ref err if err.is("API_ID_INVALID") || err.is("API_ID_PUBLISHED_FLOOD") => "api",
        ref err if err.is("PHONE_NUMBER_FLOOD") || err.is("PHONE_PASSWORD_FLOOD") => "limit",
        ref err if err.is("PHONE_NUMBER_INVALID") || err.is("PHONE_NUMBER_BANNED") => "phone",
        ref err if err.is("PHONE_CODE_*") => "code",
        ref err if err.is("PASSWORD_HASH_INVALID") || err.is("SRP_*") => "two_factor",
        ref err
            if err.is("AUTH_RESTART")
                || err.is("UPDATE_APP_TO_LOGIN")
                || err.is("EMAIL_*")
                || err.is("PHONE_NUMBER_APP_SIGNUP_FORBIDDEN")
                || err.is("PHONE_NUMBER_UNOCCUPIED") =>
        {
            "delivery"
        }
        InvocationError::Io(_)
        | InvocationError::Transport(_)
        | InvocationError::Dropped(_)
        | InvocationError::InvalidDc
        | InvocationError::Authentication(_) => "network",
        InvocationError::Rpc(ref rpc) if rpc.code >= 500 => "network",
        _ => "unknown",
    }
}

#[derive(Debug)]
pub struct Failure {
    pub reason: &'static str,
    pub wait: Option<Duration>,
}

fn flood_wait(err: &InvocationError) -> Option<Duration> {
    match err {
        InvocationError::Rpc(rpc) if err.is("FLOOD_WAIT") || err.is("FLOOD_PREMIUM_WAIT") => rpc
            .value
            .filter(|seconds| *seconds > 0)
            .map(|seconds| Duration::from_secs(u64::from(seconds))),
        _ => None,
    }
}

pub fn sign_in(
    api_id: i32,
    api_hash: Zeroizing<String>,
    start: impl Future<Output = Option<Start>>,
    prewarm: bool,
    ask: impl AsyncFnMut(Prompt<'_>) -> Result<Zeroizing<String>>,
    cancel: impl Future<Output = ()>,
    save: impl FnOnce(&[u8]) -> Result<()>,
) -> std::result::Result<(), Failure> {
    sign_in_account(
        api_id,
        api_hash,
        start,
        (prewarm, None, true),
        ask,
        cancel,
        save,
    )
}

/// Uses the same QR flow as web sign-in, preserving the owner of any replaced session.
pub fn sign_in_qr(
    api_id: i32,
    api_hash: Zeroizing<String>,
    previous: Option<&[u8]>,
    ask: impl AsyncFnMut(Prompt<'_>) -> Result<Zeroizing<String>>,
    cancel: impl Future<Output = ()>,
    save: impl FnOnce(&[u8]) -> Result<()>,
) -> std::result::Result<(), Failure> {
    let owner = previous
        .map(saved_owner)
        .transpose()
        .map_err(|reason| Failure { reason, wait: None })?;
    sign_in_account(
        api_id,
        api_hash,
        std::future::ready(Some(Start::Qr)),
        (false, owner, false),
        ask,
        cancel,
        save,
    )
}

fn sign_in_account(
    api_id: i32,
    mut api_hash: Zeroizing<String>,
    start: impl Future<Output = Option<Start>>,
    (prewarm, expected_owner, trace): (bool, Option<i64>, bool),
    mut ask: impl AsyncFnMut(Prompt<'_>) -> Result<Zeroizing<String>>,
    cancel: impl Future<Output = ()>,
    save: impl FnOnce(&[u8]) -> Result<()>,
) -> std::result::Result<(), Failure> {
    if api_id <= 0 || !LoginField::ApiHash.valid(&api_hash) {
        return Err(Failure {
            reason: "invalid Telegram application credentials",
            wait: None,
        });
    }
    let wait = Cell::new(None);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Failure {
            reason: "cannot start Telegram runtime",
            wait: None,
        })?;
    let result = runtime.block_on(async {
        tokio::pin!(cancel);
        let warm = prewarm.then(|| Connection::new(api_id, MemorySession::default()));
        let mut ready = false;
        tokio::pin!(start);
        let start = if let Some(connection) = &warm {
            let began = Instant::now();
            let probe = tokio::time::timeout(
                Duration::from_secs(3),
                connection.client.invoke(&GetNearestDc {}),
            );
            let (selected, reusable) = select_prepared(&mut start, probe, &mut cancel, |result| {
                let ready = matches!(result, Ok(Ok(_)));
                eprintln!(
                    "Web sign-in transport warmup: {} ms (ready: {ready})",
                    began.elapsed().as_millis()
                );
                ready
            })
            .await;
            ready = reusable;
            selected
        } else {
            tokio::select! { biased; _ = &mut cancel => None, start = &mut start => start }
        };
        let start = start.ok_or("sign-in cancelled")?;
        let connection = if ready {
            warm.expect("prepared connection")
        } else {
            drop(warm);
            Connection::new(api_id, MemorySession::default())
        };
        connection
            .run(async |client, session, handle, mut updates| {
                let classify = |err| {
                    wait.set(flood_wait(&err));
                    rpc_error(err)
                };
                let migrate = async |dc| {
                    if session
                        .dc_option(dc)
                        .map_err(|_| "invalid data center")?
                        .is_none()
                    {
                        return Err("invalid data center");
                    }
                    let old = session.home_dc_id().map_err(|_| "invalid data center")?;
                    if old == dc {
                        return Err("invalid data center migration");
                    }
                    handle.disconnect_from_dc(old);
                    session
                        .set_home_dc_id(dc)
                        .await
                        .map_err(|_| "data center switch failed")
                };
                let authorize = async {
                    let authorization = match start {
                        Start::Phone(mut phone) => {
                            if !LoginField::Phone.valid(&phone) {
                                return Err("invalid phone number");
                            }
                            if !phone.starts_with('+') {
                                phone.insert(0, '+');
                            }
                            let request = phone_request(api_id, &mut api_hash, &mut phone);
                            authorize_async(
                                client,
                                request,
                                &mut async |field, rejected| {
                                    ask(Prompt::Field(field, rejected)).await
                                },
                                migrate,
                                true,
                                &classify,
                            )
                            .await?
                        }
                        Start::Qr => {
                            authorize_qr(
                                client,
                                (api_id, api_hash),
                                &mut updates,
                                &mut ask,
                                migrate,
                                &classify,
                                trace,
                            )
                            .await?
                        }
                    };
                    Ok(authorization)
                };
                let auth = tokio::select! {
                    biased;
                    _ = &mut cancel => return Err("sign-in cancelled"),
                    result = authorize => result?,
                };
                let preparing = if matches!(
                    auth,
                    grammers_client::tl::enums::auth::Authorization::Authorization(_)
                ) {
                    ask(Prompt::Saving).await.map(drop)
                } else {
                    Ok(())
                };
                store_authorization(client, auth, expected_owner, |owner| {
                    preparing?;
                    encode(session, api_id, owner).and_then(|bytes| save(&bytes))
                })
                .await
            })
            .await
    });
    result.map_err(|reason| Failure {
        reason,
        wait: wait.get(),
    })
}

struct QrExport(ExportLoginToken);

impl Drop for QrExport {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0.api_hash);
    }
}

async fn authorize_qr(
    requests: &impl Requests,
    (api_id, mut api_hash): (i32, Zeroizing<String>),
    updates: &mut super::Updates,
    ask: &mut impl AsyncFnMut(Prompt<'_>) -> Result<Zeroizing<String>>,
    migrate: impl AsyncFn(i32) -> Result<()>,
    classify: &impl Fn(InvocationError) -> &'static str,
    trace: bool,
) -> Result<grammers_client::tl::enums::auth::Authorization> {
    let request = QrExport(ExportLoginToken {
        api_id,
        api_hash: std::mem::take(&mut *api_hash),
        except_ids: Vec::new(),
    });
    let mut migrated = false;
    let mut next = None;
    loop {
        let began = Instant::now();
        let (step, response) = match next.take() {
            Some(token) => (
                "importLoginToken",
                timed(requests.request(&ImportLoginToken { token })).await,
            ),
            None => (
                "exportLoginToken",
                timed(requests.request(&request.0)).await,
            ),
        };
        if trace {
            eprintln!("Web sign-in {step}: {} ms", began.elapsed().as_millis());
        }
        match response? {
            Ok(QrResponse::Success(value)) => return Ok(value.authorization),
            Ok(QrResponse::MigrateTo(value)) if !migrated => {
                let began = Instant::now();
                migrate(value.dc_id).await?;
                if trace {
                    eprintln!(
                        "Web sign-in QR data center switch: {} ms",
                        began.elapsed().as_millis()
                    );
                }
                migrated = true;
                next = Some(value.token);
            }
            Ok(QrResponse::Token(value)) => {
                let expires =
                    u64::try_from(value.expires).map_err(|_| "invalid Telegram QR expiry")?;
                let deadline = UNIX_EPOCH + Duration::from_secs(expires);
                if value.token.is_empty() || value.token.len() > 256 {
                    return Err("invalid Telegram QR token");
                }
                if deadline > SystemTime::now() {
                    let challenge = Zeroizing::new(value.token);
                    ask(Prompt::Qr(&challenge, expires * 1000)).await?;
                    let until_refresh = deadline
                        .duration_since(SystemTime::now())
                        .unwrap_or_default();
                    ask(wait_for_qr_refresh(updates, until_refresh).await).await?;
                } else {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
            Err(err) if err.is("SESSION_PASSWORD_NEEDED") => {
                return password(
                    requests,
                    &mut async |field, rejected| ask(Prompt::Field(field, rejected)).await,
                    classify,
                    true,
                )
                .await;
            }
            Err(err) => return Err(classify(err)),
            Ok(QrResponse::MigrateTo(_)) => return Err("unexpected QR authorization response"),
        }
    }
}

async fn select_prepared<T, P>(
    mut start: impl Future<Output = Option<T>> + Unpin,
    probe: impl Future<Output = P>,
    mut cancel: impl Future<Output = ()> + Unpin,
    completed: impl FnOnce(P) -> bool,
) -> (Option<T>, bool) {
    tokio::select! {
        biased;
        _ = &mut cancel => (None, false),
        selected = &mut start => (selected, false),
        result = probe => {
            let ready = completed(result);
            let selected = tokio::select! {
                biased;
                _ = &mut cancel => None,
                selected = &mut start => selected,
            };
            (selected, ready)
        }
    }
}

async fn wait_for_qr_refresh(
    updates: &mut super::Updates,
    expires_in: Duration,
) -> Prompt<'static> {
    tokio::select! {
        biased;
        _ = async {
            while let Some(update) = updates.recv().await {
                if login_updated(update) {
                    return;
                }
            }
            std::future::pending::<()>().await;
        } => Prompt::QrScanned,
        _ = tokio::time::sleep(expires_in) => Prompt::QrRefresh,
    }
}

fn login_updated(update: UpdatesLike) -> bool {
    match update {
        UpdatesLike::Updates(Updates::UpdateShort(value)) => {
            matches!(value.update, Update::LoginToken)
        }
        UpdatesLike::Updates(Updates::Updates(value)) => {
            value.updates.contains(&Update::LoginToken)
        }
        UpdatesLike::Updates(Updates::Combined(value)) => {
            value.updates.contains(&Update::LoginToken)
        }
        _ => false,
    }
}

#[cfg(all(test, byte_local_tests))]
#[path = "../../tests/unit/web_auth.rs"]
mod tests;
