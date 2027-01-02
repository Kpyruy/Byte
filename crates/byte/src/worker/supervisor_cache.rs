use super::*;
use rustix::net::{AddressFamily, SocketFlags, SocketType, UCred, socketpair, sockopt};
use rustix::process::{PidfdFlags, pidfd_open};

const MEMORY: &str = "8388608";
const PIDS: &str = "4";

const IDLE_TTL: Duration = Duration::from_secs(5);

const CAPACITY: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Module<'a> {
    pub name: &'a str,
    pub abi: &'a str,
    pub key: &'a str,
    pub wasm_sha: &'a str,
}

pub(super) fn module_name(name: &str) -> bool {
    (1..=byte_protocol::module_abi::MAX_NAME).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl<'a> Module<'a> {
    pub(super) fn parse(text: &'a str) -> Result<Self> {
        let mut fields = text.split(' ');
        let name = fields
            .next()
            .filter(|v| module_name(v))
            .ok_or("worker module name")?;
        let abi = fields
            .next()
            .filter(|v| matches!(*v, "2" | "3"))
            .ok_or("worker module ABI")?;
        let key = fields
            .next()
            .filter(|v| digest(v))
            .ok_or("worker module key")?;
        let wasm_sha = fields
            .next()
            .filter(|v| digest(v))
            .ok_or("worker Wasm digest")?;
        if fields.next().is_some() {
            return Err("worker unexpected module field".into());
        }
        Ok(Self {
            name,
            abi,
            key,
            wasm_sha,
        })
    }
}

struct Entry {
    template: Template,
    module: String,
    abi: String,
    key: String,
    wasm_sha: String,
    seen: Instant,
}

#[derive(Default)]
pub(super) struct Cache {
    // Successful use moves the entry to the back. Index zero is always LRU.
    entries: Vec<Entry>,
}

impl Cache {
    pub(super) fn hit(&self, module: Module<'_>) -> bool {
        self.entries.iter().any(|e| e.matches(module))
    }

    pub(super) fn select(
        &mut self,
        root: &OwnedFd,
        path: &str,
        image: &File,
        module: Module<'_>,
        wasm: Option<&OwnedFd>,
        until: Instant,
    ) -> Result<()> {
        if let Some(index) = self.entries.iter().position(|e| e.matches(module)) {
            if wasm.is_some() {
                return Err("worker cache hit received an image".into());
            }
            let entry = self.entries.remove(index);
            self.entries.push(entry);
            return Ok(());
        }
        let wasm = wasm.ok_or("worker cache miss lacks a sealed image")?;
        verify_wasm(wasm, module.wasm_sha)?;
        self.evict_name(root, module.name)?;
        if self.entries.len() == CAPACITY {
            self.entries.remove(0).template.stop(root)?;
        }
        self.entries.push(Entry {
            template: Template::start(root, path, image, module, wasm, until)?,
            module: module.name.into(),
            abi: module.abi.into(),
            key: module.key.into(),
            wasm_sha: module.wasm_sha.into(),
            seen: Instant::now(),
        });
        Ok(())
    }

    pub(super) fn names(&self) -> Vec<&str> {
        self.entries
            .iter()
            .map(|e| e.template.name.as_str())
            .collect()
    }

    pub(super) fn current(&self) -> &Template {
        &self.entries.last().expect("worker cache selected").template
    }

    pub(super) fn touch(&mut self) {
        self.entries.last_mut().expect("worker cache selected").seen = Instant::now();
    }

    pub(super) fn next_expiry(&self) -> Option<Instant> {
        self.entries.first().map(|entry| entry.seen + IDLE_TTL)
    }

    pub(super) fn evict_idle(&mut self, root: &OwnedFd, now: Instant) -> Result<()> {
        while self.next_expiry().is_some_and(|when| now >= when) {
            self.entries.remove(0).template.stop(root)?;
        }
        Ok(())
    }

    pub(super) fn evict_name(&mut self, root: &OwnedFd, name: &str) -> Result<()> {
        if let Some(index) = self.entries.iter().position(|e| e.module == name) {
            self.entries.remove(index).template.stop(root)?;
        }
        Ok(())
    }

    pub(super) fn evict_all(&mut self, root: &OwnedFd) -> Result<()> {
        for entry in self.entries.drain(..) {
            entry.template.stop(root)?;
        }
        Ok(())
    }
}

impl Entry {
    fn matches(&self, module: Module<'_>) -> bool {
        self.module == module.name
            && self.abi == module.abi
            && self.key == module.key
            && self.wasm_sha == module.wasm_sha
    }
}

fn verify_wasm(wasm: &OwnedFd, expected: &str) -> Result<()> {
    use rustix::fs::{FileType, SealFlags, fcntl_get_seals, fstat};
    let seals =
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL | SealFlags::EXEC;
    let stat = fstat(wasm)?;
    if !fcntl_get_seals(wasm)?.contains(seals)
        || FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || Mode::from_raw_mode(stat.st_mode) != Mode::RUSR
        || !(8..=256 * 1024).contains(&stat.st_size)
    {
        return Err("worker Wasm descriptor failed admission".into());
    }
    let len = stat.st_size as usize;
    // SAFETY: immutable seals protect this file against writes, grow and truncate.
    let map = unsafe {
        libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            wasm.as_raw_fd(),
            0,
        )
    };
    if map == libc::MAP_FAILED {
        return Err(io::Error::last_os_error().into());
    }
    let bytes = unsafe { std::slice::from_raw_parts(map.cast::<u8>(), len) };
    let sha = super::super::session::hex(&openssl::sha::sha256(bytes));
    if unsafe { libc::munmap(map, len) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    if sha != expected {
        return Err("worker Wasm digest mismatch".into());
    }
    Ok(())
}

pub(super) struct Template {
    name: String,
    socket: OwnedFd,
    leader: libc::pid_t,
    leader_fd: OwnedFd,
    peer: UCred,
    peer_fd: OwnedFd,
    group: OwnedFd,
}

fn packet(fd: &OwnedFd, until: Instant) -> Result<wire::Packet> {
    if poll(fd, libc::POLLIN, until)? & libc::POLLIN == 0 {
        return Err("worker template packet timed out".into());
    }
    wire::recv(fd)?.ok_or_else(|| "worker template closed".into())
}

fn template_events(dir: &OwnedFd) -> Result<([u64; 3], u64)> {
    let pids_max = read_value(dir, "pids.events.local")?
        .lines()
        .find_map(|line| line.strip_prefix("max "))
        .ok_or("missing local pids counter")?
        .parse()?;
    Ok((events(dir)?, pids_max))
}

fn alive(fd: &OwnedFd) -> Result<bool> {
    Ok(poll(fd, libc::POLLIN, Instant::now())? == 0)
}

fn parent(pid: libc::pid_t) -> Result<libc::pid_t> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    Ok(status
        .lines()
        .find_map(|line| line.strip_prefix("PPid:"))
        .ok_or("worker parent unavailable")?
        .trim()
        .parse()?)
}

fn fd_pid(fd: &OwnedFd) -> Result<libc::pid_t> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()))?;
    let raw: libc::pid_t = info
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .ok_or("worker pidfd identity unavailable")?
        .trim()
        .parse()?;
    if raw < 1 || !alive(fd)? {
        return Err("worker pidfd is dead".into());
    }
    Ok(raw)
}

fn verify_custody(mut child: libc::pid_t, leader: libc::pid_t, path: &str) -> Result<()> {
    for _ in 0..4 {
        if group(format!("/proc/{child}/cgroup"))? != path {
            break;
        }
        if child == leader {
            return Ok(());
        }
        child = parent(child)?;
        if child < 2 {
            break;
        }
    }
    Err("worker template is not from its private bwrap".into())
}

pub(super) fn check_kernel_support(root: &OwnedFd) -> Result<()> {
    template_events(root)?;
    let (a, b) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )?;
    enable_sender_pidfd(&a)?;
    let mut fd = -1;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: Linux writes one newly opened pidfd into fd.
    if unsafe {
        libc::getsockopt(
            b.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERPIDFD,
            (&mut fd as *mut libc::c_int).cast(),
            &mut len,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    if fd < 0 {
        return Err("sandbox peer pidfd unavailable".into());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    if len as usize != size_of::<libc::c_int>() || rustix::fs::fstatfs(&fd)?.f_type != 0x5049_4446 {
        return Err("sandbox requires pidfs".into());
    }
    let program = super::super::sandbox_program();
    let output = std::process::Command::new(program)
        .arg("--help")
        .env_clear()
        .output()?;
    if !output.status.success()
        || !output
            .stdout
            .windows(b"--ro-bind-fd".len())
            .any(|x| x == b"--ro-bind-fd")
    {
        return Err("sandbox requires Bubblewrap descriptor mounts".into());
    }
    Ok(())
}

fn enable_sender_pidfd(socket: &OwnedFd) -> Result<()> {
    let enabled: libc::c_int = 1;
    // SAFETY: SO_PASSPIDFD reads one c_int from enabled.
    if unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PASSPIDFD,
            (&enabled as *const libc::c_int).cast(),
            size_of::<libc::c_int>() as _,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

impl Template {
    pub(super) fn start(
        root: &OwnedFd,
        path: &str,
        image: &File,
        module: Module<'_>,
        wasm: &OwnedFd,
        until: Instant,
    ) -> Result<Self> {
        let name = format!("template-{}", module.name);
        let d = new_group(root, &name, MEMORY, PIDS)?;
        let expected = format!("{path}/{name}");
        let (socket, sandbox) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        sockopt::set_socket_passcred(&socket, true)?;
        sockopt::set_socket_passcred(&sandbox, true)?;
        // Credential metadata must be enabled before queuing the first prepare.
        enable_sender_pidfd(&sandbox)?;
        let (exec_read, exec_write) = pipe()?;
        let (read_gate, write_gate) = pipe()?;
        let sink = File::options().write(true).open("/dev/null")?;
        let args = box_args(image, module)?;
        let argv: Vec<_> = args
            .iter()
            .map(|s| s.as_ptr())
            .chain([ptr::null()])
            .collect();
        let (leader, leader_fd) = clone_child(
            &d,
            &argv,
            (&read_gate, &write_gate),
            &sandbox,
            &sink,
            exec_write.as_raw_fd(),
            image.as_raw_fd(),
        )?;
        drop((sandbox, read_gate, exec_write));
        check_child(leader, &leader_fd, &expected)?;
        limit_table(&d, MEMORY, PIDS)?;
        File::from(write_gate).write_all(b"G")?;
        let mut exec = File::from(exec_read);
        expect_byte(&mut exec, Some(b'X'), until)?;
        expect_byte(&mut exec, None, until)?;
        wire::send(&socket, "prepare", &[wasm.as_fd()])?;
        let ready = packet(&socket, until)?;
        if ready.text != "template ready"
            || !ready.fds.is_empty()
            || ready.peer.uid != rustix::process::geteuid()
            || ready.peer.gid != rustix::process::getegid()
        {
            return Err("worker invalid template READY".into());
        }
        let peer_fd = pidfd_open(ready.peer.pid, PidfdFlags::empty())?;
        verify_custody(ready.peer.pid.as_raw_pid(), leader, &expected)?;
        if template_events(&d)? != ([0; 3], 0) || !alive(&leader_fd)? || !alive(&peer_fd)? {
            return Err("worker template died during startup".into());
        }
        Ok(Self {
            name,
            socket,
            leader,
            leader_fd,
            peer: ready.peer,
            peer_fd,
            group: d,
        })
    }

    fn stop(self, root: &OwnedFd) -> Result<()> {
        let Self {
            socket,
            leader,
            leader_fd,
            peer_fd,
            group,
            name,
            ..
        } = self;
        let guard = Guard::new()?;
        guard.arm(200)?;
        drop(socket);
        write_value(&group, "cgroup.kill", "1")?;
        let until = Instant::now() + Duration::from_millis(150);
        terminated(leader, &leader_fd, until)?;
        if poll(&peer_fd, libc::POLLIN, until)? & libc::POLLIN == 0 {
            return Err("worker template survived stop".into());
        }
        populated(&group, until)?;
        unlinkat(root, &name, AtFlags::REMOVEDIR)?;
        Ok(())
    }

    fn receive(&self, until: Instant) -> Result<wire::Packet> {
        let response = packet(&self.socket, until)?;
        if response.peer != self.peer || !alive(&self.leader_fd)? || !alive(&self.peer_fd)? {
            return Err("worker template identity changed".into());
        }
        Ok(response)
    }

    pub(super) fn job(
        &self,
        (root, ctl): (&OwnedFd, &OwnedFd),
        path: &str,
        id: u32,
        pulse_at: Instant,
        (guard, cleanup): (&Guard, &Guard),
        templates: &[&str],
    ) -> Result<()> {
        let startup = pulse_at + Duration::from_millis(150);
        let from = format!("{path}/{}", self.name);
        let template_pid = self.peer.pid.as_raw_pid();
        topology(root, path, None, templates)?;
        check_child(self.leader, &self.leader_fd, &from)?;
        check_child(template_pid, &self.peer_fd, &from)?;
        limit_table(&self.group, MEMORY, PIDS)?;
        let ancestor_events = template_events(root)?;
        let ctl_events = template_events(ctl)?;
        let source_events = template_events(&self.group)?;
        let name = format!("job-{id}");
        let d = new_job(root, &name)?;
        let (input_child, input_host) = pipe()?;
        let (output_host, output_child) = pipe()?;
        let (gate_child, gate_host) = pipe()?;
        wire::send(
            &self.socket,
            &format!("fork {id}"),
            &[
                input_child.as_fd(),
                output_child.as_fd(),
                gate_child.as_fd(),
            ],
        )?;
        drop((input_child, output_child, gate_child));
        let response = self.receive(startup)?;
        let [pidfd]: [OwnedFd; 1] = response
            .fds
            .try_into()
            .map_err(|_| "worker invalid pidfd count")?;
        if response.text != format!("forked {id}") {
            return Err("worker invalid fork sequence".into());
        }
        let child = fd_pid(&pidfd)?;
        if child == template_pid || parent(child)? != template_pid {
            return Err("worker job parent is not its template".into());
        }
        check_child(child, &pidfd, &from)?;
        let mut members = file(&d, "cgroup.procs", OFlags::RDWR)?;
        members.write_all(child.to_string().as_bytes())?;
        let expected = format!("{path}/{name}");
        check_child(child, &pidfd, &expected)?;
        use std::io::Seek;
        members.rewind()?;
        let mut contents = String::new();
        (&mut members).take(32).read_to_string(&mut contents)?;
        if parent(child)? != template_pid || contents.trim() != child.to_string() {
            return Err("worker job cgroup placement did not stick".into());
        }
        topology(root, path, Some(&name), templates)?;
        limits(&d)?;
        check_child(template_pid, &self.peer_fd, &from)?;
        let until = Instant::now() + Duration::from_secs(3);
        guard.arm(3000)?;
        File::from(gate_host).write_all(b"G")?;
        let mut output = File::from(output_host);
        expect_byte(&mut output, Some(0xb7), startup)?;
        if Instant::now() >= startup {
            return Err("worker setup exceeded watchdog allowance".into());
        }
        check_child(child, &pidfd, &expected)?;
        check_child(template_pid, &self.peer_fd, &from)?;
        // The host independently verifies all four cgroup limits after receiving
        // READY, before it sends an invocation request or any broker input.
        let output: OwnedFd = output.into();
        let pipes = [input_host.as_fd(), output.as_fd(), pidfd.as_fd()];
        let control = unsafe { BorrowedFd::borrow_raw(1) };
        wire::send(control, &format!("ready {id} {child}"), &pipes)?;
        drop((input_host, output));

        let reply = self.receive(until)?;
        cleanup.arm(200)?;
        if reply.text != format!("reaped {id} 0")
            || !reply.fds.is_empty()
            || alive(&pidfd)?
            || Instant::now() >= until
        {
            return Err("worker completion identity or status differs".into());
        }
        let reaped_at = Instant::now();
        populated(&d, reaped_at + Duration::from_millis(150))?;
        if template_events(&d)? != ([0; 3], 0)
            || template_events(root)? != ancestor_events
            || template_events(ctl)? != ctl_events
            || template_events(&self.group)? != source_events
        {
            return Err("worker resource event changed".into());
        }
        unlinkat(root, &name, AtFlags::REMOVEDIR)?;
        topology(root, path, None, templates)?;
        check_child(template_pid, &self.peer_fd, &from)?;
        wire::send(control, &format!("ack {id}"), &[])?;
        Ok(())
    }
}
