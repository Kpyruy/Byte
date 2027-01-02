use byte_protocol::{abi, host_abi};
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
    run_with_host(bytes, expected_manifest, buffer_size, request, None)
}

pub(super) fn run_with_host<'a>(
    bytes: &[u8],
    expected_manifest: &[u8],
    buffer_size: usize,
    request: Option<&[u8]>,
    host: Option<&'a mut Exchange<'a>>,
) -> Result<Option<Vec<u8>>, Failure> {
    let module = compile(bytes, expected_manifest)?;
    invoke(&module, expected_manifest, buffer_size, request, host)
}

pub(super) fn compile(bytes: &[u8], expected_manifest: &[u8]) -> Result<Module, Failure> {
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
    let advanced = expected_manifest.starts_with(&host_abi::VERSION.to_le_bytes());
    if !advanced && module.imports().next().is_some() {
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

    Ok(module)
}

pub(super) fn check_module_contract(module: &Module, advanced: bool) -> Result<(), Failure> {
    use wasmi::{ExternType, ValType};

    let valid_func = |kind, params: &[ValType]| match kind {
        ExternType::Func(function) => {
            function.params() == params && function.results() == [ValType::I32]
        }
        _ => false,
    };
    for (name, params) in [
        ("byte_buffer", &[][..]),
        ("byte_invoke", &[ValType::I32][..]),
    ] {
        if !module
            .get_export(name)
            .is_some_and(|kind| valid_func(kind, params))
        {
            return Err("invalid template function export".into());
        }
    }
    if !matches!(
        module.get_export("memory"),
        Some(ExternType::Memory(memory)) if !memory.is_64() && memory.minimum() <= 32
    ) {
        return Err("invalid template memory export".into());
    }
    let mut imports = module.imports();
    if let Some(import) = imports.next()
        && (!advanced
            || import.module() != "byte"
            || import.name() != "exchange"
            || !valid_func(import.ty().clone(), &[ValType::I32, ValType::I32])
            || imports.next().is_some())
    {
        return Err("invalid template import".into());
    }
    Ok(())
}

pub(super) fn invoke<'a>(
    module: &Module,
    expected_manifest: &[u8],
    buffer_size: usize,
    request: Option<&[u8]>,
    host: Option<&'a mut Exchange<'a>>,
) -> Result<Option<Vec<u8>>, Failure> {
    let contract = if expected_manifest.starts_with(&abi::VERSION.to_le_bytes()) {
        "echo"
    } else {
        "module"
    };
    let advanced = expected_manifest.starts_with(&host_abi::VERSION.to_le_bytes());
    let engine = module.engine();
    let limits = StoreLimitsBuilder::new()
        .instances(1)
        .memories(1)
        .memory_size(2 * 1024 * 1024)
        .tables(1)
        .table_elements(256)
        .build();
    let _active = ActiveStore::new();
    let mut store = Store::new(engine, (limits, None));
    store.limiter(|state| &mut state.0);
    store
        .set_fuel(100_000)
        .map_err(|_| "Could not set guest fuel budget")?;
    let mut linker = Linker::new(engine);
    if advanced {
        linker.func_wrap("byte", "exchange", exchange)?;
    }
    let instance = linker
        .instantiate_and_start(&mut store, module)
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
    slot.get_mut(..request.len())
        .ok_or("Invalid guest request frame")?
        .copy_from_slice(request);

    store.data_mut().1 = host;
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

type Exchange<'a> = dyn FnMut(&[u8]) -> std::io::Result<Vec<u8>> + 'a;
type Host<'a> = (wasmi::StoreLimits, Option<&'a mut Exchange<'a>>);

fn exchange(
    mut caller: wasmi::Caller<'_, Host<'_>>,
    offset: u32,
    length: u32,
) -> Result<i32, wasmi::Error> {
    let invalid = || wasmi::Error::new("Invalid host exchange buffer");
    let offset = offset as usize;
    let length = length as usize;
    let end = offset
        .checked_add(host_abi::MAX_EXCHANGE)
        .ok_or_else(invalid)?;
    let memory = caller
        .get_export("memory")
        .and_then(wasmi::Extern::into_memory)
        .ok_or_else(invalid)?;
    let data = memory.data(&caller).get(offset..end).ok_or_else(invalid)?;
    let request = data
        .get(..length)
        .filter(|bytes| !bytes.is_empty())
        .ok_or_else(invalid)?
        .to_vec();
    let host = caller.data_mut().1.as_mut().ok_or_else(invalid)?;
    let response = host(&request).map_err(|_| wasmi::Error::new("Host exchange failed"))?;
    memory
        .data_mut(&mut caller)
        .get_mut(offset..end)
        .and_then(|slot| slot.get_mut(..response.len()))
        .ok_or_else(invalid)?
        .copy_from_slice(&response);
    Ok(response.len() as i32)
}

use std::sync::atomic::{AtomicUsize, Ordering};
static ACTIVE_STORES: AtomicUsize = AtomicUsize::new(0);

pub(super) fn active_stores() -> usize {
    ACTIVE_STORES.load(Ordering::Relaxed)
}

struct ActiveStore;
impl ActiveStore {
    fn new() -> Self {
        ACTIVE_STORES.fetch_add(1, Ordering::Relaxed);
        Self
    }
}
impl Drop for ActiveStore {
    fn drop(&mut self) {
        ACTIVE_STORES.fetch_sub(1, Ordering::Relaxed);
    }
}
