# Byte

Byte is a Rust workspace for processing Telegram commands. The `offline` and
`run` commands use a simulated transport. Only the explicit account commands
below connect to Telegram.

## Run

Byte uses Rust edition 2024. The workspace and echo example were verified
with stable Rust 1.101.0. Building bundled SQLite also requires a C compiler.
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
target path in the source checkout used to build the host. Build and use
this example only from a checkout you trust. If the artifact is missing,
`.echo` produces no output. Built-in preview commands such as `.ping`
still work. The preview uses synthetic input and writes any reply to stdout.
Third-party modules require process isolation, which this example does not
provide.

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
one and upgrades older schemas to v7 in a transaction. Run `init` before
using `run` with an older profile. `doctor` checks permissions, schema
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
cargo build --workspace --locked
cargo run --locked -p byte -- offline .ping
```
