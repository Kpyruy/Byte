use crate::app::Owner;
use byte_protocol::v1::{Message, Origin, Reply};

pub(crate) fn route(owner: &Owner, event: &Message) -> Option<Reply> {
    if event.origin != Origin::User
        || event.account_id != owner.account_id
        || event.author_id != owner.author_id
    {
        return None;
    }
    Some(Reply {
        text: crate::builtin::reply(&event.text)?.into(),
    })
}
