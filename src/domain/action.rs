use chrono::{DateTime, Utc};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::domain::knife::{HybridProperties, ItemKind};

/// Master kill-switch / execution mode for the `trade-executor` worker (`EXECUTOR_MODE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutorMode {
    /// Worker stays idle and does not execute or consume action commands.
    Off,
    /// Consumes action commands live, validates guardrails + availability, measures latency,
    /// logs to `trade_audit.jsonl`, and alerts Telegram WITHOUT spending real funds.
    DryRun,
    /// Executes real CSFloat mutations (`POST /listings/buy`, `POST/PATCH/DELETE /buy-orders`).
    On,
}

/// How producers (`radar`, `radar-bo`, `bo-manager`) dispatch autonomous actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ActionsMode {
    /// Do not execute or publish autonomous actions (alerts only).
    Off,
    /// Execute inline directly against CSFloat API (useful for standalone CLI without RabbitMQ).
    Direct,
    /// Publish agnostic `ActionCommand` messages to RabbitMQ `actions.topic` for `trade-executor`.
    Rabbitmq,
}

/// Agnostic command envelope published by producers onto `actions.topic`
/// and consumed serially (`prefetch = 1`) by the single `trade-executor` worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionCommand {
    /// Deterministic idempotency key (e.g. `buy:<listing_id>` or `bo:update:<order_id>:<new_cents>`).
    pub command_id: String,
    /// Producer identity (`radar`, `radar-bo`, `bo-manager`, `cli`).
    pub source: String,
    /// UTC timestamp when the producer detected and emitted the command (used to measure E2E latency).
    pub created_at: DateTime<Utc>,
    /// Optional expiration timestamp; stale commands (e.g. old snipes) are safely dropped instead of executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    /// Concrete action payload.
    pub action: ActionPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionPayload {
    BuyListing {
        listing_id: String,
        kind: ItemKind,
        market_hash_name: String,
        float_value: Option<f64>,
        price_cents: u64,
        price_brl: f64,
        benchmark_usd: f64,
        net_profit_brl: f64,
        net_margin_pct: f64,
        sales_7d: Option<u32>,
        trend_3v10_pct: Option<f64>,
        seller_reliability_pct: Option<f64>,
        buy_url: String,
    },
    BoCreate {
        market_hash_name: String,
        max_price_cents: u64,
        max_price_brl: f64,
        quantity: u32,
        hybrid_properties: Option<HybridProperties>,
        floor_usd: f64,
        median_sale_usd: f64,
        #[serde(default)]
        net_profit_brl: Option<f64>,
        #[serde(default)]
        gross_discount_pct: Option<f64>,
        expected_roi_pct: f64,
        #[serde(default)]
        sales_7d: Option<u32>,
        #[serde(default)]
        trend_3v10_pct: Option<f64>,
        #[serde(default)]
        fills_summary: Option<String>,
        reason: String,
        item_url: Option<String>,
    },
    BoUpdate {
        order_id: String,
        market_hash_name: String,
        old_price_cents: u64,
        new_price_cents: u64,
        new_price_brl: f64,
        quantity: u32,
        hybrid_properties: Option<HybridProperties>,
        floor_usd: Option<f64>,
        median_sale_usd: Option<f64>,
        #[serde(default)]
        net_profit_brl: Option<f64>,
        #[serde(default)]
        gross_discount_pct: Option<f64>,
        expected_roi_pct: f64,
        #[serde(default)]
        sales_7d: Option<u32>,
        #[serde(default)]
        trend_3v10_pct: Option<f64>,
        reason: String,
        item_url: Option<String>,
    },
    BoCancel {
        order_id: String,
        market_hash_name: String,
        old_price_cents: u64,
        float_filter: Option<String>,
        floor_usd: Option<f64>,
        median_sale_usd: Option<f64>,
        #[serde(default)]
        sales_7d: Option<u32>,
        #[serde(default)]
        trend_3v10_pct: Option<f64>,
        reason: String,
        item_url: Option<String>,
    },
}

impl ActionCommand {
    /// RabbitMQ topic routing key under `actions.topic`.
    pub fn routing_key(&self) -> &'static str {
        match &self.action {
            ActionPayload::BuyListing { .. } => "csfloat.action.buy",
            ActionPayload::BoCreate { .. } => "csfloat.action.bo.create",
            ActionPayload::BoUpdate { .. } => "csfloat.action.bo.update",
            ActionPayload::BoCancel { .. } => "csfloat.action.bo.cancel",
        }
    }

    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at.map(|exp| now > exp).unwrap_or(false)
    }

    pub fn queue_latency_ms(&self, now: DateTime<Utc>) -> u64 {
        (now - self.created_at).num_milliseconds().max(0) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn serializes_and_routes_agnostic_action_commands() {
        let now = Utc::now();
        let cmd = ActionCommand {
            command_id: "buy:1058708457403846422".to_string(),
            source: "radar".to_string(),
            created_at: now - Duration::milliseconds(120),
            expires_at: Some(now + Duration::seconds(20)),
            action: ActionPayload::BuyListing {
                listing_id: "1058708457403846422".to_string(),
                kind: ItemKind::Glove,
                market_hash_name: "★ Sport Gloves | Bronze Morph (Minimal Wear)".to_string(),
                float_value: Some(0.115),
                price_cents: 10_800,
                price_brl: 617.0,
                benchmark_usd: 118.0,
                net_profit_brl: 42.0,
                net_margin_pct: 6.8,
                sales_7d: Some(30),
                trend_3v10_pct: Some(0.5),
                seller_reliability_pct: Some(99.0),
                buy_url: "https://csfloat.com/item/1058708457403846422".to_string(),
            },
        };

        assert_eq!(cmd.routing_key(), "csfloat.action.buy");
        assert!(!cmd.is_expired(now));
        assert!(cmd.queue_latency_ms(now) >= 120);

        let json = serde_json::to_string(&cmd).unwrap();
        let decoded: ActionCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.command_id, cmd.command_id);
        assert_eq!(decoded.routing_key(), "csfloat.action.buy");
    }
}
