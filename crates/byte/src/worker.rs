mod wasm;

use byte_protocol::abi;
use std::{
    env, fs,
    io::{self, Read, Write},
    path::Path,
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

pub(crate) const MAX_ARTIFACT: usize = 256 * 1024;
type Failure = Box<dyn std::error::Error + Send + Sync>;
const READY: u8 = 0xb7;
const TIMEOUT: Duration = Duration::from_secs(4);
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

#[derive(Default)]
pub(crate) struct Worker {
    failures: u8,
}

impl Worker {
    pub(crate) fn invoke(
        &mut self,
        executable: &Path,
        wasm: &[u8],
        frame: &[u8],
    ) -> Result<Option<String>, Failure> {
        if self.failures >= 3 {
            return Err("Echo worker is quarantined for this host process".into());
        }
        if wasm.is_empty() || wasm.len() > MAX_ARTIFACT || abi::decode(frame).is_none() {
            return Err("Invalid echo worker request".into());
        }
        let reply = exchange(executable, wasm, frame).and_then(|output| decode_reply(&output));
        match reply {
            Ok(reply) => {
                self.failures = 0;
                Ok(reply)
            }
            Err(error) => {
                self.failures += 1;
                Err(error)
            }
        }
    }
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

fn service(unit: &str, executable: &Path) -> Result<Command, Failure> {
    if !cfg!(target_arch = "x86_64") {
        return Err("Echo worker requires the Linux x86-64 sandbox layout".into());
    }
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
        "/usr/bin/bwrap",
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
        "--ro-bind",
    ]);
    command.arg(executable).arg("/byte");
    for library in ["libc.so.6", "libm.so.6", "libgcc_s.so.1"] {
        let path = format!("/usr/lib/{library}");
        command.args(["--ro-bind", &path, &path]);
    }
    command.args([
        "--ro-bind",
        "/usr/lib/ld-linux-x86-64.so.2",
        "/lib64/ld-linux-x86-64.so.2",
        "--remount-ro",
        "/",
        "--",
        "/byte",
        "worker",
    ]);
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

async fn check_cgroup(unit: &str) -> Result<(), Failure> {
    let cgroup = manager("/usr/bin/systemctl")
        .args(["--user", "show", "--property=ControlGroup", "--value", unit])
        .stderr(Stdio::null())
        .output()
        .await?;
    let path = std::str::from_utf8(&cgroup.stdout)?.trim();
    if !cgroup.status.success() || !path.starts_with("/user.slice/") || !path.ends_with(unit) {
        return Err("Echo worker cgroup unavailable".into());
    }
    let dir = Path::new(CGROUP_ROOT).join(path.trim_start_matches('/'));
    for (file, value) in [
        ("memory.max", "67108864"),
        ("memory.swap.max", "0"),
        ("pids.max", "8"),
    ] {
        if !fs::read_to_string(dir.join(file)).is_ok_and(|text| text.trim() == value) {
            return Err("Echo worker cgroup limits unavailable".into());
        }
    }
    Ok(())
}

fn exchange(executable: &Path, wasm: &[u8], frame: &[u8]) -> Result<Vec<u8>, Failure> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let id = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let unit = format!("byte-worker-{}-{id}.service", std::process::id());
    let mut command = service(&unit, executable)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let result = timeout(TIMEOUT, async {
                let mut input = child.stdin.take().ok_or("Worker input unavailable")?;
                let mut output = child.stdout.take().ok_or("Worker output unavailable")?;
                if output.read_u8().await.ok() != Some(READY) {
                    return Err("Echo worker sandbox unavailable or terminated".into());
                }
                check_cgroup(&unit).await?;
                input.write_u32(wasm.len() as u32).await?;
                input.write_u16(frame.len() as u16).await?;
                input.write_all(wasm).await?;
                input.write_all(frame).await?;
                drop(input);
                let mut reply = Vec::new();
                output
                    .take((abi::BUFFER_SIZE + 2) as u64)
                    .read_to_end(&mut reply)
                    .await?;
                if reply.len() > abi::BUFFER_SIZE + 1 || !child.wait().await?.success() {
                    return Err("Echo worker failed or exceeded its IPC limit".into());
                }
                Ok(reply)
            })
            .await
            .unwrap_or_else(|_| Err("Echo worker timed out".into()));
            if result.is_err() {
                let _ = timeout(
                    Duration::from_millis(500),
                    manager("/usr/bin/systemctl")
                        .args(["--user", "stop", &unit])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status(),
                )
                .await;
                // The transient service has its own wall clock limit even if the host dies.
                let _ = child.kill().await;
            }
            result
        })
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
    let mut out = io::stdout().lock();
    out.write_all(&[READY])?;
    out.flush()?;
    let mut input = io::stdin().lock();
    let mut header = [0; 6];
    input.read_exact(&mut header)?;
    let size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let length = usize::from(u16::from_be_bytes([header[4], header[5]]));
    if size > MAX_ARTIFACT || length > abi::BUFFER_SIZE {
        return Err("Invalid echo worker IPC length".into());
    }
    let mut wasm = vec![0; size];
    let mut frame = [0; abi::BUFFER_SIZE];
    input.read_exact(&mut wasm)?;
    input.read_exact(&mut frame[..length])?;
    if input.read(&mut [0])? != 0 {
        return Err("Trailing echo worker IPC bytes".into());
    }
    if size == 0 && length == 0 {
        out.write_all(&[3])?;
    } else {
        if abi::decode(&frame[..length]).is_none() {
            return Err("Invalid echo worker request frame".into());
        }
        match wasm::invoke(&wasm, &frame[..length]) {
            Ok(None) => out.write_all(&[0])?,
            Ok(Some(text)) => {
                let size = abi::encode(&text, &mut frame).ok_or("Invalid echo worker reply")?;
                out.write_all(&[1])?;
                out.write_all(&frame[..size])?;
            }
            Err(error) => {
                out.write_all(&[2])?;
                out.write_all(error.to_string().as_bytes())?;
            }
        }
    }
    out.flush()?;
    Ok(())
}

#[cfg(all(test, byte_local_tests))]
#[path = "../tests/unit/worker.rs"]
mod tests;
