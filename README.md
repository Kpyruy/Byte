# Byte

Byte is a Rust workspace for processing Telegram commands. The `offline` and
`run` commands use a simulated transport. Only the explicit account commands
below connect to Telegram.

## Run

Use stable Rust with edition 2024 support and a C compiler for bundled SQLite.
Run `cargo fetch --locked` once before building offline.

```sh
cargo run --locked --offline -p byte -- offline .ping
# pong
```

Pass the entire message as one argument. The exact commands `.ping`,
`.help` and `.version` return a connectivity check, the command list and
the application version. Other messages produce no output.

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
store. It commits each input position before `run` prints a reply. No input
text is stored. A write failure stops the run. A crash after commit can lose the printed reply. Re-entering a line creates a new
event.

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
one and upgrades older schemas to v6 in a transaction. Run `init` before
using `run` with an older profile. `doctor` checks permissions, schema
version, WAL mode and database integrity. It prints `ok` on success. Directories require mode 0700 and
database files require 0600.

`backup` uses SQLite's online backup API to write a standalone
`backup.sqlite3` including committed WAL changes. `restore` creates a
separate `byte.sqlite3`. Neither command overwrites an existing destination
database. Use trusted snapshots only. Settings remain unencrypted.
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

## Saved Messages

After login, run `target/debug/byte listen` to keep listening until Ctrl+C or SIGTERM.
Send `.ping`, `.help` or `.version` in Saved Messages from another Telegram
client on the same account. Byte replies directly to the original message. It ignores
edits, forwards, bot-mediated messages and other chats. Both listening modes
finish an in-flight send before stopping. Any later pending replies are
left in the queue.

The first listen starts at the latest message ID. Later runs resume from the
last saved position and may reply to commands sent while Byte was offline.
New commands and edits in the live stream wake the listener, which also checks history every 30
seconds of inactivity. Byte requests up to 32 newer messages at a time and
compares that page with a bounded read back from its last ID. It commits each
verified page to a local inbox together with its history checkpoint. It then
records the reply intent and completes the inbox event in one transaction
before sending. Saved Messages IDs can be sparse.

This checkpoint covers the Saved Messages history Byte can still read.
Deleted messages and edits made while Byte was offline may be unavailable.
Byte records observed live edits separately and ignores them for command
dispatch. The listener does not resume a general Telegram update cursor
across restarts or process other chats.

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
Older, edited or unlinked responses may need manual review. Reconciliation
sends nothing.

SQLite stores the command kind, event identifiers, random request IDs,
timestamps and delivery states as unencrypted metadata. Message text is
never stored in the inbox or outbox. Both listening modes share the reply
queue. Up to 64 replies can be pending per account. The inbox and reply queue
are each limited to 8,192 records per profile. Completed and rejected
records covered by the continuous checkpoint are eligible for cleanup
after seven days, or earlier when space is needed. Byte stops safely if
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
