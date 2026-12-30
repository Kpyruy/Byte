const COMMANDS: &[(&str, &str)] = &[
    (".ping", "pong"),
    (
        ".help",
        "Byte commands\n.ping — Check connectivity\n.help — Show commands\n.version — Show the Byte version",
    ),
    (".version", concat!("Byte ", env!("CARGO_PKG_VERSION"))),
];

pub(crate) fn reply(command: &str) -> Option<&'static str> {
    COMMANDS
        .iter()
        .find(|(name, _)| *name == command)
        .map(|(_, text)| *text)
}

pub(crate) fn kind(text: &str) -> Option<&'static str> {
    COMMANDS
        .iter()
        .find(|(_, reply)| *reply == text)
        .map(|(name, _)| *name)
}
