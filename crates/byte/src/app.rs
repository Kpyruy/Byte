use byte_protocol::v1::{Message, Origin};
use byte_telegram::{IncomingText, OutgoingText};

/// Trusted host configuration, supplied independently of the event.
pub struct Owner {
    pub account_id: i64,
    pub author_id: i64,
}

pub fn normalize(input: IncomingText) -> Message {
    Message {
        account_id: input.account_id,
        author_id: input.author_id,
        event_id: input.event_id,
        origin: match input.origin {
            byte_telegram::Origin::User => Origin::User,
            byte_telegram::Origin::Byte | byte_telegram::Origin::Module => Origin::Byte,
        },
        chat_id: input.chat_id,
        text: input.text,
    }
}

pub fn handle(owner: &Owner, input: IncomingText) -> Option<OutgoingText> {
    let event = normalize(input);
    let settings = crate::builtin::Settings::default();
    let home = if owner.account_id == byte_telegram::fake::ACCOUNT_ID
        && owner.author_id == byte_telegram::fake::OWNER_ID
    {
        byte_telegram::fake::CHAT_ID
    } else {
        owner.account_id
    };
    let (_, command) = crate::dispatch::route(owner, &event, settings.prefix, home, false)?;
    Some(OutgoingText {
        chat_id: event.chat_id,
        text: crate::builtin::basic(command, settings, false)?,
    })
}
