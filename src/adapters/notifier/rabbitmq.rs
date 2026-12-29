use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use lapin::{
    BasicProperties, Connection, ConnectionProperties, ExchangeKind,
    options::{BasicPublishOptions, ConfirmSelectOptions, ExchangeDeclareOptions},
    types::FieldTable,
};
use serde::Serialize;
use std::collections::BTreeMap;
use tracing::info;

use crate::config::RabbitMqConfig;
use crate::domain::knife::KnifeDeal;
use crate::ports::notifier::Notifier;

/// Channel-agnostic event payload matching `notify-hub`'s `NotificationEvent` contract.
#[derive(Debug, Clone, Serialize)]
pub struct NotificationEvent {
    pub source: String,
    pub event_type: String,
    pub severity: String,
    pub title: String,
    pub message: String,
    pub url: String,
    pub url_text: String,
    pub metadata: BTreeMap<String, String>,
    pub timestamp: String,
}

impl NotificationEvent {
    pub fn from_deal(deal: &KnifeDeal) -> Self {
        let mut metadata = BTreeMap::new();
        metadata.insert(
            "Preço".to_string(),
            format!("R$ {:.2} (${:.2})", deal.price_brl, deal.price_usd),
        );
        metadata.insert(
            "Benchmark".to_string(),
            format!("R$ {:.2} (${:.2})", deal.benchmark_brl, deal.benchmark_usd),
        );
        metadata.insert(
            "Lucro Líq. (-2%)".to_string(),
            format!("+R$ {:.2} (+{:.1}% ROI)", deal.net_profit_brl, deal.net_margin_pct),
        );
        if let Some(s7d) = deal.sales_7d {
            metadata.insert("Giro (7d)".to_string(), format!("{s7d} vendas"));
        }
        if let Some(flt) = deal.float_value {
            let tag = if deal.low_float_tier { " (LOW!)" } else { "" };
            metadata.insert("Float".to_string(), format!("{flt:.5}{tag}"));
        }
        if let Some(rel) = deal.seller_reliability_pct {
            metadata.insert("Vendedor".to_string(), format!("{rel:.0}% ok"));
        }

        let trend_note = deal
            .trend_3v10_pct
            .map(|t| format!(" | Tendência 3v10: {t:+.1}%"))
            .unwrap_or_default();

        Self {
            source: "my-knife-my-life".to_string(),
            event_type: "deal_found".to_string(),
            severity: "success".to_string(),
            title: format!("[{}] {}", deal.kind.label(), deal.market_hash_name),
            message: format!(
                "Desconto {:.1}% bruto abaixo do benchmark triplo{trend_note}",
                deal.gross_discount_pct
            ),
            url: deal.buy_url.clone(),
            url_text: "🔪 Abrir no CSFloat".to_string(),
            metadata,
            timestamp: Utc::now().to_rfc3339(),
        }
    }
}

pub struct RabbitMqNotifier {
    cfg: RabbitMqConfig,
}

impl RabbitMqNotifier {
    pub fn new(cfg: RabbitMqConfig) -> Self {
        Self { cfg }
    }
}

#[async_trait]
impl Notifier for RabbitMqNotifier {
    fn name(&self) -> &'static str {
        "rabbitmq"
    }

    async fn notify_deal(&self, deal: &KnifeDeal) -> Result<()> {
        let event = NotificationEvent::from_deal(deal);
        let payload = serde_json::to_vec(&event)
            .context("Failed to serialize NotificationEvent for RabbitMQ")?;

        // Connect on demand so idle 24/7 watch loops keep ~5 MB RAM and never hold stale TCP sockets.
        let conn = Connection::connect(&self.cfg.url, ConnectionProperties::default())
            .await
            .context("Failed to connect to RabbitMQ broker")?;
        let channel = conn
            .create_channel()
            .await
            .context("Failed to open RabbitMQ channel")?;

        channel
            .confirm_select(ConfirmSelectOptions::default())
            .await
            .context("Failed to enable RabbitMQ publisher confirms")?;

        channel
            .exchange_declare(
                &self.cfg.exchange,
                ExchangeKind::Topic,
                ExchangeDeclareOptions {
                    durable: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await
            .with_context(|| format!("Failed to declare exchange '{}'", self.cfg.exchange))?;

        let confirm = channel
            .basic_publish(
                &self.cfg.exchange,
                &self.cfg.routing_key,
                BasicPublishOptions::default(),
                &payload,
                BasicProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2), // persistent message
            )
            .await
            .context("Failed to publish deal event to RabbitMQ")?
            .await
            .context("RabbitMQ broker did not confirm published message")?;

        if confirm.is_nack() {
            anyhow::bail!("RabbitMQ broker NACKed published message");
        }

        info!(
            exchange = %self.cfg.exchange,
            routing_key = %self.cfg.routing_key,
            listing_id = %deal.listing_id,
            "Deal event published to RabbitMQ"
        );

        let _ = conn.close(200, "published").await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::knife::ItemKind;

    #[test]
    fn builds_notify_hub_compatible_json_event() {
        let deal = KnifeDeal {
            listing_id: "1057436002169262069".to_string(),
            kind: ItemKind::Glove,
            market_hash_name: "★ Sport Gloves | Frosty (Field-Tested)".to_string(),
            wear_name: "Field-Tested".to_string(),
            float_value: Some(0.15821),
            low_float_tier: true,
            paint_seed: Some(123),
            price_usd: 143.36,
            price_brl: 814.00,
            benchmark_usd: 154.32,
            benchmark_brl: 876.23,
            floor_usd: Some(158.00),
            median_sale_usd: Some(168.92),
            trend_3v10_pct: Some(-2.7),
            sales_7d: Some(40),
            sales_30d: Some(40),
            ref_quantity: 217,
            gross_discount_pct: 7.1,
            net_profit_brl: 44.71,
            net_margin_pct: 5.5,
            buy_url: "https://csfloat.com/item/1057436002169262069".to_string(),
            seller_median_trade_mins: Some(10),
            seller_reliability_pct: Some(98.0),
        };

        let event = NotificationEvent::from_deal(&deal);
        let json = serde_json::to_value(&event).unwrap();

        assert_eq!(json["source"], "my-knife-my-life");
        assert_eq!(json["event_type"], "deal_found");
        assert_eq!(json["severity"], "success");
        assert_eq!(json["url"], "https://csfloat.com/item/1057436002169262069");
        assert!(json["title"].as_str().unwrap().contains("Sport Gloves | Frosty"));
        assert!(json["metadata"]["Float"].as_str().unwrap().contains("(LOW!)"));
    }
}
