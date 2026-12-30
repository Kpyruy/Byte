mod history;
mod host;
use history::History;
pub(crate) use host::HostInvocation;

use crate::worker::{self, ModuleWorkers};
use byte::{
    broker::operations::Operations,
    modules::Package,
    storage::{ModuleAction, Storage, Stream, workflows::Wake},
};
use byte_telegram::fake;
use std::{io::Write, path::Path};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(super) const STDIN: Stream = Stream {
    account_id: fake::ACCOUNT_ID,
    source: "stdin",
};

const HELP: &str = ":module trust NAME PUBLIC_KEY_HEX\n\
    :module revoke PUBLIC_KEY_HEX\n\
    :module stage PACKAGE_PATH\n\
    :module activate|reject NAME PACKAGE_SHA256\n\
    :module status|rollback|disable|enable|remove|purge NAME";

fn publisher(hex: &str) -> Result<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected a 64-digit Ed25519 public key".into());
    }
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * index..2 * index + 2], 16)?;
    }
    Ok(bytes)
}

async fn control(db: &Storage, command: &str) -> Result<String> {
    if let Some(path) = command.strip_prefix("stage ").filter(|p| !p.is_empty()) {
        let pkg = db.check_module_candidate(Package::read(Path::new(path))?)?;
        worker::validate_module(&pkg).await?;
        return db.stage_module(pkg);
    }
    match command
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] | ["help"] => Ok(HELP.into()),
        ["trust", name, key] => {
            db.trust_module((*name).into(), publisher(key)?)?;
            Ok(format!("Pinned publisher for {name}"))
        }
        ["revoke", key] => {
            db.revoke_publisher(publisher(key)?)?;
            Ok("Revoked module publisher".into())
        }
        [action, name, digest] if matches!(*action, "activate" | "reject") => {
            let action = if *action == "activate" {
                ModuleAction::Activate((*digest).into())
            } else {
                ModuleAction::Reject((*digest).into())
            };
            db.manage_module((*name).into(), action)
        }
        [action, name] => {
            let action = match *action {
                "status" => ModuleAction::Status,
                "rollback" => ModuleAction::Rollback,
                "disable" => ModuleAction::Disable,
                "enable" => ModuleAction::Enable,
                "remove" => ModuleAction::Remove,
                "purge" => ModuleAction::Purge,
                _ => return Err(HELP.into()),
            };
            db.manage_module((*name).into(), action)
        }
        _ => Err(HELP.into()),
    }
}

#[derive(Default)]
pub(super) struct Runtime {
    workers: ModuleWorkers,
    pub(super) operations: Operations,
    history: History,
}

pub(super) async fn apply(
    db: &Storage,
    runtime: &mut Runtime,
    position: u64,
    line: String,
) -> Result<Option<String>> {
    let Runtime {
        workers,
        operations,
        history,
    } = runtime;
    if let Some(command) = line
        .strip_prefix(":module ")
        .or_else(|| (line == ":module").then_some(""))
    {
        db.advance(STDIN, position)?;
        return match control(db, command).await {
            Ok(reply) => {
                host::invalidate(db, operations)?;
                Ok(Some(reply))
            }
            Err(error) => {
                eprintln!("Module control failed: {error}");
                Ok(None)
            }
        };
    }

    if let Some((id, body)) = line
        .strip_prefix(":dialog ")
        .and_then(|line| line.split_once(' '))
    {
        if body.chars().any(worker::unsafe_text) {
            db.advance(STDIN, position)?;
        } else {
            db.workflow_response(STDIN, position, id.into(), body.into())?;
        }
        return Ok(None);
    }

    if let Some((kind, text)) = line
        .strip_prefix(":history ")
        .and_then(|line| line.split_once(' '))
    {
        let media = match kind {
            "text" => None,
            "media" => Some(std::sync::Arc::from(text.as_bytes())),
            _ => {
                db.advance(STDIN, position)?;
                return Ok(None);
            }
        };
        db.advance(STDIN, position)?;
        if text.chars().any(worker::unsafe_text) {
            return Ok(None);
        }
        return Ok(history
            .insert(text, media)
            .ok()
            .map(|id| format!("[history {id}]")));
    }

    let (prefix, _) = db.command_settings()?;
    if let Some(command) = line.strip_prefix(prefix) {
        let (name, args) = command.split_once(' ').unwrap_or((command, ""));
        if let Some(call) = db.local_module(name.into())? {
            let mut host = HostInvocation::new(db, operations, history, &call, None);
            match workers
                .invoke(call.package(), args, call.readable_record(), &mut host)
                .await
            {
                Ok((reply, record)) => {
                    let draft = host.take_draft();
                    let committed = complete(db, Some(position), call, record, None, draft);
                    let accepted = matches!(committed, Ok(true));
                    host.finish(accepted).await;
                    if !committed? {
                        return Ok(None);
                    }
                    return Ok((!reply.is_empty()).then(|| format!("[module {name}] {reply}")));
                }
                Err(error) => {
                    host.finish(false).await;
                    db.advance(STDIN, position)?;
                    eprintln!("Module invocation failed: {error}");
                    return Ok(None);
                }
            }
        }
    }
    db.apply_stdin(position, line)
}

pub(super) async fn wake(
    db: &Storage,
    runtime: &mut Runtime,
    out: &mut impl Write,
    wake: Wake,
) -> Result<()> {
    let Runtime {
        workers,
        operations,
        history,
    } = runtime;
    match wake {
        Wake::Send {
            id,
            body,
            module,
            generation,
            version,
        } => {
            if current_workflow_module(db, &module, generation, version)?.is_none() {
                return db.discard_workflow(id, module, generation, version);
            }
            writeln!(out, "[dialog {id}] {body}")?;
            out.flush()?;
            db.workflow_sent(id)?;
        }
        Wake::Resume {
            id,
            module,
            generation,
            version,
            kind,
            body,
        } => {
            let Some(call) = current_workflow_module(db, &module, generation, version)? else {
                return db.discard_workflow(id, module, generation, version);
            };
            let mut host =
                HostInvocation::new(db, operations, history, &call, Some((kind, &id, &body)));
            match workers
                .invoke(call.package(), "", call.readable_record(), &mut host)
                .await
            {
                Ok((reply, record)) => {
                    let draft = host.take_draft();
                    let committed = complete(db, None, call, record, Some(id.clone()), draft);
                    let accepted = matches!(committed, Ok(true));
                    host.finish(accepted).await;
                    if committed? && !reply.is_empty() {
                        writeln!(out, "[module {module}] {reply}")?;
                        out.flush()?;
                    }
                }
                Err(error) => {
                    host.finish(false).await;
                    db.complete_module_step(None, call, None, Some(id), None)?;
                    eprintln!("Module workflow failed: {error}");
                }
            }
        }
    }
    Ok(())
}

// A refused draft rolls back the invocation but does not stop the input stream.
fn complete(
    db: &Storage,
    position: Option<u64>,
    call: byte::storage::ModuleCall,
    record: Option<String>,
    resume: Option<String>,
    draft: Option<byte::storage::workflows::Draft>,
) -> Result<bool> {
    let name = call.package().name().to_owned();
    let version = call.package().version();
    let generation = call.generation;
    match db.complete_module_step(position, call, record, resume.clone(), draft) {
        Ok(()) => Ok(true),
        Err(error)
            if error
                .downcast_ref::<byte::storage::workflows::Full>()
                .is_some() =>
        {
            eprintln!("Module workflow limit reached");
            if let Some(position) = position {
                db.advance(STDIN, position)?;
            }
            if let Some(id) = resume {
                db.discard_workflow(id, name, generation, version)?;
            }
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn current_workflow_module(
    db: &Storage,
    module: &str,
    generation: i64,
    version: u32,
) -> Result<Option<byte::storage::ModuleCall>> {
    Ok(db.local_module(module.into())?.filter(|call| {
        call.generation == generation
            && call.package().version() == version
            && call
                .package()
                .rights()
                .permits(byte_protocol::host_abi::RIGHT_WORKFLOW)
    }))
}
