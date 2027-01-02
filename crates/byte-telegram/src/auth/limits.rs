use super::{Result, WAIT, error};
use grammers_client::{
    InvocationError,
    sender::RpcError,
    tl::{
        Identifiable,
        functions::messages::{ForwardMessages, SendMessage},
    },
};

pub(crate) fn wait(err: &RpcError, method: u32) -> Option<u32> {
    if err.code != 420 {
        return None;
    }
    if err.caused_by.is_some_and(|actual| actual != method) {
        return None;
    }
    match err.name.as_str() {
        "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" => err.value.filter(|n| *n > 0),
        "SLOWMODE_WAIT"
            if matches!(
                method,
                SendMessage::CONSTRUCTOR_ID | ForwardMessages::CONSTRUCTOR_ID
            ) =>
        {
            err.value.filter(|n| *n > 0)
        }
        _ => None,
    }
}

pub(super) fn transient(err: &InvocationError) -> bool {
    matches!(err, InvocationError::Io(_) | InvocationError::Dropped(_))
        || matches!(err, InvocationError::Rpc(e) if e.code >= 500)
}

pub(super) async fn read<T>(
    method: u32,
    mut request: impl AsyncFnMut() -> grammers_client::Result<T>,
) -> Result<T> {
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    for attempt in 0..=2 {
        let delay = match timeout(WAIT, request()).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(err)) if transient(&err) => Duration::from_secs(1 << attempt),
            Ok(Err(InvocationError::Rpc(e))) => match wait(&e, method) {
                Some(seconds @ 1..=30) => Duration::from_secs(seconds.into()),
                _ => return Err(error(InvocationError::Rpc(e))),
            },
            Err(_) => Duration::from_secs(1 << attempt),
            Ok(Err(err)) => return Err(error(err)),
        };
        if attempt == 2 {
            break;
        }
        sleep(delay).await;
    }
    Err("Telegram read retry limit reached")
}

#[cfg(all(test, byte_local_tests))]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/unit/limits.rs"));
