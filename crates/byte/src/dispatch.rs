use crate::{app::Owner, security};
use byte_protocol::v1::Message;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command<'a> {
    Ping,
    Help,
    Version,
    Queue,
    Add(&'a str),
    Find(&'a str),
    Read(i64),
    Delete(i64),
}

impl Command<'_> {
    pub(crate) fn shared(self) -> bool {
        matches!(self, Self::Ping | Self::Help | Self::Version)
    }
}

pub(crate) fn parse(text: &str) -> Option<Command<'_>> {
    fn number(value: &str) -> Option<i64> {
        value
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| value.parse::<i64>().ok())
            .flatten()
            .filter(|&id| id > 0)
    }
    fn note(value: &str) -> Option<&str> {
        (!value.trim().is_empty()
            && value.len() <= 2048
            && !value
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'))
        .then_some(value)
    }

    match text {
        "ping" => Some(Command::Ping),
        "help" => Some(Command::Help),
        "version" => Some(Command::Version),
        "queue" => Some(Command::Queue),
        _ => {
            let (action, value) = text.strip_prefix("note ")?.split_once(' ')?;
            match action {
                "add" => Some(Command::Add(note(value)?)),
                "find" => Some(Command::Find(note(value)?)),
                "read" => Some(Command::Read(number(value)?)),
                "delete" => Some(Command::Delete(number(value)?)),
                _ => None,
            }
        }
    }
}

pub(crate) fn reserved(name: &str) -> bool {
    name == "note" || parse(name).is_some()
}

pub(crate) fn route<'a>(
    owner: &Owner,
    event: &'a Message,
    prefix: char,
    home_chat: i64,
    allowed: bool,
) -> Option<(&'a str, Command<'a>)> {
    if !security::is_owner(owner, event) {
        return None;
    }
    let text = event.text.strip_prefix(prefix)?;
    let command = parse(text)?;
    (event.chat_id == home_chat || (allowed && command.shared())).then_some((text, command))
}
