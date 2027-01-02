use super::{CGROUP_ROOT, Failure};
use rustix::{
    fs::{Mode, OFlags, ResolveFlags, open, openat2},
    process::{Pid, PidfdFlags, geteuid, pidfd_open},
};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs::{self, File},
    io::{self, Read},
    os::fd::AsRawFd,
    ptr::{self, NonNull},
    sync::{OnceLock, mpsc},
    time::Instant,
};
use tokio::sync::{Semaphore, SemaphorePermit, oneshot};

const SYSTEMD: &CStr = c"org.freedesktop.systemd1";
const SERVICE: &CStr = c"org.freedesktop.systemd1.Service";
const UNIT: &CStr = c"org.freedesktop.systemd1.Unit";

type Bus = *mut c_void;
type Msg = *mut c_void;

macro_rules! sd_bus_api {
    ($($name:ident: $signature:ty),+ $(,)?) => {
        struct Api { $($name: $signature),+ }

        impl Api {
            fn load() -> Option<Self> {
                let library = [c"/usr/lib/libsystemd.so.0", c"/usr/lib/x86_64-linux-gnu/libsystemd.so.0"]
                    .into_iter()
                    // SAFETY: Fixed system library paths and valid, terminated C strings.
                    .find_map(|path| NonNull::new(unsafe {
                        libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL)
                    }))?;
                let load = || Some(Self {
                    $($name: {
                        // SAFETY: The SONAME exports these stable C signatures. The handle
                        // stays open for the process lifetime on success.
                        let symbol = NonNull::new(unsafe {
                            libc::dlsym(library.as_ptr(), concat!(stringify!($name), "\0").as_ptr().cast())
                        })?;
                        unsafe { std::mem::transmute::<*mut c_void, $signature>(symbol.as_ptr()) }
                    }),+
                });
                let api = load();
                if api.is_none() {
                    // SAFETY: No symbols escape on failure.
                    unsafe { libc::dlclose(library.as_ptr()) };
                }
                api
            }
        }
    };
}

sd_bus_api! {
    sd_notify: unsafe extern "C" fn(c_int, *const c_char) -> c_int,
    sd_notify_barrier: unsafe extern "C" fn(c_int, u64) -> c_int,

    sd_bus_new: unsafe extern "C" fn(*mut Bus) -> c_int,
    sd_bus_unref: unsafe extern "C" fn(Bus) -> Bus,
    sd_bus_set_address: unsafe extern "C" fn(Bus, *const c_char) -> c_int,
    sd_bus_set_method_call_timeout: unsafe extern "C" fn(Bus, u64) -> c_int,
    sd_bus_start: unsafe extern "C" fn(Bus) -> c_int,
    sd_bus_get_fd: unsafe extern "C" fn(Bus) -> c_int,
    sd_bus_is_ready: unsafe extern "C" fn(Bus) -> c_int,
    sd_bus_process: unsafe extern "C" fn(Bus, *mut Msg) -> c_int,
    sd_bus_wait: unsafe extern "C" fn(Bus, u64) -> c_int,
    sd_bus_call_method: unsafe extern "C" fn(Bus, *const c_char, *const c_char, *const c_char, *const c_char, *mut c_void, *mut Msg, *const c_char, ...) -> c_int,
    sd_bus_get_property: unsafe extern "C" fn(Bus, *const c_char, *const c_char, *const c_char, *const c_char, *mut c_void, *mut Msg, *const c_char) -> c_int,
    sd_bus_message_unref: unsafe extern "C" fn(Msg) -> Msg,
    sd_bus_message_read_basic: unsafe extern "C" fn(Msg, c_char, *mut c_void) -> c_int,
    sd_bus_message_read_array: unsafe extern "C" fn(Msg, c_char, *mut *const c_void, *mut usize) -> c_int,
}

struct Connection {
    api: &'static Api,
    bus: Bus,
    deadline: Instant,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: The connection owns this bus reference.
        unsafe { (self.api.sd_bus_unref)(self.bus) };
    }
}

struct Message(&'static Api, Msg);

impl Drop for Message {
    fn drop(&mut self) {
        // SAFETY: This message owns its reference. sd-bus accepts NULL.
        unsafe { (self.0.sd_bus_message_unref)(self.1) };
    }
}

fn status(result: c_int) -> io::Result<c_int> {
    if result < 0 {
        return Err(io::Error::from_raw_os_error(-result));
    }
    Ok(result)
}

fn api() -> Result<&'static Api, Failure> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(Api::load)
        .as_ref()
        .ok_or_else(|| "Worker manager library unavailable".into())
}

pub(super) fn watchdog(barrier: bool) -> Result<(), Failure> {
    let api = api()?;
    // SAFETY: Fixed C message and a finite microsecond timeout.
    if unsafe { (api.sd_notify)(0, c"WATCHDOG=1".as_ptr()) } <= 0
        || (barrier && unsafe { (api.sd_notify_barrier)(0, 100_000) } <= 0)
    {
        return Err("systemd worker watchdog heartbeat or barrier failed".into());
    }
    Ok(())
}

impl Connection {
    fn connect(deadline: Instant) -> Result<Self, Failure> {
        time_left(deadline)?;
        let api = api()?;
        let uid = geteuid().as_raw();
        let address = CString::new(format!("unix:path=/run/user/{uid}/systemd/private"))?;
        let mut bus = ptr::null_mut();
        // SAFETY: sd-bus initializes the output pointer. The RAII guard owns it.
        unsafe { status((api.sd_bus_new)(&mut bus))? };
        let connection = Self { api, bus, deadline };
        // SAFETY: The bus is live and the address is a terminated local socket path.
        unsafe {
            status((api.sd_bus_set_address)(bus, address.as_ptr()))?;
            status((api.sd_bus_start)(bus))?;
        }
        Ok(connection)
    }

    fn authenticate(&self) -> Result<(), Failure> {
        let uid = geteuid().as_raw();
        // SAFETY: This address uses one Unix stream. SO_PEERCRED writes into ucred.
        let credentials = unsafe {
            let fd = status((self.api.sd_bus_get_fd)(self.bus))?;
            let mut cred = std::mem::MaybeUninit::<libc::ucred>::uninit();
            let mut len = size_of::<libc::ucred>() as libc::socklen_t;
            if libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                cred.as_mut_ptr().cast(),
                &mut len,
            ) != 0
                || len as usize != size_of::<libc::ucred>()
            {
                return Err("Worker manager peer credentials unavailable".into());
            }
            cred.assume_init()
        };
        let pid = Pid::from_raw(credentials.pid.max(0)).ok_or("Invalid worker manager PID")?;
        let pidfd = pidfd_open(pid, PidfdFlags::empty())?;
        let peer = format!("/proc/{}", pid.as_raw_pid());
        let manager_group =
            format!("0::/user.slice/user-{uid}.slice/user@{uid}.service/init.scope");
        if credentials.uid != uid
            || fs::read_to_string(format!("{peer}/cgroup"))?.trim_end() != manager_group
            || fs::read_to_string(format!("{peer}/comm"))?.trim_end() != "systemd"
            || !alive(&pidfd)?
        {
            return Err("Invalid worker manager peer".into());
        }
        Ok(())
    }

    fn remaining(&self) -> Result<(), Failure> {
        let remaining = time_left(self.deadline)?.as_micros().max(1);
        // SAFETY: The bus is live and exclusively used on this blocking thread.
        unsafe {
            status((self.api.sd_bus_set_method_call_timeout)(
                self.bus,
                remaining as u64,
            ))?
        };
        Ok(())
    }

    fn unit(&self, name: &CStr) -> Result<CString, Failure> {
        // Synchronous sd-bus calls wait for authentication before applying the method timeout.
        // SAFETY: The live bus is used only on this thread, without callbacks or output messages.
        unsafe {
            while status((self.api.sd_bus_is_ready)(self.bus))? == 0 {
                let left = time_left(self.deadline)?.as_micros().max(1) as u64;
                if status((self.api.sd_bus_process)(self.bus, ptr::null_mut()))? == 0 {
                    status((self.api.sd_bus_wait)(self.bus, left))?;
                }
            }
        }
        self.remaining()?;
        let mut msg = Message(self.api, ptr::null_mut());
        // SAFETY: GetUnit takes one string and returns an object path.
        unsafe {
            status((self.api.sd_bus_call_method)(
                self.bus,
                SYSTEMD.as_ptr(),
                c"/org/freedesktop/systemd1".as_ptr(),
                c"org.freedesktop.systemd1.Manager".as_ptr(),
                c"GetUnit".as_ptr(),
                ptr::null_mut(),
                &mut msg.1,
                c"s".as_ptr(),
                name.as_ptr(),
            ))?;
        }
        msg.string(b'o')
    }

    fn property(
        &self,
        object: &CStr,
        interface: &CStr,
        name: &CStr,
        signature: &CStr,
    ) -> Result<Message, Failure> {
        self.remaining()?;
        let mut msg = Message(self.api, ptr::null_mut());
        // SAFETY: All inputs are live strings. sd-bus verifies the requested signature.
        unsafe {
            status((self.api.sd_bus_get_property)(
                self.bus,
                SYSTEMD.as_ptr(),
                object.as_ptr(),
                interface.as_ptr(),
                name.as_ptr(),
                ptr::null_mut(),
                &mut msg.1,
                signature.as_ptr(),
            ))?;
        }
        Ok(msg)
    }

    fn snapshot(&self, object: &CStr) -> Result<Snapshot, Failure> {
        let path = self
            .property(object, SERVICE, c"ControlGroup", c"s")?
            .string(b's')?;
        let pid = self.property(object, SERVICE, c"MainPID", c"u")?.pid()?;
        let invocation = self
            .property(object, UNIT, c"InvocationID", c"ay")?
            .invocation()?;
        Ok(Snapshot {
            path,
            pid,
            invocation,
        })
    }
}

impl Message {
    fn string(&self, kind: u8) -> Result<CString, Failure> {
        let mut value: *const c_char = ptr::null();
        // SAFETY: D-Bus strings and object paths are borrowed C pointers.
        unsafe {
            if status((self.0.sd_bus_message_read_basic)(
                self.1,
                kind as c_char,
                (&mut value as *mut *const c_char).cast(),
            ))? == 0
                || value.is_null()
            {
                return Err("Missing worker manager string".into());
            }
            Ok(CStr::from_ptr(value).to_owned())
        }
    }

    fn pid(&self) -> Result<Pid, Failure> {
        let mut value = 0u32;
        // SAFETY: D-Bus type u writes one u32.
        if unsafe {
            status((self.0.sd_bus_message_read_basic)(
                self.1,
                b'u' as c_char,
                (&mut value as *mut u32).cast(),
            ))?
        } == 0
        {
            return Err("Missing worker MainPID".into());
        }
        Pid::from_raw(value.try_into()?).ok_or_else(|| "Invalid worker MainPID".into())
    }

    fn invocation(&self) -> Result<[u8; 16], Failure> {
        let mut value = ptr::null();
        let mut len = 0;
        // SAFETY: The byte array is borrowed from this message and copied before drop.
        unsafe {
            if status((self.0.sd_bus_message_read_array)(
                self.1,
                b'y' as c_char,
                &mut value,
                &mut len,
            ))? == 0
                || len != 16
                || value.is_null()
            {
                return Err("Invalid worker InvocationID".into());
            }
            let id = value.cast::<[u8; 16]>().read();
            if id == [0; 16] {
                return Err("Missing worker InvocationID".into());
            }
            Ok(id)
        }
    }
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    path: CString,
    pid: Pid,
    invocation: [u8; 16],
}

fn alive(fd: &impl AsRawFd) -> io::Result<bool> {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll points to a single live descriptor entry and does not block.
    match unsafe { libc::poll(&mut poll, 1, 0) } {
        -1 => Err(io::Error::last_os_error()),
        0 => Ok(true),
        _ => Ok(false),
    }
}

fn group_path<'a>(path: &'a str, unit: &str) -> Result<&'a str, Failure> {
    if !path.starts_with("/user.slice/")
        || path.rsplit('/').next() != Some(unit)
        || path[1..]
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err("Invalid worker cgroup path".into());
    }
    Ok(&path[1..])
}

fn limits(root: &impl std::os::fd::AsFd, relative: &str) -> Result<(), Failure> {
    let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS;
    let dir = openat2(
        root,
        relative,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        resolve,
    )?;
    for (name, value) in [
        ("memory.max", "67108864"),
        ("memory.swap.max", "0"),
        ("pids.max", "8"),
    ] {
        let fd = openat2(
            &dir,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
            resolve,
        )?;
        let mut contents = String::new();
        File::from(fd).take(32).read_to_string(&mut contents)?;
        if contents.trim() != value {
            return Err("Echo worker cgroup limits unavailable".into());
        }
    }
    Ok(())
}

fn time_left(deadline: Instant) -> Result<std::time::Duration, Failure> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(|| "Worker manager query timed out".into())
}

type Job = Box<dyn FnOnce() + Send>;

async fn submit<T: Send + 'static>(
    deadline: Instant,
    work: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    static SLOT: Semaphore = Semaphore::const_new(1);
    static LANE: OnceLock<Option<mpsc::SyncSender<Job>>> = OnceLock::new();
    let slot: SemaphorePermit<'static> =
        tokio::time::timeout_at(deadline.into(), SLOT.acquire()).await??;
    time_left(deadline)?;
    let lane = LANE
        .get_or_init(|| {
            let (send, receive) = mpsc::sync_channel::<Job>(1);
            // A blocked sd-bus call must not keep a Tokio runtime alive at shutdown.
            std::thread::Builder::new()
                .name("byte-manager".into())
                .spawn(move || {
                    while let Ok(job) = receive.recv() {
                        job();
                    }
                })
                .ok()?;
            Some(send)
        })
        .as_ref()
        .ok_or("Worker manager thread unavailable")?;
    let (reply, result) = oneshot::channel();
    lane.try_send(Box::new(move || {
        let value = time_left(deadline).and_then(|_| work());
        drop(slot);
        let _ = reply.send(value);
    }))
    .map_err(|_| "Worker manager thread unavailable")?;
    tokio::time::timeout_at(deadline.into(), result).await??
}

pub(super) async fn check(unit: &str, deadline: Instant) -> Result<(), Failure> {
    let unit = unit.to_owned();
    submit(deadline, move || check_once(&unit, deadline)).await
}

fn check_once(unit: &str, deadline: Instant) -> Result<(), Failure> {
    let connection = Connection::connect(deadline)?;
    check_unit(&connection, unit)
}

fn check_unit(connection: &Connection, unit: &str) -> Result<(), Failure> {
    connection.authenticate()?;
    let object = connection.unit(&CString::new(unit)?)?;
    let snapshot = connection.snapshot(&object)?;
    let pidfd = pidfd_open(snapshot.pid, PidfdFlags::empty())?;
    let path = snapshot.path.to_str()?;
    let relative = group_path(path, unit)?;
    let root = open(
        CGROUP_ROOT,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    limits(&root, relative)?;
    let membership = fs::read_to_string(format!("/proc/{}/cgroup", snapshot.pid.as_raw_pid()))?;
    if membership.trim_end() != format!("0::{path}")
        || connection.snapshot(&object)? != snapshot
        || !alive(&pidfd)?
    {
        return Err("Worker unit identity changed".into());
    }
    connection.remaining()?;
    Ok(())
}

#[cfg(all(test, byte_local_tests))]
#[path = "../../tests/unit/worker_manager.rs"]
mod tests;

pub(super) async fn supervisor(
    unit: String,
    pid: String,
    invocation: String,
    deadline: Instant,
) -> Result<String, Failure> {
    submit(deadline, move || {
        let connection = Connection::connect(deadline)?;
        connection.authenticate()?;
        let object = connection.unit(&CString::new(unit.as_str())?)?;
        let current = connection.snapshot(&object)?;
        let path = current.path.to_str()?;
        group_path(path, &unit)?;
        if current.pid.as_raw_pid().to_string() != pid
            || format!("{:032x}", u128::from_be_bytes(current.invocation)) != invocation
            || connection.snapshot(&object)? != current
        {
            return Err("worker supervisor identity changed".into());
        }
        connection.remaining()?;
        Ok(path.to_owned())
    })
    .await
}
