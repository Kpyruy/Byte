use super::{
    Failure, HostInvocation, exchange_pipes, manager, stop_worker,
    wire::{self, Packet},
    within_deadline,
};
use rustix::{
    fs::{Mode, OFlags, ResolveFlags, open, openat2},
    net::{AddressFamily, SocketFlags, SocketType, UCred, socketpair, sockopt},
    process::{PidfdFlags, pidfd_open},
};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::fd::{AsFd, AsRawFd, OwnedFd},
    process::Stdio,
    time::Instant,
};
use tokio::{
    io::unix::AsyncFd,
    net::unix::pipe::{Receiver, Sender},
    process::Child,
};

pub(super) struct Session {
    child: Child,
    socket: AsyncFd<OwnedFd>,
    unit: String,
    group: String,
    root: OwnedFd,
    peer: UCred,
    pidfd: OwnedFd,
    sequence: u32,
}

const RESOLVE: ResolveFlags = ResolveFlags::NO_SYMLINKS.union(ResolveFlags::BENEATH);

fn alive(fd: &OwnedFd) -> io::Result<bool> {
    let mut item = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll checks one initialized descriptor and a zero timeout.
    match unsafe { libc::poll(&mut item, 1, 0) } {
        -1 => Err(io::Error::last_os_error()),
        0 => Ok(true),
        _ => Ok(false),
    }
}

fn read_value(root: &impl AsFd, name: &str) -> Result<String, Failure> {
    let mut text = String::new();
    let fd = openat2(
        root,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
        RESOLVE,
    )?;
    File::from(fd).take(8192).read_to_string(&mut text)?;
    Ok(text)
}

fn limits(root: &impl AsFd, memory: &str, pids: &str) -> Result<(), Failure> {
    for (name, value) in [
        ("memory.max", memory),
        ("memory.swap.max", "0"),
        ("pids.max", pids),
    ] {
        if read_value(root, name)?.trim() != value {
            return Err("worker observed unexpected cgroup limits".into());
        }
    }
    Ok(())
}

async fn recv(socket: &AsyncFd<OwnedFd>) -> Result<Packet, Failure> {
    socket
        .async_io(tokio::io::Interest::READABLE, |fd| wire::recv(fd))
        .await?
        .ok_or_else(|| "worker control channel closed".into())
}

pub(super) struct Module<'a> {
    pub name: &'a str,
    pub abi: u16,
    pub key: [u8; 32],
}

pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").expect("write to string");
    }
    text
}

fn seal_wasm(bytes: &[u8]) -> Result<File, Failure> {
    use rustix::fs::{MemfdFlags, SealFlags, fchmod, fcntl_add_seals, memfd_create};
    use std::io::{Seek, Write};
    let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING | MemfdFlags::NOEXEC_SEAL;
    let mut image = File::from(memfd_create(c"byte-wasm", flags)?);
    image.write_all(bytes)?;
    fchmod(&image, Mode::RUSR)?;
    fcntl_add_seals(
        &image,
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL | SealFlags::EXEC,
    )?;
    image.rewind()?;
    Ok(image)
}

impl Session {
    pub(super) async fn start(deadline: Instant) -> Result<Self, Failure> {
        let mut nonce = [0; 8];
        openssl::rand::rand_bytes(&mut nonce)?;
        let unit = format!(
            "byte-cache-{}-{}.service",
            std::process::id(),
            u64::from_ne_bytes(nonce)
        );
        let (host, peer) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        sockopt::set_socket_passcred(&host, true)?;
        rustix::fs::fcntl_setfl(&host, OFlags::NONBLOCK)?;
        // SAFETY: AsyncFd uniquely owns this nonblocking socket for its full registration.
        let socket = unsafe { AsyncFd::register(host)? };
        let supervisor = File::open("/proc/self/exe")?;
        let supervisor_stat = rustix::fs::fstat(&supervisor)?;
        let mut command = manager("/usr/bin/systemd-run");
        command.args([
            "--user",
            "--pipe",
            "--quiet",
            "--wait",
            "--collect",
            "--service-type=exec",
            "--expand-environment=no",
            "--unit",
            &unit,
        ]);
        for property in [
            "Delegate=memory pids",
            "DelegateSubgroup=control",
            "MemoryMax=88M",
            "MemorySwapMax=0",
            "TasksMax=17",
            "LimitNOFILE=64",
            "LimitCORE=0",
            "NoNewPrivileges=yes",
            "KillMode=control-group",
            "TimeoutStopSec=200ms",
            "TimeoutAbortSec=200ms",
            "WatchdogSec=3200ms",
            "WatchdogSignal=SIGKILL",
            "NotifyAccess=main",
            "IPAddressDeny=any",
            "OOMPolicy=kill",
            "WorkingDirectory=/",
        ] {
            command.args(["-p", property]);
        }
        within_deadline(deadline)?;
        let mut child = command
            .args(["--", "/proc/self/fd/0", "worker-supervisor"])
            .stdin(Stdio::from(supervisor))
            .stdout(Stdio::from(peer))
            .stderr(Stdio::null())
            .spawn()?;
        drop(command);
        let checked = tokio::time::timeout_at(deadline.into(), async {
            let packet = recv(&socket).await?;
            let fields: Vec<_> = packet.text.split(' ').collect();
            let pid = packet.peer.pid.as_raw_pid().to_string();
            if packet.peer.uid != rustix::process::geteuid()
                || packet.peer.gid != rustix::process::getegid()
                || !packet.fds.is_empty()
                || fields.len() != 3
                || fields[0] != "hello"
                || fields[1] != pid
                || !u128::from_str_radix(fields[2], 16).is_ok_and(|id| id != 0)
                || fields[2].len() != 32
            {
                return Err("Invalid worker supervisor hello".into());
            }
            let pidfd = pidfd_open(packet.peer.pid, PidfdFlags::empty())?;
            use std::os::unix::fs::MetadataExt;
            let exe = fs::metadata(format!("/proc/{pid}/exe"))?;
            if (exe.dev(), exe.ino()) != (supervisor_stat.st_dev, supervisor_stat.st_ino) {
                return Err("worker supervisor image identity mismatch".into());
            }
            let group = super::manager::supervisor(
                unit.clone(),
                pid.clone(),
                fields[2].to_owned(),
                deadline,
            )
            .await?;
            let cgroups = open(
                "/sys/fs/cgroup",
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            let root = openat2(
                &cgroups,
                &group[1..],
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
                RESOLVE,
            )?;
            limits(&root, "92274688", "17")?;
            for (file, value) in [
                ("memory.max", "4194304"),
                ("memory.swap.max", "0"),
                ("pids.max", "1"),
            ] {
                if read_value(&root, &format!("control/{file}"))?.trim() != value {
                    return Err("worker observed wrong control limits".into());
                }
            }
            if group_membership(&pid)? != format!("0::{group}/control") || !alive(&pidfd)? {
                return Err("worker supervisor left its control group".into());
            }
            within_deadline(deadline)?;
            if !alive(&pidfd)? || child.try_wait()?.is_some() {
                return Err("worker supervisor exited during startup".into());
            }
            Ok::<_, Failure>((group.to_owned(), root, packet.peer, pidfd))
        })
        .await;
        match checked {
            Ok(Ok((group, root, peer, pidfd))) => Ok(Self {
                child,
                socket,
                unit,
                group,
                root,
                peer,
                pidfd,
                sequence: 0,
            }),
            other => {
                drop(socket);
                stop_worker(&unit, &mut child).await;
                match other {
                    Ok(Err(err)) => Err(err),
                    Err(err) => Err(err.into()),
                    _ => unreachable!(),
                }
            }
        }
    }

    async fn packet(&mut self) -> Result<Packet, Failure> {
        let packet = recv(&self.socket).await?;
        if packet.peer != self.peer || !alive(&self.pidfd)? || self.child.try_wait()?.is_some() {
            return Err("worker control identity changed".into());
        }
        Ok(packet)
    }

    pub(super) async fn run(
        &mut self,
        module: Module<'_>,
        wasm: &[u8],
        frame: &[u8],
        host: Option<&mut HostInvocation<'_>>,
        deadline: Instant,
    ) -> Result<Vec<u8>, Failure> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or("worker sequence exhausted")?;
        let id = self.sequence;
        let name = format!("job-{id}");
        within_deadline(deadline)?;
        let code = openssl::sha::sha256(wasm);
        wire::send(
            self.socket.get_ref(),
            &format!(
                "select {id} {} {} {} {}",
                module.name,
                module.abi,
                hex(&module.key),
                hex(&code)
            ),
            &[],
        )?;
        let first = self.packet().await?;
        let packet = if first.fds.is_empty() && first.text == format!("miss {id}") {
            let code = seal_wasm(wasm)?;
            wire::send(
                self.socket.get_ref(),
                &format!("code {id}"),
                &[code.as_fd()],
            )?;
            self.packet().await?
        } else {
            first
        };
        let fields: Vec<_> = packet.text.split_whitespace().collect();
        if fields.len() != 3 || fields[0] != "ready" || fields[1].parse::<u32>()? != id {
            return Err("worker READY sequence mismatch".into());
        }
        let pid = fields[2].parse::<u32>()?.to_string();
        let [input, output, pidfd]: [OwnedFd; 3] =
            packet.fds.try_into().map_err(|_| "worker wrong FD count")?;
        let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd()))?;
        if !info
            .lines()
            .any(|line| line.strip_prefix("Pid:").is_some_and(|p| p.trim() == pid))
        {
            return Err("worker pidfd identity mismatch".into());
        }
        let job = openat2(
            &self.root,
            &name,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            RESOLVE,
        )?;
        limits(&job, "67108864", "8")?;
        limits(&self.root, "92274688", "17")?;
        for (file, value) in [
            ("memory.max", "4194304"),
            ("memory.swap.max", "0"),
            ("pids.max", "1"),
        ] {
            if read_value(&self.root, &format!("control/{file}"))?.trim() != value {
                return Err("worker control limits changed".into());
            }
        }
        let template = openat2(
            &self.root,
            format!("template-{}", module.name),
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            RESOLVE,
        )?;
        limits(&template, "8388608", "4")?;
        if group_membership(&pid)? != format!("0::{}/{name}", self.group)
            || group_membership(&self.peer.pid.as_raw_pid().to_string())?
                != format!("0::{}/control", self.group)
            || !alive(&pidfd)?
            || !alive(&self.pidfd)?
        {
            return Err("worker or supervisor identity changed".into());
        }
        let fstat_input = rustix::fs::fstat(&input)?;
        let fstat_output = rustix::fs::fstat(&output)?;
        if (fstat_input.st_dev, fstat_input.st_ino) == (fstat_output.st_dev, fstat_output.st_ino) {
            return Err("worker pipe endpoints alias".into());
        }
        let input = Sender::from_owned_fd(input)?;
        let output = Receiver::from_owned_fd(output)?;
        within_deadline(deadline)?;
        let reply = exchange_pipes(input, output, &[], frame, host).await?;
        let ack = self.packet().await?;
        if ack.text != format!("ack {id}") || !ack.fds.is_empty() || alive(&pidfd)? {
            return Err("worker completion identity mismatch".into());
        }
        match openat2(
            &self.root,
            &name,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            RESOLVE,
        ) {
            Err(rustix::io::Errno::NOENT) => {}
            _ => return Err("worker leaf still present".into()),
        }
        within_deadline(deadline)?;
        Ok(reply)
    }
}

fn group_membership(pid: &str) -> io::Result<String> {
    Ok(fs::read_to_string(format!("/proc/{pid}/cgroup"))?
        .trim_end()
        .to_owned())
}

impl Session {
    pub(super) async fn stop(self) {
        let Self {
            unit,
            mut child,
            socket,
            ..
        } = self;
        drop(socket);
        stop_worker(&unit, &mut child).await;
    }

    pub(super) async fn invalidate(&mut self, name: Option<&str>) -> Result<(), Failure> {
        let request = name.map_or_else(|| "evict-all".into(), |name| format!("evict {name}"));
        wire::send(self.socket.get_ref(), &request, &[])?;
        let ack = self.packet().await?;
        if ack.fds.is_empty() && ack.text == "evicted" {
            return Ok(());
        }
        Err("invalid template eviction acknowledgement".into())
    }
}
