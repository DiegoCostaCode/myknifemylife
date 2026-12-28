use anyhow::Result;

/// Persistence port for deduplicating already-alerted listing IDs.
pub trait SeenStore: Send + Sync {
    fn is_seen(&self, listing_id: &str) -> bool;
    fn mark_seen(&mut self, listing_id: &str);
    fn persist(&mut self) -> Result<()>;
}
