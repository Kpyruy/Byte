use byte_protocol::abi;
use wasmi::{
    CompilationMode, Config, EnforcedLimits, Engine, Linker, Module, Store, StoreLimitsBuilder,
    TypedResumableCall,
    errors::{ErrorKind, InstantiationError},
};

use super::Failure;

pub(super) fn run(
    bytes: &[u8],
    expected_manifest: &[u8],
    buffer_size: usize,
    request: Option<&[u8]>,
) -> Result<Option<Vec<u8>>, Failure> {
    let contract = if expected_manifest.starts_with(&abi::VERSION.to_le_bytes()) {
        "echo"
    } else {
        "module"
    };
    let mut config = Config::default();
    config
        .allow_start_fn(false)
        .ignore_custom_sections(false)
        .wasm_tail_call(false)
        .wasm_multi_memory(false)
        .compilation_mode(CompilationMode::Eager)
        .enforced_limits(EnforcedLimits::strict())
        .set_max_recursion_depth(64)
        .set_max_stack_height(64 * 1024)
        .consume_fuel(true);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, bytes).map_err(|error| match error.kind() {
        ErrorKind::UserLimits(_) | ErrorKind::ImplementationLimits(_) => {
            "Guest exceeds compilation limits".into()
        }
        ErrorKind::Translation(_) => "Guest translation rejected".into(),
        _ => format!("Invalid or unsupported {contract} WebAssembly"),
    })?;
    if module.imports().next().is_some() {
        return Err("Guest imports are forbidden".into());
    }
    let mut manifest = module
        .custom_sections()
        .filter(|section| section.name() == abi::MANIFEST_SECTION);
    if manifest.next().map(|section| section.data()) != Some(expected_manifest)
        || manifest.next().is_some()
    {
        return Err(format!("Invalid or incompatible {contract} manifest").into());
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
        .map_err(|_| "Could not set guest fuel budget")?;
    let instance = Linker::new(&engine)
        .instantiate_and_start(&mut store, &module)
        .map_err(|error| match error.kind() {
            ErrorKind::Memory(_)
            | ErrorKind::Instantiation(InstantiationError::FailedToInstantiateMemory(_))
            | ErrorKind::Instantiation(InstantiationError::TooManyMemories) => {
                "Guest memory allocation failed"
            }
            ErrorKind::Table(_)
            | ErrorKind::Instantiation(InstantiationError::FailedToInstantiateTable(_))
            | ErrorKind::Instantiation(InstantiationError::TooManyTables) => {
                "Guest table allocation failed"
            }
            _ => "Guest instantiation failed",
        })?;
    let memory = instance
        .get_memory(&store, "memory")
        .ok_or("Missing guest memory")?;
    if memory.ty(&store).is_64() {
        return Err("guest memory must use 32-bit addresses".into());
    }
    let buffer = instance
        .get_typed_func::<(), i32>(&store, "byte_buffer")
        .map_err(|_| format!("Missing or incompatible {contract} byte_buffer export"))?;
    let call = instance
        .get_typed_func::<u32, i32>(&store, "byte_invoke")
        .map_err(|_| format!("Missing or incompatible {contract} byte_invoke export"))?;

    let Some(request) = request else {
        return Ok(None);
    };
    let offset = completed(buffer.call_resumable(&mut store, ()))?;
    let offset = usize::try_from(offset).map_err(|_| "Invalid guest buffer address")?;
    let end = offset
        .checked_add(buffer_size)
        .ok_or("Invalid guest buffer bounds")?;
    let slot = memory
        .data_mut(&mut store)
        .get_mut(offset..end)
        .ok_or("Invalid guest buffer bounds")?;
    slot[..request.len()].copy_from_slice(request);

    let result = completed(call.call_resumable(&mut store, request.len() as u32))?;
    match result {
        abi::NO_REPLY => Ok(None),
        abi::INVALID_FRAME => Err("Guest rejected the request".into()),
        abi::HANDLER_ERROR => Err("Guest handler failed".into()),
        size if (1..=buffer_size as i32).contains(&size) => {
            let frame = memory
                .data(&store)
                .get(offset..offset + size as usize)
                .ok_or("Invalid guest reply frame")?;
            Ok(Some(frame.to_vec()))
        }
        _ => Err("Invalid guest result code".into()),
    }
}

fn completed(call: Result<TypedResumableCall<i32>, wasmi::Error>) -> Result<i32, Failure> {
    match call {
        Ok(TypedResumableCall::Finished(value)) => Ok(value),
        Ok(TypedResumableCall::OutOfFuel(_)) => Err("Guest exhausted its fuel budget".into()),
        Ok(TypedResumableCall::HostTrap(_)) => Err("Guest call was interrupted".into()),
        Err(error) => match error.as_trap_code() {
            Some(trap) => Err(format!("Guest trapped: {}", trap.trap_message()).into()),
            None => Err("Guest call failed".into()),
        },
    }
}
