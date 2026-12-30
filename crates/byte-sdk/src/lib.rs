//! Guest handlers can be tested as ordinary Rust functions.
pub mod advanced;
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

use byte_protocol::abi;

/// One invocation, with its argument tail and at most one reply.
pub struct Context<'a> {
    args: &'a str,
    output: [u8; abi::BUFFER_SIZE],
    size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    ArgumentsTooLong,
    ReplyTooLong,
    AlreadyReplied,
}

impl<'a> Context<'a> {
    fn new(args: &'a str) -> Self {
        Self {
            args,
            output: [0; abi::BUFFER_SIZE],
            size: 0,
        }
    }

    pub fn args(&self) -> &'a str {
        self.args
    }

    pub fn reply(&mut self, text: &str) -> Result<(), Error> {
        if self.size != 0 {
            return Err(Error::AlreadyReplied);
        }
        self.size = abi::encode(text, &mut self.output).ok_or(Error::ReplyTooLong)?;
        Ok(())
    }
}

/// Runs the same handler locally and discards any reply if the handler fails.
pub struct MockCtx;

impl MockCtx {
    pub fn run(
        args: &str,
        handler: impl FnOnce(&mut Context<'_>) -> Result<(), Error>,
    ) -> Result<Option<Reply>, Error> {
        if args.len() > abi::MAX_TEXT {
            return Err(Error::ArgumentsTooLong);
        }
        let mut ctx = Context::new(args);
        handler(&mut ctx)?;
        Ok(abi::decode(&ctx.output[..ctx.size]).map(|text| Reply { text: text.into() }))
    }
}

#[doc(hidden)]
pub use byte_protocol::abi as guest_abi;

#[doc(hidden)]
pub fn invoke(
    buffer: &mut [u8; abi::BUFFER_SIZE],
    size: usize,
    handler: impl FnOnce(&mut Context<'_>) -> Result<(), Error>,
) -> i32 {
    let Some(args) = buffer.get(..size).and_then(abi::decode) else {
        return abi::INVALID_FRAME;
    };
    let mut ctx = Context::new(args);
    if handler(&mut ctx).is_err() {
        return abi::HANDLER_ERROR;
    }
    let Context { output, size, .. } = ctx;
    buffer[..size].copy_from_slice(&output[..size]);
    size as i32
}

/// Exports the ABI entry points and embeds a manifest for the module name.
#[macro_export]
macro_rules! module {
    ($name:literal, $handler:path) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            use $crate::guest_abi::{BUFFER_SIZE, manifest, manifest_size};

            #[used]
            #[unsafe(link_section = "byte.manifest")]
            static MANIFEST: [u8; manifest_size($name)] = manifest($name);
            static mut BUFFER: [u8; BUFFER_SIZE] = [0; BUFFER_SIZE];

            #[unsafe(no_mangle)]
            extern "C" fn byte_buffer() -> i32 {
                (&raw mut BUFFER) as i32
            }

            #[unsafe(no_mangle)]
            extern "C" fn byte_invoke(size: u32) -> i32 {
                // ABI v1 runs once per instance without imports or reentrancy.
                $crate::invoke(unsafe { &mut *(&raw mut BUFFER) }, size as usize, $handler)
            }
        };
    };
}
