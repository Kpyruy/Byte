//! ABI v3 keeps the v2 invocation frame and adds one bounded host exchange.
pub const VERSION: u16 = 3;
pub const MAX_EXCHANGE: usize = 4096;
pub const MAX_GROUP: usize = 8;
pub const MAX_ITEM: usize = 480;
pub const HANDLE_SIZE: usize = 16;
pub const RIGHT_OPERATIONS: u8 = 4;
pub const RIGHT_WORKFLOW: u8 = 8;
pub const RIGHT_HISTORY: u8 = 16;
pub const RIGHT_TL: u8 = 32;
pub const RIGHT_COPY: u8 = 64;
pub const RIGHT_MEDIA_READ: u8 = 128;
pub const MEDIA_READ_CHUNK: usize = 256;

pub const START_TIMER: u8 = 1;
pub const WAIT: u8 = 2;
pub const JOIN: u8 = 3;
pub const NEXT_COMPLETED: u8 = 4;
pub const CANCEL: u8 = 5;
pub const REMINDER: u8 = 6;
pub const DIALOG: u8 = 7;
pub const EVENT: u8 = 8;
pub const HISTORY: u8 = 9;
pub const TL: u8 = 10;
pub const COPY: u8 = 11;
pub const DOWNLOAD: u8 = 12;
pub const MEDIA_OPEN: u8 = 13;
pub const MEDIA_NEXT: u8 = 14;
pub const HTTPS_GET: u8 = 15;
pub const BUTTON: u8 = 16;
pub const MAX_HTTPS_RESULT: usize = MAX_EXCHANGE - 1;
pub const MAX_BUTTON_LABEL: usize = 64;

pub const OK: u8 = 0;
pub const DENIED: u8 = 1;
pub const LIMIT: u8 = 2;
pub const INVALID: u8 = 3;
pub const MISSING: u8 = 4;
pub const PENDING: u8 = 5;
pub const FAILED: u8 = 6;
pub const OUTCOME_UNKNOWN: u8 = 7;

pub type Handle = [u8; HANDLE_SIZE];

pub const fn manifest<const N: usize>(name: &str) -> [u8; N] {
    assert!(N == name.len() + 2);
    let mut result = [0; N];
    result[0] = VERSION as u8;
    let mut index = 0;
    while index < name.len() {
        result[index + 2] = name.as_bytes()[index];
        index += 1;
    }
    result
}
