//! Guest handlers can be tested as ordinary Rust functions.
pub use byte_protocol::v1::{Message, Origin, Reply};

/// Construct a local event without a Telegram session or guest runtime.
pub fn test_message(text: &str) -> Message {
    Message {
        account_id: 10,
        author_id: 20,
        event_id: 1,
        origin: Origin::User,
        chat_id: 1,
        text: text.into(),
    }
}
