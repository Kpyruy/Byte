//! Telegram transport and offline adapter.
pub mod auth;
pub mod module_transport;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    User,
    Byte,
    Module,
}

#[derive(Debug)]
pub struct IncomingText {
    pub account_id: i64,
    pub author_id: i64,
    pub event_id: u64,
    pub origin: Origin,
    pub chat_id: i64,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct OutgoingText {
    pub chat_id: i64,
    pub text: String,
}

pub mod fake {
    use super::{IncomingText, Origin, OutgoingText};

    pub const ACCOUNT_ID: i64 = 10;
    pub const CHAT_ID: i64 = 1;
    pub const OWNER_ID: i64 = 20;

    pub fn incoming(text: String) -> IncomingText {
        IncomingText {
            account_id: ACCOUNT_ID,
            author_id: OWNER_ID,
            event_id: 1,
            origin: Origin::User,
            chat_id: CHAT_ID,
            text,
        }
    }

    pub fn echo(sent: OutgoingText, event_id: u64) -> IncomingText {
        IncomingText {
            origin: Origin::Byte,
            event_id,
            chat_id: sent.chat_id,
            ..incoming(sent.text)
        }
    }
}
