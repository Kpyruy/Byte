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
target path in the source checkout used to build the host. Use controlled artifacts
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
ABI v1 guests have no host imports. KV and HTTPS are host broker APIs for
controlled callers. Their permissions are default-deny and scoped to the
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
| Permissions | 1 | Bits 0 and 1 request `record.read` and `record.write`. ABI v3 also uses bits 2–6 for `operations`, `workflow`, `history`, `tl` and `media.copy`, respectively. Unused bits must be zero. |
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
retry it automatically. The live Telegram commands do not call the module
broker. The guest receives no session, file paths or SQL access.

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
a reply. A write failure stops the run. A crash after commit can lose the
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
one and upgrades older schemas to v9 in a transaction. Run `init` before
using local module controls on an older profile. `doctor` checks permissions, schema
version, WAL mode and database integrity. It prints `ok` on success. Directories require mode 0700 and
database files require 0600.

`backup` uses SQLite's online backup API to write a standalone
`backup.sqlite3` including committed WAL changes. `restore` creates a
separate `byte.sqlite3`. Neither command overwrites an existing destination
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
