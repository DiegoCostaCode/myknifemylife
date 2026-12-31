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
use crate::domain::analyzer::CSFLOAT_SELL_FEE_RATE;
use crate::domain::knife::{
    AutoBuyExecution, BoActionExecution, BuyOrderOpportunity, KnifeDeal, buy_order_pattern_hint,
    infer_item_kind_from_name, recommended_buy_order_float_filter, shorten_wear_in_name,
};
use crate::ports::notifier::Notifier;

/// Ordered key-value field for compact Telegram cards (`notify-hub`).
/// An empty `label` and `value` renders as a visual blank-line separator.
#[derive(Debug, Clone, Serialize)]
pub struct EventField {
    pub label: String,
    pub value: String,
}

impl EventField {
    fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
        }
    }

    fn separator() -> Self {
        Self {
            label: String::new(),
            value: String::new(),
        }
    }
}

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
    pub compact: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<EventField>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    pub timestamp: String,
}

fn liquidity_label(sales_7d: u32) -> &'static str {
    if sales_7d >= 25 {
        "🔥 Muito rápida"
    } else if sales_7d >= 15 {
        "🟢 Rápida"
    } else if sales_7d >= 8 {
        "🟡 Média"
    } else {
        "🔴 Lenta"
    }
}

fn format_trend_tag(trend_3v10: Option<f64>) -> String {
    match trend_3v10 {
        Some(t) if t >= 2.0 => format!(" (📈 {t:+.1}%)"),
        Some(t) if t <= -2.0 => format!(" (📉 {t:+.1}%)"),
        Some(t) => format!(" (↔️ {t:+.1}%)"),
        None => String::new(),
    }
}

impl NotificationEvent {
    pub fn from_deal(deal: &KnifeDeal) -> Self {
        let floor_text = match (deal.floor_usd, deal.median_sale_usd) {
            (Some(f), Some(m)) => format!("${f:.2} (méd ${m:.2})"),
            (Some(f), None) => format!("${f:.2}"),
            (None, Some(m)) => format!("méd ${m:.2}"),
            (None, None) => format!("${:.2}", deal.benchmark_usd),
        };

        let mut fields = vec![
            EventField::new(
                "💰 Lucro (-2%)",
                format!("+R$ {:.0} (+{:.1}%)", deal.net_profit_brl, deal.net_margin_pct),
            ),
            EventField::new("📉 Desconto", format!("{:.1}%", deal.gross_discount_pct)),
            EventField::separator(),
            EventField::new(
                "🛒 Comprar agora",
                format!("${:.2} (R$ {:.0})", deal.price_usd, deal.price_brl),
            ),
            EventField::new("🏷️ Menor anúncio", floor_text),
        ];

        if let Some(min_offer) = deal.min_offer_usd.filter(|&p| p > 0.0) {
            let bargain_roi = ((deal.benchmark_usd * (1.0 - CSFLOAT_SELL_FEE_RATE) - min_offer)
                / min_offer)
                * 100.0;
            fields.push(EventField::new(
                "🤝 Barganha",
                format!("mín ${min_offer:.2} ({bargain_roi:+.1}% líq.)"),
            ));
        }

        fields.push(EventField::separator());

        if let Some(s7d) = deal.sales_7d {
            fields.push(EventField::new(
                "⚡ Liquidez",
                format!(
                    "{s7d}/7d · {}{}",
                    liquidity_label(s7d),
                    format_trend_tag(deal.trend_3v10_pct)
                ),
            ));
        }
        if let Some(flt) = deal.float_value {
            let tag = if deal.low_float_tier { " 🔥 BAIXO" } else { "" };
            fields.push(EventField::new("🎯 Float", format!("{flt:.5}{tag}")));
        }
        if let Some(rel) = deal.seller_reliability_pct {
            let speed = deal
                .seller_median_trade_mins
                .map(|m| format!(" (~{m}m)"))
                .unwrap_or_default();
            fields.push(EventField::new("🛡️ Vendedor", format!("{rel:.0}% ok{speed}")));
        }

        let short_skin = shorten_wear_in_name(&deal.market_hash_name);

        Self {
            source: "my-knife-my-life".to_string(),
            event_type: "deal_found".to_string(),
            severity: "warning".to_string(),
            title: "🚨 OPORTUNIDADE · COMPRAR AGORA".to_string(),
            message: format!("{} {}", deal.kind.icon(), short_skin),
            url: deal.buy_url.clone(),
            url_text: "⚡ Comprar no CSFloat".to_string(),
            compact: true,
            fields,
            metadata: BTreeMap::new(),
            timestamp: Utc::now().to_rfc3339(),
        }
    }

    pub fn from_buy_order(opp: &BuyOrderOpportunity) -> Self {
        let top_bo = opp
            .top_buy_order_usd
            .map(|p| format!("${p:.2} ({}x)", opp.top_buy_order_qty.unwrap_or(1)))
            .unwrap_or_else(|| "nenhuma".to_string());

        let float_guide = recommended_buy_order_float_filter(opp.kind, &opp.market_hash_name);
        let bargain_text = match opp.floor_min_offer_usd.filter(|&p| p > 0.0) {
            Some(min_offer) => {
                let bargain_roi = ((opp.fair_resale_usd * (1.0 - CSFLOAT_SELL_FEE_RATE)
                    - min_offer)
                    / min_offer)
                    * 100.0;
                let flt_suffix = opp
                    .floor_float_value
                    .map(|f| format!(" · float {f:.3}"))
                    .unwrap_or_default();
                if bargain_roi >= 2.0 {
                    format!("mín ${min_offer:.2} ({bargain_roi:+.1}% líq.){flt_suffix}")
                } else {
                    format!("mín ${min_offer:.2} (sem margem){flt_suffix}")
                }
            }
            None => "desativada".to_string(),
        };

        let mut fields = vec![
            EventField::new(
                "💰 Lucro (-2%)",
                format!("+R$ {:.0} (+{:.1}%)", opp.net_profit_brl, opp.net_margin_pct),
            ),
            EventField::new("📉 Desconto", format!("{:.1}%", opp.gross_discount_pct)),
            EventField::separator(),
            EventField::new(
                "🎯 Encomendar",
                format!("${:.2} (R$ {:.0})", opp.suggested_bid_usd, opp.suggested_bid_brl),
            ),
            EventField::new("🎚️ Float ideal", float_guide),
            EventField::new("🥇 Maior encomenda", top_bo),
            EventField::new(
                "🏷️ Menor anúncio",
                format!("${:.2} (méd ${:.2})", opp.floor_usd, opp.median_sale_usd),
            ),
            EventField::new("🤝 Barganha", bargain_text),
            EventField::separator(),
            EventField::new(
                "⚡ Liquidez",
                format!(
                    "{}/7d · {}{}",
                    opp.sales_7d,
                    liquidity_label(opp.sales_7d),
                    format_trend_tag(opp.trend_3v10_pct)
                ),
            ),
            EventField::new(
                "✅ Fechamentos",
                format!(
                    "{}x/30d ({}x/7d) · méd ${:.2}",
                    opp.fills_at_target_30d, opp.fills_at_target_7d, opp.avg_fill_usd
                ),
            ),
        ];

        if let Some(hint) = buy_order_pattern_hint(&opp.market_hash_name) {
            fields.push(EventField::new("🎨 Padrão", hint));
        }

        let short_skin = shorten_wear_in_name(&opp.market_hash_name);

        Self {
            source: "my-knife-my-life".to_string(),
            event_type: "buy_order_found".to_string(),
            severity: "info".to_string(),
            title: "📌 ENCOMENDA".to_string(),
            message: format!("{} {}", opp.kind.icon(), short_skin),
            url: opp.item_url.clone(),
            url_text: "📌 Abrir no CSFloat".to_string(),
            compact: true,
            fields,
            metadata: BTreeMap::new(),
            timestamp: Utc::now().to_rfc3339(),
        }
    }

    /// Ultra-compact 2-line execution receipt delivered right after the full SNIPE card.
    pub fn from_auto_buy(exec: &AutoBuyExecution) -> Self {
        let line1 = if exec.bought {
            format!(
                "✅ Sim · ${:.2} (R$ {:.0})",
                exec.price_usd, exec.price_brl
            )
        } else {
            match &exec.outcome_reason {
                Some(reason) => format!("❌ Não · {reason}"),
                None => "❌ Não".to_string(),
            }
        };

        let mut fields = vec![EventField::new("Comprou", line1)];

        let mut telemetry_parts: Vec<String> = Vec::new();
        if let Some(total_ms) = exec.total_latency_ms {
            let q = exec
                .queue_latency_ms
                .map(|q| format!(" (fila {q}ms)"))
                .unwrap_or_default();
            telemetry_parts.push(format!("{total_ms}ms{q}"));
        }
        if exec.bought {
            if let Some(bal) = exec.balance_after_usd {
                telemetry_parts.push(format!("Saldo ${bal:.2}"));
            }
        }
        if !telemetry_parts.is_empty() {
            fields.push(EventField::new("⏱️", telemetry_parts.join(" · ")));
        }
        if exec.dry_run {
            fields.push(EventField::separator());
            fields.push(EventField::new(
                "ℹ️ Modo simulação",
                "Nada foi executado de verdade! Habilite nas opções.",
            ));
        }

        let short_skin = shorten_wear_in_name(&exec.market_hash_name);

        Self {
            source: "my-knife-my-life".to_string(),
            event_type: "auto_buy_executed".to_string(),
            severity: if exec.bought { "critical" } else { "warning" }.to_string(),
            title: "⚡ COMPRA AUTOMÁTICA".to_string(),
            message: format!("{} {}", exec.kind.icon(), short_skin),
            url: exec.buy_url.clone(),
            url_text: "🔗 Abrir no CSFloat".to_string(),
            compact: true,
            fields,
            metadata: BTreeMap::new(),
            timestamp: Utc::now().to_rfc3339(),
        }
    }

    /// Unified Buy Order card (`📌 ENCOMENDA · BUY ORDER`) with an extra autonomous action section
    /// at the bottom so all Buy Order alerts share one consistent visual layout.
    pub fn from_bo_action(exec: &BoActionExecution) -> Self {
        let kind = exec
            .kind
            .unwrap_or_else(|| infer_item_kind_from_name(&exec.market_hash_name));
        let mut fields = Vec::new();

        // Block 1: Profit & discount (same top block as `from_buy_order`)
        match (exec.net_profit_brl, exec.expected_roi_pct) {
            (Some(brl), Some(roi)) => {
                fields.push(EventField::new(
                    "💰 Lucro (-2%)",
                    format!("+R$ {brl:.0} ({roi:+.1}%)"),
                ));
            }
            (None, Some(roi)) => {
                fields.push(EventField::new("💰 Retorno líq. (-2%)", format!("{roi:+.1}%")));
            }
            _ => {}
        }
        if let Some(disc) = exec.gross_discount_pct {
            fields.push(EventField::new("📉 Desconto", format!("{disc:.1}%")));
        }

        if !fields.is_empty() {
            fields.push(EventField::separator());
        }

        // Block 2: Order pricing, float & market reference
        if let (Some(new_usd), Some(new_brl)) = (exec.new_price_usd, exec.new_price_brl) {
            fields.push(EventField::new(
                "🎯 Encomendar",
                format!("${new_usd:.2} (R$ {new_brl:.0})"),
            ));
        } else if let Some(old_usd) = exec.old_price_usd {
            fields.push(EventField::new("💵 Lance anterior", format!("${old_usd:.2}")));
        }

        let float_display = exec
            .float_filter
            .clone()
            .unwrap_or_else(|| "Livre".to_string());
        fields.push(EventField::new("🎚️ Float", float_display));

        match (exec.floor_usd, exec.median_sale_usd) {
            (Some(f), Some(m)) => {
                fields.push(EventField::new("🏷️ Menor anúncio", format!("${f:.2} (méd ${m:.2})")));
            }
            (Some(f), None) => {
                fields.push(EventField::new("🏷️ Menor anúncio", format!("${f:.2}")));
            }
            (None, Some(m)) => {
                fields.push(EventField::new("🏷️ Média (10v)", format!("${m:.2}")));
            }
            _ => {}
        }

        if let Some(s7d) = exec.sales_7d {
            fields.push(EventField::new(
                "⚡ Liquidez",
                format!(
                    "{s7d}/7d · {}{}",
                    liquidity_label(s7d),
                    format_trend_tag(exec.trend_3v10_pct)
                ),
            ));
        }
        if let Some(fills) = &exec.fills_summary {
            fields.push(EventField::new("✅ Fechamentos", fills.clone()));
        }

        // Block 3: Autonomous action section (extra section on the unified Encomenda card)
        fields.push(EventField::separator());
        let action_summary = match (exec.old_price_usd, exec.new_price_usd) {
            (Some(old), Some(new)) => {
                format!("{} · ${old:.2} → ${new:.2}", exec.action.label_pt())
            }
            (None, Some(new)) => format!("{} · ${new:.2}", exec.action.label_pt()),
            (Some(old), None) => format!("{} · era ${old:.2}", exec.action.label_pt()),
            _ => exec.action.label_pt().to_string(),
        };
        fields.push(EventField::new("🤖 Ação", action_summary));
        fields.push(EventField::new("📝 Motivo", exec.reason.clone()));
        if let Some(total_ms) = exec.total_latency_ms {
            let q = exec
                .queue_latency_ms
                .map(|q| format!(" (fila {q}ms)"))
                .unwrap_or_default();
            fields.push(EventField::new("⏱️ Latência", format!("{total_ms}ms{q}")));
        }
        if exec.dry_run {
            fields.push(EventField::separator());
            fields.push(EventField::new(
                "ℹ️ Modo simulação",
                "Nada foi executado de verdade! Habilite nas opções.",
            ));
        }

        let short_skin = shorten_wear_in_name(&exec.market_hash_name);

        Self {
            source: "my-knife-my-life".to_string(),
            event_type: "bo_action_executed".to_string(),
            severity: "info".to_string(),
            title: "📌 ENCOMENDA".to_string(),
            message: format!("{} {}", kind.icon(), short_skin),
            url: exec
                .item_url
                .clone()
                .unwrap_or_else(|| "https://csfloat.com/profile/buy-orders".to_string()),
            url_text: "📌 Abrir no CSFloat".to_string(),
            compact: true,
            fields,
            metadata: BTreeMap::new(),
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

    async fn publish_event(
        &self,
        event: &NotificationEvent,
        ref_id: &str,
        routing_key_override: Option<&str>,
    ) -> Result<()> {
        let routing_key = routing_key_override.unwrap_or(&self.cfg.routing_key);
        let payload = serde_json::to_vec(event)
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
                routing_key,
                BasicPublishOptions::default(),
                &payload,
                BasicProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2), // persistent message
            )
            .await
            .context("Failed to publish event to RabbitMQ")?
            .await
            .context("RabbitMQ broker did not confirm published message")?;

        if confirm.is_nack() {
            anyhow::bail!("RabbitMQ broker NACKed published message");
        }

        info!(
            exchange = %self.cfg.exchange,
            routing_key,
            event_type = %event.event_type,
            ref_id,
            "Notification event published to RabbitMQ"
        );

        let _ = conn.close(200, "published").await;
        Ok(())
    }
}

#[async_trait]
impl Notifier for RabbitMqNotifier {
    fn name(&self) -> &'static str {
        "rabbitmq"
    }

    async fn notify_deal(&self, deal: &KnifeDeal) -> Result<()> {
        let event = NotificationEvent::from_deal(deal);
        self.publish_event(&event, &deal.listing_id, None).await
    }

    async fn notify_buy_order(&self, opp: &BuyOrderOpportunity) -> Result<()> {
        let event = NotificationEvent::from_buy_order(opp);
        self.publish_event(&event, &opp.listing_id, None).await
    }

    async fn notify_auto_buy(&self, exec: &AutoBuyExecution) -> Result<()> {
        let event = NotificationEvent::from_auto_buy(exec);
        self.publish_event(&event, &exec.listing_id, Some("csfloat.trade.bought"))
            .await
    }

    async fn notify_bo_action(&self, exec: &BoActionExecution) -> Result<()> {
        let event = NotificationEvent::from_bo_action(exec);
        self.publish_event(&event, &exec.order_id, Some("csfloat.bo.managed"))
            .await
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
            min_offer_usd: Some(136.19),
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
        assert_eq!(json["compact"], true);
        assert_eq!(json["url"], "https://csfloat.com/item/1057436002169262069");
        assert_eq!(json["title"], "🚨 OPORTUNIDADE · COMPRAR AGORA");
        assert!(json["message"].as_str().unwrap().contains("Sport Gloves | Frosty (FT)"));
        let fields = json["fields"].as_array().unwrap();
        assert!(fields.iter().any(|f| f["label"] == "🎯 Float" && f["value"].as_str().unwrap().contains("BAIXO")));
    }

    #[test]
    fn builds_notify_hub_compatible_buy_order_event() {
        let opp = BuyOrderOpportunity {
            listing_id: "1055959894013906263".to_string(),
            kind: ItemKind::Glove,
            market_hash_name: "★ Hand Wraps | CAUTION! (Minimal Wear)".to_string(),
            floor_usd: 166.20,
            floor_min_offer_usd: Some(149.58),
            floor_float_value: Some(0.1214),
            median_sale_usd: 165.89,
            fair_resale_usd: 165.89,
            target_bid_usd: 155.93,
            top_buy_order_usd: Some(154.00),
            top_buy_order_qty: Some(1),
            suggested_bid_usd: 155.00,
            suggested_bid_brl: 880.57,
            gross_discount_pct: 6.56,
            net_profit_brl: 43.01,
            net_margin_pct: 4.88,
            fills_at_target_30d: 12,
            fills_at_target_7d: 3,
            avg_fill_usd: 148.50,
            min_real_sale_usd: 128.00,
            p10_real_sale_usd: 130.90,
            sales_7d: 18,
            sales_30d: 40,
            trend_3v10_pct: Some(-1.7),
            ref_quantity: 120,
            item_url: "https://csfloat.com/item/1055959894013906263".to_string(),
        };

        let event = NotificationEvent::from_buy_order(&opp);
        let json = serde_json::to_value(&event).unwrap();

        assert_eq!(json["event_type"], "buy_order_found");
        assert_eq!(json["compact"], true);
        assert_eq!(json["url"], "https://csfloat.com/item/1055959894013906263");
        assert_eq!(json["title"], "📌 ENCOMENDA");
        assert!(json["message"].as_str().unwrap().contains("CAUTION! (MW)"));
        let fields = json["fields"].as_array().unwrap();
        assert!(fields.iter().any(|f| f["label"] == "🎯 Encomendar" && f["value"].as_str().unwrap().contains("$155.00")));
        assert!(fields.iter().any(|f| f["label"] == "🎚️ Float ideal" && f["value"] == "0.07 - 0.135"));
        assert!(fields.iter().any(|f| f["label"] == "🤝 Barganha" && f["value"].as_str().unwrap().contains("mín $149.58")));
        assert!(fields.iter().any(|f| f["label"] == "✅ Fechamentos" && f["value"].as_str().unwrap().contains("méd $148.50")));
    }
}
