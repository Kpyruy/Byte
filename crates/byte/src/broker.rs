//! Host-only capability boundary. Workers never mint contexts or receive permits.
mod https;
pub mod module_transport;
pub mod operations;
pub mod transfer;

use crate::storage::module_kv::ModuleKv;
use byte_telegram::OutgoingText;
use reqwest::{Url, header::HeaderValue};
use std::{
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, watch};

pub use https::{Origin, Response as HttpsResponse, Transport as HttpsTransport};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Context {
    module: String,
    account: i64,
    chat: i64,
    event: u64,
}

impl Context {
    /// Call only after the host authenticates the event and selects the module.
    pub fn from_host(module: String, account: i64, chat: i64, event: u64) -> Result<Self, Error> {
        if module.is_empty()
            || module.len() > 64
            || !module
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || account <= 0
            || chat == 0
            || event == 0
        {
            return Err(Error::Denied);
        }
        Ok(Self {
            module,
            account,
            chat,
            event,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Resource {
    Reply,
    KvRead(String),
    KvWrite(String),
    Https(Origin),
}

pub struct Authorization {
    destination: Url,
    value: HeaderValue,
}

impl Authorization {
    pub fn new(destination: &str, value: &str) -> Result<Self, Error> {
        let destination = https::url(destination)?;
        if value.len() > 2048 || value.is_empty() {
            return Err(Error::Denied);
        }
        let mut value = HeaderValue::from_str(value).map_err(|_| Error::Denied)?;
        value.set_sensitive(true);
        Ok(Self { destination, value })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Denied,
    Quota,
    Transport,
    Timeout,
    Response,
    Busy,
}

impl std::fmt::Display for Error {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::Denied => "Broker denied the operation",
            Self::Quota => "Broker quota exhausted",
            Self::Transport => "Broker HTTPS connection failed",
            Self::Timeout => "Broker HTTPS operation timed out",
            Self::Response => "Broker rejected the HTTPS response",
            Self::Busy => "Broker HTTPS concurrency limit reached",
        })
    }
}

impl std::error::Error for Error {}

struct Grant {
    context: Context,
    resource: Resource,
    until: Instant,
    remaining: Mutex<u16>,
    result_bytes: Mutex<usize>,
    revoked: watch::Sender<bool>,
    auth: Option<Authorization>,
}

pub struct Permit(Arc<Grant>);

/// A result belongs to one permit generation and one invocation context.
pub struct HttpsResult {
    grant: Arc<Grant>,
    url: Url,
    result: Result<Vec<u8>, Error>,
}

pub struct Broker {
    grants: Mutex<Vec<Weak<Grant>>>,
    kv: Mutex<ModuleKv>,
    slots: Semaphore,
}

impl Default for Broker {
    fn default() -> Self {
        Self {
            grants: Mutex::default(),
            kv: Mutex::default(),
            slots: Semaphore::new(4),
        }
    }
}

impl Broker {
    /// Installs a host-approved grant. A manifest or guest request cannot call this.
    pub fn grant(
        &self,
        context: &Context,
        resource: Resource,
        quota: u16,
        lifetime: Duration,
        auth: Option<Authorization>,
    ) -> Result<Permit, Error> {
        let key = match &resource {
            Resource::KvRead(key) | Resource::KvWrite(key) => Some(key),
            _ => None,
        };
        if !(1..=64).contains(&quota)
            || lifetime.is_zero()
            || lifetime > Duration::from_secs(300)
            || key.is_some_and(|key| key.is_empty() || key.len() > 128)
            || auth.as_ref().is_some_and(|auth| {
                !matches!(&resource, Resource::Https(origin) if origin.matches(&auth.destination))
            })
        {
            return Err(Error::Denied);
        }
        let mut grants = self.grants.lock().map_err(|_| Error::Denied)?;
        let now = Instant::now();
        let mut combined = false;
        grants.retain(|entry| {
            let Some(grant) = entry.upgrade() else {
                return false;
            };
            if grant.until <= now || *grant.revoked.borrow() {
                return false;
            }
            if &grant.context == context && grant.resource == resource {
                grant.revoked.send_replace(true);
                return false;
            }
            if grant.context.module == context.module && grant.context.account == context.account {
                combined |= matches!(
                    (&resource, &grant.resource),
                    (Resource::KvRead(_), Resource::Https(_))
                        | (Resource::Https(_), Resource::KvRead(_))
                );
            }
            true
        });
        if grants.len() >= 1024 {
            return Err(Error::Quota);
        }
        if combined {
            eprintln!(
                "Byte warning: these grants allow private data to be read and sent to an external HTTPS destination."
            );
        }
        let grant = Arc::new(Grant {
            context: context.clone(),
            resource,
            until: now + lifetime,
            remaining: Mutex::new(quota),
            result_bytes: Mutex::new(https::MAX_BODY),
            revoked: watch::channel(false).0,
            auth,
        });
        grants.push(Arc::downgrade(&grant));
        Ok(Permit(grant))
    }

    pub fn revoke(&self, permit: &Permit) -> Result<(), Error> {
        let grants = self.grants.lock().map_err(|_| Error::Denied)?;
        if !grants
            .iter()
            .any(|entry| entry.as_ptr() == Arc::as_ptr(&permit.0))
        {
            return Err(Error::Denied);
        }
        permit.0.revoked.send_replace(true);
        Ok(())
    }

    fn authorize<T>(
        &self,
        grant: &Arc<Grant>,
        context: &Context,
        resource: &Resource,
        charge: bool,
        action: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        let grants = self.grants.lock().map_err(|_| Error::Denied)?;
        if !grants
            .iter()
            .any(|entry| entry.as_ptr() == Arc::as_ptr(grant))
            || &grant.context != context
            || &grant.resource != resource
            || *grant.revoked.borrow()
            || Instant::now() >= grant.until
        {
            return Err(Error::Denied);
        }
        if charge {
            if matches!(resource, Resource::Https(_))
                && *grant.result_bytes.lock().map_err(|_| Error::Denied)? == 0
            {
                return Err(Error::Quota);
            }
            let mut remaining = grant.remaining.lock().map_err(|_| Error::Denied)?;
            *remaining = remaining.checked_sub(1).ok_or(Error::Quota)?;
        }
        action()
    }

    pub fn reply(
        &self,
        permit: &Permit,
        context: &Context,
        text: String,
    ) -> Result<OutgoingText, Error> {
        if text.len() > byte_protocol::abi::MAX_TEXT {
            return Err(Error::Quota);
        }
        self.authorize(&permit.0, context, &Resource::Reply, true, || {
            Ok(OutgoingText {
                chat_id: context.chat,
                text,
            })
        })
    }

    pub fn kv_read(
        &self,
        permit: &Permit,
        context: &Context,
        key: String,
    ) -> Result<Option<Vec<u8>>, Error> {
        let resource = Resource::KvRead(key.clone());
        self.authorize(&permit.0, context, &resource, true, || {
            Ok(self.kv.lock().map_err(|_| Error::Denied)?.read(
                &context.module,
                context.account,
                &key,
            ))
        })
    }

    pub fn kv_write(
        &self,
        permit: &Permit,
        context: &Context,
        key: String,
        value: Vec<u8>,
    ) -> Result<(), Error> {
        let resource = Resource::KvWrite(key.clone());
        self.authorize(&permit.0, context, &resource, true, || {
            self.kv
                .lock()
                .map_err(|_| Error::Denied)?
                .write(&context.module, context.account, &key, value)
                .then_some(())
                .ok_or(Error::Quota)
        })
    }

    pub async fn https_get(
        &self,
        permit: &Permit,
        context: &Context,
        url: &str,
    ) -> Result<HttpsResult, Error> {
        self.fetch(permit, context, https::url(url)?, &https::Network)
            .await
    }

    /// Injects a trusted host transport while retaining normal broker policy.
    pub async fn https_get_with(
        &self,
        permit: &Permit,
        context: &Context,
        url: &str,
        transport: &impl HttpsTransport,
    ) -> Result<HttpsResult, Error> {
        self.fetch(permit, context, https::url(url)?, transport)
            .await
    }

    async fn fetch(
        &self,
        permit: &Permit,
        context: &Context,
        url: Url,
        transport: &impl https::Transport,
    ) -> Result<HttpsResult, Error> {
        let grant = &permit.0;
        let resource = Resource::Https(Origin::from_url(&url)?);
        self.authorize(grant, context, &resource, false, || Ok(()))?;
        let _slot = self.slots.try_acquire().map_err(|_| Error::Busy)?;
        let mut revoked = grant.revoked.subscribe();
        self.authorize(grant, context, &resource, true, || Ok(()))?;
        let budget = grant
            .until
            .saturating_duration_since(Instant::now())
            .min(https::TOTAL_TIME);
        let check = || self.authorize(grant, context, &resource, false, || Ok(()));
        let result = tokio::select! {
            biased;
            _ = revoked.changed() => return Err(Error::Denied),
            result = tokio::time::timeout(budget, https::fetch(transport, &url, grant.auth.as_ref(), check)) => {
                result.unwrap_or(Err(Error::Timeout))
            }
        };
        check()?;
        Ok(HttpsResult {
            grant: grant.clone(),
            url,
            result,
        })
    }

    pub fn https_read(
        &self,
        permit: &Permit,
        context: &Context,
        result: HttpsResult,
    ) -> Result<Vec<u8>, Error> {
        let resource = self.result_resource(permit, &result)?;
        self.authorize(&permit.0, context, &resource, false, || {
            let mut remaining = permit.0.result_bytes.lock().map_err(|_| Error::Denied)?;
            if *remaining == 0 {
                return Err(Error::Quota);
            }
            let body = result.result?;
            *remaining = remaining.checked_sub(body.len()).ok_or(Error::Quota)?;
            Ok(body)
        })
    }

    /// Explicit reattempt of a failed GET, charged again against the same grant.
    pub async fn https_retry(
        &self,
        permit: &Permit,
        context: &Context,
        result: HttpsResult,
    ) -> Result<HttpsResult, Error> {
        self.retry(permit, context, result, &https::Network).await
    }

    async fn retry(
        &self,
        permit: &Permit,
        context: &Context,
        result: HttpsResult,
        transport: &impl https::Transport,
    ) -> Result<HttpsResult, Error> {
        let resource = self.result_resource(permit, &result)?;
        self.authorize(&permit.0, context, &resource, false, || Ok(()))?;
        if !matches!(result.result, Err(Error::Transport | Error::Timeout)) {
            return Err(Error::Denied);
        }
        self.fetch(permit, context, result.url, transport).await
    }

    fn result_resource(&self, permit: &Permit, result: &HttpsResult) -> Result<Resource, Error> {
        if !Arc::ptr_eq(&permit.0, &result.grant) {
            return Err(Error::Denied);
        }
        Ok(Resource::Https(Origin::from_url(&result.url)?))
    }
}

#[cfg(all(test, byte_local_tests))]
#[path = "../tests/unit/broker.rs"]
mod tests;
