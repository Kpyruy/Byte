use super::Result;

pub const RECOVERY_GAP: &str =
    "RecoveryGap: Saved Messages history could not be verified. Run byte queue reconcile";
pub const PAGE: i32 = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SavedRevision {
    New,
    Edit(i32),
}

#[derive(Clone, Copy, Debug)]
pub struct SavedEvent {
    pub id: i32,
    pub revision: SavedRevision,
    pub command: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SavedRecovery {
    pub required_id: i32,
    pub target_id: i32,
    pub blocked: bool,
}

pub enum Outcome {
    Sent,
    Rejected,
    Wait(u32),
}

pub trait Delivery {
    fn start(&self, account: i64, latest: i32) -> Result<i32>;
    fn recovery(&self, account: i64) -> Result<SavedRecovery>;
    fn require(&self, account: i64, id: i32, blocked: bool) -> Result<()>;
    fn observe(&self, account: i64, target: i32) -> Result<()>;
    fn edit(&self, account: i64, id: i32, pts: i32) -> Result<()>;
    fn ingest(
        &self,
        account: i64,
        previous: i32,
        events: &[SavedEvent],
        repair: bool,
        latest: i32,
    ) -> Result<()>;
    fn once(&self, account: i64, event: SavedEvent) -> Result<()>;
    fn process(&self, account: i64) -> Result<()>;
    fn pending(&self, account: i64) -> Result<Vec<i32>>;
    fn claim(&self, account: i64, id: i32) -> Result<Option<(i64, String)>>;
    fn confirm(&self, account: i64, id: i32, text: &str) -> Result<bool>;
    fn finish(&self, account: i64, id: i32, outcome: Outcome) -> Result<()>;
}
