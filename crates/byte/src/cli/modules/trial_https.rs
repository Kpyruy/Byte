use byte::broker::{Broker, Context, Error, Origin, Resource};
use byte_protocol::host_abi as wire;
use std::time::Duration;

pub(super) struct TrialHttps {
    origin: Origin,
    package: [u8; 32],
    broker: Broker,
    attempted: bool,
    #[cfg(all(test, byte_local_tests))]
    pub(super) fixture: Option<tests::Fixture>,
}

impl TrialHttps {
    pub(super) fn new(origin: Origin, package: [u8; 32]) -> Self {
        Self {
            origin,
            package,
            broker: Broker::default(),
            attempted: false,
            #[cfg(all(test, byte_local_tests))]
            fixture: None,
        }
    }

    pub(super) async fn get(
        &mut self,
        owner: &byte::broker::operations::Owner,
        package: [u8; 32],
        request: &[u8],
    ) -> Result<Vec<u8>, u8> {
        let url = std::str::from_utf8(request).map_err(|_| wire::INVALID)?;
        if self.package != package || Origin::parse(url).map_err(status)? != self.origin {
            return Err(wire::DENIED);
        }
        if self.attempted {
            return Err(wire::LIMIT);
        }
        let context = Context::from_host(owner.module.clone(), owner.account, owner.chat, 1)
            .map_err(status)?;
        let permit = self
            .broker
            .grant(
                &context,
                Resource::Https(self.origin.clone()),
                1,
                Duration::from_secs(2),
                None,
            )
            .map_err(status)?;
        self.attempted = true;

        #[cfg(all(test, byte_local_tests))]
        let result = self
            .broker
            .https_get_with(
                &permit,
                &context,
                url,
                self.fixture.as_ref().ok_or(wire::FAILED)?,
            )
            .await;
        #[cfg(not(all(test, byte_local_tests)))]
        let result = self.broker.https_get(&permit, &context, url).await;

        let body = self
            .broker
            .https_read(&permit, &context, result.map_err(status)?)
            .map_err(status)?;
        (body.len() <= wire::MAX_HTTPS_RESULT)
            .then_some(body)
            .ok_or(wire::LIMIT)
    }
}

fn status(error: Error) -> u8 {
    match error {
        Error::Denied => wire::DENIED,
        Error::Quota | Error::Busy => wire::LIMIT,
        Error::Transport | Error::Timeout | Error::Response => wire::FAILED,
    }
}

#[cfg(all(test, byte_local_tests))]
#[path = "../../../tests/unit/trial_https.rs"]
pub(super) mod tests;
