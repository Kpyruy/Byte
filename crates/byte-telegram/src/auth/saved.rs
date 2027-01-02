use super::limits::{read, transient, wait};
use super::saved_events::{
    Delivery, Dialog, Outcome, PAGE, RECOVERY_GAP, SavedEvent, SavedRevision,
};
use super::{Result, connected, decode, error, get_owner, timed, verify_owner};
use crate::{IncomingText, Origin};
use grammers_client::{
    Client, InvocationError,
    sender::UpdatesConfiguration,
    session::types::PeerId,
    tl::{
        Identifiable,
        enums::messages::Messages,
        enums::{Message, Peer, Update, User},
        functions::{
            messages::{GetHistory, GetMessages, SendMessage},
            updates::{GetChannelDifference, GetDifference, GetState},
            users::GetUsers,
        },
        types::{InputMessageId, InputPeerSelf, InputPeerUser, InputReplyToMessage},
    },
};
use std::{pin::Pin, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep, sleep_until, timeout},
};

fn is_owner(peer: &Peer, owner: i64) -> bool {
    matches!(peer, Peer::User(user) if user.user_id == owner)
}

fn plain(message: &Message) -> Option<&grammers_client::tl::types::Message> {
    let Message::Message(msg) = message else {
        return None;
    };
    (msg.id > 0
        && msg.fwd_from.is_none()
        && msg.via_bot_id.is_none()
        && msg.via_business_bot_id.is_none()
        && msg.guestchat_via_from.is_none()
        && !msg.from_scheduled
        && msg.media.is_none()
        && msg.edit_date.is_none())
    .then_some(msg)
}

fn direct(owner: i64, message: &Message) -> Option<&grammers_client::tl::types::Message> {
    let msg = plain(message)?;
    // A self-chat message can omit from_id and need not carry the outgoing flag.
    (is_owner(&msg.peer_id, owner)
        && msg
            .from_id
            .as_ref()
            .is_none_or(|peer| is_owner(peer, owner))
        && msg
            .saved_peer_id
            .as_ref()
            .is_none_or(|peer| is_owner(peer, owner)))
    .then_some(msg)
}

fn private_input(owner: i64, message: &Message) -> Option<IncomingText> {
    let msg = plain(message)?;
    let Peer::User(peer) = &msg.peer_id else {
        return None;
    };
    if !msg.out
        || peer.user_id <= 0
        || peer.user_id == owner
        || msg.saved_peer_id.is_some()
        || msg
            .from_id
            .as_ref()
            .is_some_and(|author| !is_owner(author, owner))
    {
        return None;
    }
    Some(IncomingText {
        account_id: owner,
        author_id: owner,
        chat_id: peer.user_id,
        event_id: msg.id as u64,
        origin: Origin::User,
        text: msg.message.clone(),
    })
}

async fn private_peer(client: &Client, owner: i64, input: &IncomingText) -> Result<Option<Dialog>> {
    let id = i32::try_from(input.event_id).map_err(|_| "invalid event ID")?;
    let request = GetMessages {
        id: vec![InputMessageId { id }.into()],
    };
    let (messages, users) = match read(GetMessages::CONSTRUCTOR_ID, async || {
        client.invoke(&request).await
    })
    .await?
    {
        Messages::Messages(page) => (page.messages, page.users),
        Messages::Slice(page) => (page.messages, page.users),
        _ => return Ok(None),
    };
    Ok(verified_private_peer(owner, input, &messages, &users))
}

fn verified_private_peer(
    owner: i64,
    input: &IncomingText,
    messages: &[Message],
    users: &[User],
) -> Option<Dialog> {
    let [message] = messages else { return None };
    let direct = private_input(owner, message)?;
    if direct.event_id != input.event_id
        || direct.chat_id != input.chat_id
        || direct.text != input.text
    {
        return None;
    }
    users.iter().find_map(|user| {
        let User::User(user) = user else { return None };
        (user.id == input.chat_id && !user.min).then_some(Dialog {
            id: user.id,
            access_hash: user.access_hash?,
        })
    })
}

fn is_command(text: &str) -> bool {
    matches!(text, ".ping" | ".help" | ".version")
}

fn command(owner: i64, after: i32, message: &Message) -> Option<IncomingText> {
    let msg = direct(owner, message)?;
    if msg.id <= after || !is_command(&msg.message) {
        return None;
    }
    Some(IncomingText {
        account_id: owner,
        author_id: owner,
        chat_id: owner,
        event_id: msg.id as u64,
        origin: Origin::User,
        text: msg.message.clone(),
    })
}

fn history_request(after: Option<i32>) -> Result<GetHistory> {
    // A negative offset selects the oldest page above the exclusive checkpoint.
    let (offset_id, add_offset, limit) = match after {
        None => (0, 0, 1),
        Some(id) => (
            id.checked_add(1).ok_or("Saved Messages ID exhausted")?,
            -PAGE,
            PAGE,
        ),
    };
    Ok(GetHistory {
        peer: InputPeerSelf {}.into(),
        min_id: after.unwrap_or(0),
        limit,
        offset_id,
        offset_date: 0,
        add_offset,
        max_id: 0,
        hash: 0,
    })
}

fn saved_revision(owner: i64, message: &Message) -> Result<SavedRevision> {
    match message {
        Message::Message(msg) if is_owner(&msg.peer_id, owner) => match msg.edit_date {
            None => Ok(SavedRevision::New),
            Some(date) if date > 0 => Ok(SavedRevision::Edit(date)),
            Some(_) => Err(RECOVERY_GAP),
        },
        Message::Service(msg) if is_owner(&msg.peer_id, owner) => Ok(SavedRevision::New),
        _ => Err(RECOVERY_GAP),
    }
}

fn witness_request(after: i32, end: i32) -> GetHistory {
    GetHistory {
        peer: InputPeerSelf {}.into(),
        min_id: after,
        max_id: end + 1,
        limit: PAGE + 1,
        offset_id: end + 1,
        offset_date: 0,
        add_offset: 0,
        hash: 0,
    }
}

fn page_keys(owner: i64, after: i32, mut page: Vec<Message>) -> Result<Vec<Message>> {
    if page.len() > PAGE as usize {
        return Err(RECOVERY_GAP);
    }
    page.sort_unstable_by_key(Message::id);
    let mut previous = after;
    for message in &page {
        let id = message.id();
        if id <= previous || id == i32::MAX {
            return Err(RECOVERY_GAP);
        }
        saved_revision(owner, message)?;
        previous = id;
    }
    Ok(page)
}

async fn checked_page(
    owner: i64,
    after: i32,
    expected: i32,
    mut fetch: impl AsyncFnMut(GetHistory) -> Result<Vec<Message>>,
) -> Result<Vec<Message>> {
    let page = page_keys(owner, after, fetch(history_request(Some(after))?).await?)?;
    let Some(end) = page.last().map(Message::id) else {
        return if expected > after {
            Err(RECOVERY_GAP)
        } else {
            Ok(page)
        };
    };
    let other = page_keys(owner, after, fetch(witness_request(after, end)).await?)?;
    if page.len() != other.len() {
        return Err(RECOVERY_GAP);
    }
    for (first, second) in page.iter().zip(other) {
        if first.id() != second.id()
            || saved_revision(owner, first)? != saved_revision(owner, &second)?
            || direct(owner, first).map(|msg| &msg.message)
                != direct(owner, &second).map(|msg| &msg.message)
        {
            return Err(RECOVERY_GAP);
        }
    }
    Ok(page)
}

fn latest_id(owner: i64, page: Vec<Message>) -> Result<i32> {
    if page.len() > 1 {
        return Err(RECOVERY_GAP);
    }
    Ok(page_keys(owner, 0, page)?.first().map_or(0, Message::id))
}

fn classify(owner: i64, message: &Message) -> Result<SavedEvent> {
    Ok(SavedEvent {
        id: message.id(),
        revision: saved_revision(owner, message)?,
        command: None,
        input: direct(owner, message).map(|msg| msg.message.clone()),
    })
}

async fn saved_messages(client: &Client, after: Option<i32>) -> Result<Vec<Message>> {
    history(client, history_request(after)?).await
}

async fn history(client: &Client, request: GetHistory) -> Result<Vec<Message>> {
    match read(GetHistory::CONSTRUCTOR_ID, async || {
        client.invoke(&request).await
    })
    .await?
    {
        Messages::Messages(page) => Ok(page.messages),
        Messages::Slice(page) => Ok(page.messages),
        _ => Err(RECOVERY_GAP),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ListenMode {
    Once,
    Continuous,
}

async fn stopping(stop: Pin<&mut impl Future<Output = Result<()>>>) -> Option<Result<()>> {
    tokio::select! {
        biased;
        result = stop => Some(result),
        _ = std::future::ready(()) => None,
    }
}

async fn drain_pending(
    mut stop: Pin<&mut impl Future<Output = Result<()>>>,
    ids: Vec<i32>,
    mut send: impl AsyncFnMut(i32) -> Result<bool>,
) -> Result<bool> {
    for id in ids {
        if let Some(result) = stopping(stop.as_mut()).await {
            return result.map(|()| false);
        }
        send(id).await?;
    }
    Ok(true)
}

async fn receive_once(
    owner: i64,
    mut after: i32,
    mut wake: impl AsyncFnMut(i32) -> Result<Option<IncomingText>>,
    mut recent: impl AsyncFnMut(i32) -> Result<Vec<Message>>,
    respond: impl AsyncFnOnce(IncomingText) -> Result<()>,
    stop: impl Future<Output = Result<()>>,
) -> Result<()> {
    let mut stop = std::pin::pin!(stop);
    let mut more = false;
    loop {
        let signal = if more {
            None
        } else {
            tokio::select! {
                biased;
                result = &mut stop => return result,
                signal = timeout(Duration::from_secs(8), wake(after)) => signal.ok().transpose()?.flatten(),
            }
            .filter(|input| input.text == ".ping")
        };
        let input = match signal {
            Some(input) => Some(input),
            None => {
                let mut page = tokio::select! {
                    biased;
                    result = &mut stop => return result,
                    page = recent(after) => page?,
                };
                more = page.len() == PAGE as usize;
                if page.len() > PAGE as usize || (more && page.iter().all(|m| m.id() <= after)) {
                    return Err(RECOVERY_GAP);
                }
                page.sort_unstable_by_key(Message::id);
                let found = page.iter().find_map(|message| {
                    let event = command(owner, after, message)?;
                    (event.text == ".ping").then_some(event)
                });
                if let Some(message) = page.last() {
                    after = after.max(message.id());
                }
                found
            }
        };
        if let Some(input) = input {
            if let Some(result) = stopping(stop.as_mut()).await {
                return result;
            }
            return respond(input).await;
        }
    }
}

async fn send(client: &Client, queue: &impl Delivery, owner: i64, id: i32) -> Result<bool> {
    send_reply(queue, owner, id, async |request: SendMessage| {
        client.invoke(&request).await.map(|_| ())
    })
    .await
}

async fn send_reply(
    queue: &impl Delivery,
    owner: i64,
    id: i32,
    invoke: impl AsyncFnOnce(SendMessage) -> grammers_client::Result<()>,
) -> Result<bool> {
    let Some(intent) = queue.claim(owner, id)? else {
        return Ok(false);
    };
    let request = reply_request(id, intent.peer, intent.text, intent.random_id);
    match timed(invoke(request)).await {
        Ok(Ok(())) => queue.finish(owner, id, Outcome::Sent).map(|()| true),
        Ok(Err(InvocationError::Rpc(e))) => {
            if let Some(seconds) = wait(&e, SendMessage::CONSTRUCTOR_ID) {
                queue.finish(owner, id, Outcome::Wait(seconds))?;
                eprintln!("Telegram · Reply send paused for {seconds}s.");
                return Err(
                    "Telegram send limit reached. Pending reply saved for the next listen run",
                );
            }
            if e.code >= 500 || e.name == "RANDOM_ID_DUPLICATE" {
                return Err("OutcomeUnknown: send outcome unknown; run byte queue reconcile");
            }
            queue.finish(owner, id, Outcome::Rejected)?;
            Err(error(InvocationError::Rpc(e)))
        }
        _ => Err("OutcomeUnknown: send outcome unknown; run byte queue reconcile"),
    }
}

pub(crate) fn reply_request(
    id: i32,
    peer: Option<Dialog>,
    text: String,
    random_id: i64,
) -> SendMessage {
    SendMessage {
        peer: match peer {
            Some(peer) => InputPeerUser {
                user_id: peer.id,
                access_hash: peer.access_hash,
            }
            .into(),
            None => InputPeerSelf {}.into(),
        },
        message: text,
        random_id,
        no_webpage: true,
        silent: false,
        background: false,
        clear_draft: false,
        reply_to: Some(
            InputReplyToMessage {
                reply_to_msg_id: id,
                top_msg_id: None,
                reply_to_peer_id: None,
                quote_text: None,
                quote_entities: None,
                quote_offset: None,
                monoforum_peer_id: None,
                todo_item_id: None,
                poll_option: None,
                quote_rich: None,
            }
            .into(),
        ),
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_floodskip: false,
        allow_paid_stars: None,
        suggested_post: None,
        rich_message: None,
    }
}

fn linked_reply(owner: i64, message: &Message) -> Option<(i32, &str)> {
    let msg = direct(owner, message)?;
    let Some(grammers_client::tl::enums::MessageReplyHeader::Header(header)) = &msg.reply_to else {
        return None;
    };
    let id = header.reply_to_msg_id?;
    if id <= 0 || id >= msg.id || header.reply_to_scheduled || header.reply_to_peer_id.is_some() {
        return None;
    }
    Some((id, &msg.message))
}

async fn latest_for_recovery(client: &Client, queue: &impl Delivery, owner: i64) -> Result<i32> {
    let latest = saved_messages(client, None)
        .await
        .and_then(|page| latest_id(owner, page));
    if latest == Err(RECOVERY_GAP) {
        queue.require(owner, 0, true)?;
    }
    latest
}

async fn recover_page(
    queue: &impl Delivery,
    owner: i64,
    after: i32,
    repair: bool,
    latest: i32,
    fetch: impl AsyncFnMut(GetHistory) -> Result<Vec<Message>>,
) -> Result<i32> {
    let state = queue.recovery(owner)?;
    let expected = state.required_id.max(state.target_id).max(latest);
    let page = checked_page(owner, after, expected, fetch).await;
    let page = match page {
        Err(RECOVERY_GAP) => {
            queue.require(owner, 0, true)?;
            return Err(RECOVERY_GAP);
        }
        other => other?,
    };
    let next = page.last().map_or(after, Message::id);
    let events = page
        .iter()
        .map(|message| classify(owner, message))
        .collect::<Result<Vec<_>>>()?;
    if let Err(err) = queue.ingest(owner, after, &events, repair, latest) {
        if err == RECOVERY_GAP {
            queue.require(owner, 0, true)?;
        }
        return Err(err);
    }
    Ok(next)
}

pub fn reconcile(bytes: &[u8], queue: &impl Delivery) -> Result<usize> {
    let (api_id, owner, session) = decode(bytes)?;
    connected(api_id, session, async move |client, _, _, _| {
        let me = read(GetUsers::CONSTRUCTOR_ID, async || get_owner(client).await).await?;
        verify_owner(me, owner)?;
        let request = GetHistory {
            limit: 100,
            ..history_request(None)?
        };
        let messages = history(client, request).await?;
        let mut matched = 0;
        for message in &messages {
            if let Some((id, text)) = linked_reply(owner, message)
                && queue.confirm(owner, id, text)?
            {
                matched += 1;
            }
        }
        if queue.recovery(owner)?.blocked {
            let latest = latest_for_recovery(client, queue, owner).await?;
            let mut after = queue.start(owner, latest)?;
            if latest > after {
                queue.observe(owner, latest)?;
            }
            while queue.recovery(owner)?.blocked {
                after = recover_page(queue, owner, after, true, latest, async |request| {
                    history(client, request).await
                })
                .await?;
            }
        }
        Ok(matched)
    })
}

fn updates_retry(err: &InvocationError) -> Option<Duration> {
    if transient(err) {
        return Some(Duration::from_secs(1));
    }
    if let InvocationError::Rpc(rpc) = err {
        for method in [
            GetState::CONSTRUCTOR_ID,
            GetDifference::CONSTRUCTOR_ID,
            GetChannelDifference::CONSTRUCTOR_ID,
        ] {
            if let Some(seconds) = wait(rpc, method) {
                return Some(Duration::from_secs(seconds.into()));
            }
        }
    }
    None
}

fn one_shot_sent(sent: bool) -> Result<()> {
    sent.then_some(())
        .ok_or("no pong sent. That command was already processed")
}

async fn tick_before_wait(
    modules: bool,
    stop: impl Future<Output = Result<()>>,
    tick: impl AsyncFnOnce() -> Result<bool>,
) -> Result<Option<bool>> {
    let worked = if modules {
        tokio::select! {
            biased;
            result = stop => return result.map(|()| None),
            result = tick() => result?,
        }
    } else {
        false
    };
    Ok(Some(worked))
}

pub fn listen(
    bytes: &[u8],
    queue: &impl Delivery,
    mode: ListenMode,
    ready: impl FnOnce(),
    prefix: char,
) -> Result<()> {
    listen_with_modules(
        bytes,
        queue,
        mode,
        ready,
        prefix,
        |_, _| Ok(false),
        async |_| Ok(false),
    )
}

pub fn listen_with_modules(
    bytes: &[u8],
    queue: &impl Delivery,
    mode: ListenMode,
    ready: impl FnOnce(),
    prefix: char,
    modules_start: impl FnOnce(i64, i32) -> Result<bool>,
    mut module_tick: impl AsyncFnMut(&crate::module_transport::SavedTransport) -> Result<bool>,
) -> Result<()> {
    let (api_id, owner, session) = decode(bytes)?;
    if queue.recovery(owner)?.blocked {
        return Err(RECOVERY_GAP);
    }
    connected(api_id, session, async move |client, _, _, updates| {
        let mut interrupt =
            signal(SignalKind::interrupt()).map_err(|_| "cannot listen for Ctrl+C")?;
        let mut term = signal(SignalKind::terminate()).map_err(|_| "cannot listen for SIGTERM")?;
        let mut stop = std::pin::pin!(async {
            tokio::select! {
                _ = interrupt.recv() => {},
                _ = term.recv() => {},
            }
            match mode {
                ListenMode::Once => Err("one-shot check cancelled"),
                ListenMode::Continuous => Ok(()),
            }
        });
        let (mut stream, start) = tokio::select! {
            biased;
            result = &mut stop => return result,
            result = async {
                let me = read(GetUsers::CONSTRUCTOR_ID, async || get_owner(client).await).await?;
                verify_owner(me, owner)?;
                let stream = client
                    .stream_updates(updates, UpdatesConfiguration { catch_up: false })
                    .await
                    .map_err(|_| "cannot start updates")?;
                let start = latest_for_recovery(client, queue, owner).await?;
                Ok::<_, &str>((stream, start))
            } => result?,
        };
        let mut next_update = Instant::now();
        if mode == ListenMode::Once {
            ready();
            return receive_once(
                owner,
                start,
                async |after| {
                    sleep_until(next_update).await;
                    loop {
                        match stream.next_raw().await {
                            Ok((Update::NewMessage(update), _, _)) => {
                                if let Some(input) = command(owner, after, &update.message) {
                                    return Ok(Some(input));
                                }
                            }
                            Ok(_) => continue,
                            Err(err) => {
                                let delay = updates_retry(&err).ok_or_else(|| error(err))?;
                                next_update = Instant::now() + delay;
                                return Ok(None);
                            }
                        }
                    }
                },
                async |after| saved_messages(client, Some(after)).await,
                async |event| {
                    let id = i32::try_from(event.event_id).map_err(|_| "invalid event ID")?;
                    queue.once(owner, SavedEvent {
                        id,
                        revision: SavedRevision::New,
                        command: Some(".ping"),
                        input: None,
                    })?;
                    one_shot_sent(send(client, queue, owner, id).await?)
                },
                async {
                    tokio::select! {
                        biased;
                        result = &mut stop => result,
                        _ = sleep(Duration::from_secs(120)) => Err("no .ping received within two minutes"),
                    }
                },
            ).await;
        }
        let mut after = queue.start(owner, start)?;
        let modules = modules_start(owner, start)?;
        let mut latest = start;
        if latest > after {
            queue.observe(owner, latest)?;
        }
        ready();
        let module_transport = crate::module_transport::SavedTransport::new(client.clone(), owner)
            .map_err(|_| "invalid Saved Messages module owner")?;
        loop {
            let next = tokio::select! {
                biased;
                result = &mut stop => return result,
                next = recover_page(queue, owner, after, false, latest, async |request| history(client, request).await) => next?,
            };
            let advanced = next > after;
            after = next;
            loop {
                queue.process(owner)?;
                let ids = queue.pending(owner)?;
                if ids.is_empty() {
                    break;
                }
                if !drain_pending(stop.as_mut(), ids, async |id| {
                    send(client, queue, owner, id).await
                })
                .await?
                {
                    return Ok(());
                }
            }
            let Some(module_work) = tick_before_wait(modules, &mut stop, async || {
                module_tick(&module_transport).await
            })
            .await?
            else {
                return Ok(());
            };
            if advanced || module_work {
                continue;
            }
            let wake = async {
                sleep_until(next_update).await;
                loop {
                    match stream.next_raw().await {
                        Ok((Update::NewMessage(update), _, peers)) => {
                            if let Some(message) = direct(owner, &update.message)
                                && message.id > after
                                && message.message.starts_with(prefix)
                            {
                                queue.require(owner, message.id, false)?;
                                return Ok::<_, &str>(None);
                            }
                            if let Some(input) = private_input(owner, &update.message)
                                && input.text.starts_with(prefix)
                                && queue.dialog_allowed(owner, input.chat_id)?
                            {
                                return Ok(Some((input, peers)));
                            }
                        }
                        Ok((Update::EditMessage(update), _, _))
                            if matches!(
                                saved_revision(owner, &update.message),
                                Ok(SavedRevision::Edit(_))
                            ) =>
                        {
                            queue.edit(owner, update.message.id(), update.pts)?;
                            return Ok(None);
                        }
                        Ok(_) => {}
                        Err(err) => {
                            let delay = updates_retry(&err).ok_or_else(|| error(err))?;
                            next_update = Instant::now() + delay;
                            return Ok(None);
                        }
                    }
                }
            };
            let idle = Instant::now() + Duration::from_secs(30);
            tokio::pin!(wake);
            let candidate = loop {
                tokio::select! {
                    biased;
                    result = &mut stop => return result,
                    result = &mut wake => break result?,
                    _ = sleep_until(idle) => break None,
                    _ = sleep(Duration::from_secs(1)), if modules => {}
                }
                tokio::select! {
                    biased;
                    result = &mut stop => return result,
                    result = module_tick(&module_transport) => { result?; }
                }
            };
            if let Some((input, peers)) = candidate {
                let found = tokio::select! {
                    biased;
                    result = &mut stop => return result,
                    found = async {
                        let peer = PeerId::user(input.chat_id).ok_or("invalid private Telegram peer")?;
                        if let Some(reference) = peers.get_ref(peer).await
                            .map_err(|_| "cannot resolve private Telegram peer")?
                            && reference.id == peer && reference.auth.hash() != 0
                        {
                            Ok(Some(Dialog { id: input.chat_id, access_hash: reference.auth.hash() }))
                        } else {
                            private_peer(client, owner, &input).await
                        }
                    } => found?,
                };
                if let Some(peer) = found {
                    queue.dialog(owner, peer, input)?;
                }
            }
            latest = tokio::select! {
                biased;
                result = &mut stop => return result,
                latest = latest_for_recovery(client, queue, owner) => latest?,
            };
            if latest > after {
                queue.observe(owner, latest)?;
            }
        }
    })
}

#[cfg(all(test, byte_local_tests))]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/unit/saved.rs"));
