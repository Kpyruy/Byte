use super::{DENIED, Result, asset, auth_asset, bearer, equal, loopback, protect, runtime, token};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use byte::{profile::Profile, storage::Storage};
use byte_telegram::auth::{
    LoginField,
    web::{Prompt as SignInPrompt, Start, sign_in},
};
use rpassword as terminal_input;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, IsTerminal},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use zeroize::Zeroizing;

const LONG_POLL: Duration = Duration::from_secs(6);
const RESULT_WINDOW: Duration = Duration::from_secs(15);
const RESPONSE_GRACE: Duration = Duration::from_secs(2);
type Reply<T> = std::result::Result<Json<T>, StatusCode>;

#[derive(Clone, Serialize)]
struct Step {
    step: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    qr: Option<String>,
    #[serde(rename = "qrExpiresAtMs", skip_serializing_if = "Option::is_none")]
    qr_expires_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<&'static str>,
}

impl Step {
    fn new(step: &'static str) -> Self {
        Self {
            step,
            hint: None,
            qr: None,
            qr_expires_at_ms: None,
            failure: None,
        }
    }
}

struct Flow {
    changes: watch::Sender<u64>,
    retry_at: Option<Instant>,
    stage: &'static str,
    launch: Option<String>,
    session_bearer: String,
    step: Step,
    input: Option<mpsc::Sender<Zeroizing<String>>>,
    start: Option<mpsc::Sender<Start>>,
    opened: Option<oneshot::Sender<()>>,
    cancel: Option<oneshot::Sender<()>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    #[serde(flatten)]
    step: Step,
    stage: &'static str,
    revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after_ms: Option<u64>,
}

impl Flow {
    fn publish(&mut self, step: Step) {
        self.step = step;
        self.changes.send_modify(|revision| *revision += 1);
    }

    fn progress(&self) -> Progress {
        let mut step = self.step.clone();
        if step.qr_expires_at_ms.is_some_and(|expires| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .is_ok_and(|now| now.as_millis() >= u128::from(expires))
        }) {
            step.qr = None;
            step.qr_expires_at_ms = None;
        }
        Progress {
            step,
            stage: self.stage,
            revision: *self.changes.borrow(),
            retry_after_ms: self.retry_at.and_then(|retry| {
                let remaining = retry.checked_duration_since(Instant::now())?;
                let ms = remaining.as_nanos().div_ceil(1_000_000) as u64;
                (ms > 0).then_some(ms)
            }),
        }
    }

    fn fail(&mut self, failure: byte_telegram::auth::web::Failure) {
        self.input = None;
        self.retry_at = failure
            .wait
            .and_then(|wait| Instant::now().checked_add(wait));
        let category = match failure.reason {
            "network"
            | "Telegram timed out. Check active sessions before retrying"
            | "Telegram transport stopped unexpectedly. Check session status"
            | "invalid data center"
            | "invalid data center migration"
            | "invalid Telegram data center migration"
            | "data center switch failed" => "network",
            "limit" => "limit",
            "api" | "invalid Telegram application credentials" => "api",
            "phone" | "invalid phone number" => "phone",
            "delivery"
            | "unsupported web code delivery"
            | "Telegram requires payment to deliver the login code"
            | "an existing Telegram account is required" => "delivery",
            "code" => "code",
            "two_factor" | "unsupported Telegram 2FA method" | "invalid Telegram 2FA challenge" => {
                "two_factor"
            }
            _ if self.stage == "save" => "storage",
            _ => "unknown",
        };
        if category == "two_factor" {
            self.stage = "two_factor";
        }
        self.publish(Step {
            failure: Some(category),
            ..Step::new("failed")
        });
    }
    fn close(&mut self) {
        self.launch = None;
        self.input = None;
        self.start = None;
        self.opened = None;
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        if !matches!(self.step.step, "done" | "closed") {
            self.publish(Step::new("closed"));
        }
    }
}

#[derive(Clone)]
struct App {
    flow: Arc<Mutex<Flow>>,
    stop: Arc<Notify>,
    observed: Arc<Notify>,
}

#[derive(Deserialize)]
struct Launch {
    launch: String,
}
#[derive(Serialize)]
struct Started {
    #[serde(rename = "token")]
    session_bearer: String,
}

async fn launch(State(app): State<App>, Json(input): Json<Launch>) -> Reply<Started> {
    let mut flow = app
        .flow
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if flow.step.step == "closed" {
        return Err(StatusCode::GONE);
    }
    if !flow
        .launch
        .as_ref()
        .is_some_and(|secret| equal(secret, &input.launch))
    {
        return Err(DENIED);
    }
    flow.launch = None;
    if let Some(opened) = flow.opened.take() {
        let _ = opened.send(());
    }
    Ok(Json(Started {
        session_bearer: flow.session_bearer.clone(),
    }))
}

#[derive(Deserialize)]
struct Input {
    action: String,
    value: String,
    after: Option<u64>,
}

async fn step(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Input>,
) -> Reply<Progress> {
    if input.action == "poll" {
        return poll(&app, &headers, input.after).await;
    }
    let value = Zeroizing::new(input.value);
    let mut flow = app
        .flow
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    authorize(&flow, &headers)?;
    if input.action == "cancel" {
        flow.close();
        app.stop.notify_one();
        return Ok(Json(flow.progress()));
    }
    if flow.step.step == "failed" && input.action == "retry" {
        if flow.retry_at.is_some_and(|time| Instant::now() < time) {
            return Ok(Json(flow.progress()));
        }
        flow.retry_at = None;
        flow.stage = "setup";
        flow.publish(Step::new("start"));
        return Ok(Json(flow.progress()));
    }
    match (flow.step.step, input.action.as_str()) {
        ("start", "phone") if LoginField::Phone.valid(&value) => {
            flow.start
                .as_ref()
                .ok_or(StatusCode::CONFLICT)?
                .try_send(Start::Phone(value))
                .map_err(|_| StatusCode::CONFLICT)?;
        }
        ("start", "qr") if value.is_empty() => {
            flow.start
                .as_ref()
                .ok_or(StatusCode::CONFLICT)?
                .try_send(Start::Qr)
                .map_err(|_| StatusCode::CONFLICT)?;
        }
        ("code", "code")
            if (1..=16).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit()) =>
        {
            flow.input
                .take()
                .ok_or(StatusCode::CONFLICT)?
                .try_send(value)
                .map_err(|_| StatusCode::CONFLICT)?;
        }
        ("password", "password") if (1..=256).contains(&value.len()) => {
            flow.input
                .take()
                .ok_or(StatusCode::CONFLICT)?
                .try_send(value)
                .map_err(|_| StatusCode::CONFLICT)?;
        }
        _ => return Err(StatusCode::BAD_REQUEST),
    }
    flow.stage = match input.action.as_str() {
        "qr" => "qr",
        "phone" => "phone",
        "code" => "code",
        "password" => "two_factor",
        _ => unreachable!("validated sign-in action"),
    };
    flow.publish(Step::new("pending"));
    Ok(Json(flow.progress()))
}

fn authorize(flow: &Flow, headers: &HeaderMap) -> std::result::Result<(), StatusCode> {
    if flow.launch.is_some()
        || !bearer(headers).is_some_and(|value| equal(&flow.session_bearer, value))
    {
        return Err(DENIED);
    }
    if flow.step.step == "closed" {
        return Err(StatusCode::GONE);
    }
    Ok(())
}

async fn poll(app: &App, headers: &HeaderMap, after: Option<u64>) -> Reply<Progress> {
    let mut changes = {
        let flow = app
            .flow
            .lock()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        authorize(&flow, headers)?;
        let progress = flow.progress();
        if progress.step.step == "done" {
            app.observed.notify_one();
        }
        if after != Some(progress.revision) || !matches!(progress.step.step, "pending" | "qr") {
            return Ok(Json(progress));
        }
        flow.changes.subscribe()
    };
    let _ = tokio::time::timeout(LONG_POLL, changes.changed()).await;
    let flow = app
        .flow
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    authorize(&flow, headers)?;
    let progress = flow.progress();
    if progress.step.step == "done" {
        app.observed.notify_one();
    }
    Ok(Json(progress))
}

fn router(app: App) -> Router {
    Router::new()
        .route("/", get(|| async { asset("/auth/index.html") }))
        .route("/assets/{name}", get(auth_asset))
        .route("/api/auth/start", post(launch))
        .route("/api/auth/step", post(step))
        .with_state(app)
}

fn qr_image(bytes: &[u8]) -> Result<String> {
    let url = Zeroizing::new(format!(
        "tg://login?token={}",
        URL_SAFE_NO_PAD.encode(bytes)
    ));
    let code = qrcode::QrCode::new(url.as_bytes())?;
    let width = code.width() + 8;
    let mut pixels = vec![255; width * width];
    for y in 0..code.width() {
        for x in 0..code.width() {
            if code[(x, y)] == qrcode::Color::Dark {
                pixels[(y + 4) * width + x + 4] = 0;
            }
        }
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width as u32, width as u32);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.write_header()?.write_image_data(&pixels)?;
    Ok(format!("data:image/png;base64,{}", STANDARD.encode(&png)))
}

fn credentials() -> Result<(i32, Zeroizing<String>)> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err("Web sign-in requires a terminal for Telegram application credentials".into());
    }
    let api = Zeroizing::new(terminal_input::prompt_password("Telegram API ID: ")?);
    let hash = Zeroizing::new(terminal_input::prompt_password("Telegram API hash: ")?);
    if !LoginField::ApiId.valid(&api) || !LoginField::ApiHash.valid(&hash) {
        return Err("invalid Telegram application credentials".into());
    }
    Ok((api.parse()?, hash))
}

pub(crate) fn run() -> Result<()> {
    let profile = Profile::from_env()?;
    let _lock = profile.lock()?;
    let mut db = profile.open()?;
    if db.has_session()? {
        return Err(
            "This profile already has a saved session. Use byte login to recover it".into(),
        );
    }
    let (api, hash) = credentials()?;
    let key = profile.session_key(true)?;
    runtime()?.block_on(async {
        let listener = loopback(0).await?;
        let host = listener.local_addr()?.to_string();
        let origin = format!("http://{host}");
        let launch_link = token()?;
        let (start, mut starts) = mpsc::channel(1);
        let (opened, opening) = oneshot::channel();
        let (cancel, mut cancelled) = oneshot::channel();
        let app = App {
            flow: Arc::new(Mutex::new(Flow {
                changes: watch::channel(0).0,
                retry_at: None,
                stage: "setup",
                launch: Some(launch_link.clone()),
                session_bearer: token()?,
                step: Step::new("start"),
                input: None,
                start: Some(start),
                opened: Some(opened),
                cancel: Some(cancel),
            })),
            stop: Arc::new(Notify::new()),
            observed: Arc::new(Notify::new()),
        };
        let router = protect(router(app.clone()), host, origin.clone());
        eprintln!("Open in your local browser: {origin}/#{launch_link}");
        let worker = app.flow.clone();
        let thread = std::thread::Builder::new()
            .name("byte-web-sign-in".into())
            .spawn(move || {
                if opening.blocking_recv().is_err() {
                    return;
                }
                let mut prewarm = true;
                loop {
                let flow = worker.clone();
                    let result = sign_in(
                        api,
                        hash.clone(),
                        starts.recv(),
                        std::mem::take(&mut prewarm),
                        async |prompt| present_prompt(&flow, prompt).await,
                        async { let _ = (&mut cancelled).await; },
                        |bytes| save(&flow, &mut db, &key, bytes),
                    );
                let Ok(mut flow) = worker.lock() else { break };
                if matches!(flow.step.step, "closed" | "done") {
                    break;
                }
                if let Err(failure) = result {
                    flow.fail(failure);
                }
                }
            })?;
        let monitor = app.clone();
        let shutdown = async move {
            let finished = async {
                let mut changes = monitor.flow.lock().ok().map(|flow| flow.changes.subscribe());
                while let Some(changes) = &mut changes {
                    if monitor.flow.lock().is_ok_and(|flow| flow.step.step == "done") {
                        let _ = tokio::time::timeout(RESULT_WINDOW, monitor.observed.notified()).await;
                        break;
                    }
                    if changes.changed().await.is_err() { break; }
                }
            };
            tokio::select! {
                _ = finished => tokio::time::sleep(RESPONSE_GRACE).await,
                _ = monitor.stop.notified() => tokio::time::sleep(RESPONSE_GRACE).await,
                _ = tokio::signal::ctrl_c() => {}
            }
            if let Ok(mut flow) = monitor.flow.lock() {
                flow.close();
            }
        };
        let mut listener_task = tokio::spawn(async move { axum::serve(listener, router).await });
        let result = tokio::select! {
            result = &mut listener_task => result.map_err(io::Error::other).and_then(|result| result),
            _ = shutdown => {
                listener_task.abort();
                let _ = listener_task.await;
                Ok(())
            }
        };
        if let Ok(mut flow) = app.flow.lock() {
            flow.close();
        }
        thread.join().map_err(|_| "sign-in worker failed")?;
        Ok(result?)
    })
}

async fn present_prompt(
    flow: &Mutex<Flow>,
    event: SignInPrompt<'_>,
) -> std::result::Result<Zeroizing<String>, &'static str> {
    let stage = match event {
        SignInPrompt::QrRefresh | SignInPrompt::QrScanned | SignInPrompt::Saving => {
            Step::new("pending")
        }
        SignInPrompt::Qr(bytes, expires) => {
            let began = Instant::now();
            let rendered = qr_image(bytes);
            eprintln!(
                "Web sign-in QR rendering: {} ms",
                began.elapsed().as_millis()
            );
            let qr = rendered.map_err(|_| "QR rendering failed")?;
            Step {
                qr: Some(qr),
                qr_expires_at_ms: Some(expires),
                ..Step::new("qr")
            }
        }
        SignInPrompt::Field(field, rejected) => {
            let mut step = match field {
                LoginField::Code => Step::new("code"),
                LoginField::Password(hint) => Step {
                    hint: hint.map(|hint| {
                        hint.chars()
                            .filter(|c| !crate::worker::unsafe_text(*c))
                            .take(128)
                            .collect()
                    }),
                    ..Step::new("password")
                },
                _ => return Err("unexpected sign-in prompt"),
            };
            if rejected {
                step.failure = Some("wrong_password");
            }
            let (send, mut receive) = mpsc::channel(1);
            {
                let mut flow = flow.lock().map_err(|_| "sign-in closed")?;
                if flow.step.step == "closed" {
                    return Err("sign-in cancelled");
                }
                flow.stage = if step.step == "password" {
                    "two_factor"
                } else {
                    "code"
                };
                flow.input = Some(send);
                flow.publish(step);
            }
            return receive.recv().await.ok_or("sign-in cancelled");
        }
    };
    let mut flow = flow.lock().map_err(|_| "sign-in closed")?;
    if flow.step.step == "closed" {
        return Err("sign-in cancelled");
    }
    match event {
        SignInPrompt::Saving => flow.stage = "save",
        SignInPrompt::QrScanned => flow.stage = "account",
        SignInPrompt::QrRefresh | SignInPrompt::Qr(..) => flow.stage = "qr",
        SignInPrompt::Field(..) => unreachable!("field prompts return before publishing"),
    }
    flow.publish(stage);
    flow.input = None;
    Ok(Zeroizing::new(String::new()))
}

fn save(
    flow: &Mutex<Flow>,
    db: &mut Storage,
    key: &byte::storage::SessionKey,
    bytes: &[u8],
) -> std::result::Result<(), &'static str> {
    let mut flow = flow.lock().map_err(|_| "sign-in closed")?;
    if flow.step.step == "closed" {
        return Err("sign-in cancelled");
    }
    if db
        .has_session()
        .map_err(|_| "could not check saved session")?
    {
        return Err("saved session already exists");
    }
    db.save_session(key, bytes)
        .map_err(|_| "could not save session")?;
    flow.publish(Step::new("done"));
    Ok(())
}

#[cfg(all(test, byte_local_tests))]
#[path = "../../tests/unit/web_auth.rs"]
mod tests;
