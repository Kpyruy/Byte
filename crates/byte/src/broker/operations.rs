use byte_protocol::host_abi::{self as wire, Handle};
use std::{
    collections::BTreeMap,
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{task::JoinHandle, time::Instant};

const MAX_SLOTS: usize = 32;
const MAX_OWNER_BYTES: usize = 16 * 1024;
const MAX_BYTES: usize = 64 * 1024;
const TTL: Duration = Duration::from_secs(30);
const DEADLINE: Duration = Duration::from_secs(2);

#[derive(Clone, PartialEq, Eq)]
pub struct Owner {
    pub module: String,
    pub account: i64,
    pub chat: i64,
    pub generation: i64,
}

type Completion = (u64, Result<Vec<u8>, u8>);

struct Slot {
    owner: Owner,
    expires: Instant,
    bytes: usize,
    task: JoinHandle<Completion>,
    done: Option<Completion>,
    cancelled: bool,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
pub struct Operations {
    slots: BTreeMap<Handle, Slot>,
    completion: Arc<AtomicU64>,
}

impl Operations {
    pub fn invalidate(&mut self, mut live: impl FnMut(&Owner) -> bool) {
        for slot in self.slots.values_mut().filter(|slot| !live(&slot.owner)) {
            slot.cancelled = true;
            slot.task.abort();
        }
    }

    pub async fn collect(&mut self) {
        let now = Instant::now();
        for slot in self.slots.values_mut() {
            if now >= slot.expires {
                slot.cancelled = true;
                slot.task.abort();
            }
            if slot.done.is_none() && slot.task.is_finished() {
                slot.done = Some((&mut slot.task).await.unwrap_or_else(|_| {
                    (
                        self.completion.fetch_add(1, Ordering::Relaxed),
                        Err(wire::FAILED),
                    )
                }));
            }
        }
        // Keep reservations until the runtime has released the task.
        self.slots
            .retain(|_, slot| !slot.cancelled || slot.done.is_none());
    }

    pub fn maintenance_in(&self) -> Option<Duration> {
        self.slots
            .values()
            .map(|slot| {
                if slot.cancelled {
                    Duration::from_millis(5)
                } else {
                    slot.expires.saturating_duration_since(Instant::now())
                }
            })
            .min()
    }

    pub async fn start(
        &mut self,
        owner: &Owner,
        request_bytes: usize,
        result_bytes: usize,
        work: impl Future<Output = Result<Vec<u8>, u8>> + Send + 'static,
    ) -> Result<Handle, u8> {
        self.collect().await;
        let bytes = request_bytes.checked_add(result_bytes).ok_or(wire::LIMIT)?;
        let same_module =
            |slot: &&Slot| slot.owner.module == owner.module && slot.owner.account == owner.account;
        let owned = self.slots.values().filter(same_module);
        if owned.clone().count() >= wire::MAX_GROUP
            || self.slots.len() >= MAX_SLOTS
            || bytes > MAX_OWNER_BYTES.saturating_sub(owned.map(|slot| slot.bytes).sum())
            || bytes > MAX_BYTES.saturating_sub(self.slots.values().map(|slot| slot.bytes).sum())
        {
            return Err(wire::LIMIT);
        }
        let mut handle = [0; wire::HANDLE_SIZE];
        openssl::rand::rand_bytes(&mut handle).map_err(|_| wire::FAILED)?;
        if self.slots.contains_key(&handle) {
            return Err(wire::FAILED);
        }
        let completion = self.completion.clone();
        let task = tokio::spawn(async move {
            let result = tokio::time::timeout(DEADLINE, work)
                .await
                .unwrap_or(Err(wire::FAILED))
                .and_then(|bytes| {
                    (bytes.len() <= result_bytes)
                        .then_some(bytes)
                        .ok_or(wire::LIMIT)
                });
            (completion.fetch_add(1, Ordering::Relaxed), result)
        });
        self.slots.insert(
            handle,
            Slot {
                owner: owner.clone(),
                expires: Instant::now() + TTL,
                bytes,
                task,
                done: None,
                cancelled: false,
            },
        );
        Ok(handle)
    }

    fn lookup(&self, owner: &Owner, handle: &Handle) -> Option<&Slot> {
        self.slots
            .get(handle)
            .filter(|slot| &slot.owner == owner && !slot.cancelled)
    }

    pub async fn cancel(&mut self, owner: &Owner, handles: &[Handle]) -> Vec<u8> {
        self.collect().await;
        handles
            .iter()
            .map(|handle| {
                let Some(slot) = self
                    .slots
                    .get_mut(handle)
                    .filter(|slot| &slot.owner == owner && !slot.cancelled)
                else {
                    return wire::MISSING;
                };
                slot.cancelled = true;
                slot.task.abort();
                wire::OK
            })
            .collect()
    }

    /// Wait for all or for the earliest completion. Pending entries remain usable.
    pub async fn wait(
        &mut self,
        owner: &Owner,
        handles: &[Handle],
        next: bool,
        delay: Duration,
    ) -> Vec<(usize, Result<Vec<u8>, u8>)> {
        let end = Instant::now() + delay;
        loop {
            self.collect().await;
            if next
                && let Some((index, _)) = handles
                    .iter()
                    .enumerate()
                    .filter_map(|(index, handle)| {
                        Some((index, self.lookup(owner, handle)?.done.as_ref()?.0))
                    })
                    .min_by_key(|&(_, completion)| completion)
            {
                return vec![(index, self.take(owner, &handles[index]))];
            }
            let pending = handles
                .iter()
                .any(|handle| self.lookup(owner, handle).is_some_and(|s| s.done.is_none()));
            if !pending || Instant::now() >= end {
                return handles
                    .iter()
                    .enumerate()
                    .map(|(index, handle)| {
                        (
                            index,
                            if next && self.lookup(owner, handle).is_some() {
                                Err(wire::PENDING)
                            } else {
                                self.take(owner, handle)
                            },
                        )
                    })
                    .collect();
            }
            tokio::time::sleep_until(end.min(Instant::now() + Duration::from_millis(5))).await;
        }
    }

    fn take(&mut self, owner: &Owner, handle: &Handle) -> Result<Vec<u8>, u8> {
        if self
            .lookup(owner, handle)
            .ok_or(wire::MISSING)?
            .done
            .is_none()
        {
            return Err(wire::PENDING);
        }
        self.slots
            .remove(handle)
            .and_then(|mut slot| slot.done.take())
            .ok_or(wire::MISSING)?
            .1
    }
}

#[cfg(all(test, byte_local_tests))]
#[path = "../../tests/unit/operations.rs"]
mod tests;
