use byte_protocol::abi;
use rustix::fs::{Mode, OFlags, open};
use std::{error::Error, fs::File, io::Read};
use wasmi::{
    CompilationMode, Config, EnforcedLimits, Engine, Linker, Module, Store, StoreLimitsBuilder,
    TypedResumableCall,
    errors::{ErrorKind, InstantiationError},
};

const EXAMPLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../modules/examples/echo/target/wasm32-unknown-unknown/release/byte_example_echo.wasm"
);
const MANIFEST: [u8; abi::manifest_size("echo")] = abi::manifest("echo");
const MAX_ARTIFACT: usize = 256 * 1024;
type Failure = Box<dyn Error + Send + Sync>;

pub(super) fn reply(message: &str) -> Result<Option<String>, Failure> {
    let args = match message {
        ".echo" => "",
        text => match text.strip_prefix(".echo ") {
            Some(args) => args,
            None => return Ok(super::offline_reply(text.into(), 1)),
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
    invoke(&bytes, &request[..size])
}

fn invoke(bytes: &[u8], request: &[u8]) -> Result<Option<String>, Failure> {
    let mut config = Config::default();
    config
        .allow_start_fn(false)
        .ignore_custom_sections(false)
        .wasm_tail_call(false)
        .compilation_mode(CompilationMode::Eager)
        .enforced_limits(EnforcedLimits::strict())
        .set_max_recursion_depth(64)
        .set_max_stack_height(64 * 1024)
        .consume_fuel(true);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, bytes).map_err(|error| match error.kind() {
        ErrorKind::UserLimits(_) | ErrorKind::ImplementationLimits(_) => {
            "Echo guest exceeds compilation limits"
        }
        ErrorKind::Translation(_) => "Echo guest translation rejected",
        _ => "Invalid or unsupported echo WebAssembly",
    })?;
    if module.imports().next().is_some() {
        return Err("Echo guest imports are forbidden".into());
    }
    let mut manifest = module
        .custom_sections()
        .filter(|section| section.name() == abi::MANIFEST_SECTION);
    if manifest.next().map(|section| section.data()) != Some(MANIFEST.as_slice())
        || manifest.next().is_some()
    {
        return Err("Invalid or incompatible echo manifest".into());
    }

    let limits = StoreLimitsBuilder::new()
        .instances(1)
        .memories(1)
        .memory_size(2 * 1024 * 1024)
        .tables(1)
        .table_elements(256)
        .build();
    let mut store = Store::new(&engine, limits);
    store.limiter(|limits| limits);
    store
        .set_fuel(100_000)
        .map_err(|_| "Could not set echo fuel budget")?;
    let instance = Linker::new(&engine)
        .instantiate_and_start(&mut store, &module)
        .map_err(|error| match error.kind() {
            ErrorKind::Memory(_)
            | ErrorKind::Instantiation(InstantiationError::FailedToInstantiateMemory(_))
            | ErrorKind::Instantiation(InstantiationError::TooManyMemories) => {
                "Echo guest memory allocation failed"
            }
            ErrorKind::Table(_)
            | ErrorKind::Instantiation(InstantiationError::FailedToInstantiateTable(_))
            | ErrorKind::Instantiation(InstantiationError::TooManyTables) => {
                "Echo guest table allocation failed"
            }
            _ => "Echo guest instantiation failed",
        })?;
    let memory = instance
        .get_memory(&store, "memory")
        .ok_or("Missing echo memory")?;
    let buffer = instance
        .get_typed_func::<(), i32>(&store, "byte_buffer")
        .map_err(|_| "Missing or incompatible echo byte_buffer export")?;
    let call = instance
        .get_typed_func::<u32, i32>(&store, "byte_invoke")
        .map_err(|_| "Missing or incompatible echo byte_invoke export")?;

    let offset = completed(buffer.call_resumable(&mut store, ()))?;
    let offset = usize::try_from(offset).map_err(|_| "Invalid echo buffer address")?;
    let end = offset
        .checked_add(abi::BUFFER_SIZE)
        .ok_or("Invalid echo buffer bounds")?;
    let slot = memory
        .data_mut(&mut store)
        .get_mut(offset..end)
        .ok_or("Invalid echo buffer bounds")?;
    slot[..request.len()].copy_from_slice(request);

    let result = completed(call.call_resumable(&mut store, request.len() as u32))?;
    match result {
        abi::NO_REPLY => Ok(None),
        abi::INVALID_FRAME => Err("Echo guest rejected the request".into()),
        abi::HANDLER_ERROR => Err("Echo handler failed".into()),
        size if (1..=abi::BUFFER_SIZE as i32).contains(&size) => {
            let frame = memory
                .data(&store)
                .get(offset..offset + size as usize)
                .and_then(abi::decode)
                .ok_or("Invalid echo reply frame")?;
            Ok(Some(frame.into()))
        }
        _ => Err("Invalid echo result code".into()),
    }
}

fn completed(call: Result<TypedResumableCall<i32>, wasmi::Error>) -> Result<i32, Failure> {
    match call {
        Ok(TypedResumableCall::Finished(value)) => Ok(value),
        Ok(TypedResumableCall::OutOfFuel(_)) => Err("Echo guest exhausted its fuel budget".into()),
        Ok(TypedResumableCall::HostTrap(_)) => Err("Echo guest call was interrupted".into()),
        Err(error) => match error.as_trap_code() {
            Some(trap) => Err(format!("Echo guest trapped: {}", trap.trap_message()).into()),
            None => Err("Echo guest call failed".into()),
        },
    }
}
