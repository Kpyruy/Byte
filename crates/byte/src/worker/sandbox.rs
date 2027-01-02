use std::io;

// This syscall policy targets the native x86-64 ABI.
const AUDIT_ARCH: u32 = 0xc000_003e;
const LD_ABS: u16 = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
const JEQ: u16 = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
const JSET: u16 = (libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K) as u16;
const RET: u16 = (libc::BPF_RET | libc::BPF_K) as u16;
const KILL: u32 = libc::SECCOMP_RET_KILL_PROCESS;
const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;
const DENY: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;

const fn stmt(code: u16, k: u32) -> libc::sock_filter {
    libc::sock_filter {
        code,
        jt: 0,
        jf: 0,
        k,
    }
}

const fn jump(code: u16, k: u32, jt: u8, jf: u8) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf, k }
}

pub(super) fn restrict_job() -> io::Result<()> {
    restrict(false)
}

pub(super) fn restrict_template() -> io::Result<()> {
    restrict(true)
}

fn restrict(template: bool) -> io::Result<()> {
    #[cfg(not(target_arch = "x86_64"))]
    compile_error!("Worker seccomp policy requires native x86-64");

    let mut filter = vec![
        stmt(LD_ABS, 4), // seccomp_data.arch
        jump(JEQ, AUDIT_ARCH, 1, 0),
        stmt(RET, KILL),
        stmt(LD_ABS, 0), // seccomp_data.nr
    ];
    let mut allow = |number| filter.extend([jump(JEQ, number as u32, 0, 1), stmt(RET, ALLOW)]);
    for syscall in [
        libc::SYS_brk,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_futex,
        libc::SYS_clock_gettime,
        libc::SYS_getrandom,
        libc::SYS_rt_sigreturn,
        libc::SYS_exit,
        libc::SYS_exit_group,
    ] {
        allow(syscall);
    }
    if template {
        // The template manages only its private peer and gated forked children.
        for syscall in [
            libc::SYS_fstat,
            libc::SYS_fstatfs,
            libc::SYS_fcntl,
            libc::SYS_close,
            libc::SYS_close_range,
            libc::SYS_dup2,
            libc::SYS_fork,
            libc::SYS_getpid,
            libc::SYS_getppid,
            libc::SYS_wait4,
            libc::SYS_pidfd_open,
        ] {
            allow(syscall);
        }
        filter.extend([
            jump(JEQ, libc::SYS_prctl as u32, 0, 4),
            stmt(LD_ABS, 16),
            jump(JEQ, libc::PR_SET_PDEATHSIG as u32, 0, 1),
            stmt(RET, ALLOW),
            stmt(RET, DENY),
            jump(JEQ, libc::SYS_seccomp as u32, 0, 4),
            stmt(LD_ABS, 16),
            jump(JEQ, libc::SECCOMP_SET_MODE_FILTER, 0, 1),
            stmt(RET, ALLOW),
            stmt(RET, DENY),
        ]);
        for syscall in [libc::SYS_sendmsg, libc::SYS_recvmsg] {
            filter.extend([
                jump(JEQ, syscall as u32, 0, 4),
                stmt(LD_ABS, 16),
                jump(JEQ, 0, 0, 1),
                stmt(RET, ALLOW),
                stmt(RET, DENY),
            ]);
        }
    }
    filter.extend([
        jump(JEQ, libc::SYS_read as u32, 0, 5),
        stmt(LD_ABS, 16), // args[0]
        jump(JEQ, 0, 1, 0),
        jump(JEQ, if template { 3 } else { 0 }, 0, 1),
        stmt(RET, ALLOW),
        stmt(RET, DENY),
        jump(JEQ, libc::SYS_write as u32, 0, 5),
        stmt(LD_ABS, 16),
        jump(JEQ, 1, 1, 0),
        jump(JEQ, 2, 0, 1),
        stmt(RET, ALLOW),
        stmt(RET, DENY),
    ]);
    // Keep mappings anonymous, private and non-executable.
    filter.extend([
        jump(JEQ, libc::SYS_mmap as u32, 0, 7),
        stmt(LD_ABS, 32), // args[2], prot
        jump(JSET, libc::PROT_EXEC as u32, 3, 0),
        stmt(LD_ABS, 40), // args[3], flags
        jump(JSET, libc::MAP_ANONYMOUS as u32, 0, 1),
        jump(JSET, libc::MAP_SHARED as u32, 0, 1),
        stmt(RET, DENY),
        stmt(RET, ALLOW),
        jump(JEQ, libc::SYS_mprotect as u32, 0, 3),
        stmt(LD_ABS, 32),
        jump(JSET, libc::PROT_EXEC as u32, 1, 0),
        stmt(RET, ALLOW),
        stmt(RET, DENY),
    ]);
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: the kernel copies the initialized program. The inherited NNP lock prevents widening.
    if unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            0,
            &program,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
