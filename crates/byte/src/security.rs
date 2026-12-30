use crate::app::Owner;
use byte_protocol::v1::{Message, Origin};

pub(crate) fn is_owner(owner: &Owner, event: &Message) -> bool {
    event.origin == Origin::User
        && event.account_id == owner.account_id
        && event.author_id == owner.author_id
}
