use crate::dispatch::Command;

#[derive(Clone, Copy)]
pub(crate) struct Settings {
    pub(crate) prefix: char,
    pub(crate) ukrainian: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            prefix: '.',
            ukrainian: false,
        }
    }
}

impl Settings {
    pub(crate) fn text(self, en: &'static str, uk: &'static str) -> &'static str {
        if self.ukrainian { uk } else { en }
    }
}

const VERSION: &str = concat!("Byte ", env!("CARGO_PKG_VERSION"));
const LEGACY_HELP: &str = "Byte commands\n.ping — Check connectivity\n.help — Show commands\n.version — Show the Byte version";

pub(crate) fn reply(command: &str) -> Option<&'static str> {
    match command {
        ".ping" => Some("pong"),
        ".help" => Some(LEGACY_HELP),
        ".version" => Some(VERSION),
        _ => None,
    }
}

pub(crate) fn basic(command: Command<'_>, settings: Settings, private: bool) -> Option<String> {
    let Settings { prefix: p, .. } = settings;
    let text = match command {
        Command::Ping => "pong".into(),
        Command::Version => VERSION.into(),
        Command::Help => {
            let title = settings.text("Byte commands", "Команди Byte");
            let ping = settings.text("Check connectivity", "Перевірити зв’язок");
            let help = settings.text("Show commands", "Показати команди");
            let version = settings.text("Show the Byte version", "Показати версію Byte");
            let mut text =
                format!("{title}\n{p}ping — {ping}\n{p}help — {help}\n{p}version — {version}");
            if private {
                let queue = settings.text("Show queue counts", "Показати стан черги");
                text.push_str(&format!(
                    "\n{p}queue — {queue}\n{p}note add <text>\n{p}note find <text>\n{p}note read <id>\n{p}note delete <id>"
                ));
            }
            text
        }
        _ => return None,
    };
    Some(text)
}

pub(crate) fn kind(text: &str) -> Option<&'static str> {
    [".ping", ".help", ".version"]
        .into_iter()
        .find(|&kind| reply(kind) == Some(text))
}
