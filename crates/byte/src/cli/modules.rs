use crate::worker::{self, ModuleWorkers};
use byte::{
    modules::Package,
    storage::{ModuleAction, Storage, Stream},
};
use byte_telegram::fake;
use std::path::Path;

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

pub(super) async fn apply(
    db: &Storage,
    workers: &mut ModuleWorkers,
    position: u64,
    line: String,
) -> Result<Option<String>> {
    if let Some(command) = line
        .strip_prefix(":module ")
        .or_else(|| (line == ":module").then_some(""))
    {
        db.advance(STDIN, position)?;
        return match control(db, command).await {
            Ok(reply) => Ok(Some(reply)),
            Err(error) => {
                eprintln!("Module control failed: {error}");
                Ok(None)
            }
        };
    }

    let (prefix, _) = db.command_settings()?;
    if let Some(command) = line.strip_prefix(prefix) {
        let (name, args) = command.split_once(' ').unwrap_or((command, ""));
        if let Some(call) = db.local_module(name.into())? {
            match workers
                .invoke(call.package(), args, call.readable_record())
                .await
            {
                Ok((reply, record)) => {
                    db.complete_module_call(position, call, record)?;
                    return Ok((!reply.is_empty()).then(|| format!("[module {name}] {reply}")));
                }
                Err(error) => {
                    db.advance(STDIN, position)?;
                    eprintln!("Module invocation failed: {error}");
                    return Ok(None);
                }
            }
        }
    }
    db.apply_stdin(position, line)
}
