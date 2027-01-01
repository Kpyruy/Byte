use byte_protocol::host_abi as wire;

pub use wire::Handle;
pub const ABI_VERSION: u16 = wire::VERSION;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Error(pub u8);

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Eq, PartialEq)]
pub struct Completion {
    pub index: usize,
    pub result: Result<Vec<u8>>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct WorkflowEvent {
    pub kind: WorkflowKind,
    pub correlation: String,
    pub body: String,
}

#[derive(Debug, Eq, PartialEq)]
pub enum WorkflowKind {
    Reminder,
    Response,
    Timeout,
}

#[derive(Clone, Copy)]
pub enum HistoryFilter {
    All = 0,
    Text = 1,
    Media = 2,
}

#[derive(Debug, Eq, PartialEq)]
pub struct HistoryMessage {
    pub id: i32,
    pub text: String,
    pub media: bool,
}

type Exchange<'a> = dyn FnMut(&[u8]) -> Vec<u8> + 'a;

pub struct Context<'a> {
    args: &'a str,
    record: &'a str,
    exchange: &'a mut Exchange<'a>,
    reply: String,
    replacement: String,
}

impl<'a> Context<'a> {
    pub fn args(&self) -> &'a str {
        self.args
    }

    pub fn record(&self) -> &'a str {
        self.record
    }

    pub fn reply(&mut self, text: &str) {
        self.reply = text.into();
    }

    pub fn replace_record(&mut self, text: &str) {
        self.replacement = text.into();
    }

    fn call(&mut self, op: u8, fields: &[u8]) -> Result<Vec<u8>> {
        if fields.len() >= wire::MAX_EXCHANGE {
            return Err(Error(wire::LIMIT));
        }
        let mut bytes = vec![op];
        bytes.extend(fields);
        let mut response = (self.exchange)(&bytes).into_iter();
        match response.next() {
            Some(wire::OK) => Ok(response.collect()),
            Some(status) => Err(Error(status)),
            None => Err(Error(wire::FAILED)),
        }
    }

    pub fn start_timer(&mut self, millis: u32, payload: &[u8]) -> Result<Handle> {
        if payload.len() > wire::MAX_ITEM {
            return Err(Error(wire::LIMIT));
        }
        let mut fields = millis.to_le_bytes().to_vec();
        fields.extend(payload);
        self.call(wire::START_TIMER, &fields)?
            .try_into()
            .map_err(|_| Error(wire::FAILED))
    }

    pub fn wait(&mut self, handle: Handle, millis: u32) -> Result<Vec<u8>> {
        self.group(wire::WAIT, &[handle], millis)?
            .pop()
            .ok_or(Error(wire::FAILED))?
            .result
    }

    pub fn join(&mut self, handles: &[Handle], millis: u32) -> Result<Vec<Completion>> {
        self.group(wire::JOIN, handles, millis)
    }

    pub fn next_completed(
        &mut self,
        handles: &[Handle],
        millis: u32,
    ) -> Result<Option<Completion>> {
        self.wait_any(handles, millis)
    }

    pub fn wait_any(&mut self, handles: &[Handle], millis: u32) -> Result<Option<Completion>> {
        Ok(self
            .group(wire::NEXT_COMPLETED, handles, millis)?
            .into_iter()
            .find(|item| item.result != Err(Error(wire::PENDING))))
    }

    fn group(&mut self, op: u8, handles: &[Handle], millis: u32) -> Result<Vec<Completion>> {
        let mut fields = millis.to_le_bytes().to_vec();
        fields.extend(tokens(handles)?);
        let result = self.call(op, &fields)?;
        let mut remaining = result.as_slice();
        let mut items = Vec::new();
        while !remaining.is_empty() {
            let ([index, status, a, b], body) = remaining
                .split_first_chunk::<4>()
                .ok_or(Error(wire::FAILED))?;
            let (data, tail) = body
                .split_at_checked(u16::from_le_bytes([*a, *b]).into())
                .ok_or(Error(wire::FAILED))?;
            items.push(Completion {
                index: usize::from(*index),
                result: if *status == wire::OK {
                    Ok(data.to_vec())
                } else {
                    Err(Error(*status))
                },
            });
            remaining = tail;
        }
        Ok(items)
    }

    pub fn cancel(&mut self, handles: &[Handle]) -> Result<Vec<Result<()>>> {
        let statuses = self.call(wire::CANCEL, &tokens(handles)?)?;
        Ok(statuses
            .into_iter()
            .map(|status| {
                if status == wire::OK {
                    Ok(())
                } else {
                    Err(Error(status))
                }
            })
            .collect())
    }

    fn schedule(&mut self, op: u8, millis: u32, text: &str) -> Result<()> {
        if text.len() > byte_protocol::abi::MAX_TEXT {
            return Err(Error(wire::LIMIT));
        }
        let mut fields = millis.to_le_bytes().to_vec();
        fields.extend(text.as_bytes());
        self.call(op, &fields).map(drop)
    }

    pub fn reminder(&mut self, millis: u32, text: &str) -> Result<()> {
        self.schedule(wire::REMINDER, millis, text)
    }

    pub fn bot_dialog(&mut self, millis: u32, prompt: &str) -> Result<()> {
        self.schedule(wire::DIALOG, millis, prompt)
    }

    /// Shows a one-use button in the local workflow host. A press produces a
    /// Response event with the button label as its body.
    pub fn button(&mut self, millis: u32, prompt: &str, label: &str) -> Result<()> {
        if label.is_empty() || prompt.is_empty() {
            return Err(Error(wire::INVALID));
        }
        if label.len() > wire::MAX_BUTTON_LABEL || prompt.len() > byte_protocol::abi::MAX_TEXT {
            return Err(Error(wire::LIMIT));
        }
        let mut fields = millis.to_le_bytes().to_vec();
        fields.push(label.len() as u8);
        fields.extend(label.as_bytes());
        fields.extend(prompt.as_bytes());
        self.call(wire::BUTTON, &fields).map(drop)
    }

    pub fn event(&mut self) -> Result<Option<WorkflowEvent>> {
        let data = match self.call(wire::EVENT, &[]) {
            Ok(data) => data,
            Err(Error(wire::MISSING)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let (&kind, rest) = data.split_first().ok_or(Error(wire::FAILED))?;
        let kind = match kind {
            1 => WorkflowKind::Reminder,
            2 => WorkflowKind::Response,
            3 => WorkflowKind::Timeout,
            _ => return Err(Error(wire::FAILED)),
        };
        let (correlation, body) = rest.split_at_checked(32).ok_or(Error(wire::FAILED))?;
        Ok(Some(WorkflowEvent {
            kind,
            correlation: text(correlation)?,
            body: text(body)?,
        }))
    }

    pub fn history(
        &mut self,
        before: i32,
        limit: u8,
        filter: HistoryFilter,
    ) -> Result<Vec<HistoryMessage>> {
        let mut fields = before.to_le_bytes().to_vec();
        fields.extend([limit, filter as u8]);
        messages(&self.call(wire::HISTORY, &fields)?)
    }

    pub fn tl_history(&mut self, layer: u16, object: &[u8]) -> Result<Vec<HistoryMessage>> {
        if object.len() > wire::MAX_EXCHANGE - 3 {
            return Err(Error(wire::LIMIT));
        }
        let mut fields = layer.to_le_bytes().to_vec();
        fields.extend(object);
        messages(&self.call(wire::TL, &fields)?)
    }

    /// One GET to a host-approved HTTPS origin. Available only in an explicitly
    /// authorized trial. The result is a complete body of at most 4,095 bytes.
    pub fn https_get(&mut self, url: &str) -> Result<Vec<u8>> {
        let body = self.call(wire::HTTPS_GET, url.as_bytes())?;
        if body.len() > wire::MAX_HTTPS_RESULT {
            return Err(Error(wire::LIMIT));
        }
        Ok(body)
    }

    /// Opens one synthetic media item for this invocation. Requires media.read.
    pub fn open_media(&mut self, id: i32) -> Result<()> {
        self.call(wire::MEDIA_OPEN, &id.to_le_bytes()).map(drop)
    }

    /// Pulls at most 256 bytes. None marks EOF and consumes no further data.
    pub fn next_media_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        let bytes = self.call(wire::MEDIA_NEXT, &[])?;
        if bytes.len() > wire::MEDIA_READ_CHUNK {
            return Err(Error(wire::FAILED));
        }
        Ok((!bytes.is_empty()).then_some(bytes))
    }

    pub fn copy_media(&mut self, id: i32) -> Result<i32> {
        Ok(i32::from_le_bytes(self.id_action(wire::COPY, id)?))
    }

    pub fn download_media(&mut self, id: i32) -> Result<u32> {
        Ok(u32::from_le_bytes(self.id_action(wire::DOWNLOAD, id)?))
    }

    fn id_action(&mut self, op: u8, id: i32) -> Result<[u8; 4]> {
        self.call(op, &id.to_le_bytes())?
            .try_into()
            .map_err(|_| Error(wire::FAILED))
    }
}

fn tokens(handles: &[Handle]) -> Result<Vec<u8>> {
    if !(1..=wire::MAX_GROUP).contains(&handles.len()) {
        return Err(Error(wire::INVALID));
    }
    Ok(handles.as_flattened().to_vec())
}

fn text(bytes: &[u8]) -> Result<String> {
    String::from_utf8(bytes.into()).map_err(|_| Error(wire::FAILED))
}

fn messages(mut bytes: &[u8]) -> Result<Vec<HistoryMessage>> {
    let mut messages = Vec::new();
    while !bytes.is_empty() {
        let ([a, b, c, d, media, e, f], body) =
            bytes.split_first_chunk::<7>().ok_or(Error(wire::FAILED))?;
        let (message, tail) = body
            .split_at_checked(u16::from_le_bytes([*e, *f]).into())
            .ok_or(Error(wire::FAILED))?;
        messages.push(HistoryMessage {
            id: i32::from_le_bytes([*a, *b, *c, *d]),
            text: text(message)?,
            media: *media != 0,
        });
        bytes = tail;
    }
    Ok(messages)
}

/// Reply and proposed record replacement from a native invocation.
pub struct MockOutput {
    pub reply: String,
    /// An empty value leaves the caller's record unchanged.
    pub record: String,
}

/// Runs an ABI v3 handler in native Rust. Host calls return permission denied.
pub struct MockCtx;

impl MockCtx {
    pub fn run(
        args: &str,
        record: &str,
        handler: impl FnOnce(&mut Context<'_>) -> Result<()>,
    ) -> Result<MockOutput> {
        run_handler(args, record, handler, &mut |_| vec![wire::DENIED])
    }
}

fn run_handler(
    args: &str,
    record: &str,
    handler: impl FnOnce(&mut Context<'_>) -> Result<()>,
    exchange: &mut Exchange<'_>,
) -> Result<MockOutput> {
    let fits = |text: &str| text.len() <= byte_protocol::abi::MAX_TEXT;
    if !fits(args) || !fits(record) {
        return Err(Error(wire::LIMIT));
    }
    let mut context = Context {
        args,
        record,
        exchange,
        reply: String::new(),
        replacement: String::new(),
    };
    handler(&mut context)?;
    if !fits(&context.reply) || !fits(&context.replacement) {
        return Err(Error(wire::LIMIT));
    }
    Ok(MockOutput {
        reply: context.reply,
        record: context.replacement,
    })
}

/// Runs a handler against a native exchange or the worker import.
#[doc(hidden)]
pub fn invoke(
    buffer: &mut [u8; module_abi::BUFFER_SIZE],
    size: u32,
    handler: impl FnOnce(&mut Context<'_>) -> Result<()>,
    mut exchange: impl FnMut(&[u8]) -> Vec<u8>,
) -> i32 {
    let Some((args, record)) = buffer.get(..size as usize).and_then(module_abi::decode) else {
        return byte_protocol::abi::INVALID_FRAME;
    };
    let Ok(output) = run_handler(args, record, handler, &mut exchange) else {
        return byte_protocol::abi::HANDLER_ERROR;
    };
    let Some(reply) = module_abi::encode(&output.reply, &output.record) else {
        return byte_protocol::abi::HANDLER_ERROR;
    };
    buffer[..reply.len()].copy_from_slice(&reply);
    reply.len() as i32
}

#[doc(hidden)]
pub use byte_protocol::{host_abi, module_abi};

/// Exports a signed-package guest with ABI v3 host exchanges.
#[macro_export]
macro_rules! advanced_module {
    ($name:literal, $handler:path) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            use $crate::advanced::{host_abi, module_abi};

            #[used]
            #[unsafe(link_section = "byte.manifest")]
            static MANIFEST: [u8; $name.len() + 2] = host_abi::manifest($name);
            static mut BUFFER: [u8; module_abi::BUFFER_SIZE] = [0; module_abi::BUFFER_SIZE];

            #[link(wasm_import_module = "byte")]
            unsafe extern "C" {
                fn exchange(offset: u32, length: u32) -> i32;
            }

            #[unsafe(no_mangle)]
            extern "C" fn byte_buffer() -> i32 {
                (&raw mut BUFFER) as i32
            }

            #[unsafe(no_mangle)]
            extern "C" fn byte_invoke(size: u32) -> i32 {
                // One invocation per instance. The exchange uses a separate stack buffer.
                $crate::advanced::invoke(
                    unsafe { &mut *(&raw mut BUFFER) },
                    size,
                    $handler,
                    |request| {
                        let mut slot = [0u8; host_abi::MAX_EXCHANGE];
                        slot[..request.len()].copy_from_slice(request);
                        let size =
                            unsafe { exchange(slot.as_mut_ptr() as u32, request.len() as u32) };
                        slot.get(..size as usize).unwrap_or_default().to_vec()
                    },
                )
            }
        };
    };
}
