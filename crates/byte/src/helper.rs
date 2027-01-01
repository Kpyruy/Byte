mod provision;

use crate::web::{Result, miniapp::now};
use byte::{
    profile::Profile,
    storage::{Storage, web::WebOwner},
};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    time::Duration,
};
use zeroize::Zeroizing;

const BODY_LIMIT: usize = 256 * 1024;

pub(crate) fn read_bot_credential(profile: &Profile) -> Result<Zeroizing<String>> {
    let (path, _) = provision::configured_path(profile)?;
    read_credential(&path)?.ok_or_else(|| {
        "No helper credential file. Run byte helper or configure BYTE_BOT_TOKEN_FILE".into()
    })
}

fn read_credential(path: &std::path::Path) -> Result<Option<Zeroizing<String>>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path);
    let file = match file {
        Ok(file) => file,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && matches!(path.symlink_metadata(), Err(err) if err.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || !matches!(meta.permissions().mode() & 0o777, 0o400 | 0o600) {
        return Err("expected a private bot token file".into());
    }
    let mut credential = Zeroizing::new(String::new());
    file.take(257).read_to_string(&mut credential)?;
    let len = credential.trim_end_matches(['\n', '\r']).len();
    credential.truncate(len);
    let valid = credential.split_once(':').is_some_and(|(id, token)| {
        id.parse::<i64>().is_ok_and(|id| id > 0)
            && id.bytes().all(|b| b.is_ascii_digit())
            && (20..=128).contains(&token.len())
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    });
    if !valid {
        return Err("invalid bot token format".into());
    }
    Ok(Some(credential))
}

#[derive(Debug)]
struct CredentialRejected;
impl std::fmt::Display for CredentialRejected {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(
            "Bot API rejected the helper credential. Configure the correct credential file",
        )
    }
}
impl std::error::Error for CredentialRejected {}

struct Bot {
    client: Client,
    credential: Zeroizing<String>,
    id: i64,
}

impl Bot {
    fn new(credential: Zeroizing<String>) -> Result<Self> {
        let id = credential
            .split_once(':')
            .ok_or("invalid token")?
            .0
            .parse()?;
        let client = Client::builder()
            .tls_backend_rustls()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            client,
            credential,
            id,
        })
    }

    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: &'static str,
        body: Value,
    ) -> Result<T> {
        let url = Url::parse(&format!(
            "https://api.telegram.org/bot{}/{method}",
            *self.credential
        ))
        .map_err(|_| "helper request construction failed")?;
        let mut response = self
            .client
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|_| "helper unavailable")?;
        if matches!(
            response.status(),
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::NOT_FOUND
        ) {
            return Err(CredentialRejected.into());
        }
        if !response.status().is_success() {
            return Err("helper request rejected".into());
        }
        let mut data = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "helper response interrupted")?
        {
            if chunk.len() > BODY_LIMIT - data.len() {
                return Err("helper response too large".into());
            }
            data.extend(chunk);
        }
        #[derive(Deserialize)]
        struct Answer<T> {
            ok: bool,
            result: Option<T>,
        }
        let answer: Answer<T> =
            serde_json::from_slice(&data).map_err(|_| "invalid helper response")?;
        answer
            .result
            .filter(|_| answer.ok)
            .ok_or_else(|| "helper request rejected".into())
    }
}

#[derive(Deserialize)]
struct User {
    id: i64,
}
#[derive(Deserialize)]
struct Chat {
    id: i64,
    #[serde(rename = "type")]
    kind: String,
}
#[derive(Deserialize)]
struct Message {
    from: Option<User>,
    chat: Chat,
    text: Option<String>,
}
#[derive(Deserialize)]
struct StatusMessage {
    message_id: i64,
    from: Option<User>,
    chat: Chat,
}

impl StatusMessage {
    fn is_private_bot_message(&self, bot: i64, owner: i64) -> bool {
        self.message_id > 0
            && self.chat.id == owner
            && self.chat.kind == "private"
            && self.from.as_ref().is_some_and(|user| user.id == bot)
    }
}
#[derive(Deserialize)]
struct Callback {
    id: String,
    from: User,
    data: Option<String>,
    message: Option<StatusMessage>,
}
#[derive(Deserialize)]
struct Update {
    update_id: i64,
    message: Option<Message>,
    callback_query: Option<Callback>,
}

async fn process(bot: &Bot, db: &Storage, owner: WebOwner, update: Update) -> Result<()> {
    // Claim before any effect. An uncertain reply is deliberately skipped on restart.
    if !db.web_owner_current(owner)? || !db.helper_advance(bot.id, update.update_id)? {
        return Ok(());
    }
    if let Some(message) = update.message
        && message.from.is_some_and(|user| user.id == owner.id)
        && message.chat.id == owner.id
        && message.chat.kind == "private"
        && message.text.as_deref() == Some("/start")
    {
        let callback_id = crate::web::token()?;
        let now = now()?;
        if db.issue_callback(bot.id, callback_id.clone(), owner.id, now, now + 120)? {
            let sent: StatusMessage = bot.call("sendMessage", json!({
                "chat_id": owner.id, "text": "Byte",
                "reply_markup": {"inline_keyboard": [[{"text": "Status", "callback_data": callback_id}]]},
            })).await?;
            if !sent.is_private_bot_message(bot.id, owner.id)
                || !db.bind_status_message(bot.id, callback_id, owner.id, sent.message_id)?
            {
                return Err("helper status message could not be bound".into());
            }
        }
    }
    if let Some(callback) = update.callback_query {
        status_callback(db, bot.id, owner, callback, async |method, body| {
            bot.call::<Value>(method, body).await.map(drop)
        })
        .await?;
    }
    Ok(())
}

async fn status_callback(
    db: &Storage,
    bot: i64,
    owner: WebOwner,
    callback: Callback,
    mut send: impl AsyncFnMut(&'static str, Value) -> Result<()>,
) -> Result<()> {
    if callback.from.id == owner.id
        && let Some(message) = callback.message
        && message.is_private_bot_message(bot, owner.id)
        && let Some(data) = callback.data.filter(|value| value.len() == 43)
        && (1..=128).contains(&callback.id.len())
        && db.take_callback(bot, data, owner, message.message_id, now()?)?
    {
        let text = "Byte has a saved local profile. Live Telegram connection was not checked.";
        let alert = send(
            "answerCallbackQuery",
            json!({"callback_query_id": callback.id, "text": text, "show_alert": true}),
        )
        .await;
        if alert
            .as_ref()
            .is_err_and(|error| error.is::<CredentialRejected>())
        {
            return alert;
        }
        let edit = send(
            "editMessageText",
            json!({"chat_id": owner.id, "message_id": message.message_id, "text": text,
                "reply_markup": {"inline_keyboard": []}}),
        )
        .await;
        edit.and(alert)?;
    }
    Ok(())
}

pub(crate) fn run() -> Result<()> {
    let profile = Profile::from_env()?;
    let db = profile.open()?;
    let owner = db.web_owner(&profile.session_key(false)?)?;
    let bot = provision::open_or_create(&profile, &db)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let work = async {
                loop {
                    if !db.web_owner_current(owner)? {
                        return Err("helper owner session changed".into());
                    }
                    let offset = db.helper_offset(bot.id)?;
                    let result = bot
                        .call::<Vec<Update>>(
                            "getUpdates",
                            json!({
                                "offset": offset, "limit": 16, "timeout": 20,
                                "allowed_updates": ["message","callback_query"],
                            }),
                        )
                        .await;
                    if !apply_poll(&db, result, async |update| {
                        process(&bot, &db, owner, update).await
                    })
                    .await?
                    {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            };
            tokio::select! {
                result = work => result,
                result = tokio::signal::ctrl_c() => Ok(result?),
            }
        })
}

async fn apply_poll(
    db: &Storage,
    result: Result<Vec<Update>>,
    mut process: impl AsyncFnMut(Update) -> Result<()>,
) -> Result<bool> {
    let mut updates = match result {
        Ok(updates) => updates,
        Err(error) if error.is::<CredentialRejected>() => return Err(error),
        Err(_) => {
            db.log_web_error("helper_unavailable")?;
            return Ok(false);
        }
    };
    if updates.len() > 16 {
        db.log_web_error("helper_unavailable")?;
        return Ok(false);
    }
    updates.sort_unstable_by_key(|update| update.update_id);
    for update in updates {
        if let Err(error) = process(update).await {
            if error.is::<CredentialRejected>() {
                return Err(error);
            }
            db.log_web_error("helper_delivery")?;
        }
    }
    Ok(true)
}

#[cfg(all(test, byte_local_tests))]
#[path = "../tests/unit/helper.rs"]
mod tests;
