# Byte

Byte is a Rust workspace for processing Telegram commands. The `offline` and
`run` commands use a simulated transport. Only the explicit account commands
below connect to Telegram.

## Run

Byte uses Rust edition 2024. The workspace and echo example were verified
with stable Rust 1.101.0. Building bundled SQLite requires a C compiler.
HTTPS uses native TLS and requires OpenSSL development files on Linux.
Run `cargo fetch --locked` once before building offline.

```sh
cargo run --locked --offline -p byte -- offline .ping
# pong
```

Pass the entire message as one argument. In the stateless offline preview, `.ping`,
`.help` and `.version` return a connectivity check, the command list and
the application version. Other messages produce no output.

## Install a Linux build

### Ubuntu 24.04 x86-64

Use the build linked against OpenSSL 3. If you have the verified
`Byte-Ubuntu-24.04.run` installer, run it as your regular login user
from an interactive SSH terminal with a systemd user manager.

```sh
bash ./Byte-Ubuntu-24.04.run
"$HOME/.local/bin/byte" login --qr
```

The installer checks the embedded binary, installs Bubblewrap through
apt if missing and runs the sandbox check. On hosts restricting user
namespaces it may ask for administrator approval to install a dedicated
root-owned Bubblewrap copy and its AppArmor profile. The profile grants
user namespace creation to that copy. Anyone in the account's private
group can run it. The system Bubblewrap profile and global sysctl stay
unchanged. Keep the dedicated copy updated when Bubblewrap changes.
The installer refuses to overwrite a different binary or sandbox.
It initializes a new profile and leaves existing databases in place.
Review the upgrade steps below for an existing installation.

### Manual installation

The tested target is x86-64 Linux with glibc. A prebuilt host with embedded
web assets needs no Rust, Node.js or Python at runtime. Check the build's
library list against the target, including the OpenSSL major version.
Install system CA certificates. Signed modules also need a user systemd
manager, cgroup v2 with memory and task limits, user namespaces, Bubblewrap
and the paths listed under Worker isolation.

Before running a candidate, obtain the expected Ed25519 public key from a
trusted channel. Compare its fingerprint independently. A public key in
the same download alone cannot authenticate its origin. With OpenSSL 3+
and GNU coreutils, run these checks inside the unpacked directory.

```sh
set -eu
openssl pkeyutl -verify -pubin -inkey release.pub -rawin \
  -in SHA256SUMS -sigfile SHA256SUMS.sig
sha256sum --strict -c SHA256SUMS
ldd ./byte
```

Resolve any missing libraries before continuing. For a first installation
under your own account, use a private terminal and run

```sh
umask 077
install -Dm755 ./byte "$HOME/.local/bin/byte"
export PATH="$HOME/.local/bin:$PATH"
byte init
byte doctor --details
byte doctor --worker --details
byte offline .ping
```

Choose one sign-in method in the Telegram account section. Once
`byte status` confirms authorization, `byte listen` accepts live commands.
Use `byte run` to test installed Wasm modules with local stdin. To enable
an installed module for Saved Messages, grant it live access separately.

### Optional user service

Use the same account and XDG directories as the interactive login.
Stop any foreground listener first. Place this unit in
`~/.config/systemd/user/byte.service`. It runs only the Telegram listener.

```ini
[Unit]
Description=Byte Telegram listener
StartLimitIntervalSec=300
StartLimitBurst=3

[Service]
Type=exec
UMask=0077
ExecStartPre=%h/.local/bin/byte doctor
ExecStart=%h/.local/bin/byte listen
Restart=on-failure
RestartSec=15
TimeoutStopSec=90

[Install]
WantedBy=default.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now byte.service
systemctl --user status byte.service
```

This enables startup with the user manager. The manager may stop at logout.
To stop the listener and remove automatic startup, run
`systemctl --user disable --now byte.service`. Keep credentials out of
service files. Run login, logout and database maintenance interactively
with the listener stopped.

### Upgrade and recovery

1. Stop the listener, helper, Mini App and local runners. Wait for in-flight
   operations to settle. Record the queue status with `byte queue`. Preserve
   the previous executable, the configuration and the session key separately.
2. With the **old** executable, make a standalone snapshot and rehearse
   recovery in a fresh directory. This includes installed modules, pins,
   grants, queued deliveries, workflows and the encrypted authorization.

   ```sh
   set -eu
   umask 077
   data="${XDG_DATA_HOME:-$HOME/.local/share}/byte"
   drill=$(mktemp -d "$HOME/byte-recovery.XXXXXXXX")
   byte backup "$data" "$drill/before"
   byte restore "$drill/before" "$drill/check"
   byte doctor "$drill/check"
   ```

3. Verify the new file and signature. With traffic still stopped, run
   `./byte init`, `./byte doctor --details`, `./byte doctor --worker --details`
   and `./byte queue`. Check the migration status and compare the queue.
   Install the verified file and restart only the services you used.
4. If checks fail **before traffic resumes**, preserve the failed data
   directory. Use the previous executable to restore the previous snapshot
   into an empty directory on the same filesystem. Check it with the old
   doctor, restore the matching configuration and key, and switch the data
   directory and executable back while all writers are stopped.
5. **After new writes**, take a fresh backup and fix forward or reconcile
   the new records first. Reverting the old snapshot can discard accepted
   events or replay effects. Inspect uncertain deliveries before retrying.
   Never run two instances with the same Telegram authorization.

### Compatibility and changes

| Guest ABI | Entry point | Available capabilities |
| --- | --- | --- |
| 1 | `offline --echo` | Local example with no imports |
| 2 | Signed package in `run` | Reply and approved record access |
| 3 | Signed package in `run`, developer trial or explicitly enabled in `listen` | Broker calls with explicit rights. Live access is limited to Saved Messages media and private helper buttons. |

**0.1.0, unreleased.** The workspace includes Telegram sign-in and Saved
Messages commands, isolated signed modules, SQLite recovery, the optional
helper and two embedded web interfaces. Database schema 12 adds live module
grants, queues and wait state. The current limits include 64 publisher bindings and
8 MiB per media transfer. The 1 GiB experiment used a separate build.
HTTP trials require explicit approval for one origin and guest digest.

**Security reports.** Use the repository's private vulnerability reporting
form if available. Otherwise request a private contact from the maintainer
before sharing details. Provide the affected version, platform, impact and
a minimal synthetic reproduction. Never post credentials, session files,
QR codes, message history or database snapshots in an issue.

## Local echo example

With the `wasm32-unknown-unknown` standard library installed for your Rust
toolchain, build the separate guest and invoke it from the workspace:

```sh
cargo build --manifest-path modules/examples/echo/Cargo.toml --locked --release --target wasm32-unknown-unknown
cargo run --locked -p byte -- offline --echo '.echo Hello Byte'
# Hello Byte
```

On Arch Linux with `rust-src` and `wasm-ld` and no prebuilt target standard
library, build the guest standard library from source:

```sh
RUSTC_BOOTSTRAP=1 CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_LINKER=wasm-ld \
  cargo --config /usr/lib/rustlib/src/rust/library/.cargo/config.toml \
  -Zbuild-std=std,panic_abort build --manifest-path modules/examples/echo/Cargo.toml \
  --locked --release --target wasm32-unknown-unknown
```

The `--echo` preview looks for the release artifact at its default Cargo
target path relative to the current working directory. Run it from a trusted
workspace root. Use controlled artifacts
from a checkout you trust. If the artifact is missing,
`.echo` produces no output. Built-in preview commands such as `.ping`
still work. The preview uses synthetic input and writes any reply to stdout.

### Worker isolation

On Linux x86-64, echo launches a fresh instance of the same executable as
`byte worker`, under a user systemd service and Bubblewrap. Run
`byte doctor --worker` to exercise the sandbox and verify the live cgroup
limits. The storage forms of `doctor` still check the profile. The sandbox
uses the user manager under `/run/user/<uid>`, cgroup v2 with memory and PID
controllers, user namespaces, and the Arch Linux glibc loader layout.

The worker uses UID and GID 65534 inside its user namespace, no capabilities,
an isolated network namespace with at most loopback, and a read-only root.
Byte and its runtime libraries are the only host mounts. Standard input
and output carry one bounded request and response. Standard error goes to a
sink. The worker checks its identity, limits, environment and extra
descriptors before accepting input. The systemd service enforces 64 MiB of
memory, zero swap, eight tasks, 64 descriptors, disabled core dumps and a
three-second lifetime. The host applies a four-second IPC deadline and
rejects output from a failed process. Failure ends that invocation. Three
consecutive failures quarantine echo for the life of that host process.
With no message argument, `byte offline --echo` reads UTF-8 lines from
standard input until EOF and never opens a profile. Lines may contain up
to 2,056 bytes, including any LF or CRLF ending. Invalid UTF-8 or an
overlong line ends the stream. Invocation failures are reported to
standard error and processing continues. A quarantined echo stays
disabled in that stream, and built-ins such as `.ping` remain available.
The stream exits unsuccessfully if any request failed. The single-message
form still processes one request and exits.

Absence of the required isolation disables guest execution. The worker
cannot open the profile, access Telegram or reach the host network. Built-in
offline commands still work. The Arch loader layout includes read-only mounts
for the executable, glibc, OpenSSL and their runtime libraries.

The guest receives the UTF-8 argument tail after `.echo `, or an empty
string for `.echo`. The SDK exposes it as `Context::args()`. The handler
can stage one reply with `Context::reply()` and return a `Result`. A failed
invocation discards the reply. `MockCtx::run` runs the same handler natively.
Use `byte_sdk::module!("echo", echo)` to embed the generated manifest and
export the ABI.

### Echo ABI v1

The ABI version is independent of the SDK package version. The custom
section `byte.manifest` occurs once and contains little-endian `u16` version
1 followed by the four ASCII bytes `echo`. The guest may export helpers,
but the host uses only linear memory `memory` and these entry points:

| Export | Contract |
| --- | --- |
| `byte_buffer() -> i32` | Offset of the guest-owned 2,052-byte buffer |
| `byte_invoke(i32) -> i32` | Takes the request frame size and returns the reply frame size, 0 for no reply, -1 for an invalid frame or -2 for handler failure |

Each frame is a little-endian `u16` ABI version, a little-endian `u16` UTF-8
byte count and exactly that many text bytes, up to 2,048. The format is flat.
The host validates the buffer bounds, writes the request, invokes the guest
once and copies any valid reply before releasing the instance and its
buffer. Imports and start functions are forbidden. Execution uses Wasmi
with fuel, memory, stack and compilation limits.

### Host broker

The host binds echo to its synthetic account, invocation and original chat.
An explicit one-use grant allows the broker to stage the reply for that chat.
ABI v1 guests have no host imports. The host broker controls access to KV and
HTTPS. Their permissions are default-deny and scoped to the
host-provided module, account, chat, event and resource. Replacing a grant
invalidates the previous generation. Each attempt spends quota, and reading
or retrying an HTTPS result requires its original live grant. Each HTTPS
grant can deliver a cumulative 64 KiB of result bodies. This byte budget
is separate from the attempt quota, so the final permitted attempt can
still deliver its result. An exhausted byte budget blocks new requests
and retries. KV is bounded
and in memory for the lifetime of the broker. Its keys are scoped to the
module and account.

HTTPS supports GET to an explicitly approved DNS name and port. It resolves
each hop, rejects DNS answers containing internal or special-use addresses,
pins the connection to one vetted address and checks the connected peer.
It uses native certificate and hostname verification, disables proxies
and validates up to three same-origin redirects. The broker allows at most
four concurrent requests, sets a two-second connect timeout and an
eight-second overall deadline, and accepts at most 64 KiB of uncompressed
response body. It rejects encoded responses. A host-supplied Authorization
value is used only for the exact approved initial URL. Redirects carry no
Authorization value. Revocation cancels work still in progress and denies
result access. An already transmitted request can have effects at its
destination.

Combining private KV reads and outbound HTTPS grants can disclose private
data to the approved external destination. The broker warns when it issues
those grants to the same module and account.

## Develop a module locally

Build Byte from the source checkout and keep that checkout available to the
guest project. The SDK is private to the workspace. The generated project
depends on the matching SDK version through a relative Cargo path. Use the
same source revision for the host and SDK while developing.

From the Byte checkout, with the sandbox requirements above and the
`wasm32-unknown-unknown` target standard library installed:

```sh
cargo build --locked --offline -p byte
byte_checkout="$PWD"
byte="$byte_checkout/target/debug/byte"
author_dir="$(mktemp -d)"
cd "$author_dir"
"$byte" module new jot jot "$byte_checkout"
cd jot
cargo generate-lockfile --offline
cargo run --locked --offline --example mock
cargo build --locked --offline --release --target wasm32-unknown-unknown

wasm=target/wasm32-unknown-unknown/release/guest.wasm
"$byte" module check jot "$wasm"
"$byte" module try jot "$wasm" record.read,record.write 'Hello Byte' ''
# Hello Byte
# Hello Byte
```

On Arch Linux without a prebuilt Wasm standard library, the
`rust-src` and `wasm-ld` command under “Local echo example” also works
from the generated directory. Omit the echo-specific `--manifest-path`.

`module new` requires a destination directory that does not exist. The
generated ABI v3 handler echoes and saves a nonempty argument, and uses an
empty argument to read the note. The native `advanced::MockCtx` runs the
same handler and returns a reply and proposed record replacement. Its
host calls return permission denied.

`module check` verifies the named ABI v3 manifest and worker entry points.
`module try` processes the given argument strings in order through the
isolated worker. Byte signs a temporary package in memory and verifies it
through the regular package admission path. The trial uses a disposable
database and synthetic account. Each argument runs in a fresh guest
instance. The record carries over within that command only, with
`record.read` and `record.write` granted explicitly. For example,
`byte module try jot "$wasm" none 'Hello Byte'` fails because it requests
a record write without the grant. Specify `none` or comma-separated
permission names. The developer command accepts ABI v3 Wasm and does not
produce a distributable signed package.

`module try` exercises short operations and single-process record
changes. Use the signed-module host described below for workflows that
wake later or survive a restart. The guest SDK exposes timers, workflow
events and bounded synthetic history and media operations. A separate trial
option below grants one HTTPS GET to an approved origin. The helper's Telegram
buttons are unavailable to guests. The SDK can pull synthetic media bytes using
the separately approved `media.read` right.

### Parallel timers and completion order

Create a separate guest from the external author directory.

```sh
"$byte" module new timers timers "$byte_checkout"
cd timers
```

Replace `src/lib.rs` with this handler. It starts both timers before waiting
and removes each completed handle before asking for the next result. The
completion index refers to the current pending list.

```rust
use byte_sdk::advanced::{Context, Error, host_abi};

pub fn handle(ctx: &mut Context<'_>) -> Result<(), Error> {
    let slow = ctx.start_timer(150, b"slow")?;
    let fast = ctx.start_timer(5, b"fast")?;
    let mut pending = vec![slow, fast];
    let mut order = Vec::new();

    while !pending.is_empty() {
        let item = ctx
            .next_completed(&pending, 250)?
            .ok_or(Error(host_abi::PENDING))?;
        pending.remove(item.index);
        let payload = item.result?;
        order.push(String::from_utf8(payload).map_err(|_| Error(host_abi::INVALID))?);
    }

    ctx.reply(&order.join(" then "));
    Ok(())
}

byte_sdk::advanced_module!("timers", handle);
```

The generated native mock covers the note template. After replacing the
handler, rebuild the Wasm and use the worker for the timer example.

```sh
cargo generate-lockfile --offline
cargo build --locked --offline --release --target wasm32-unknown-unknown
wasm=target/wasm32-unknown-unknown/release/guest.wasm
"$byte" module check timers "$wasm"
"$byte" module try timers "$wasm" operations ''
# fast then slow
"$byte" module try timers "$wasm" none ''
# Fails because starting a timer requires operations.
```

### HTTPS GET in one trial

From the external author directory, create a guest for the HTTPS example.

```sh
"$byte" module new httpsdemo httpsdemo "$byte_checkout"
cd httpsdemo
```

Replace `src/lib.rs` with this handler. It replies with the response byte
count. Prefix the URL with `twice ` to check the attempt limit.

```rust
use byte_sdk::advanced::{Context, Error, host_abi};

pub fn handle(ctx: &mut Context<'_>) -> Result<(), Error> {
    let args = ctx.args();
    let second = args.strip_prefix("twice ");
    let url = second.unwrap_or(args);
    match ctx.https_get(url) {
        Ok(body) => {
            if second.is_some() {
                match ctx.https_get(url) {
                    Err(Error(host_abi::LIMIT)) => {}
                    Err(error) => return Err(error),
                    Ok(_) => return Err(Error(host_abi::FAILED)),
                }
            }
            ctx.reply(&format!("Received {} bytes", body.len()));
        }
        Err(Error(host_abi::DENIED)) => ctx.reply("HTTPS denied"),
        Err(Error(host_abi::LIMIT)) => ctx.reply("HTTPS limit exceeded"),
        Err(error) => return Err(error),
    }
    Ok(())
}

byte_sdk::advanced_module!("httpsdemo", handle);
```

```sh
cargo generate-lockfile --offline
cargo build --locked --offline --release --target wasm32-unknown-unknown
wasm=target/wasm32-unknown-unknown/release/guest.wasm
"$byte" module check httpsdemo "$wasm"
"$byte" module try httpsdemo "$wasm" none 'https://example.com/'
# HTTPS denied

sha="$(sha256sum "$wasm" | cut -d ' ' -f 1)"
# Sends a live request to example.com. Review the guest before granting access.
"$byte" module try --allow-https https://example.com "$sha" \
    httpsdemo "$wasm" none 'https://example.com/'
```

The grant covers a single argument invocation and the exact Wasm bytes
identified by the lowercase SHA-256. The origin is an HTTPS DNS name and
port, with 443 as the default. The URL supplied by the guest can contain a
path and query at that origin. The guest can send its arguments or other data
it can read to that destination. Byte supplies no credentials and gives the
guest no direct socket access. The grant is discarded when the trial ends
and is unavailable to installed modules.

The broker applies the DNS, address, TLS and redirect checks described
above. The trial allows one attempt with a two-second grant lifetime.
A different origin is denied before DNS resolution. The guest receives a
complete response body of at most 4,095 bytes. A larger body within the
broker's 64 KiB limit returns `LIMIT`. A broker response error returns
`FAILED`. The usual 2,048-byte limit for guest text replies still applies.

### Reminder, dialog and button across restarts

Return to the external author directory and create the workflow guest.

```sh
"$byte" module new agenda agenda "$byte_checkout"
cd agenda
```

Replace `src/lib.rs` with the following code. An ordinary invocation
schedules a step. An invocation with no arguments checks for a workflow
event and handles the outcome.

```rust
use byte_sdk::advanced::{Context, Error, WorkflowKind, host_abi};

pub fn handle(ctx: &mut Context<'_>) -> Result<(), Error> {
    let scheduled = match ctx.args() {
        "remind" => ctx.reminder(2_000, "Review the notes"),
        "ask" => ctx.bot_dialog(8_000, "Approve the plan?"),
        "button" => ctx.button(60_000, "Approve the plan?", "Approve"),
        "button-short" => ctx.button(2_000, "Approve the plan?", "Approve"),
        "" => {
            if let Some(event) = ctx.event()? {
                match event.kind {
                    WorkflowKind::Reminder | WorkflowKind::Response => {
                        ctx.reply(&event.body);
                    }
                    WorkflowKind::Timeout => ctx.reply("The request timed out."),
                }
            }
            return Ok(());
        }
        _ => {
            ctx.reply("Use remind, ask or button.");
            return Ok(());
        }
    };
    match scheduled {
        Ok(()) => ctx.reply("Scheduled."),
        Err(Error(host_abi::DENIED)) => ctx.reply("Workflow permission denied."),
        Err(error) => return Err(error),
    }
    Ok(())
}

byte_sdk::advanced_module!("agenda", handle);
```

Use the same Cargo steps as for the timers and set `wasm` to the new
`guest.wasm`. Run `"$byte" module check agenda "$wasm"`. Then run the
following block from the new guest directory with Python 3 and OpenSSL
installed. It generates an ephemeral publisher key and two test packages
with the same guest. The first requests no rights. The second requests
`workflow`. The script deletes the private key when it exits and prints the
commands with the generated public key and package digests.

```sh
python3 - "$wasm" <<'PY'
import hashlib
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

name = b"agenda"
wasm = Path(sys.argv[1]).read_bytes()
with tempfile.TemporaryDirectory() as work:
    private = Path(work) / "publisher.pem"
    source = Path(work) / "unsigned.bmod"
    subprocess.run(["openssl", "genpkey", "-algorithm", "Ed25519", "-out", private], check=True)
    public = subprocess.check_output(["openssl", "pkey", "-in", private, "-pubout", "-outform", "DER"])
    prefix = bytes.fromhex("302a300506032b6570032100")
    if len(public) != len(prefix) + 32 or not public.startswith(prefix):
        raise SystemExit("Unexpected Ed25519 public key format")
    for filename, version, rights in [("agenda-denied.bmod", 1, 0), ("agenda.bmod", 2, 8)]:
        header = b"BYTEMOD1" + struct.pack("<HHIBB", 3, 1, version, rights, len(name))
        signed = header + name + public[len(prefix):] + wasm
        source.write_bytes(signed)
        signature = subprocess.check_output([
            "openssl", "pkeyutl", "-sign", "-rawin", "-inkey", private, "-in", source,
        ])
        if len(signature) != 64:
            raise SystemExit("Unexpected Ed25519 signature length")
        package = signed + signature
        with Path(filename).open("xb") as file:
            file.write(package)
        if version == 1:
            print(f":module trust agenda {public[len(prefix):].hex()}")
        print(f":module stage {filename}")
        print(f":module activate agenda {hashlib.sha256(package).hexdigest()}")
PY
```

Start Byte against a fresh synthetic profile. Keep this shell and its XDG
settings for every restart below.

```sh
scratch="$(mktemp -d)"
export XDG_CONFIG_HOME="$scratch/config" XDG_DATA_HOME="$scratch/data"
export XDG_CACHE_HOME="$scratch/cache" XDG_STATE_HOME="$scratch/state"
"$byte" init
"$byte" run
```

1. Paste the printed trust command and the first stage and activate commands.
   Enter `.agenda remind`, `.agenda ask` and `.agenda button`. Each prints
   `[module agenda] Workflow permission denied.`
2. Paste the second stage and activate commands after reviewing the requested
   `+workflow` permission. Enter `.agenda remind`. Once you see
   `[module agenda] Scheduled.`, close stdin with Ctrl+D and run `"$byte" run`
   again. Keep stdin open. Byte prints `[module agenda] Review the notes` once,
   even if the deadline passed before startup.
3. Enter `.agenda ask`. Byte prints `[dialog ID] Approve the plan?`. Before
   eight seconds elapse, send `:dialog ID approved` with the printed ID.
   Byte prints `[module agenda] approved` once. Resubmit the same response
   and expect no output.
4. Enter `.agenda ask` again, close stdin after the new prompt and reopen
   `"$byte" run` with the same XDG directories. Leave stdin open and wait for
   `[module agenda] The request timed out.` Byte shows a single prompt across
   both runs and ignores late responses for that ID.
5. Enter `.agenda button`. Byte prints `[button ID]` followed by a JSON
   object with `label` and `prompt`. Restart Byte using the same profile.
   Within 60 seconds of scheduling, enter `:press ID` with that ID.
   Byte prints `[module agenda] Approve` once. A repeated press is silent.
   Enter `.agenda button-short` and wait for the timeout to try expiry.

Prompts, button presses, text responses and timeouts in this example use the
local stdin/stdout workflow host. Restarting creates a new Wasm invocation
for the saved result.
Short timers use in-memory handles with a separate lifetime.

### Pull synthetic media in chunks

Create a `reader` guest with `"$byte" module new reader reader "$byte_checkout"`.
In that project, replace `src/lib.rs` with the following code and build
`guest.wasm` using the same Cargo steps as above.

```rust
use byte_sdk::advanced::{Context, Error, host_abi};

pub fn handle(ctx: &mut Context<'_>) -> Result<(), Error> {
    let (id, stop_early) = match ctx.args().strip_prefix("stop ") {
        Some(id) => (id, true),
        None => (ctx.args(), false),
    };
    let id = id.parse().map_err(|_| Error(host_abi::INVALID))?;
    match ctx.open_media(id) {
        Ok(()) => {}
        Err(Error(host_abi::DENIED)) => {
            ctx.reply("Media read denied.");
            return Ok(());
        }
        Err(error) => return Err(error),
    }

    let mut summaries = Vec::new();
    while let Some(chunk) = ctx.next_media_chunk()? {
        if stop_early {
            return Err(Error(host_abi::FAILED));
        }
        let text = std::str::from_utf8(&chunk).map_err(|_| Error(host_abi::INVALID))?;
        let first = text.chars().next().ok_or(Error(host_abi::FAILED))?;
        summaries.push(format!("{first}:{}", chunk.len()));
    }
    if ctx.next_media_chunk()?.is_some() {
        return Err(Error(host_abi::FAILED));
    }
    ctx.reply(&format!("{} | EOF", summaries.join(", ")));
    Ok(())
}

byte_sdk::advanced_module!("reader", handle);
```

This example summarizes ASCII fixtures. Compute over raw bytes when UTF-8
characters may cross a chunk boundary.

Use the Python signing block in “Reminder and dialog across restarts” with
`name = b"reader"`, `("reader-copy.bmod", 1, 64)` and
`("reader.bmod", 2, 128)`. Change `agenda` to `reader` in the printed
commands. Start a fresh temporary profile as shown in that section. Paste
the trust command and the first stage and activate commands to approve
`media.copy`, then use these shell commands to build a synthetic stdin line:

```sh
python3 -c 'print(":history media " + "A" * 256 + "B" * 256 + "C" * 17)'
```

Paste the generated line into `byte run` and use the ID it prints.
With only `media.copy`, `.reader ID` prints
`[module reader] Media read denied.` Stage and activate the second package
in that same process after reviewing `-media.copy +media.read`.
Now `.reader ID` prints `[module reader] A:256, B:256, C:17 | EOF`.
`.reader stop ID` fails after the first chunk. Run `.reader ID` again
to read the item from the beginning with a fresh invocation.

## Signed local modules

Run `byte init` to prepare the profile, then enter commands in the same
`byte run` process. `:module help` shows the available controls. Local
module commands use the configured command prefix. For example, a module
named `notes` registers `.notes` with the default prefix. The built-in
`.note` keeps its own storage. Installed modules run only on simulated
stdin input. Telegram commands and stateless `offline` never load them.

```text
:module trust notes PUBLIC_KEY_HEX
:module stage /path/to/notes.bmod
:module activate notes PACKAGE_SHA256
:module status notes
.notes example
```

Obtain the publisher's 64-digit raw Ed25519 public key through a trusted
channel before pinning it. Each module name has one permanent publisher pin
per profile, with at most 64 pins. A publisher may be pinned to several
names. `:module revoke PUBLIC_KEY_HEX` permanently blocks that key across its
pins in the current profile. Revoked code cannot run, activate, re-enable or
roll back.

Staging verifies the signed manifest and publisher, then checks the WASM
in the worker. It prints a permission diff with `+` for new, `-` for removed
and `=` for retained permissions, plus a SHA-256 digest of the staged file.
Activation explicitly approves the exact digest and the complete displayed
permission set. A signature and a pin alone grant no permissions. Use
`:module reject NAME PACKAGE_SHA256` to discard the proposed package. The
previously active package and its permissions continue to apply until
activation succeeds.

Each successful update requires a higher version and the same state schema.
Activation commits the package, its granted permissions and a snapshot of
the previous package and record in one SQLite transaction. A failed
activation leaves the staged package available for retry. The following
controls operate on the same live profile:

| Control | Effect |
| --- | --- |
| `:module rollback NAME` | Restores the previous package, permissions and record as of the update. Consumes the rollback snapshot, clears staged code and discards record changes made since the update. |
| `:module disable NAME` / `:module enable NAME` | Stops or resumes routing while retaining the package, permissions, record and rollback snapshot. Updates preserve a disabled module's disabled status. |
| `:module remove NAME` | Removes active, staged and rollback packages and their permissions. Reinstalling with the same publisher and schema can reuse the saved record. |
| `:module purge NAME` | Deletes the packages, permissions and record from the live profile. The publisher pin and revocation remain in force. |

Calls and controls are serialized in `byte run`. An earlier call finishes
within the worker deadline before a later control is processed. Guest traps,
rejected effects and worker failures discard the reply and any requested
write. After three consecutive invocation failures of an active package,
`run` quarantines that package for the process. A successful call resets
its failure count. Oversized arguments do not count as a failure. Other
modules, built-ins and an updated package remain available. The worker runs
without a SQLite transaction. ABI v3 can leave host operations or durable
workflow steps behind when the worker exits. A permitted record replacement and its stdin cursor
commit together before the reply is printed. The host prefixes every guest
reply with `[module NAME]`.

On supported Linux x86-64 systems, Byte can reuse a compiled module in a
separate worker template. Each invocation gets its own process, an empty
Wasmi Store and a fresh cgroup with the same 64 MiB, zero-swap and eight-task
limits. The supervisor caches up to two templates, each with a separate
8 MiB and four-task limit. It evicts the least recently used template at
capacity and removes idle templates after five seconds. The cache keeps
compiled code only. It also checks the approved package, module generation
and current authorization before reusing a template.

The cache requires cgroup v2 delegation, pidfs, PIDFD credential passing,
seccomp and Bubblewrap descriptor mounts. When its supervisor cannot start,
Byte uses the one-use worker for the session. A failure during an invocation
discards its output. Byte does not retry it on another worker. Sandboxes
for different templates have separate namespaces. An invocation shares
its template's namespaces and uses a stricter syscall filter, a separate
address space and independent resource limits. Staging and
`byte doctor --worker` use the one-use worker.

Packages, records, permissions and publisher trust are part of SQLite
backup and restore. Restoring a snapshot also restores the trust decisions
and rollback snapshot captured at backup time. Purging affects the live
profile, and existing backups can still contain the deleted data. ABI v2
supports one UTF-8 record per module in the local stdin profile. State
schema changes require a fresh record after purge. Module records are
stored as unencrypted text.

### Package format

A package is a single binary file with the following fields in order. All
integers are unsigned and little-endian.

| Field | Bytes | Value |
| --- | ---: | --- |
| Magic | 8 | ASCII `BYTEMOD1` |
| ABI | 2 | 2 or 3 |
| State schema | 2 | Nonzero compatibility number |
| Version | 4 | Nonzero package revision |
| Permissions | 1 | Bits 0 and 1 request `record.read` and `record.write`. ABI v3 also uses bits 2–7 for `operations`, `workflow`, `history`, `tl`, `media.copy` and `media.read`, respectively. In ABI v2, unused bits must be zero. |
| Name length | 1 | 1–32 bytes |
| Name | Variable | Lowercase ASCII, starting with a letter, followed by letters, digits or hyphens. Core names and `echo` are reserved. |
| Publisher | 32 | Raw Ed25519 public key |
| WASM | Variable | 1–262,144 bytes, ending 64 bytes before EOF |
| Signature | 64 | Raw Ed25519 signature over every preceding byte, verified with OpenSSL |

The maximum package size is 262,290 bytes. The exact WASM must contain one
`byte.manifest` custom section holding the little-endian ABI number and the
manifest's exact name bytes. Start functions are forbidden. ABI v2 has
no imports. ABI v3 may import only `byte.exchange(i32, i32) -> i32`.
The worker checks the WASM and export types before calling guest functions.
It uses the same isolation, fuel and memory limits as echo.

The exports are `memory` (32-bit linear memory), `byte_buffer() -> i32` and
`byte_invoke(i32) -> i32`. The buffer must have room for 4,102 bytes. The
input is the byte size of a frame consisting of u16 version 2, two u16 field
lengths, then the two UTF-8 fields in order. Both package ABIs use this
frame. Each field is at most 2,048 bytes. Input fields are the argument tail and the current record. The
record field is empty when there is no record or the package lacks
`record.read`. Result 0 means no reply or operation, -1 rejects the input
frame, -2 signals handler failure, and a positive result is the byte size
of the result frame in the same buffer. Its fields are a reply and an
optional nonempty replacement record. Control characters, Unicode line
separators and bidirectional controls in either result field reject the
whole result. A write requires `record.write`. An empty field
skips the corresponding reply or write. The host chooses the record owner
and handles storage.

### ABI v3 operations and workflows

Use `byte_sdk::advanced_module!` for ABI v3. Its handler takes
`byte_sdk::advanced::Context`. The worker accepts up to 32 host calls per
invocation. Each call uses a separate 4,096-byte buffer and the existing
worker time, fuel and memory limits. The host checks approved permissions
and the current installed generation.

`start_timer` runs a volatile host operation for up to one second and
returns an opaque handle. Use `wait` for one handle, `join` for results in
input order, `wait_any` or `next_completed` for the earliest completion,
and `cancel` for one or more handles. Each wait is capped at 250 ms.
A join can return success, failure and pending entries together. Reading a
completed result consumes it. Pending entries can be polled again. The
broker reserves slots and payload bytes before launching work, with up to
eight operations and 16 KiB per module and account, and 32 operations and
64 KiB total. Timer results can carry up to 480 bytes and expire 30 seconds
after start. Handles are scoped to the module, account, chat and installed
generation. They become invalid when `byte run` exits.

`reminder` and `bot_dialog` schedule a durable step in SQLite schema 9.
For reminders, dialogs and buttons, pass a delay of 1 to 2,592,000,000 ms
(30 days) and a message of 1 to 2,048 UTF-8 bytes without control characters.
Run `byte init` on an existing profile to upgrade it before staging ABI v3.
A successful invocation may schedule one step, with at most eight pending
steps per module and account and 128 per profile. Its record update, stdin
position and new step commit together. During the wait there is no guest
instance. The scheduler can wake without another stdin line and starts a
new worker. At wake, the SDK exposes a reminder, response or timeout through
`Context::event()`. Disable, remove, purge, replacement, rollback and
publisher revocation discard pending work for the affected installed
generation. Enabling or rolling back code starts a new generation.

The simulated dialog prompt is printed as `[dialog ID] BODY`. Submit a
response as `:dialog ID TEXT` in the same profile. The matching response
and deadline compete for a single transition. An expired or previously
handled response has no effect. If the process stops after claiming a prompt
and before confirming its output, the prompt is treated as uncertain and
will never be sent again automatically. A matching response can still
resolve it before the deadline. Committed outcomes survive restart. Guest
replies to stdout can be lost when a process stops after committing the
step and before printing it.

`button` also requires the `workflow` right and SQLite schema 11. Run
`byte init` to upgrade an existing synthetic profile. Each step carries
one button with a label of up to 64 UTF-8 bytes and a prompt of up to
2,048 UTF-8 bytes. The local host binds the press to the emitted ID, the
synthetic account and chat, and the active module generation. The guest
receives a `Response` event with the saved label, or a `Timeout` event
with the prompt. `:dialog` accepts text dialogs only. A button can be
pressed after its output has been confirmed and before its deadline.
If output was interrupted, the button expires without being reissued.

### ABI v3 history and media

In `byte run`, `:history text TEXT` and `:history media TEXT` insert
synthetic history records. The media form uses the UTF-8 bytes as the
synthetic payload. History retains the last 64 records in memory. SDK
history reads return up to eight records with host-side text or media
filtering. The separately granted `tl` permission admits only the
canonical layer 233 `messages.getHistory` constructor with
`inputPeerSelf`, a nonnegative offset ID and a limit of 1–8. Other fields
must be zero. The host validates the complete TL object and applies the
same typed history path.

With `media.copy`, the guest can copy a synthetic media record or spool its
bytes through a bounded host transfer and receive the byte count. The
spool uses one chunk of up to 4 KiB at a time and an anonymous temporary file
that closes on completion, transfer error or cancellation. The trusted
Telegram adapter supports Saved Messages photo and document copy using
Telegram's existing media reference, and download up to 8 MiB. A copy whose
send result is uncertain returns a distinct status and the broker does not
retry it automatically. The guest receives no session, file paths, URLs or
SQL access.

`media.read` grants byte access independently of `media.copy`. A guest can
open one existing synthetic media item (up to 2,048 bytes) per invocation.
Byte spools the bounded payload to an anonymous host file and returns up to
256 bytes per `next_media_chunk` call. Reads are driven by the caller and do
not prefetch chunks. `None` marks EOF. Byte closes the file at EOF or when
the invocation exits, including guest failure. The stream cannot be carried
to the next invocation and does not support seeking.

## Web sign-in and control panel

Build both web entry points before building Byte with web assets. Use Node.js
20.19+ or 22.12+ and npm. The Rust build reads the generated assets locally.
It never runs npm or downloads frontend dependencies. Without the assets,
the Rust-only binary still builds and refuses to start either web listener.

```sh
npm --prefix web ci
npm --prefix web run build
cargo fetch --locked
cargo build --workspace --locked --offline
```

For a synthetic preview, run `npm --prefix web run preview -- --port 5187`
and open `http://127.0.0.1:5187/auth/` or
`http://127.0.0.1:5187/miniapp/`. The preview contains in-memory sample data
and never contacts Byte or Telegram. The sign-in preview uses simulation
buttons and does not collect credentials. Production builds omit preview mode.
Both interfaces provide English, Ukrainian and Russian display strings.
The separate bot command language setting supports English and Ukrainian.

### Local web sign-in

`byte login --web` requires an initialized profile with no saved session and
a local terminal. Enter your Telegram application API ID and hash at the
masked prompts. Open the one-time address shown in that terminal. Use a
Telegram QR scan or your international phone number, then enter the login
code and cloud password if Telegram requests them. For an existing or
revoked saved session, use `byte login`.

The temporary listener binds only to IPv4 loopback on a random port and
checks the exact Host and Origin. The one-time launch secret is carried in
the URL fragment and removed from the address bar. Subsequent requests
use a bearer held in browser memory. The listener remains available while
you enter a code or a cloud password. Byte shows the time until a Telegram
QR code expires and hides it until refresh when that time runs out. A
Telegram scan confirmation switches the browser to account verification.
Byte starts preparing the Telegram connection when the one-time launch
address is accepted. QR and phone requests still require a user choice.
A request uses a fresh connection if preparation has not completed. When Telegram
specifies a rate-limit wait, Byte shows the countdown and enables Retry
once it ends. Network timeouts still apply. A failed attempt can return to the method
picker in the same window and never resends a login code automatically.
When Telegram rejects the cloud password, Byte requests a fresh challenge
in the same sign-in and waits for you to enter the password again. Check
Telegram Settings → Devices if authorization or session storage was
uncertain before trying again.

The listener stops on success, cancellation or Ctrl+C. The profile lock
remains held until the sign-in worker exits. A confirmed authorization is
saved in Byte's encrypted session store.

### Helper bot and Mini App

Run `byte init` to upgrade the database. Both processes read the helper
credential from the path in `BYTE_BOT_TOKEN_FILE` when set, or from
`$XDG_CONFIG_HOME/byte/helper.token` by default. Byte requires a regular
private file with mode 0400 or 0600. The processes use the saved Byte
session to identify the profile owner. Replacing the saved session
invalidates existing panel authorization and stops a helper bound to the
old session.

When the default file is absent, an explicit `byte helper` invocation
can create one bot through the saved owner's verified @BotFather chat.
It proceeds from a recognized idle conversation, sends `/newbot`, follows
the expected English prompts, and checks the new bot ID and username
through Bot API `getMe` before publishing a private file. Initial
provisioning requires exclusive access to the profile. A durable attempt
marker blocks automatic repetition after interruption or an uncertain
result. If the flow encounters a different prompt, rate limit, or manual
challenge, inspect the @BotFather chat and install the verified credential
file yourself. An explicit missing path or an invalid or revoked credential
requires correction. Mini App startup only reads the configured file.

- `byte helper` starts the separate Bot API long poller. In the bot's private
  chat, the owner can use `/start` and its one-use Status button. Status
  shows an alert and updates the bot's original private message to confirm
  that Byte has a saved local profile. It does not check live connectivity.
  Use `/start` to replace buttons issued before message binding. The helper
  claims each update before acting. Repeated update IDs and consumed or
  expired callbacks have no effect. If a reply is uncertain after a restart,
  the helper skips it. API failures are recorded as bounded error categories.
- `byte miniapp 8900 https://byte.example` explicitly starts the panel on
  `127.0.0.1:8900`. Configure your HTTPS reverse proxy to preserve the
  configured Host and Origin, and configure your bot to open that HTTPS URL.
  While Overview is visible, the panel samples the `byte miniapp` process
  every five seconds. On Linux it shows resident memory in MiB, uptime and
  CPU usage, where 100% equals one full CPU core. CPU needs two samples.
  A dash means a reading is unavailable. Separate listeners and workers
  are excluded. The local Vite preview uses sample values.
  On Overview, select the card title to edit it directly. The editor
  opens with the current name selected. Hover over or tap the card image
  to reveal the settings
  button. If the image is hidden, use the top of the card. In the editor,
  rename the card, position the image, and choose which readings and labels
  to display. You can also replace the readings with your own text.
  Choose a preset or add a JPEG, PNG or WebP photo up to 8 MiB. The browser
  stores the card preferences and a resized copy of your photo locally for
  this site. It never uploads your photo. A different hostname has separate
  preferences. Clearing site data removes them.
  Preset artwork is optional and supplied at build time. Only include
  images you intend to distribute with the panel.
  The panel lists installed modules, approved permissions and recent helper
  or module error categories. Changes to the command prefix and command
  language save automatically to the same SQLite profile as the CLI.
  The interface language stays on the device when local storage is available.
  If a save cannot be confirmed, reopen the panel to check the stored values.
  The panel validates Telegram's
  signed launch data, requires the saved owner, accepts launch data under
  two minutes old and gives the browser a five-minute session. Repeating
  a launch or a settings action is rejected. Open the panel again from
  Telegram when its session expires.

Neither process starts automatically. The Mini App has no owner sign-in
routes, and both listeners bind only to loopback. The panel does not probe
Telegram for live connectivity.

## Local storage

On Linux, `byte init` creates private `byte` directories under the XDG config,
data, state and cache roots. Relative or unset XDG paths use the standard
defaults under `HOME`. Keep the four roots separate. The database lives
under `XDG_DATA_HOME`, which defaults to `$HOME/.local/share`. Use a local filesystem.

`byte doctor` checks the default profile. `byte run` locks its data directory
and processes simulated owner messages from standard input until EOF, Ctrl+C
or SIGTERM. A signal discards unfinished input. Stop the active process
before upgrading the same profile with `init`.

Two optional environment variables control the default profile. Invalid
values stop startup without printing the supplied value.

| Variable | Default | Range |
| --- | ---: | --- |
| `BYTE_MAX_LINE_BYTES` | 65536 | 1–65536 bytes per UTF-8 input line including its ending |
| `BYTE_WRITER_CAPACITY` | 16 | 1–256 queued database operations |

`run` numbers input lines across restarts. Settings, sessions, delivery
records and cursors share a bounded queue and one SQLite worker per open
store. It commits each input position and any note change together before printing
a reply. When SQLite runs out of space, `byte run` pauses input and retries
the database operation with a delay of up to two seconds. Free disk space
to resume. Stopping while paused can discard uncommitted input.
A crash after commit can lose the
printed reply. Re-entering a line creates a new event.

```sh
byte init
byte doctor
printf '.ping\n' | byte run
```

For isolated storage operations, supply explicit directories with an existing
parent. For example, after building with `cargo build --locked`:

```sh
root=$(mktemp -d)
target/debug/byte init "$root/data"
target/debug/byte doctor "$root/data"
target/debug/byte backup "$root/data" "$root/copy"
target/debug/byte restore "$root/copy" "$root/restored"
target/debug/byte doctor "$root/restored"
```

`init` creates a SQLite settings database in WAL mode or checks an existing
one and upgrades older schemas to v12 in a transaction. Run `init` before
using local module controls on an older profile. `doctor` checks permissions, schema
version, WAL mode and database integrity. It prints `ok` on success. Directories require mode 0700 and
database files require 0600.

`backup` uses SQLite's online backup API to write a standalone
`backup.sqlite3` including committed WAL changes. `restore` creates a
separate `byte.sqlite3` in a new or empty directory. It rejects snapshots
with SQLite sidecars. Neither command overwrites an existing destination
database. Use trusted snapshots only. Settings, ACL entries, delivery metadata
and notes remain unencrypted.
The offline command does not read or write this database.

## Telegram account

Use a private interactive terminal on Linux. Obtain your own API ID and
API hash from [Telegram](https://my.telegram.org/apps). Run the following
from the workspace root after `cargo build --locked`.

```sh
target/debug/byte init
target/debug/byte login
target/debug/byte status
```

For terminal QR login use `byte login --qr` instead of `byte login`.
Use an interactive UTF-8 terminal with true color and enough space for
the entire code. Enter your Telegram application API ID and hash. On
your signed-in phone open Telegram Settings → Devices → Link Desktop
Device and scan the code. Enter your cloud password in the terminal if
requested. Keep the screen private and never record or share the QR.
Byte refreshes expired codes automatically. Ctrl+C cancels the attempt.
An authorized profile reuses its existing session. A revoked profile
can only be signed back in as the same owner.

On first login, enter the API ID, API hash, international phone number (with or without a leading `+`),
Telegram code and, if requested, your two-step verification password.
The terminal masks input. After validation it shows the first and last two
characters of long identifiers and phone numbers. Codes and passwords stay
hidden. If Telegram supplies a 2FA hint, it appears before the password
prompt. Use a private screen. Submit a blank line to cancel.

Preview all steps with synthetic input using `target/debug/byte login --preview`.
The preview does not open a profile or connect to Telegram. Set `NO_COLOR=1`
to disable color.

Never pass credentials as
command arguments. Login creates a private key in the XDG config directory
(`byte/session.key`) and stores the encrypted authorization in the data
directory. Keep the key separately from database backups.

`status` checks the saved session and never requests a code. With a saved
session, `login` also checks the signed-in user. If Telegram confirms that the
authorization has expired or been revoked, `login` starts a new sign-in for
the same account. Byte replaces the saved authorization only after a
successful sign-in. If the login code expires, run `byte login` again to
request a new code. If Telegram requires a payment to deliver the code,
Byte stops and reports the requirement.

`byte logout` revokes the current session and removes the matching local
record after confirmation or a recognized revocation. A timeout or network
error leaves the local record in place. If logout times out, check Telegram
Settings → Devices before retrying.

## Commands and private notes

`byte config` shows the current prefix and command language. The defaults
are `.` and English. Stop the listener or local runner before changing
settings. Use `byte config prefix '.'`, `byte config prefix '!'` or
`byte config prefix '/'`, and `byte config language en` or
`byte config language uk`. The chosen prefix and language apply to `run`
and `listen`. The stateless `offline` preview uses the defaults.

Send commands on the owner account in Saved Messages, or enter one command
per line in `byte run`. The local runner stores its own notes separately
from Telegram. With the default prefix, these commands are available.

| Command | Result |
| --- | --- |
| `.ping` | Check connectivity |
| `.help` | Show available commands |
| `.version` | Show Byte's version |
| `.queue` | Show reply counts for the current Telegram account |
| `.note add <text>` | Save a note and return its ID |
| `.note find <text>` | Find up to 20 note IDs by a case-sensitive substring |
| `.note read <id>` | Read a note by ID |
| `.note delete <id>` | Delete a note by ID |

Notes are limited to 1,024 per store and owner, with 2,048 UTF-8 bytes per
note. Enter only note text you intend to store in the private SQLite
profile and its backups. Reading a note in Saved Messages sends its text
back to Saved Messages.

After login, `byte listen` listens until Ctrl+C or SIGTERM. It replies to
the original message. Groups, channels, messages from other people, edits,
forwards and bot-mediated commands do not execute. Both listening modes
finish an in-flight send before stopping and retain later pending replies.

### Live modules in Saved Messages

Run `byte init`, then use `byte run` to install and activate a signed ABI v3
package. With the listener stopped, grant the active package live access.

```sh
byte module live-enable NAME SHA256 media.copy,media.read
byte listen
```

Supply the exact active package digest for `SHA256` and grant only the rights
the module needs. To allow private helper buttons as well, include `workflow`
in the comma-separated rights and append the numeric `BOT_ID` after them.
Run `byte helper` with that bot's credential and use its private chat as the
profile owner. Callbacks are single-use and bound to the owner, bot, original
button message, package generation and expiration time.

- `media.copy` permits copying existing Saved Messages photos and documents
  to Saved Messages or downloading up to 8 MiB through an anonymous host file.
- `media.read` permits one open media stream per invocation, up to 256 bytes
  per read and 6,144 bytes total. An external media operation has a 1,250 ms
  timeout and is also subject to the worker deadline.
- `workflow` permits private helper buttons. Live modules have no access to
  HTTPS, raw TL, history, offline records, reminders or text dialogs.

The grant is tied to the saved authorization and active package generation.
Run `byte module live-disable NAME` with the listener stopped to revoke it.
Restoring a database clears live grants and queues while retaining installed
packages. A send with an unknown result is never retried automatically.

### Allowed private dialogs

Private dialogs are off by default. With the listener stopped, use
`byte acl allow <private-user-id>` to enable `ping`, `help` and `version`
for your own outgoing messages to that Telegram user. Byte binds the
permission to the saved Telegram account. It replies in the same dialog.
The peer cannot invoke commands. Notes, queue diagnostics and configuration
are unavailable in these dialogs. Use `byte acl deny <private-user-id>`
to revoke access and cancel any pending replies to that dialog. Both ACL
commands run locally. Commands in these dialogs are accepted from the live
update stream only, so they can be missed while the listener is stopped.

### Saved Messages delivery

The first listen starts at the latest message ID. Later runs resume from the
last saved position and may reply to commands sent while Byte was offline.
New commands and edits in the live stream wake the listener. It also checks
history every 30 seconds of inactivity. Byte requests up to 32 newer messages at a time and
compares that page with a bounded read back from its last ID. It commits each
verified page to a local inbox together with its history checkpoint. It then
records the reply intent and completes the inbox event in one transaction
before sending. Saved Messages IDs can be sparse.

This checkpoint covers the Saved Messages history Byte can still read.
Deleted messages and edits made while Byte was offline may be unavailable.
Byte records observed live edits separately and ignores them for command
dispatch. The listener does not resume a general Telegram update cursor
across restarts.

Run `target/debug/byte queue` to see the local profile's inbox backlog,
pending, unconfirmed and rejected reply counts, and the longest remaining
send wait. This works while the listener runs and does not connect to Telegram.
Unconfirmed includes sends in flight and attempts interrupted before confirmation.

If a page cannot be verified or omits a known message, Byte records
`RecoveryGap` and pauses replies for that account across restarts. Stop the
listener and run `target/debug/byte queue reconcile`. It rechecks history
from the saved checkpoint. A newer message cannot clear an earlier
unresolved history bound.
Restart the listener after a successful history check. Reconciliation
also checks up to 100 recent Saved Messages for unconfirmed replies. A
reply must link directly to the original message and match the expected
text for the signed-in account. An identical manual reply can also match.
Older, edited or unlinked responses and unconfirmed private-dialog
sends need manual review. Reconciliation sends nothing.

SQLite stores event identifiers, random request IDs, timestamps and delivery
states as unencrypted metadata. It keeps accepted command arguments until
processing and generated replies until confirmation or rejection. This can
include note text. Ordinary chat messages are not stored. Both listening
modes share the reply queue. Up to 64 replies can be pending per account.
The inbox and reply queue are each limited to 8,192 records per profile. Completed and rejected
records covered by the Saved Messages checkpoint or the last accepted
command ID for their private dialog are eligible for cleanup after seven
days, or earlier when space is needed. Byte stops safely if
it cannot make space without dropping unfinished work.

History reads and owner checks retry twice on transient failures or Telegram
waits up to 30 seconds. When the live update stream hits a temporary error
or rate limit, Byte checks history while waiting to read live updates again.
For an explicit send flood wait or slow mode delay, Byte stores the deadline
and stops. Restart `listen` after the wait to use the same request ID.
A send with an unknown outcome is kept for reconciliation and skipped on
restart. Telegram delivery can remain unconfirmed. Restoring an older backup
also restores its queue and checkpoint.

### One-shot check

After login, run `target/debug/byte ping-once`. Wait for the prompt, then
send exactly `.ping` to Saved Messages from another Telegram client on the
same account. Byte waits up to two minutes for a new direct message and
sends at most one `pong` to Saved Messages before exiting. It ignores other
chats, edits, forwards and bot-mediated messages. Before the prompt it
gets the latest Saved Messages ID. If live updates miss a command, Byte
checks up to 32 newer Saved Messages every eight seconds. It reports success
after Telegram confirms a new reply. Press Ctrl+C or send SIGTERM to
cancel the check before a send starts. It skips earlier messages and sends
with an unknown outcome.

## Session storage API

The host library supports one session of up to 1 MiB, encrypted with
XChaCha20-Poly1305 and a fresh random nonce per write. `SessionKey::read`
accepts a separate 32-byte binary key file with mode 0400 or 0600. Keep it
outside the database and backup directories. Use `Storage::rotate_session_key`
with both keys and verify the new key before retiring the old one. Older
snapshots still need their original key.

A lost key cannot be recovered from the database. Preserve the old data,
revoke the old session in Telegram and use a fresh profile for a new login.
The offline CLI does not authenticate with Telegram or decrypt sessions.

## Local checks

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
cargo run --locked -p byte -- offline .ping
```
