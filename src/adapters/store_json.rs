use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use crate::ports::store::SeenStore;

const SEEN_TTL_DAYS: i64 = 14;

/// Persists alerted listing IDs locally in JSON with automatic 14-day TTL pruning.
pub struct JsonSeenStore {
    path: PathBuf,
    entries: HashMap<String, DateTime<Utc>>,
}

impl JsonSeenStore {
    pub fn load(path: PathBuf) -> Result<Self> {
        let entries = if path.exists() {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("Failed to read seen store at {}", path.display()))?;
            serde_json::from_str::<HashMap<String, DateTime<Utc>>>(&raw).unwrap_or_default()
        } else {
            HashMap::new()
        };

        let mut store = Self { path, entries };
        store.prune_expired();
        Ok(store)
    }

    fn prune_expired(&mut self) {
        let cutoff = Utc::now() - Duration::days(SEEN_TTL_DAYS);
        self.entries.retain(|_, seen_at| *seen_at >= cutoff);
    }
}

impl SeenStore for JsonSeenStore {
    fn is_seen(&self, listing_id: &str) -> bool {
        self.entries.contains_key(listing_id)
    }

    fn mark_seen(&mut self, listing_id: &str) {
        self.entries.insert(listing_id.to_string(), Utc::now());
    }

    fn persist(&mut self) -> Result<()> {
        self.prune_expired();
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).with_context(|| {
                    format!("Failed to create directory {}", parent.display())
                })?;
            }
        }
        let serialized = serde_json::to_string_pretty(&self.entries)
            .context("Failed to serialize seen listings")?;
        fs::write(&self.path, serialized)
            .with_context(|| format!("Failed to write seen store at {}", self.path.display()))?;
        Ok(())
    }
}
