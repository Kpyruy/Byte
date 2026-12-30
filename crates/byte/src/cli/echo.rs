use crate::worker::Worker;
use byte::modules::MAX_ARTIFACT;
use byte_protocol::abi;
use rustix::fs::{Mode, OFlags, open};
use std::{
    error::Error,
    fs::File,
    io::{self, Read, Write},
};

const EXAMPLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../modules/examples/echo/target/wasm32-unknown-unknown/release/byte_example_echo.wasm"
);
type Failure = Box<dyn Error + Send + Sync>;

fn reply(worker: &mut Worker, message: &str, event_id: u64) -> Result<Option<String>, Failure> {
    let args = match message {
        ".echo" => "",
        text => match text.strip_prefix(".echo ") {
            Some(args) => args,
            None => return Ok(super::offline_reply(text.into(), event_id)),
        },
    };

    let mut request = [0; abi::BUFFER_SIZE];
    let size = abi::encode(args, &mut request).ok_or("Echo arguments exceed the byte limit")?;

    let file = match open(
        EXAMPLE,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_ARTIFACT as u64 {
        return Err("Invalid echo artifact file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_ARTIFACT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_ARTIFACT {
        return Err("Echo artifact exceeds the byte limit".into());
    }
    let event = byte_telegram::fake::incoming(message.into());
    let broker = byte::broker::Broker::default();
    let context =
        byte::broker::Context::from_host("echo".into(), event.account_id, event.chat_id, event_id)?;
    let permit = broker.grant(
        &context,
        byte::broker::Resource::Reply,
        1,
        std::time::Duration::from_secs(8),
        None,
    )?;
    let Some(text) = worker.invoke(&std::env::current_exe()?, &bytes, &request[..size])? else {
        return Ok(None);
    };
    let reply = broker.reply(&permit, &context, text)?;
    Ok(Some(reply.text))
}

pub(super) fn one(message: &str) -> Result<Option<String>, Failure> {
    reply(&mut Worker::default(), message, 1)
}

pub(super) fn stream() -> Result<(), Failure> {
    const MAX_LINE: usize = ".echo ".len() + abi::MAX_TEXT + "\r\n".len();
    let mut worker = Worker::default();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut event = 0u64;
    let mut failed = false;
    while let Some(mut line) = super::read_line(&mut input, MAX_LINE)? {
        super::strip_line_ending(&mut line);
        event = event.checked_add(1).ok_or("event sequence exhausted")?;
        match reply(&mut worker, &line, event) {
            Ok(Some(text)) => {
                writeln!(output, "{text}")?;
                output.flush()?;
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("Byte error: {error}");
                failed = true;
            }
        }
    }
    if failed {
        return Err("Offline echo stream had failed requests".into());
    }
    Ok(())
}
