use super::{Result, SessionStatus, check_session, connected, decode};
use grammers_client::{
    Client, InvocationError,
    message::InputMessage,
    peer::Peer,
    session::types::PeerRef,
    tl::enums::{Message, Peer as MessagePeer, User},
};
use std::time::Duration;
use zeroize::Zeroizing;

const FATHER: i64 = 93_372_553;
const MANUAL: &str = "Check your @BotFather chat and finish setup manually, then install the verified credential file";
const WAIT: Duration = Duration::from_secs(8);
const DEADLINE: Duration = Duration::from_secs(48);

struct Line {
    id: i32,
    outgoing: bool,
    text: Zeroizing<String>,
}

fn peer_is(peer: &MessagePeer, id: i64) -> bool {
    matches!(peer, MessagePeer::User(user) if user.user_id == id)
}

// A direct private message can omit from_id. The verified chat and direction
// identify its sender, and an explicit contradictory sender invalidates it.
fn direct_author(
    peer: &MessagePeer,
    sender: Option<&MessagePeer>,
    outgoing: bool,
    owner: i64,
) -> bool {
    peer_is(peer, FATHER)
        && sender.is_none_or(|peer| peer_is(peer, if outgoing { owner } else { FATHER }))
}

async fn rpc<T>(
    action: impl Future<Output = std::result::Result<T, InvocationError>>,
) -> Result<T> {
    match tokio::time::timeout(WAIT, action).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(InvocationError::Rpc(err))) if err.code == 420 || err.name.starts_with("FLOOD") => {
            Err("Telegram rate-limited provisioning. Wait and finish setup manually in @BotFather")
        }
        _ => Err(MANUAL),
    }
}

async fn history(client: &Client, peer: PeerRef, owner: i64) -> Result<Vec<Line>> {
    let mut history = client.iter_messages(peer).limit(4);
    let mut lines = Vec::new();
    while let Some(message) = rpc(history.next()).await? {
        let Message::Message(raw) = message.raw else {
            return Err(MANUAL);
        };
        if raw.id <= 0
            || !direct_author(&raw.peer_id, raw.from_id.as_ref(), raw.out, owner)
            || raw.fwd_from.is_some()
            || raw.edit_date.is_some()
            || raw.via_bot_id.is_some()
            || raw.via_business_bot_id.is_some()
            || raw.guestchat_via_from.is_some()
            || raw.from_scheduled
            || raw.message.len() > 4096
        {
            return Err(MANUAL);
        }
        lines.push(Line {
            id: raw.id,
            outgoing: raw.out,
            text: Zeroizing::new(raw.message),
        });
    }
    Ok(lines)
}

fn credential(line: &str) -> bool {
    line.split_once(':').is_some_and(|(id, suffix)| {
        id.parse::<i64>().is_ok_and(|id| id > 0)
            && id.bytes().all(|b| b.is_ascii_digit())
            && (20..=128).contains(&suffix.len())
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

fn idle(lines: &[Line]) -> bool {
    let Some(last) = lines.first() else {
        return true;
    };
    !last.outgoing
        && (last
            .text
            .starts_with("I can help you create and manage Telegram bots.")
            || last
                .text
                .starts_with("Done! Congratulations on your new bot.")
            || last.text.as_str() == "Canceled."
            || last.text.as_str() == "Cancelled.")
}

fn fresh(lines: &[Line], sent: i32) -> Result<Option<&Line>> {
    let mut after = lines.iter().filter(|line| line.id > sent);
    let Some(reply) = after.next() else {
        return Ok(None);
    };
    if reply.outgoing
        || after.next().is_some()
        || !lines.iter().any(|line| line.outgoing && line.id == sent)
    {
        return Err(MANUAL);
    }
    Ok(Some(reply))
}

async fn exchange(
    client: &Client,
    peer: PeerRef,
    owner: i64,
    previous: Option<i32>,
    text: &str,
) -> Result<Line> {
    if history(client, peer, owner)
        .await?
        .first()
        .map(|line| line.id)
        != previous
    {
        return Err(MANUAL);
    }
    let input = InputMessage::new().text(text).link_preview(false);
    let sent = rpc(client.send_message(peer, input)).await?.id();
    if sent <= previous.unwrap_or(0) {
        return Err(MANUAL);
    }
    loop {
        let mut lines = history(client, peer, owner).await?;
        if fresh(&lines, sent)?.is_some() {
            return Ok(lines.remove(0));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn create(
    mut send: impl AsyncFnMut(Option<i32>, &str) -> Result<Line>,
    mut previous: Option<i32>,
    username: &str,
) -> Result<Zeroizing<String>> {
    for (outgoing, expected) in [
        (
            "/newbot",
            "Alright, a new bot. How are we going to call it?",
        ),
        (
            "Byte Helper",
            "Good. Now let's choose a username for your bot.",
        ),
    ] {
        let reply = send(previous, outgoing).await?;
        if !reply.text.starts_with(expected) {
            return Err(MANUAL);
        }
        previous = Some(reply.id);
    }
    let reply = send(previous, username).await?;
    if !reply
        .text
        .starts_with("Done! Congratulations on your new bot.")
        || !reply
            .text
            .split_whitespace()
            .any(|word| word.trim_end_matches(['.', '/', ',']) == format!("t.me/{username}"))
    {
        return Err(MANUAL);
    }
    let mut candidates = reply
        .text
        .lines()
        .map(str::trim)
        .filter(|line| credential(line));
    let value = candidates.next().ok_or(MANUAL)?;
    if candidates.next().is_some() {
        return Err(MANUAL);
    }
    Ok(Zeroizing::new(value.into()))
}

/// Creates one bot through an audited, explicitly invoked owner flow.
pub fn provision(
    session_bytes: &[u8],
    username: &str,
    reserve: impl FnOnce() -> Result<()>,
) -> Result<Zeroizing<String>> {
    if !username.starts_with("Byte_")
        || !username.ends_with("_bot")
        || username.len() > 32
        || !username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("invalid generated bot username");
    }
    let (api, owner, session) = decode(session_bytes)?;
    connected(api, session, async |client, _, _, _| {
        let run = async {
            if !matches!(
                tokio::time::timeout(WAIT, check_session(client, owner, false)).await,
                Ok(Ok(SessionStatus::Authorized))
            ) {
                return Err("The saved Telegram owner session is unavailable");
            }
            let peer = rpc(client.resolve_username("BotFather"))
                .await?
                .ok_or(MANUAL)?;
            let Peer::User(user) = &peer else {
                return Err(MANUAL);
            };
            if !matches!(&user.raw, User::User(raw) if raw.id == FATHER && raw.bot && raw.verified
                && raw.username.as_ref().is_some_and(|name| name.eq_ignore_ascii_case("BotFather")))
            {
                return Err(MANUAL);
            }
            let peer = tokio::time::timeout(WAIT, peer.to_ref())
                .await
                .map_err(|_| MANUAL)?
                .map_err(|_| MANUAL)?
                .ok_or(MANUAL)?;
            let previous = history(client, peer, owner).await?;
            if !idle(&previous) {
                return Err(MANUAL);
            }
            reserve()?;
            create(
                async |before, text: &str| exchange(client, peer, owner, before, text).await,
                previous.first().map(|line| line.id),
                username,
            )
            .await
        };
        tokio::time::timeout(DEADLINE, run)
            .await
            .map_err(|_| MANUAL)?
    })
}

#[cfg(all(test, byte_local_tests))]
#[path = "../../tests/unit/helper.rs"]
mod tests;
