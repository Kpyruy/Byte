use super::{HostInvocation, Result, Runtime};
use byte::{
    profile::Profile,
    storage::{Storage, live_modules::Job},
};
use byte_protocol::host_abi as wire;
use byte_telegram::module_transport::SavedTransport;
use std::ffi::OsString;

pub(in crate::cli) fn configure(args: &[OsString]) -> Result<()> {
    let profile = Profile::from_env()?;
    let _lock = profile.lock()?;
    let mut db = profile.open()?;
    db.upgrade()?;
    let owner = db.web_owner(&profile.session_key(false)?)?;
    let help =
        "byte module live-disable NAME | byte module live-enable NAME SHA256 RIGHTS [BOT_ID]";
    let args = args
        .iter()
        .map(|arg| arg.to_str().ok_or(help))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    match args.as_slice() {
        ["live-disable", name] => db.set_live_module(owner, (*name).into(), None),
        ["live-enable", name, digest, rights, tail @ ..] if tail.len() <= 1 => {
            let bot = tail.first().map(|value| value.parse::<i64>()).transpose()?;
            let mut mask = 0;
            for right in rights.split(',') {
                let bit = match right {
                    "workflow" => wire::RIGHT_WORKFLOW,
                    "media.copy" => wire::RIGHT_COPY,
                    "media.read" => wire::RIGHT_MEDIA_READ,
                    _ => return Err(help.into()),
                };
                if mask & bit != 0 {
                    return Err(help.into());
                }
                mask |= bit;
            }
            db.set_live_module(owner, (*name).into(), Some(((*digest).into(), mask, bot)))?;
            println!("Enabled Saved Messages access for {name}");
            Ok(())
        }
        _ => Err(help.into()),
    }
}

pub(in crate::cli) async fn tick(
    db: &Storage,
    runtime: &mut Runtime,
    transport: &SavedTransport,
) -> Result<bool> {
    let account = transport.owner();
    if db.live_wait_remaining(false, account)? > 0 {
        return Err("Telegram wait still active. Retry listen later".into());
    }
    if let Some(reply) = db.claim_live_reply(account)? {
        if reply.session.id == account
            && db.live_module_current(reply.session, reply.name.clone(), reply.generation, 0)?
            && transport
                .reply(reply.message_id, reply.random_id, reply.body.clone())
                .await
                .is_err()
        {
            let wait = transport.take_wait();
            if wait > 0 {
                db.live_wait(false, account, wait)?;
                db.requeue_live_reply(account, reply, wait)?;
                return Err("Telegram wait still active. Retry listen later".into());
            } else {
                db.log_web_error("module_invocation")?;
            }
        }
        return Ok(true);
    }
    let Some(job) = db.claim_live_job(account)? else {
        return Ok(false);
    };
    invoke(db, runtime, account, job, Some(transport)).await?;
    if db.live_wait_remaining(false, account)? > 0 {
        return Err("Telegram wait still active. Retry listen later".into());
    }
    Ok(true)
}

async fn invoke(
    db: &Storage,
    runtime: &mut Runtime,
    account: i64,
    mut job: Job,
    transport: Option<&SavedTransport>,
) -> Result<()> {
    if job.session.id != account
        || job.rights == 0
        || !db.live_module_current(job.session, job.name.clone(), job.generation, job.rights)?
    {
        return Ok(());
    }
    let Some(call) = db
        .local_module(job.name.clone())?
        .filter(|call| call.generation == job.generation)
    else {
        return Ok(());
    };
    let event = job.event.take();
    let event = event
        .as_ref()
        .map(|(kind, id, body)| (*kind, id.as_str(), body.as_str()));
    let mut host = HostInvocation::new(
        db,
        &mut runtime.operations,
        &mut runtime.history,
        &call,
        event,
    )
    .for_saved(job.session, job.rights, transport);
    match runtime
        .workers
        .invoke(call.package(), &job.args, "", &mut host)
        .await
    {
        Ok((reply, _)) => {
            let button = host
                .take_draft()
                .map(|draft| {
                    let mut bytes = [0; 16];
                    openssl::rand::rand_bytes(&mut bytes)?;
                    Ok::<_, openssl::error::ErrorStack>((
                        bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
                        draft,
                    ))
                })
                .transpose()?;
            let reply = if reply.is_empty() {
                reply
            } else {
                format!("[module {}] {reply}", job.name)
            };
            let result = db.complete_live_job(account, job, call, reply, button);
            host.finish(result.is_ok()).await;
            result
        }
        Err(_) => {
            host.finish(false).await;
            db.log_web_error("module_invocation")
        }
    }
}

#[cfg(all(test, byte_local_tests))]
#[path = "../../../tests/unit/live_modules.rs"]
mod tests;
