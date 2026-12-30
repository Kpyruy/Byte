//! Runtime-independent Rust contracts and the flat guest invocation ABI.
pub mod abi;
pub mod host_abi;
pub mod module_abi;

pub mod v1 {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Origin {
        User,
        Byte,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub struct Message {
        pub account_id: i64,
        pub author_id: i64,
        pub event_id: u64,
        pub origin: Origin,
        pub chat_id: i64,
        pub text: String,
    }

    /// The host binds a reply to the triggering message's chat.
    #[derive(Debug, PartialEq, Eq)]
    pub struct Reply {
        pub text: String,
    }
}
