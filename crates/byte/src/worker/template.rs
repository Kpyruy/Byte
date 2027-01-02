use std::{
    fs::File,
    io::{self, Read},
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd},
};

use super::{
    ADVANCED_MODE, Failure, MAX_ARTIFACT, MODULE_MODE, sandbox, serve_prepared, valid_name, wasm,
    wire,
};
use byte_protocol::{host_abi, module_abi};
use rustix::{
    net::{SocketType, sockopt},
    process::{Pid, PidfdFlags, pidfd_open},
};

// Linux socket(7) and linux/magic.h. pidfs supplies a stable inode for each live process.
const SCM_PIDFD: libc::c_int = 0x04;
const PID_FS_MAGIC: libc::c_long = 0x5049_4446;
type Identity = (u64, u64);

fn identity(fd: impl AsFd) -> Result<Identity, Failure> {
    let stat = rustix::fs::fstat(fd)?;
    Ok((stat.st_dev, stat.st_ino))
}

pub(super) struct Prepared {
    pub(super) name: String,
    pub(super) mode: u8,
    pub(super) module: wasmi::Module,
}

fn prepare(name: &str, abi: &str, image: OwnedFd) -> Result<Prepared, Failure> {
    use rustix::fs::{FileType, Mode, SealFlags, fcntl_get_seals};

    let (version, mode) = match abi {
        "2" => (module_abi::VERSION, MODULE_MODE),
        "3" => (host_abi::VERSION, ADVANCED_MODE),
        _ => return Err("unsupported template ABI".into()),
    };
    if !valid_name(name) {
        return Err("invalid template name".into());
    }
    let stat = rustix::fs::fstat(&image)?;
    let size = usize::try_from(stat.st_size)?;
    let required =
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL | SealFlags::EXEC;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || Mode::from_raw_mode(stat.st_mode) != Mode::RUSR
        || !(8..=MAX_ARTIFACT).contains(&size)
        || !fcntl_get_seals(&image)?.contains(required)
    {
        return Err("invalid sealed template artifact".into());
    }

    use std::os::unix::fs::FileExt;
    let mut bytes = vec![0; size];
    File::from(image).read_exact_at(&mut bytes, 0)?;
    sandbox::restrict_template()?;
    let mut manifest = version.to_le_bytes().to_vec();
    manifest.extend_from_slice(name.as_bytes());
    let module = wasm::compile(&bytes, &manifest)?;
    wasm::check_module_contract(&module, mode == ADVANCED_MODE)?;
    let name = name.to_owned();
    Ok(Prepared { name, mode, module })
}

fn check_pipe(fd: &OwnedFd, access: libc::c_int) -> Result<Identity, Failure> {
    let stat = rustix::fs::fstat(fd)?;
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if stat.st_mode & libc::S_IFMT != libc::S_IFIFO
        || flags < 0
        || flags & (libc::O_ACCMODE | libc::O_NONBLOCK) != access
    {
        return Err("invalid template pipe".into());
    }
    Ok((stat.st_dev, stat.st_ino))
}

fn isolate(input: RawFd, output: RawFd, gate: RawFd, parent: libc::pid_t) -> Result<(), Failure> {
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) } != 0
        || unsafe { libc::getppid() } != parent
        || unsafe { libc::dup2(input, 0) } != 0
        || unsafe { libc::dup2(output, 1) } != 1
        || unsafe { libc::dup2(gate, 3) } != 3
        || unsafe { libc::syscall(libc::SYS_close_range, 4u32, u32::MAX, 0) } != 0
    {
        return Err("cannot isolate template child".into());
    }
    // A caller has already closed any other descriptor >=3. This owns the gate at FD 3.
    let mut gate = unsafe { File::from_raw_fd(3) };
    let mut byte = [0];
    gate.read_exact(&mut byte)?;
    if byte != *b"G" || gate.read(&mut byte)? != 0 {
        return Err("invalid template gate".into());
    }
    drop(gate);
    // SAFETY: fd 2 is the sink inherited from the supervisor.
    let sink = unsafe { BorrowedFd::borrow_raw(2) };
    let stat = rustix::fs::fstat(sink)?;
    let flags = unsafe { libc::fcntl(sink.as_raw_fd(), libc::F_GETFL) };
    if stat.st_mode & libc::S_IFMT != libc::S_IFCHR
        || libc::major(stat.st_rdev) != 1
        || libc::minor(stat.st_rdev) != 3
        || flags < 0
        || flags & libc::O_ACCMODE != libc::O_WRONLY
    {
        return Err("invalid template stderr sink".into());
    }
    sandbox::restrict_job()?;
    Ok(())
}

type Request = (String, Vec<OwnedFd>);

fn receive(peer: &libc::ucred, expected_sender: Identity) -> Result<Option<Request>, Failure> {
    let bad = || -> Failure { "invalid template control packet".into() };
    let mut bytes = [0u8; 320];
    // Ancestor PID is translated to 0 in this PID namespace. libc::ucred permits that value.
    let mut control = [0usize; 16];
    let mut io = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut io;
    msg.msg_iovlen = 1;
    let length = loop {
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of_val(&control);
        let received = unsafe { libc::recvmsg(0, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if received >= 0 {
            break received as usize;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    };
    let mut rights = Vec::new();
    let mut credentials = None;
    let mut sender = None;
    let mut valid = msg.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) == 0;
    // SAFETY: msg owns aligned kernel-filled ancillary storage until all received FDs are wrapped.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while let Some(header) = cmsg.as_ref() {
            let base = libc::CMSG_LEN(0) as usize;
            let payload = header.cmsg_len.checked_sub(base).ok_or_else(bad)?;
            let data = libc::CMSG_DATA(cmsg);
            match (header.cmsg_level, header.cmsg_type) {
                (libc::SOL_SOCKET, libc::SCM_RIGHTS)
                    if payload.is_multiple_of(size_of::<RawFd>()) =>
                {
                    valid &= rights.is_empty();
                    for i in 0..(payload / size_of::<RawFd>()) {
                        rights.push(OwnedFd::from_raw_fd(
                            data.cast::<RawFd>().add(i).read_unaligned(),
                        ));
                    }
                }
                (libc::SOL_SOCKET, libc::SCM_CREDENTIALS)
                    if payload == size_of::<libc::ucred>() =>
                {
                    valid &= credentials.is_none();
                    credentials = Some(data.cast::<libc::ucred>().read_unaligned());
                }
                (libc::SOL_SOCKET, SCM_PIDFD) if payload == size_of::<RawFd>() => {
                    let pidfd = OwnedFd::from_raw_fd(data.cast::<RawFd>().read_unaligned());
                    valid &= sender.replace(pidfd).is_none();
                }
                _ => valid = false,
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    if length == 0 && credentials.is_none() && rights.is_empty() && sender.is_none() && valid {
        return Ok(None);
    }
    if !valid
        || !credentials.is_some_and(|p| p.pid == peer.pid && p.uid == peer.uid && p.gid == peer.gid)
        || identity(sender.ok_or_else(bad)?)? != expected_sender
    {
        return Err(bad());
    }
    Ok(Some((
        std::str::from_utf8(&bytes[..length])?.to_owned(),
        rights,
    )))
}

pub(super) fn run(name: &str, abi: &str) -> Result<(), Failure> {
    super::check_process()?;
    // SAFETY: 0 and 1 are from clone_child and remain open in the template parent.
    let socket = unsafe { BorrowedFd::borrow_raw(0) };
    let output = unsafe { BorrowedFd::borrow_raw(1) };
    if sockopt::socket_type(socket)? != SocketType::SEQPACKET
        || identity(socket)? != identity(output)?
        || unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0
    {
        return Err("invalid template control".into());
    }
    sockopt::set_socket_passcred(socket, true)?;
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of_val(&peer) as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            0,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut peer as *mut libc::ucred).cast(),
            &mut length,
        )
    } != 0
        || length as usize != std::mem::size_of_val(&peer)
        || peer.pid != 0
    {
        return Err("invalid template control peer".into());
    }
    let enable: libc::c_int = 1;
    let mut peer_fd = -1;
    let mut len = size_of::<RawFd>() as libc::socklen_t;
    // SAFETY: Linux reads an int for SO_PASSPIDFD and returns one owned fd for SO_PEERPIDFD.
    if unsafe {
        libc::setsockopt(
            0,
            libc::SOL_SOCKET,
            libc::SO_PASSPIDFD,
            (&enable as *const libc::c_int).cast(),
            size_of_val(&enable) as libc::socklen_t,
        )
    } != 0
        || unsafe {
            libc::getsockopt(
                0,
                libc::SOL_SOCKET,
                libc::SO_PEERPIDFD,
                (&mut peer_fd as *mut RawFd).cast(),
                &mut len,
            )
        } != 0
        || peer_fd < 0
    {
        return Err("cannot authenticate template control peer".into());
    }
    let peer_fd = unsafe { OwnedFd::from_raw_fd(peer_fd) };
    if len as usize != size_of::<RawFd>() || rustix::fs::fstatfs(&peer_fd)?.f_type != PID_FS_MAGIC {
        return Err("template control requires pidfs".into());
    }
    let expected_sender = identity(&peer_fd)?;
    let (command, fds) = receive(&peer, expected_sender)?.ok_or("template image absent")?;
    let [image]: [OwnedFd; 1] = fds.try_into().map_err(|_| "invalid template image count")?;
    if command != "prepare" {
        return Err("invalid template preparation command".into());
    }
    let prepared = prepare(name, abi, image)?;
    if wasm::active_stores() != 0 {
        return Err("template contains an active Store".into());
    }
    wire::send(socket, "template ready", &[])?;
    let mut previous = None;

    loop {
        let Some((text, fds)) = receive(&peer, expected_sender)? else {
            return Ok(());
        };
        let sequence: u32 = text
            .strip_prefix("fork ")
            .ok_or("invalid template request")?
            .parse()?;
        if text != format!("fork {sequence}") || previous.is_some_and(|id| sequence <= id) {
            return Err("invalid template sequence".into());
        }
        previous = Some(sequence);
        let [input, output, gate]: [OwnedFd; 3] = fds
            .try_into()
            .map_err(|_| "invalid template descriptor count")?;
        let input_id = check_pipe(&input, libc::O_RDONLY)?;
        let output_id = check_pipe(&output, libc::O_WRONLY)?;
        let gate_id = check_pipe(&gate, libc::O_RDONLY)?;
        if input_id == output_id || input_id == gate_id || output_id == gate_id {
            return Err("template requires three distinct pipes".into());
        }

        let parent = unsafe { libc::getpid() };
        // This dedicated program has initialized Wasmi eagerly and has never started a thread or Store.
        let child = unsafe { libc::syscall(libc::SYS_fork) as libc::pid_t };
        if child == 0 {
            let status = isolate(
                input.into_raw_fd(),
                output.into_raw_fd(),
                gate.into_raw_fd(),
                parent,
            )
            .and_then(|()| serve_prepared(Some(&prepared)));
            unsafe { libc::_exit(if status.is_ok() { 0 } else { 1 }) };
        }
        let child = Pid::from_raw(child)
            .filter(|pid| pid.as_raw_pid() > 0)
            .ok_or_else(io::Error::last_os_error)?;
        drop((input, output, gate));
        let pidfd = pidfd_open(child, PidfdFlags::empty())?;
        wire::send(socket, &format!("forked {sequence}"), &[pidfd.as_fd()])?;
        let mut status = 0;
        loop {
            let waited = unsafe { libc::waitpid(child.as_raw_pid(), &mut status, 0) };
            if waited == child.as_raw_pid() {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error.into());
            }
        }
        wire::send(socket, &format!("reaped {sequence} {status}"), &[])?;
    }
}
