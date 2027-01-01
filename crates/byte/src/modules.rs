//! Verification of signed local module packages before they reach a worker.
use crate::{dispatch, storage::Result};
use byte_protocol::{host_abi, module_abi};
use openssl::{
    pkey::{Id, PKey},
    sha::sha256,
    sign::{Signer, Verifier},
};
use std::{fs::File, io::Read, os::unix::fs::OpenOptionsExt, path::Path};

pub const MAX_BINDINGS: usize = 64;
pub const MAX_ARTIFACT: usize = 256 * 1024;
const MAX_PACKAGE: usize = 18 + module_abi::MAX_NAME + 32 + MAX_ARTIFACT + 64;

const RIGHTS: [&str; 8] = [
    "record.read",
    "record.write",
    "operations",
    "workflow",
    "history",
    "tl",
    "media.copy",
    "media.read",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rights(u8);

impl Rights {
    pub fn names(self) -> Vec<&'static str> {
        RIGHTS
            .into_iter()
            .enumerate()
            .filter_map(|(index, right)| self.permits(1 << index).then_some(right))
            .collect()
    }

    pub const NONE: Self = Self(0);

    pub fn read(self) -> bool {
        self.0 & 1 != 0
    }

    pub fn write(self) -> bool {
        self.0 & 2 != 0
    }

    pub fn permits(self, bit: u8) -> bool {
        self.0 & bit != 0
    }

    pub fn diff(self, next: Self) -> String {
        let changes = RIGHTS
            .into_iter()
            .enumerate()
            .filter_map(|(index, right)| {
                let bit = 1 << index;
                let mark = match (self.0 & bit != 0, next.0 & bit != 0) {
                    (false, true) => '+',
                    (true, false) => '-',
                    (true, true) => '=',
                    (false, false) => return None,
                };
                Some(format!("{mark}{right}"))
            })
            .collect::<Vec<_>>();
        if changes.is_empty() {
            "none".into()
        } else {
            changes.join(" ")
        }
    }
}

pub struct Package {
    bytes: Vec<u8>,
    wasm_start: usize,
    abi: u16,
    name: String,
    version: u32,
    schema: u16,
    rights: Rights,
    publisher: [u8; 32],
}

pub fn valid_name(name: &str) -> bool {
    (1..=module_abi::MAX_NAME).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !dispatch::reserved(name)
        && !matches!(name, "echo" | "module")
}

impl Package {
    pub fn read(path: &Path) -> Result<Self> {
        Self::verify(read_bounded(path, MAX_PACKAGE)?)
    }

    /// Build and verify an in-memory package for a disposable author trial.
    pub fn for_local_trial(name: &str, artifact: &Path, rights: &str) -> Result<Self> {
        if !valid_name(name) {
            return Err("invalid or reserved module command name".into());
        }
        let mut mask = 0;
        if rights != "none" {
            for right in rights.split(',') {
                let index = RIGHTS
                    .iter()
                    .position(|name| *name == right)
                    .ok_or("unknown trial permission")?;
                let bit = 1 << index;
                if mask & bit != 0 {
                    return Err("duplicate trial permission".into());
                }
                mask |= bit;
            }
        }
        let wasm = read_bounded(artifact, MAX_ARTIFACT)?;
        if wasm.is_empty() {
            return Err("empty module artifact".into());
        }
        let key = PKey::generate_ed25519()?;
        let mut bytes = b"BYTEMOD1".to_vec();
        bytes.extend(host_abi::VERSION.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend([mask, name.len() as u8]);
        bytes.extend(name.as_bytes());
        bytes.extend(key.raw_public_key()?);
        bytes.extend(wasm);
        let signature = Signer::new_without_digest(&key)?.sign_oneshot_to_vec(&bytes)?;
        bytes.extend(signature);
        Self::verify(bytes)
    }

    pub fn verify(bytes: Vec<u8>) -> Result<Self> {
        let invalid = "invalid module package";
        if bytes.len() > MAX_PACKAGE {
            return Err("module package exceeds size limit".into());
        }
        let (signed, signature) = bytes.split_at(bytes.len().checked_sub(64).ok_or(invalid)?);
        let (header, content) = signed.split_first_chunk::<18>().ok_or(invalid)?;
        let abi = u16::from_le_bytes([header[8], header[9]]);
        let schema = u16::from_le_bytes([header[10], header[11]]);
        let version = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
        let rights = Rights(header[16]);
        let name_len = usize::from(header[17]);
        if &header[..8] != b"BYTEMOD1"
            || !matches!(abi, module_abi::VERSION | host_abi::VERSION)
            || version == 0
            || schema == 0
            || (abi == module_abi::VERSION && rights.0 & !3 != 0)
        {
            return Err("unsupported module manifest".into());
        }
        let (name, payload) = content.split_at_checked(name_len).ok_or(invalid)?;
        let name = std::str::from_utf8(name).map_err(|_| invalid)?;
        if !valid_name(name) {
            return Err("invalid or reserved module command name".into());
        }
        let (publisher, wasm) = payload.split_first_chunk::<32>().ok_or(invalid)?;
        if wasm.is_empty() || wasm.len() > MAX_ARTIFACT {
            return Err("invalid module artifact size".into());
        }
        let key = PKey::public_key_from_raw_bytes(publisher, Id::ED25519)?;
        if !Verifier::new_without_digest(&key)?.verify_oneshot(signature, signed)? {
            return Err("invalid module package signature".into());
        }
        Ok(Self {
            name: name.into(),
            abi,
            version,
            schema,
            rights,
            publisher: *publisher,
            wasm_start: 18 + name_len + 32,
            bytes,
        })
    }

    pub fn digest(&self) -> String {
        self.fingerprint()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        sha256(&self.bytes)
    }

    pub fn abi(&self) -> u16 {
        self.abi
    }

    pub fn wasm_digest(&self) -> String {
        sha256(self.wasm())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub fn wasm(&self) -> &[u8] {
        &self.bytes[self.wasm_start..self.bytes.len() - 64]
    }

    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn version(&self) -> u32 {
        self.version
    }
    pub fn schema(&self) -> u16 {
        self.schema
    }
    pub fn rights(&self) -> Rights {
        self.rights
    }
    pub fn publisher(&self) -> &[u8; 32] {
        &self.publisher
    }
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

// Refuse pipes and devices before reading, even if supplied by mistake.
fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err("expected a regular module package file".into());
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err("module file exceeds size limit".into());
    }
    Ok(bytes)
}
