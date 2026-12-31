use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::domain::knife::{AutoBuyExecution, BoActionExecution, BoActionKind};

const STATE_RETENTION_DAYS: i64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutedBuyRecord {
    pub timestamp: DateTime<Utc>,
    pub listing_id: String,
    pub market_hash_name: String,
    pub price_cents: u64,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoEditRecord {
    pub timestamp: DateTime<Utc>,
    pub market_hash_name: String,
    pub action: BoActionKind,
    pub old_price_cents: Option<u64>,
    pub new_price_cents: Option<u64>,
    pub dry_run: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TradeStateFile {
    #[serde(default)]
    auto_buys: Vec<ExecutedBuyRecord>,
    #[serde(default)]
    bo_edits: Vec<BoEditRecord>,
    #[serde(default)]
    processed_commands: std::collections::HashMap<String, DateTime<Utc>>,
}

/// Persistent guardrail state (`data/trade_state.json`) + append-only JSONL audit trail
/// (`data/trade_audit.jsonl`) for autonomous trades and Buy Order actions.
pub struct TradeStateStore {
    state_path: PathBuf,
    audit_path: PathBuf,
    state: TradeStateFile,
}

impl TradeStateStore {
    pub fn load(state_path: PathBuf, audit_path: PathBuf) -> Result<Self> {
        let state = if state_path.exists() {
            let raw = fs::read_to_string(&state_path).with_context(|| {
                format!("Failed to read trade state at {}", state_path.display())
            })?;
            serde_json::from_str::<TradeStateFile>(&raw).unwrap_or_default()
        } else {
            TradeStateFile::default()
        };

        let mut store = Self {
            state_path,
            audit_path,
            state,
        };
        store.prune_old();
        Ok(store)
    }

    fn prune_old(&mut self) {
        let cutoff = Utc::now() - Duration::days(STATE_RETENTION_DAYS);
        self.state.auto_buys.retain(|r| r.timestamp >= cutoff);
        self.state.bo_edits.retain(|r| r.timestamp >= cutoff);
        let cmd_cutoff = Utc::now() - Duration::hours(24);
        self.state
            .processed_commands
            .retain(|_, ts| *ts >= cmd_cutoff);
    }

    pub fn was_command_processed(&self, command_id: &str) -> bool {
        let cutoff = Utc::now() - Duration::hours(24);
        self.state
            .processed_commands
            .get(command_id)
            .map(|ts| *ts >= cutoff)
            .unwrap_or(false)
    }

    pub fn mark_command_processed(&mut self, command_id: &str) -> Result<()> {
        self.state
            .processed_commands
            .insert(command_id.to_string(), Utc::now());
        self.persist_state()
    }

    pub fn record_command_skipped(
        &self,
        command_id: &str,
        reason: &str,
        queue_latency_ms: u64,
    ) -> Result<()> {
        let payload = serde_json::json!({
            "command_id": command_id,
            "reason": reason,
            "queue_latency_ms": queue_latency_ms,
        });
        self.append_audit_line("command_skipped", &payload)
    }

    /// Number of real (non-dry-run) autonomous purchases executed in the last 24 hours.
    pub fn real_buys_last_24h(&self) -> u32 {
        let cutoff = Utc::now() - Duration::hours(24);
        self.state
            .auto_buys
            .iter()
            .filter(|r| !r.dry_run && r.timestamp >= cutoff)
            .count() as u32
    }

    /// Whether a real purchase was already executed for this exact listing ID.
    pub fn was_listing_bought(&self, listing_id: &str) -> bool {
        self.state
            .auto_buys
            .iter()
            .any(|r| !r.dry_run && r.listing_id == listing_id)
    }

    /// Number of real Buy Order price edits (`Raised` or `Lowered`) for a skin in the last 24 hours.
    pub fn real_bo_edits_last_24h(&self, market_hash_name: &str) -> u32 {
        let cutoff = Utc::now() - Duration::hours(24);
        self.state
            .bo_edits
            .iter()
            .filter(|r| {
                !r.dry_run
                    && r.timestamp >= cutoff
                    && r.market_hash_name == market_hash_name
                    && matches!(r.action, BoActionKind::Raised | BoActionKind::Lowered)
            })
            .count() as u32
    }

    pub fn record_auto_buy(&mut self, exec: &AutoBuyExecution) -> Result<()> {
        let price_cents = (exec.price_usd * 100.0).round() as u64;
        if !exec.dry_run && exec.bought {
            self.state.auto_buys.push(ExecutedBuyRecord {
                timestamp: Utc::now(),
                listing_id: exec.listing_id.clone(),
                market_hash_name: exec.market_hash_name.clone(),
                price_cents,
                dry_run: false,
            });
            self.persist_state()?;
        }
        self.append_audit_line("auto_buy", exec)
    }

    pub fn record_bo_action(&mut self, exec: &BoActionExecution) -> Result<()> {
        if !exec.dry_run {
            self.state.bo_edits.push(BoEditRecord {
                timestamp: Utc::now(),
                market_hash_name: exec.market_hash_name.clone(),
                action: exec.action,
                old_price_cents: exec.old_price_usd.map(|p| (p * 100.0).round() as u64),
                new_price_cents: exec.new_price_usd.map(|p| (p * 100.0).round() as u64),
                dry_run: false,
            });
            self.persist_state()?;
        }
        self.append_audit_line("bo_action", exec)
    }

    fn persist_state(&mut self) -> Result<()> {
        self.prune_old();
        ensure_parent_dir(&self.state_path)?;
        let json = serde_json::to_string_pretty(&self.state)
            .context("Failed to serialize trade state")?;
        fs::write(&self.state_path, json).with_context(|| {
            format!("Failed to write trade state at {}", self.state_path.display())
        })?;
        Ok(())
    }

    fn append_audit_line<T: Serialize>(&self, event: &str, data: &T) -> Result<()> {
        ensure_parent_dir(&self.audit_path)?;
        let entry = serde_json::json!({
            "ts": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "event": event,
            "data": data,
        });
        let mut line = serde_json::to_string(&entry)
            .context("Failed to serialize trade audit JSONL entry")?;
        line.push('\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.audit_path)
            .with_context(|| {
                format!("Failed to open trade audit log at {}", self.audit_path.display())
            })?;
        file.write_all(line.as_bytes())
            .context("Failed to append to trade audit log")?;
        Ok(())
    }
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create directory {}", parent.display())
            })?;
        }
    }
    Ok(())
}
