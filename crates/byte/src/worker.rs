mod manager;
mod sandbox;
mod session;
mod supervisor;
mod template;
mod wasm;
mod wire;

use crate::cli::modules::HostInvocation;
use byte::modules::{MAX_ARTIFACT, MAX_BINDINGS, Package, valid_name};
use byte_protocol::{abi, host_abi, module_abi};
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdout, Command},
};

const MAX_REQUEST: usize = 2 + module_abi::MAX_NAME + module_abi::BUFFER_SIZE;
const MAX_RESPONSE: usize = 1 + module_abi::BUFFER_SIZE;
const MODULE_MODE: u8 = 2;
const ADVANCED_MODE: u8 = 7;
const HOST_EXCHANGE: u8 = 6;
const VALIDATED: u8 = 4;
const MODULE_RESPONSE: u8 = 5;
type Failure = Box<dyn std::error::Error + Send + Sync>;
const READY: u8 = 0xb7;
const TIMEOUT: Duration = Duration::from_secs(4);
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

#[derive(Default)]
struct FailureStreak(u8);

impl FailureStreak {
    fn quarantined(&self) -> bool {
        self.0 >= 3
    }

    fn observe<T>(&mut self, result: Result<T, Failure>) -> Result<T, Failure> {
        self.0 = if result.is_ok() { 0 } else { self.0 + 1 };
        result
    }
}

#[derive(Default)]
pub(crate) struct Worker {
    failures: FailureStreak,
}

impl Worker {
    pub(crate) fn invoke(
        &mut self,
        executable: &Path,
        wasm: &[u8],
        frame: &[u8],
    ) -> Result<Option<String>, Failure> {
        if self.failures.quarantined() {
            return Err("Echo worker is quarantined for this host process".into());
        }
        if wasm.is_empty() || wasm.len() > MAX_ARTIFACT || abi::decode(frame).is_none() {
            return Err("Invalid echo worker request".into());
        }
        self.failures
            .observe(exchange(executable, wasm, frame).and_then(|output| decode_reply(&output)))
    }
}

struct ModuleAttempt {
    digest: [u8; 32],
    failures: FailureStreak,
}

#[derive(Default)]
pub(crate) struct ModuleWorkers {
    attempts: BTreeMap<String, ModuleAttempt>,
    cache: Option<session::Session>,
    cache_unavailable: bool,
    owner: Option<byte::storage::web::WebOwner>,
}

impl ModuleWorkers {
    pub(crate) async fn invoke(
        &mut self,
        package: &Package,
        args: &str,
        record: &str,
        host: &mut HostInvocation<'_>,
    ) -> Result<(String, Option<String>), Failure> {
        let frame = module_abi::encode(args, record).ok_or("module input exceeds field size")?;
        let name = package.name();
        let owner = host.cache_owner();
        if self.owner != owner {
            self.owner = owner;
            self.attempts.clear();
            if let Some(cache) = self.cache.take() {
                cache.stop().await;
            }
        }
        if self.attempts.len() >= MAX_BINDINGS && !self.attempts.contains_key(name) {
            return Err("module binding limit reached".into());
        }
        let digest = package.fingerprint();
        let attempt = self
            .attempts
            .entry(name.into())
            .or_insert_with(|| ModuleAttempt {
                digest,
                failures: FailureStreak::default(),
            });
        if attempt.digest != digest {
            *attempt = ModuleAttempt {
                digest,
                failures: FailureStreak::default(),
            };
        }
        if attempt.failures.quarantined() {
            return Err(format!("module {name} is quarantined for this host process").into());
        }
        let cache_key = invocation_key(digest, host.cache_generation());
        attempt.failures.observe(
            invoke_module(
                package,
                &frame,
                host,
                cache_key,
                &mut self.cache,
                &mut self.cache_unavailable,
            )
            .await,
        )
    }

    pub(crate) async fn invalidate(&mut self, command: &str) {
        let mut parts = command.split_ascii_whitespace();
        let name = match (parts.next(), parts.next()) {
            (Some("revoke"), Some(_)) => None,
            (
                Some("activate" | "rollback" | "disable" | "enable" | "remove" | "purge"),
                Some(name),
            ) => Some(name),
            _ => return,
        };
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let result = tokio::time::timeout(Duration::from_secs(1), cache.invalidate(name)).await;
        if !matches!(result, Ok(Ok(()))) {
            self.cache.take().expect("cache was present").stop().await;
        }
    }
}

fn invocation_key(digest: [u8; 32], (generation, rights): (i64, u8)) -> [u8; 32] {
    let mut identity = [0; 41];
    identity[..32].copy_from_slice(&digest);
    identity[32..40].copy_from_slice(&generation.to_le_bytes());
    identity[40] = rights;
    openssl::sha::sha256(&identity)
}

pub(crate) fn serve_supervisor() -> Result<(), Failure> {
    supervisor::run()
}

pub(crate) fn serve_template(name: &str, abi: &str) -> Result<(), Failure> {
    template::run(name, abi)
}

fn decode_reply(output: &[u8]) -> Result<Option<String>, Failure> {
    match output {
        [0] => Ok(None),
        [1, frame @ ..] => abi::decode(frame)
            .map(|text| Some(text.into()))
            .ok_or_else(|| "Invalid echo worker reply frame".into()),
        [2, error @ ..]
            if (1..=240).contains(&error.len())
                && error.iter().all(|byte| matches!(byte, 32..=126)) =>
        {
            Err(String::from_utf8_lossy(error).into_owned().into())
        }
        _ => Err("Invalid echo worker response".into()),
    }
}

pub(crate) fn doctor() -> Result<(), Failure> {
    if exchange(&env::current_exe()?, &[], &[])? != [3] {
        return Err("Invalid echo worker isolation probe".into());
    }
    Ok(())
}

fn manager(program: &str) -> Command {
    let uid = rustix::process::getuid().as_raw();
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
        .kill_on_drop(true);
    command
}

fn trusted_bwrap(path: &Path) -> bool {
    // A trusted file can still be replaced through a writable parent directory.
    path.ancestors().enumerate().all(|(depth, entry)| {
        fs::symlink_metadata(entry).is_ok_and(|metadata| {
            metadata.uid() == 0
                && metadata.mode() & 0o022 == 0
                && if depth == 0 {
                    metadata.is_file() && metadata.mode() & 0o111 != 0
                } else {
                    metadata.is_dir()
                }
        })
    })
}

fn sandbox_program() -> &'static str {
    const LOCAL_BWRAP: &str = "/usr/local/libexec/byte/bwrap";
    if trusted_bwrap(Path::new(LOCAL_BWRAP)) {
        LOCAL_BWRAP
    } else {
        "/usr/bin/bwrap"
    }
}

fn sandbox_command(
    bind: &str,
    executable: impl AsRef<OsStr>,
    worker_args: &[&str],
) -> Result<(&'static str, Vec<OsString>), Failure> {
    if !cfg!(target_arch = "x86_64") {
        return Err("Byte worker requires the Linux x86-64 sandbox layout".into());
    }
    let lib_dir = if Path::new("/usr/lib/ld-linux-x86-64.so.2").is_file() {
        "/usr/lib"
    } else {
        "/usr/lib/x86_64-linux-gnu"
    };
    let mut args: Vec<OsString> = [
        "--unshare-user",
        "--unshare-pid",
        "--unshare-net",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup",
        "--disable-userns",
        "--uid",
        "65534",
        "--gid",
        "65534",
        "--cap-drop",
        "ALL",
        "--new-session",
        "--die-with-parent",
        "--clearenv",
        "--chdir",
        "/",
        bind,
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.push(executable.as_ref().to_owned());
    args.push("/byte".into());
    for library in ["libc.so.6", "libm.so.6", "libgcc_s.so.1"] {
        let path = format!("{lib_dir}/{library}");
        args.extend(["--ro-bind".into(), OsString::from(&path), path.into()]);
    }
    let openssl_major = openssl::version::number() >> 28;
    for library in ["libssl", "libcrypto"] {
        let path = format!("{lib_dir}/{library}.so.{openssl_major}");
        args.extend(["--ro-bind".into(), OsString::from(&path), path.into()]);
    }
    for library in [
        "libz.so.1",
        "libzstd.so.1",
        "libbrotlienc.so.1",
        "libbrotlidec.so.1",
        "libbrotlicommon.so.1",
    ] {
        let path = format!("{lib_dir}/{library}");
        args.extend(["--ro-bind-try".into(), OsString::from(&path), path.into()]);
    }
    args.extend([
        "--ro-bind".into(),
        format!("{lib_dir}/ld-linux-x86-64.so.2").into(),
        "/lib64/ld-linux-x86-64.so.2".into(),
        "--remount-ro".into(),
        "/".into(),
        "--".into(),
        "/byte".into(),
    ]);
    args.extend(worker_args.iter().map(OsString::from));
    Ok((sandbox_program(), args))
}

fn service(unit: &str, executable: &Path) -> Result<Command, Failure> {
    let (bwrap, sandbox) = sandbox_command("--ro-bind", executable, &["worker"])?;
    let mut command = manager("/usr/bin/systemd-run");
    command.args([
        "--user",
        "--pipe",
        "--quiet",
        "--wait",
        "--collect",
        "--unit",
        unit,
        "--service-type=exec",
        "--expand-environment=no",
        "-p",
        "WorkingDirectory=/",
        "-p",
        "MemoryMax=64M",
        "-p",
        "MemorySwapMax=0",
        "-p",
        "TasksMax=8",
        "-p",
        "LimitNOFILE=64",
        "-p",
        "LimitCORE=0",
        "-p",
        "NoNewPrivileges=yes",
        "-p",
        "RuntimeMaxSec=3s",
        "-p",
        "TimeoutStopSec=200ms",
        "-p",
        "KillMode=control-group",
        "--",
        bwrap,
    ]);
    command.args(sandbox);
    // SAFETY: close_range only marks inherited descriptors close-on-exec.
    unsafe {
        command.pre_exec(|| {
            if libc::syscall(
                libc::SYS_close_range,
                3_u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(command)
}

async fn check_cgroup(unit: &str, deadline: Instant) -> Result<(), Failure> {
    manager::check(unit, deadline).await
}

fn within_deadline(deadline: Instant) -> Result<(), Failure> {
    if Instant::now() >= deadline {
        return Err("Worker timed out".into());
    }
    Ok(())
}

async fn stop_worker(unit: &str, child: &mut Child) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let _ = child.start_kill();
    let stop = manager("/usr/bin/systemctl")
        .args(["--user", "stop", unit])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let stop_and_reap = async {
        if let Ok(mut stop) = stop {
            let stop_deadline = deadline - Duration::from_millis(100);
            if tokio::time::timeout_at(stop_deadline, stop.wait())
                .await
                .is_err()
            {
                let _ = stop.start_kill();
                let _ = tokio::time::timeout_at(deadline, stop.wait()).await;
            }
        }
    };
    // Tokio retains any killed child still awaiting kernel exit in its Unix orphan reaper.
    let _ = tokio::join!(
        tokio::time::timeout_at(deadline, child.wait()),
        stop_and_reap
    );
}

fn exchange(executable: &Path, wasm: &[u8], frame: &[u8]) -> Result<Vec<u8>, Failure> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(exchange_inner(executable, wasm, frame, None))
}

async fn exchange_inner(
    executable: &Path,
    wasm: &[u8],
    frame: &[u8],
    mut host: Option<&mut HostInvocation<'_>>,
) -> Result<Vec<u8>, Failure> {
    let deadline = Instant::now() + TIMEOUT;
    let mut nonce = [0; 8];
    openssl::rand::rand_bytes(&mut nonce)?;
    let id = u64::from_ne_bytes(nonce);
    let unit = format!("byte-worker-{}-{id:016x}.service", std::process::id());
    let mut command = service(&unit, executable)?;
    within_deadline(deadline)?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = tokio::time::timeout_at(deadline.into(), async {
        within_deadline(deadline)?;
        let mut input = child.stdin.take().ok_or("Worker input unavailable")?;
        let mut output = child.stdout.take().ok_or("Worker output unavailable")?;
        if output.read_u8().await.ok() != Some(READY) {
            return Err("Byte worker sandbox unavailable or terminated".into());
        }
        check_cgroup(&unit, deadline).await?;
        if child.try_wait()?.is_some() {
            return Err("Worker terminated before receiving input".into());
        }
        within_deadline(deadline)?;
        let reply =
            exchange_frames(&mut input, &mut output, wasm, frame, host.as_deref_mut()).await?;
        drop(input);
        let reply = finish_reply(&mut child, output, reply).await?;
        within_deadline(deadline)?;
        Ok(reply)
    })
    .await
    .unwrap_or_else(|_| Err("Worker timed out".into()));
    if result.is_err() {
        stop_worker(&unit, &mut child).await;
    }
    result
}

async fn finish_reply(
    child: &mut Child,
    output: ChildStdout,
    reply: Vec<u8>,
) -> Result<Vec<u8>, Failure> {
    let reply = read_worker_eof(output, reply).await?;
    if !child.wait().await?.success() {
        return Err("Worker launcher exited unsuccessfully".into());
    }
    Ok(reply)
}

async fn exchange_pipes(
    mut input: impl tokio::io::AsyncWrite + Unpin,
    mut output: impl tokio::io::AsyncRead + Unpin,
    wasm: &[u8],
    frame: &[u8],
    host: Option<&mut HostInvocation<'_>>,
) -> Result<Vec<u8>, Failure> {
    let reply = exchange_frames(&mut input, &mut output, wasm, frame, host).await?;
    drop(input);
    read_worker_eof(output, reply).await
}

async fn exchange_frames(
    input: &mut (impl tokio::io::AsyncWrite + Unpin),
    output: &mut (impl tokio::io::AsyncRead + Unpin),
    wasm: &[u8],
    frame: &[u8],
    mut host: Option<&mut HostInvocation<'_>>,
) -> Result<Vec<u8>, Failure> {
    input.write_u32(wasm.len() as u32).await?;
    input.write_u16(frame.len() as u16).await?;
    input.write_all(wasm).await?;
    input.write_all(frame).await?;
    let mut reply = Vec::new();
    if let Some(host) = host.as_mut() {
        let mut calls = 0;
        loop {
            let tag = output.read_u8().await?;
            if tag != HOST_EXCHANGE {
                reply.push(tag);
                break;
            }
            calls += 1;
            if calls > 32 {
                return Err("Guest exceeded host call limit".into());
            }
            let length = usize::from(output.read_u16().await?);
            if !(1..=host_abi::MAX_EXCHANGE).contains(&length) {
                return Err("Invalid host exchange length".into());
            }
            let mut bytes = vec![0; length];
            output.read_exact(&mut bytes).await?;
            let response = host.exchange(&bytes).await;
            if !(1..=host_abi::MAX_EXCHANGE).contains(&response.len()) {
                return Err("Invalid host response length".into());
            }
            input.write_u16(response.len() as u16).await?;
            input.write_all(&response).await?;
            input.flush().await?;
        }
    }
    Ok(reply)
}

async fn read_worker_eof(
    output: impl tokio::io::AsyncRead + Unpin,
    mut reply: Vec<u8>,
) -> Result<Vec<u8>, Failure> {
    output
        .take((MAX_RESPONSE + 1 - reply.len()) as u64)
        .read_to_end(&mut reply)
        .await?;
    if reply.len() > MAX_RESPONSE {
        return Err("Worker exceeded its IPC limit".into());
    }
    Ok(reply)
}

async fn module_request(
    package: &Package,
    frame: &[u8],
    host: Option<&mut HostInvocation<'_>>,
) -> Result<Vec<u8>, Failure> {
    let name = package.name().as_bytes();
    let advanced = package.abi() == host_abi::VERSION;
    let mode = if advanced { ADVANCED_MODE } else { MODULE_MODE };
    let mut request = vec![mode, name.len() as u8];
    request.extend_from_slice(name);
    request.extend_from_slice(frame);
    #[cfg(not(test))]
    let executable = env::current_exe()?;
    #[cfg(test)]
    let executable = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/byte");
    exchange_inner(
        &executable,
        package.wasm(),
        &request,
        host.filter(|_| advanced),
    )
    .await
}

pub(crate) async fn validate_module(package: &Package) -> Result<(), Failure> {
    let output = module_request(package, &[], None).await?;
    if output == [VALIDATED] {
        return Ok(());
    }
    decode_reply(&output)?;
    Err("invalid module validation response".into())
}

async fn invoke_module(
    package: &Package,
    frame: &[u8],
    host: &mut HostInvocation<'_>,
    key: [u8; 32],
    cache: &mut Option<session::Session>,
    cache_unavailable: &mut bool,
) -> Result<(String, Option<String>), Failure> {
    let deadline = Instant::now() + TIMEOUT;
    if cache.is_none() && !*cache_unavailable {
        let probe_deadline = Instant::now() + Duration::from_millis(750);
        match session::Session::start(probe_deadline).await {
            Ok(session) => *cache = Some(session),
            Err(_) => *cache_unavailable = true,
        }
    }
    let output = if let Some(session) = cache.as_mut() {
        let mode = if package.abi() == host_abi::VERSION {
            ADVANCED_MODE
        } else {
            MODULE_MODE
        };
        let name = package.name();
        let mut request = vec![mode, name.len() as u8];
        request.extend_from_slice(name.as_bytes());
        request.extend_from_slice(frame);
        let module = session::Module {
            name,
            abi: package.abi(),
            key,
        };
        let broker = (mode == ADVANCED_MODE).then_some(host);
        let result = tokio::time::timeout_at(
            deadline.into(),
            session.run(module, package.wasm(), &request, broker, deadline),
        )
        .await
        .unwrap_or_else(|_| Err("Worker timed out".into()));
        if result.is_err() {
            cache.take().expect("cache was present").stop().await;
        }
        result?
    } else {
        module_request(package, frame, Some(host)).await?
    };
    match output.as_slice() {
        [0] => Ok((String::new(), None)),
        [MODULE_RESPONSE, frame @ ..] => {
            let (reply, write) =
                module_abi::decode(frame).ok_or("invalid module response frame")?;
            if reply.chars().any(unsafe_text) || write.chars().any(unsafe_text) {
                return Err("module response contains control characters".into());
            }
            if !write.is_empty() && !package.rights().write() {
                return Err("module record.write denied".into());
            }
            Ok((reply.into(), (!write.is_empty()).then(|| write.into())))
        }
        _ => {
            decode_reply(&output)?;
            Err("invalid module invocation response".into())
        }
    }
}

pub(crate) fn unsafe_text(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}'
        )
}

pub(crate) fn check_process() -> Result<(), Failure> {
    use rustix::process::{Resource, getegid, geteuid, getrlimit};
    let caps = rustix::thread::capabilities(None)?;
    if !caps.effective.is_empty()
        || !caps.permitted.is_empty()
        || !caps.inheritable.is_empty()
        || geteuid().as_raw() != 65534
        || getegid().as_raw() != 65534
        || env::vars_os().any(|(key, value)| key != "PWD" || value != "/")
        || !rustix::thread::no_new_privs()?
        || !rustix::fs::statvfs("/")?
            .f_flag
            .contains(rustix::fs::StatVfsMountFlags::RDONLY)
        || !isolated_network()?
        || getrlimit(Resource::Nofile).maximum != Some(64)
        || getrlimit(Resource::Core).maximum != Some(0)
        || ["/proc", "/sys", "/dev", "/etc", "/run", "/tmp"]
            .iter()
            .any(|entry| Path::new(entry).exists())
        || (3..64).any(|fd| {
            // SAFETY: F_GETFD queries the descriptor without pointers or side effects.
            unsafe { libc::fcntl(fd, libc::F_GETFD) != -1 }
        })
    {
        return Err("Invalid echo worker process isolation".into());
    }
    Ok(())
}

fn isolated_network() -> io::Result<bool> {
    // SAFETY: if_nameindex returns a terminated array owned until if_freenameindex.
    unsafe {
        let interfaces = libc::if_nameindex();
        if interfaces.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut entry = interfaces;
        let mut isolated = true;
        while (*entry).if_index != 0 {
            isolated &= std::ffi::CStr::from_ptr((*entry).if_name).to_bytes() == b"lo";
            entry = entry.add(1);
        }
        libc::if_freenameindex(interfaces);
        Ok(isolated)
    }
}

pub(crate) fn serve() -> Result<(), Failure> {
    serve_prepared(None)
}

fn serve_prepared(prepared: Option<&template::Prepared>) -> Result<(), Failure> {
    let mut out = io::stdout().lock();
    out.write_all(&[READY])?;
    out.flush()?;
    let mut input = io::stdin().lock();
    let mut header = [0; 6];
    input.read_exact(&mut header)?;
    let size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let length = usize::from(u16::from_be_bytes([header[4], header[5]]));
    if size > MAX_ARTIFACT || length > MAX_REQUEST || (prepared.is_some() && size != 0) {
        return Err("Invalid echo worker IPC length".into());
    }
    let mut wasm = vec![0; size];
    let mut frame = [0; MAX_REQUEST];
    input.read_exact(&mut wasm)?;
    input.read_exact(&mut frame[..length])?;
    if frame.first() != Some(&ADVANCED_MODE) && input.read(&mut [0])? != 0 {
        return Err("Trailing echo worker IPC bytes".into());
    }
    let request = &frame[..length];
    if size == 0 && length == 0 && prepared.is_none() {
        out.write_all(&[3])?;
    } else if size == 0 && prepared.is_none() {
        return Err("missing worker artifact".into());
    } else if let [mode @ (MODULE_MODE | ADVANCED_MODE), name_len, fields @ ..] = request {
        let (name, frame) = fields
            .split_at_checked(usize::from(*name_len))
            .ok_or("invalid module IPC name length")?;
        let name = std::str::from_utf8(name)?;
        if !valid_name(name)
            || prepared.is_some_and(|module| module.name != name || module.mode != *mode)
        {
            return Err("invalid module IPC name".into());
        }
        let request = if frame.is_empty() {
            None
        } else {
            module_abi::decode(frame).ok_or("invalid module IPC frame")?;
            Some(frame)
        };
        let advanced = *mode == ADVANCED_MODE;
        let version = if advanced {
            host_abi::VERSION
        } else {
            module_abi::VERSION
        };
        let mut manifest = version.to_le_bytes().to_vec();
        manifest.extend_from_slice(name.as_bytes());
        let reply = if advanced {
            let mut exchange = |bytes: &[u8]| -> io::Result<Vec<u8>> {
                out.write_all(&[HOST_EXCHANGE])?;
                out.write_all(&(bytes.len() as u16).to_be_bytes())?;
                out.write_all(bytes)?;
                out.flush()?;
                let mut length = [0; 2];
                input.read_exact(&mut length)?;
                let length = usize::from(u16::from_be_bytes(length));
                if !(1..=host_abi::MAX_EXCHANGE).contains(&length) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid response length",
                    ));
                }
                let mut response = vec![0; length];
                input.read_exact(&mut response)?;
                Ok(response)
            };
            if let Some(prepared) = prepared {
                wasm::invoke(
                    &prepared.module,
                    &manifest,
                    module_abi::BUFFER_SIZE,
                    request,
                    Some(&mut exchange),
                )
            } else {
                wasm::run_with_host(
                    &wasm,
                    &manifest,
                    module_abi::BUFFER_SIZE,
                    request,
                    Some(&mut exchange),
                )
            }
        } else if let Some(prepared) = prepared {
            wasm::invoke(
                &prepared.module,
                &manifest,
                module_abi::BUFFER_SIZE,
                request,
                None,
            )
        } else {
            wasm::run(&wasm, &manifest, module_abi::BUFFER_SIZE, request)
        };
        if wasm::active_stores() != 0 {
            return Err("Guest Store survived invocation".into());
        }
        let reply = reply.and_then(|reply| {
            if let Some(frame) = &reply {
                module_abi::decode(frame).ok_or("invalid module reply frame")?;
            }
            Ok(reply)
        });
        write_reply(
            &mut out,
            reply,
            MODULE_RESPONSE,
            if request.is_none() { VALIDATED } else { 0 },
        )?;
    } else {
        if prepared.is_some() {
            return Err("invalid cached module request".into());
        }
        abi::decode(request).ok_or("Invalid echo worker request frame")?;
        let manifest = abi::manifest::<{ abi::manifest_size("echo") }>("echo");
        let reply =
            wasm::run(&wasm, &manifest, abi::BUFFER_SIZE, Some(request)).and_then(|reply| {
                if let Some(frame) = &reply {
                    abi::decode(frame).ok_or("Invalid echo reply frame")?;
                }
                Ok(reply)
            });
        write_reply(&mut out, reply, 1, 0)?;
    }
    out.flush()?;
    Ok(())
}

fn write_reply(
    out: &mut impl Write,
    reply: Result<Option<Vec<u8>>, Failure>,
    response: u8,
    empty: u8,
) -> io::Result<()> {
    match reply {
        Ok(None) => out.write_all(&[empty]),
        Ok(Some(frame)) => {
            out.write_all(&[response])?;
            out.write_all(&frame)
        }
        Err(error) => {
            out.write_all(&[2])?;
            out.write_all(error.to_string().as_bytes())
        }
    }
}

#[cfg(all(test, byte_local_tests))]
#[path = "../tests/unit/worker.rs"]
mod tests;
