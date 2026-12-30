//! ABI v1 exchanges flat UTF-8 argument and reply frames in little-endian order.
//! Each frame contains a two-byte ABI version, a two-byte byte count, then text.
//! The guest owns one fixed buffer for the lifetime of its instance. The host
//! writes one frame, calls once, copies the reply, then drops the instance.
//! No imports, start function, allocation calls or nested fields are allowed.

pub const VERSION: u16 = 1;
pub const MANIFEST_SECTION: &str = "byte.manifest";
pub const MAX_TEXT: usize = 2048;
const HEADER: usize = 4;
pub const BUFFER_SIZE: usize = HEADER + MAX_TEXT;

pub const NO_REPLY: i32 = 0;
pub const INVALID_FRAME: i32 = -1;
pub const HANDLER_ERROR: i32 = -2;
// Positive results are the reply frame size, including its header.

/// Byte count of the ABI version followed by the UTF-8 module name.
pub const fn manifest_size(name: &str) -> usize {
    size_of::<u16>() + name.len()
}

/// Construct the exact bytes stored in the guest's manifest custom section.
pub const fn manifest<const N: usize>(name: &str) -> [u8; N] {
    assert!(N == manifest_size(name));
    let mut bytes = [0; N];
    let version = VERSION.to_le_bytes();
    bytes[0] = version[0];
    bytes[1] = version[1];
    let mut index = 0;
    while index < name.len() {
        bytes[version.len() + index] = name.as_bytes()[index];
        index += 1;
    }
    bytes
}

pub fn encode(text: &str, buffer: &mut [u8]) -> Option<usize> {
    let len = text.len();
    if len > MAX_TEXT {
        return None;
    }
    let frame = buffer.get_mut(..HEADER + len)?;
    frame[..2].copy_from_slice(&VERSION.to_le_bytes());
    frame[2..HEADER].copy_from_slice(&(len as u16).to_le_bytes());
    frame[HEADER..].copy_from_slice(text.as_bytes());
    Some(frame.len())
}

pub fn decode(frame: &[u8]) -> Option<&str> {
    let (header, bytes) = frame.split_at_checked(HEADER)?;
    let version = u16::from_le_bytes([header[0], header[1]]);
    let len = usize::from(u16::from_le_bytes([header[2], header[3]]));
    if version != VERSION || len != bytes.len() || len > MAX_TEXT {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}
