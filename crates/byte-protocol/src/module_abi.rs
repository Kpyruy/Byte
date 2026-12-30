//! ABI v2 carries two bounded UTF-8 fields in each frame.
//! The request holds command arguments and the authorized state record.
//! The response holds a reply and an optional request to replace the record.

pub const VERSION: u16 = 2;
pub const MAX_NAME: usize = 32;
pub const BUFFER_SIZE: usize = 6 + 2 * crate::abi::MAX_TEXT;

pub fn encode(first: &str, second: &str) -> Option<Vec<u8>> {
    if first.len() > crate::abi::MAX_TEXT || second.len() > crate::abi::MAX_TEXT {
        return None;
    }
    let mut result = Vec::with_capacity(6 + first.len() + second.len());
    result.extend_from_slice(&VERSION.to_le_bytes());
    result.extend_from_slice(&(first.len() as u16).to_le_bytes());
    result.extend_from_slice(&(second.len() as u16).to_le_bytes());
    result.extend_from_slice(first.as_bytes());
    result.extend_from_slice(second.as_bytes());
    Some(result)
}

pub fn decode(frame: &[u8]) -> Option<(&str, &str)> {
    let ([v0, v1, a0, a1, b0, b1], body) = frame.split_first_chunk::<6>()?;
    let first = usize::from(u16::from_le_bytes([*a0, *a1]));
    let second = usize::from(u16::from_le_bytes([*b0, *b1]));
    if u16::from_le_bytes([*v0, *v1]) != VERSION
        || first > crate::abi::MAX_TEXT
        || second > crate::abi::MAX_TEXT
        || first + second != body.len()
    {
        return None;
    }
    let (first, second) = body.split_at(first);
    Some((
        std::str::from_utf8(first).ok()?,
        std::str::from_utf8(second).ok()?,
    ))
}
