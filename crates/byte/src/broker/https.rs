use super::{Authorization, Error};
use reqwest::{
    Client, Url,
    header::{ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, HeaderValue, LOCATION},
};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

pub(super) const TOTAL_TIME: Duration = Duration::from_secs(8);
const CONNECT_TIME: Duration = Duration::from_secs(2);
pub(super) const MAX_BODY: usize = 64 * 1024;
const MAX_URL: usize = 2048;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Origin {
    name: String,
    port: u16,
}

impl Origin {
    pub fn parse(value: &str) -> Result<Self, Error> {
        Self::from_url(&url(value)?)
    }

    pub fn parse_exact(value: &str) -> Result<Self, Error> {
        let authority = value.strip_prefix("https://").ok_or(Error::Denied)?;
        let authority = authority.strip_suffix('/').unwrap_or(authority);
        if authority.ends_with(':')
            || !authority
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
        {
            return Err(Error::Denied);
        }
        Self::parse(value)
    }

    pub(super) fn from_url(url: &Url) -> Result<Self, Error> {
        let domain = url.domain().ok_or(Error::Denied)?;
        let port = url
            .port_or_known_default()
            .filter(|port| *port != 0)
            .ok_or(Error::Denied)?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.as_str().len() > MAX_URL
            || !domain.contains('.')
            || domain.len() > 253
            || domain.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            || domain == "localhost.localdomain"
            || [".local", ".localhost", ".internal", ".home.arpa"]
                .iter()
                .any(|suffix| domain.ends_with(suffix))
        {
            return Err(Error::Denied);
        }
        Ok(Self {
            name: domain.into(),
            port,
        })
    }

    pub(super) fn matches(&self, url: &Url) -> bool {
        Self::from_url(url).is_ok_and(|origin| &origin == self)
    }
}

pub(super) fn url(value: &str) -> Result<Url, Error> {
    if value.len() > MAX_URL
        || !value.starts_with("https://")
        || value
            .bytes()
            .any(|b| b.is_ascii_control() || matches!(b, b' ' | b'\\'))
    {
        return Err(Error::Denied);
    }
    let url = Url::parse(value).map_err(|_| Error::Denied)?;
    Origin::from_url(&url)?;
    Ok(url)
}

pub struct Response {
    pub peer: Option<SocketAddr>,
    pub status: u16,
    pub location: Option<String>,
    pub encoded: bool,
    pub body: Vec<u8>,
}

// Only trusted host callers may provide a transport.
#[allow(async_fn_in_trait)]
pub trait Transport {
    async fn resolve(&self, domain: &str) -> Result<Vec<IpAddr>, Error>;
    async fn get(
        &self,
        url: &Url,
        endpoint: SocketAddr,
        auth: Option<&HeaderValue>,
    ) -> Result<Response, Error>;
}

pub(super) struct Network;

impl Transport for Network {
    async fn resolve(&self, domain: &str) -> Result<Vec<IpAddr>, Error> {
        // A subprocess makes a stuck system resolver cancellable with the operation.
        // Query the absolute DNS name to bypass local search suffixes.
        let mut lookup = Command::new("/usr/bin/getent")
            .env_clear()
            .args(["ahosts", &format!("{domain}.")])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Error::Transport)?;
        let mut answer = Vec::new();
        lookup
            .stdout
            .take()
            .ok_or(Error::Transport)?
            .take(8193)
            .read_to_end(&mut answer)
            .await
            .map_err(|_| Error::Transport)?;
        if answer.len() > 8192 || !lookup.wait().await.map_err(|_| Error::Transport)?.success() {
            return Err(Error::Transport);
        }
        std::str::from_utf8(&answer)
            .map_err(|_| Error::Transport)?
            .lines()
            .map(|line| {
                line.split_whitespace()
                    .next()
                    .ok_or(Error::Transport)?
                    .parse()
                    .map_err(|_| Error::Transport)
            })
            .collect()
    }

    async fn get(
        &self,
        url: &Url,
        endpoint: SocketAddr,
        auth: Option<&HeaderValue>,
    ) -> Result<Response, Error> {
        let domain = url.domain().ok_or(Error::Denied)?;
        let client = Client::builder()
            .tls_backend_native()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(CONNECT_TIME)
            .http1_only()
            .pool_max_idle_per_host(0)
            .resolve(domain, endpoint)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .map_err(|_| Error::Transport)?;
        let mut request = client.get(url.clone()).header(ACCEPT_ENCODING, "identity");
        if let Some(auth) = auth {
            request = request.header(AUTHORIZATION, auth.clone());
        }
        let mut response = request.send().await.map_err(|err| {
            if err.is_timeout() {
                Error::Timeout
            } else {
                Error::Transport
            }
        })?;
        let peer = response.remote_addr();
        if peer != Some(endpoint) {
            return Err(Error::Denied);
        }
        let status = response.status().as_u16();
        let encoded = response
            .headers()
            .get_all(CONTENT_ENCODING)
            .iter()
            .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"));
        let mut locations = response.headers().get_all(LOCATION).iter();
        let location = locations
            .next()
            .map(|value| {
                value
                    .to_str()
                    .map(str::to_owned)
                    .map_err(|_| Error::Response)
            })
            .transpose()?;
        if locations.next().is_some() {
            return Err(Error::Response);
        }
        let mut body = Vec::new();
        if !encoded && (200..300).contains(&status) {
            if response
                .content_length()
                .is_some_and(|size| size > MAX_BODY as u64)
            {
                return Err(Error::Response);
            }
            while let Some(chunk) = response.chunk().await.map_err(|_| Error::Response)? {
                if chunk.len() > MAX_BODY - body.len() {
                    return Err(Error::Response);
                }
                body.extend_from_slice(&chunk);
            }
        }
        Ok(Response {
            peer,
            status,
            location,
            encoded,
            body,
        })
    }
}

pub(super) async fn fetch(
    transport: &impl Transport,
    url: &Url,
    auth: Option<&Authorization>,
    check: impl Fn() -> Result<(), Error>,
) -> Result<Vec<u8>, Error> {
    let origin = Origin::from_url(url)?;
    let mut target = url.clone();
    for hop in 0..=3 {
        check()?;
        let addresses = transport.resolve(&origin.name).await?;
        let address = *addresses.first().ok_or(Error::Transport)?;
        if addresses.into_iter().any(|addr| !public_address(addr)) {
            return Err(Error::Denied);
        }
        let endpoint = SocketAddr::new(address, origin.port);
        let auth = auth.filter(|auth| hop == 0 && auth.destination == target);
        check()?;
        let response = transport
            .get(&target, endpoint, auth.map(|auth| &auth.value))
            .await?;
        check()?;
        if response.peer != Some(endpoint) {
            return Err(Error::Denied);
        }
        if response.encoded || response.body.len() > MAX_BODY {
            return Err(Error::Response);
        }
        match response.status {
            200..=299 => return Ok(response.body),
            301 | 302 | 303 | 307 | 308 if hop < 3 => {
                let location = response.location.ok_or(Error::Response)?;
                if location.len() > MAX_URL
                    || location
                        .bytes()
                        .any(|b| b.is_ascii_control() || matches!(b, b' ' | b'\\'))
                {
                    return Err(Error::Response);
                }
                target = target.join(&location).map_err(|_| Error::Response)?;
                if !origin.matches(&target) {
                    return Err(Error::Denied);
                }
            }
            _ => return Err(Error::Response),
        }
    }
    Err(Error::Response)
}

fn public_address(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !matches!(
        (a, b, c),
        (0 | 10 | 127 | 224..=255, _, _)
            | (100, 64..=127, _)
            | (169, 254, _)
            | (172, 16..=31, _)
            | (192, 0, 0 | 2)
            | (192, 88, 99)
            | (192, 168, _)
            | (198, 18 | 19, _)
            | (198, 51, 100)
            | (203, 0, 113)
    )
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let [a, b, ..] = ip.segments();
    (0x2000..=0x3fff).contains(&a)
        && !matches!((a, b), (0x2001, 0..=0x01ff | 0x0db8) | (0x2002 | 0x3fff, _))
}
