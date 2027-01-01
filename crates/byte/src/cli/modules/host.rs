use super::{History, Result, STDIN, trial_https::TrialHttps};
use byte::{
    broker::{
        module_transport,
        operations::{Operations, Owner},
        transfer::MediaStream,
    },
    modules::Rights,
    storage::{ModuleCall, Storage, workflows::Draft},
};
use byte_protocol::host_abi::{self as wire, Handle};
use byte_telegram::fake;
use std::time::Duration;

pub(crate) struct HostInvocation<'a> {
    db: &'a Storage,
    operations: &'a mut Operations,
    history: &'a mut History,
    staged_history: Option<History>,
    media: MediaStream,
    pub(super) https: Option<(TrialHttps, [u8; 32])>,
    started: Vec<Handle>,
    owner: Owner,
    rights: Rights,
    draft: Option<Draft>,
    event: Option<(u8, &'a str, &'a str)>,
}

impl<'a> HostInvocation<'a> {
    pub(super) fn new(
        db: &'a Storage,
        operations: &'a mut Operations,
        history: &'a mut History,
        call: &ModuleCall,
        event: Option<(u8, &'a str, &'a str)>,
    ) -> Self {
        Self {
            db,
            operations,
            history,
            staged_history: None,
            media: MediaStream::default(),
            https: None,
            started: Vec::new(),
            owner: Owner {
                module: call.package().name().into(),
                account: STDIN.account_id,
                chat: fake::CHAT_ID,
                generation: call.generation,
            },
            rights: call.package().rights(),
            draft: None,
            event,
        }
    }

    pub(crate) async fn exchange(&mut self, message: &[u8]) -> Vec<u8> {
        match self.request(message).await {
            Ok(body) => {
                let mut out = vec![wire::OK];
                out.extend(body);
                out
            }
            Err(status) => vec![status],
        }
    }

    pub(super) async fn finish(self, committed: bool) {
        if committed {
            if let Some(history) = self.staged_history {
                *self.history = history;
            }
        } else {
            self.operations.cancel(&self.owner, &self.started).await;
        }
    }

    pub(super) fn take_draft(&mut self) -> Option<Draft> {
        self.draft.take()
    }

    fn require_live(&self) -> std::result::Result<(), u8> {
        let live = self
            .db
            .module_generation_live(self.owner.module.clone(), self.owner.generation)
            .map_err(|_| wire::FAILED)?;
        live.then_some(()).ok_or(wire::DENIED)
    }

    async fn request(&mut self, message: &[u8]) -> std::result::Result<Vec<u8>, u8> {
        let (&op, bytes) = message.split_first().ok_or(wire::INVALID)?;
        let right = match op {
            wire::START_TIMER | wire::WAIT | wire::JOIN | wire::NEXT_COMPLETED | wire::CANCEL => {
                wire::RIGHT_OPERATIONS
            }
            wire::REMINDER | wire::DIALOG | wire::BUTTON | wire::EVENT => wire::RIGHT_WORKFLOW,
            wire::HTTPS_GET => {
                self.require_live()?;
                let (grant, fingerprint) = self.https.as_mut().ok_or(wire::DENIED)?;
                let body = grant.get(&self.owner, *fingerprint, bytes).await?;
                self.require_live()?;
                return Ok(body);
            }
            wire::MEDIA_OPEN | wire::MEDIA_NEXT => wire::RIGHT_MEDIA_READ,
            wire::HISTORY | wire::TL | wire::COPY | wire::DOWNLOAD => {
                self.require_live()?;
                if op == wire::COPY && self.rights.permits(wire::RIGHT_COPY) {
                    self.staged_history
                        .get_or_insert_with(|| self.history.clone());
                }
                let history = self.staged_history.as_mut().unwrap_or(self.history);
                return module_transport::request(
                    history,
                    |bit| self.rights.permits(bit),
                    op,
                    bytes,
                )
                .await;
            }
            _ => return Err(wire::INVALID),
        };
        if !self.rights.permits(right) {
            return Err(wire::DENIED);
        }
        self.require_live()?;
        match op {
            wire::START_TIMER => {
                let (delay, payload) = delay(bytes).ok_or(wire::INVALID)?;
                if delay > Duration::from_secs(1) || payload.len() > wire::MAX_ITEM {
                    return Err(wire::LIMIT);
                }
                let length = payload.len();
                let payload = payload.to_vec();
                let handle = self
                    .operations
                    .start(&self.owner, bytes.len(), length, async move {
                        tokio::time::sleep(delay).await;
                        Ok(payload)
                    })
                    .await?;
                self.started.push(handle);
                Ok(handle.to_vec())
            }
            wire::WAIT | wire::JOIN | wire::NEXT_COMPLETED => {
                let (delay, tokens) = delay(bytes).ok_or(wire::INVALID)?;
                let handles = handles(tokens).ok_or(wire::INVALID)?;
                if delay > Duration::from_millis(250) || (op == wire::WAIT && handles.len() != 1) {
                    return Err(wire::LIMIT);
                }
                let results = self
                    .operations
                    .wait(&self.owner, &handles, op == wire::NEXT_COMPLETED, delay)
                    .await;
                self.require_live()?;
                let mut out = Vec::new();
                for (index, result) in results {
                    out.push(index as u8);
                    match result {
                        Ok(data) => {
                            out.push(wire::OK);
                            out.extend((data.len() as u16).to_le_bytes());
                            out.extend(data);
                        }
                        Err(status) => out.extend([status, 0, 0]),
                    }
                }
                Ok(out)
            }
            wire::CANCEL => {
                let handles = handles(bytes).ok_or(wire::INVALID)?;
                Ok(self.operations.cancel(&self.owner, &handles).await)
            }
            wire::MEDIA_OPEN => {
                let id = i32::from_le_bytes(bytes.try_into().map_err(|_| wire::INVALID)?);
                if id <= 0 {
                    return Err(wire::INVALID);
                }
                // Streams use the original synthetic chat history, scoped by this invocation.
                let data = self.history.media_bytes(id).ok_or(wire::MISSING)?;
                self.media.open(data)?;
                Ok(Vec::new())
            }
            wire::MEDIA_NEXT if bytes.is_empty() => {
                Ok(self.media.next_chunk()?.unwrap_or_default())
            }
            wire::REMINDER | wire::DIALOG | wire::BUTTON => {
                if self.draft.is_some() {
                    return Err(wire::LIMIT);
                }
                let (delay, body) = delay(bytes).ok_or(wire::INVALID)?;
                let draft = if op == wire::BUTTON {
                    if !self
                        .db
                        .workflow_buttons_available()
                        .map_err(|_| wire::FAILED)?
                    {
                        return Err(wire::DENIED);
                    }
                    let (&len, body) = body.split_first().ok_or(wire::INVALID)?;
                    let (label, prompt) = body.split_at_checked(len.into()).ok_or(wire::INVALID)?;
                    Draft::button(
                        delay,
                        workflow_text(prompt)?.into(),
                        workflow_text(label)?.into(),
                    )
                } else {
                    Draft::new(op == wire::DIALOG, delay, workflow_text(body)?.into())
                };
                self.draft = Some(draft.map_err(|_| wire::INVALID)?);
                Ok(Vec::new())
            }
            wire::EVENT if bytes.is_empty() => {
                let Some((kind, id, body)) = self.event else {
                    return Err(wire::MISSING);
                };
                let mut result = vec![kind];
                result.extend(id.as_bytes());
                result.extend(body.as_bytes());
                Ok(result)
            }
            _ => Err(wire::INVALID),
        }
    }
}

fn workflow_text(bytes: &[u8]) -> std::result::Result<&str, u8> {
    let text = std::str::from_utf8(bytes).map_err(|_| wire::INVALID)?;
    if text.chars().any(crate::worker::unsafe_text) {
        return Err(wire::INVALID);
    }
    Ok(text)
}

fn delay(bytes: &[u8]) -> Option<(Duration, &[u8])> {
    let (delay, rest) = bytes.split_first_chunk::<4>()?;
    Some((
        Duration::from_millis(u32::from_le_bytes(*delay).into()),
        rest,
    ))
}

fn handles(bytes: &[u8]) -> Option<Vec<Handle>> {
    let (handles, remainder) = bytes.as_chunks::<{ wire::HANDLE_SIZE }>();
    if !remainder.is_empty() || !(1..=wire::MAX_GROUP).contains(&handles.len()) {
        return None;
    }
    Some(handles.to_vec())
}

pub(super) fn invalidate(db: &Storage, operations: &mut Operations) -> Result<()> {
    let mut error = None;
    operations.invalidate(|owner| {
        match db.module_generation_live(owner.module.clone(), owner.generation) {
            Ok(live) => live,
            Err(err) => {
                error = Some(err);
                false
            }
        }
    });
    error.map_or(Ok(()), Err)
}
