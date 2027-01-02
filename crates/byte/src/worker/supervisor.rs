#[path = "supervisor_cache.rs"]
mod cache;
use super::{manager, sandbox_command, wire};
use cache::{Cache, Module, module_name};
use rustix::fs::{AtFlags, Mode, OFlags, ResolveFlags, mkdirat, open, openat2, unlinkat};
use std::{
    env,
    ffi::{CString, c_char},
    fs::{self, File},
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    path::Path,
    ptr,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, super::Failure>;
const LIMITS: [(&str, &str); 3] = [
    ("memory.max", "67108864"),
    ("memory.swap.max", "0"),
    ("pids.max", "8"),
];
const RESOLVE: ResolveFlags = ResolveFlags::BENEATH.union(ResolveFlags::NO_SYMLINKS);

fn group(path: impl AsRef<Path>) -> Result<String> {
    let source = fs::read_to_string(path)?;
    let relative = source
        .trim_end()
        .strip_prefix("0::/user.slice/")
        .ok_or("cgroup v2 user path unavailable")?;
    if relative.split('/').any(|p| matches!(p, "" | "." | "..")) {
        return Err("invalid cgroup component".into());
    }
    Ok(format!("user.slice/{relative}"))
}

fn file(dir: &impl AsFd, name: &str, flags: OFlags) -> Result<File> {
    Ok(openat2(dir, name, flags | OFlags::CLOEXEC, Mode::empty(), RESOLVE)?.into())
}

fn read_value(dir: &impl AsFd, name: &str) -> Result<String> {
    let mut value = String::new();
    file(dir, name, OFlags::RDONLY)?
        .take(1024)
        .read_to_string(&mut value)?;
    Ok(value)
}

fn write_value(dir: &impl AsFd, name: &str, value: &str) -> Result<()> {
    file(dir, name, OFlags::WRONLY)?.write_all(value.as_bytes())?;
    Ok(())
}

fn limits(dir: &impl AsFd) -> Result<()> {
    for (name, value) in LIMITS {
        if read_value(dir, name)?.trim() != value {
            return Err(format!("invalid limit {name}").into());
        }
    }
    Ok(())
}

fn pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut ends = [-1; 2];
    // SAFETY: pipe2 initializes two fresh descriptors or returns an error.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) })
}

fn poll(fd: &impl AsRawFd, events: i16, until: Instant) -> Result<i16> {
    let mut item = libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    };
    loop {
        let delay = until
            .saturating_duration_since(Instant::now())
            .as_nanos()
            .div_ceil(1_000_000) as i32;
        // SAFETY: points to one initialized pollfd entry.
        let result = unsafe { libc::poll(&mut item, 1, delay) };
        if result >= 0 {
            return Ok(item.revents);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    }
}

fn pulse(barrier: bool) -> Result<()> {
    manager::watchdog(barrier)
}

fn terminated(pid: libc::pid_t, fd: &OwnedFd, until: Instant) -> Result<i32> {
    if poll(fd, libc::POLLIN, until)? & libc::POLLIN == 0 {
        return Err("pidfd did not become readable".into());
    }
    let mut status = 0;
    // SAFETY: this PID is our own child, pinned by its pidfd. WNOHANG bounds the wait.
    if unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } != pid {
        return Err(io::Error::last_os_error().into());
    }
    Ok(status)
}

fn populated(group: &impl AsFd, until: Instant) -> Result<usize> {
    use std::os::unix::fs::FileExt;
    let events = file(group, "cgroup.events", OFlags::RDONLY)?;
    let mut retries = 0;
    loop {
        let mut bytes = [0; 128];
        let size = events.read_at(&mut bytes, 0)?;
        if bytes[..size]
            .split(|&c| c == b'\n')
            .any(|line| line == b"populated 0")
        {
            return Ok(retries);
        }
        let now = Instant::now();
        if now >= until {
            return Err("job cgroup stayed populated".into());
        }
        retries += 1;
        let mut item = libc::pollfd {
            fd: events.as_raw_fd(),
            events: libc::POLLPRI,
            revents: 0,
        };
        let dt = (until - now).as_nanos().min(100_000);
        let ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: dt as _,
        };
        let code = unsafe { libc::ppoll(&mut item, 1, &ts, ptr::null()) };
        if code < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return Err(io::Error::last_os_error().into());
        }
    }
}

fn box_args(image: &File, module: Module<'_>) -> Result<Vec<CString>> {
    let descriptor = image.as_raw_fd().to_string();
    let (bwrap, args) = sandbox_command(
        "--ro-bind-fd",
        &descriptor,
        &["worker-template", module.name, module.abi],
    )?;
    std::iter::once(std::ffi::OsString::from(bwrap))
        .chain(args)
        .map(|arg| Ok(CString::new(arg.into_encoded_bytes())?))
        .collect()
}

fn clone_child(
    dir: &impl AsFd,
    argv: &[*const c_char],
    gate: RawPair<'_>,
    socket: &OwnedFd,
    sink: &File,
    execfd: libc::c_int,
    image: libc::c_int,
) -> Result<(libc::pid_t, OwnedFd)> {
    let mut preserved = [image as u32, execfd as u32];
    preserved.sort_unstable();
    if preserved[0] < 3 || preserved[0] == preserved[1] {
        return Err("invalid inherited sandbox descriptors".into());
    }
    let mut pidfd = -1;
    let args: [u64; 11] = [
        libc::CLONE_INTO_CGROUP | libc::CLONE_PIDFD as u64,
        (&mut pidfd as *mut i32) as u64,
        0,
        0,
        libc::SIGCHLD as u64,
        0,
        0,
        0,
        0,
        0,
        dir.as_fd().as_raw_fd() as u64,
    ];
    // SAFETY: clone3 with no VM/thread sharing forks this single-threaded supervisor.
    // The child runs only syscalls on inherited, already prepared inputs before exec.
    unsafe {
        let parent = libc::getpid();
        let pid = libc::syscall(libc::SYS_clone3, args.as_ptr(), size_of_val(&args));
        if pid < 0 {
            return Err(io::Error::last_os_error().into());
        }
        if pid == 0 {
            let mut byte = 0u8;
            libc::close(gate.1.as_raw_fd());
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                || libc::getppid() != parent
                || libc::read(gate.0.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) != 1
                || byte != b'G'
                || libc::dup2(socket.as_raw_fd(), 0) < 0
                || libc::dup2(socket.as_raw_fd(), 1) < 0
                || libc::dup2(sink.as_raw_fd(), 2) < 0
            {
                libc::_exit(90);
            }
            if libc::fcntl(image, libc::F_SETFD, 0) < 0 {
                libc::_exit(95);
            }
            // Keep only the pinned executable and the close-on-exec proof pipe.
            let mut first = 3u32;
            for end in preserved {
                if first < end && libc::syscall(libc::SYS_close_range, first, end - 1, 0u32) != 0 {
                    libc::_exit(95);
                }
                first = end + 1;
            }
            if libc::syscall(libc::SYS_close_range, first, u32::MAX, 0u32) != 0
                || libc::write(execfd, b"X".as_ptr().cast(), 1) != 1
            {
                libc::_exit(95);
            }
            libc::execve(argv[0], argv.as_ptr(), [ptr::null()].as_ptr());
            libc::write(execfd, b"E".as_ptr().cast(), 1);
            libc::_exit(91);
        }
        Ok((pid as libc::pid_t, OwnedFd::from_raw_fd(pidfd)))
    }
}

type RawPair<'a> = (&'a OwnedFd, &'a OwnedFd);

fn new_job(root: &impl AsFd, name: &str) -> Result<OwnedFd> {
    new_group(root, name, LIMITS[0].1, LIMITS[2].1)
}

fn new_group(root: &impl AsFd, name: &str, memory: &str, pids: &str) -> Result<OwnedFd> {
    mkdirat(root, name, Mode::RUSR | Mode::WUSR | Mode::XUSR)?;
    let d = openat2(
        root,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        RESOLVE,
    )?;
    for (key, value) in [
        ("memory.max", memory),
        ("memory.swap.max", "0"),
        ("pids.max", pids),
    ] {
        write_value(&d, key, value)?;
    }
    limit_table(&d, memory, pids)?;
    Ok(d)
}

fn check_child(pid: libc::pid_t, fd: &OwnedFd, expected: &str) -> Result<()> {
    if group(format!("/proc/{pid}/cgroup"))? != expected
        || poll(fd, libc::POLLIN, Instant::now())? != 0
    {
        return Err("job identity differs".into());
    }
    Ok(())
}

fn expect_byte(output: &mut File, expected: Option<u8>, until: Instant) -> Result<()> {
    if poll(output, libc::POLLIN, until)? == 0 {
        return Err("worker IPC timeout".into());
    }
    let mut byte = [0];
    let actual = if output.read(&mut byte)? == 0 {
        None
    } else {
        Some(byte[0])
    };
    if actual != expected {
        return Err(format!("unexpected IPC {actual:?}, expected {expected:?}").into());
    }
    Ok(())
}

struct Guard(libc::timer_t);
impl Guard {
    fn new() -> Result<Self> {
        unsafe {
            let mut ev: libc::sigevent = std::mem::zeroed();
            ev.sigev_notify = libc::SIGEV_SIGNAL;
            ev.sigev_signo = libc::SIGKILL;
            let mut t = std::ptr::null_mut();
            if libc::timer_create(libc::CLOCK_MONOTONIC, &mut ev, &mut t) != 0 {
                return Err(io::Error::last_os_error().into());
            }
            Ok(Self(t))
        }
    }
    fn arm(&self, ms: i64) -> Result<i64> {
        unsafe {
            let mut ts: libc::itimerspec = std::mem::zeroed();
            if libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts.it_value) != 0 {
                return Err(io::Error::last_os_error().into());
            }
            let start = ts.it_value.tv_sec * 1_000_000_000 + ts.it_value.tv_nsec;
            let end = start + ms * 1_000_000;
            ts.it_value.tv_sec = end / 1_000_000_000;
            ts.it_value.tv_nsec = end % 1_000_000_000;
            if libc::timer_settime(self.0, libc::TIMER_ABSTIME, &ts, ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error().into());
            }
            Ok(start)
        }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            libc::timer_delete(self.0);
        }
    }
}
fn send(msg: &str) -> Result<()> {
    let written = unsafe { libc::send(1, msg.as_ptr().cast(), msg.len(), libc::MSG_NOSIGNAL) };
    if written != msg.len() as isize {
        return Err("control reply incomplete".into());
    }
    Ok(())
}

fn events(dir: &impl AsFd) -> Result<[u64; 3]> {
    let text = read_value(dir, "memory.events.local")?;
    let mut snapshot = [0; 3];
    for (index, key) in ["max ", "oom ", "oom_kill "].into_iter().enumerate() {
        snapshot[index] = text
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .ok_or("missing local memory counter")?
            .parse()?;
    }
    Ok(snapshot)
}

fn topology(root: &OwnedFd, path: &str, job: Option<&str>, templates: &[&str]) -> Result<()> {
    let folders: Vec<_> = fs::read_dir(format!("/sys/fs/cgroup/{path}"))?
        .filter_map(|entry| match entry {
            Ok(entry) => match entry.file_type() {
                Ok(kind) if kind.is_dir() => Some(Ok(entry.file_name())),
                Ok(kind) if kind.is_file() => None,
                Ok(_) => Some(Err(io::Error::other("unexpected cgroup entry"))),
                Err(e) => Some(Err(e)),
            },
            Err(e) => Some(Err(e)),
        })
        .collect::<io::Result<_>>()?;
    if folders.len() != 1 + usize::from(job.is_some()) + templates.len()
        || templates
            .iter()
            .any(|template| !folders.iter().any(|name| name == template))
        || !folders.iter().any(|name| name == "control")
        || job.is_some_and(|job| !folders.iter().any(|name| name == job))
        || !read_value(root, "cgroup.procs")?.trim().is_empty()
    {
        return Err("unexpected worker cgroup topology".into());
    }
    Ok(())
}

fn limit_table(dir: &impl AsFd, memory: &str, pids: &str) -> Result<()> {
    for (name, value) in [
        ("memory.max", memory),
        ("memory.swap.max", "0"),
        ("pids.max", pids),
    ] {
        if read_value(dir, name)?.trim() != value {
            return Err("worker control or ancestor limits changed".into());
        }
    }
    Ok(())
}

pub(super) fn run() -> Result<()> {
    if env::var("WATCHDOG_USEC").as_deref() != Ok("3200000") {
        return Err("worker supervisor requires its systemd watchdog".into());
    }
    // FD 0 is the pinned binary used by systemd for exec. FD 1 is its private control socket.
    let image = unsafe { BorrowedFd::borrow_raw(0) }.try_clone_to_owned()?;
    let image = File::from(image);
    let control = unsafe { BorrowedFd::borrow_raw(1) };
    let peer = rustix::net::sockopt::socket_peercred(control)?;
    if peer.uid != rustix::process::geteuid()
        || peer.gid != rustix::process::getegid()
        || rustix::net::sockopt::socket_type(control)? != rustix::net::SocketType::SEQPACKET
        || fs::read_dir("/proc/self/fd")?.count() != 5
    {
        return Err("worker supervisor received an invalid private channel".into());
    }
    // Compare the pinned regular fd with this process's actual executable.
    use std::os::unix::fs::MetadataExt;
    let pinned = image.metadata()?;
    let running = fs::metadata("/proc/self/exe")?;
    if !pinned.is_file() || (pinned.dev(), pinned.ino()) != (running.dev(), running.ino()) {
        return Err("worker supervisor executable changed".into());
    }
    rustix::net::sockopt::set_socket_passcred(control, true)?;
    let membership = group("/proc/self/cgroup")?;
    let path = membership
        .strip_suffix("/control")
        .ok_or("missing control subgroup")?;
    if !path
        .rsplit('/')
        .next()
        .unwrap_or("")
        .starts_with("byte-cache-")
    {
        return Err("refusing an unexpected worker cgroup".into());
    }
    let cgroups = open(
        "/sys/fs/cgroup",
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let root = openat2(
        &cgroups,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        RESOLVE,
    )?;
    for (key, value) in [
        ("memory.max", "92274688"),
        ("memory.swap.max", "0"),
        ("pids.max", "17"),
    ] {
        if read_value(&root, key)?.trim() != value {
            return Err("wrong ancestor".into());
        }
    }
    if !read_value(&root, "cgroup.procs")?.trim().is_empty() {
        return Err("delegated root is not empty".into());
    }
    write_value(&root, "cgroup.subtree_control", "+memory +pids")?;
    cache::check_kernel_support(&root)?;
    let ctl = openat2(
        &root,
        "control",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        RESOLVE,
    )?;
    for (key, value) in [
        ("memory.max", "4194304"),
        ("memory.swap.max", "0"),
        ("pids.max", "1"),
    ] {
        write_value(&ctl, key, value)?;
        if read_value(&ctl, key)?.trim() != value {
            return Err("wrong control".into());
        }
    }
    if read_value(&ctl, "cgroup.procs")?.trim() != std::process::id().to_string() {
        return Err("invalid control membership".into());
    }
    pulse(true)?;
    send(&format!(
        "hello {} {}",
        std::process::id(),
        env::var("INVOCATION_ID")?
    ))?;
    let mut cache = Cache::default();
    let mut heartbeat = Instant::now() + Duration::from_secs(1);
    let mut id = 1u32;
    loop {
        if id == u32::MAX {
            return Err("worker job sequence exhausted".into());
        }
        loop {
            let now = Instant::now();
            cache.evict_idle(&root, now)?;
            if now >= heartbeat {
                pulse(false)?;
                heartbeat = Instant::now() + Duration::from_secs(1);
            }
            let wake = cache
                .next_expiry()
                .map_or(heartbeat, |expiry| expiry.min(heartbeat));
            if poll(&control, libc::POLLIN, wake)? != 0 {
                break;
            }
        }
        let Some(packet) = wire::recv(control)? else {
            cache.evict_all(&root)?;
            break;
        };
        if packet.peer != peer || !packet.fds.is_empty() {
            return Err("worker request identity invalid".into());
        }
        if packet.text == "evict-all" {
            cache.evict_all(&root)?;
            send("evicted")?;
            continue;
        }
        if let Some(name) = packet.text.strip_prefix("evict ") {
            if !module_name(name) {
                return Err("worker eviction name invalid".into());
            }
            cache.evict_name(&root, name)?;
            send("evicted")?;
            continue;
        }
        let prefix = format!("select {id} ");
        let meta = packet
            .text
            .strip_prefix(&prefix)
            .ok_or("invalid worker request sequence")?;
        let module = Module::parse(meta)?;
        let job_pulse_not_before = Instant::now();
        {
            limit_table(&root, "92274688", "17")?;
            limit_table(&ctl, "4194304", "1")?;
            let guard = Guard::new()?;
            let cleanup = Guard::new()?;
            let pulse_at = Instant::now();
            pulse(true)?;
            guard.arm(3100)?;
            let result: Result<()> = (|| {
                let code = if cache.hit(module) {
                    None
                } else {
                    send(&format!("miss {id}"))?;
                    let wait = pulse_at + Duration::from_millis(150);
                    if poll(&control, libc::POLLIN, wait)? & libc::POLLIN == 0 {
                        return Err("worker admission wait expired".into());
                    }
                    let message = wire::recv(control)?.ok_or("worker closed during admission")?;
                    if message.peer != peer || message.text != format!("code {id}") {
                        return Err("worker invalid code packet".into());
                    }
                    let [wasm]: [OwnedFd; 1] = message
                        .fds
                        .try_into()
                        .map_err(|_| "worker expected one Wasm descriptor")?;
                    Some(wasm)
                };
                cache.select(
                    &root,
                    path,
                    &image,
                    module,
                    code.as_ref(),
                    pulse_at + Duration::from_millis(150),
                )?;
                let names = cache.names();
                cache.current().job(
                    (&root, &ctl),
                    path,
                    id,
                    pulse_at,
                    (&guard, &cleanup),
                    &names,
                )?;
                cache.touch();
                Ok(())
            })();
            if result.is_err() {
                cleanup.arm(200)?;
                let until = Instant::now() + Duration::from_millis(150);
                let _ = cache.evict_all(&root);
                for name in [format!("job-{id}"), format!("template-{}", module.name)] {
                    if let Ok(leaf) = openat2(
                        &root,
                        &name,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                        Mode::empty(),
                        RESOLVE,
                    ) {
                        let _ = write_value(&leaf, "cgroup.kill", "1");
                        let _ = populated(&leaf, until);
                        let _ = unlinkat(&root, &name, AtFlags::REMOVEDIR);
                    }
                }
                return result;
            }
        }
        heartbeat = job_pulse_not_before + Duration::from_secs(1);
        id += 1;
    }
    Ok(())
}
