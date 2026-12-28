use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use reqwest::Client;
use serde_json::json;
use std::time::Duration;
use tracing::info;

use crate::config::{WhatsAppConfig, WhatsAppMode};
use crate::domain::knife::KnifeDeal;
use crate::ports::notifier::Notifier;

/// Official Meta WhatsApp Cloud API adapter.
///
/// Supports:
/// - `WhatsAppMode::Text`: Free-form message with link preview (works inside the 24h customer-service window).
/// - `WhatsAppMode::Template`: Approved Utility template message (works proactively 24/7).
pub struct WhatsAppCloudNotifier {
    http: Client,
    cfg: WhatsAppConfig,
}

impl WhatsAppCloudNotifier {
    pub fn new(cfg: WhatsAppConfig) -> Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .context("Failed to initialize WhatsApp Cloud API HTTP client")?;
        Ok(Self { http, cfg })
    }

    fn endpoint(&self) -> String {
        format!(
            "https://graph.facebook.com/{}/{}/messages",
            self.cfg.api_version, self.cfg.phone_number_id
        )
    }

    fn format_text_body(deal: &KnifeDeal) -> String {
        let float_str = deal
            .float_value
            .map(|f| format!("{f:.5}"))
            .unwrap_or_else(|| "N/A".to_string());
        let trade_str = deal
            .seller_median_trade_mins
            .map(|m| format!("{m} min"))
            .unwrap_or_else(|| "N/A".to_string());

        let sales_str = deal
            .sales_7d
            .map(|s| format!("{s} vendas/7d"))
            .unwrap_or_else(|| format!("{} ref", deal.ref_quantity));

        format!(
            "{} *MY KNIFE, MY LIFE — Oportunidade ({}) no CSFloat!*\n\n\
             *Skin:* {}\n\
             *Preço:* R$ {:.2} (${:.2})\n\
             *Bench (Ref/Floor/Vendas):* R$ {:.2} (${:.2})\n\
             *Desconto bruto:* -{:.1}%\n\
             *Lucro líq. (-2% taxa):* +R$ {:.2} (+{:.1}% ROI)\n\
             *Float:* {} | *Liquidez:* {} | *Trade:* {}\n\n\
             🛒 *Link de compra:*\n{}",
            deal.kind.icon(),
            deal.kind.label(),
            deal.market_hash_name,
            deal.price_brl,
            deal.price_usd,
            deal.benchmark_brl,
            deal.benchmark_usd,
            deal.gross_discount_pct,
            deal.net_profit_brl,
            deal.net_margin_pct,
            float_str,
            sales_str,
            trade_str,
            deal.buy_url
        )
    }

    fn build_payload(&self, deal: &KnifeDeal) -> serde_json::Value {
        match self.cfg.mode {
            WhatsAppMode::Template => {
                let float_str = deal
                    .float_value
                    .map(|f| format!("{f:.5}"))
                    .unwrap_or_else(|| "N/A".to_string());

                json!({
                    "messaging_product": "whatsapp",
                    "to": self.cfg.to_number,
                    "type": "template",
                    "template": {
                        "name": self.cfg.template_name,
                        "language": { "code": self.cfg.template_lang },
                        "components": [
                            {
                                "type": "body",
                                "parameters": [
                                    { "type": "text", "text": deal.market_hash_name },
                                    { "type": "text", "text": format!("R$ {:.2} (${:.2})", deal.price_brl, deal.price_usd) },
                                    { "type": "text", "text": format!("-{:.1}% | +R$ {:.2} (+{:.1}% líq.)", deal.gross_discount_pct, deal.net_profit_brl, deal.net_margin_pct) },
                                    { "type": "text", "text": format!("Float {} | {} ref", float_str, deal.ref_quantity) },
                                    { "type": "text", "text": deal.buy_url }
                                ]
                            }
                        ]
                    }
                })
            }
            WhatsAppMode::Text | WhatsAppMode::Console => {
                json!({
                    "messaging_product": "whatsapp",
                    "recipient_type": "individual",
                    "to": self.cfg.to_number,
                    "type": "text",
                    "text": {
                        "preview_url": true,
                        "body": Self::format_text_body(deal)
                    }
                })
            }
        }
    }
}

#[async_trait]
impl Notifier for WhatsAppCloudNotifier {
    fn name(&self) -> &'static str {
        "whatsapp-cloud-api"
    }

    async fn notify_deal(&self, deal: &KnifeDeal) -> Result<()> {
        let payload = self.build_payload(deal);
        let resp = self
            .http
            .post(self.endpoint())
            .bearer_auth(&self.cfg.access_token)
            .json(&payload)
            .send()
            .await
            .context("Failed to send request to Meta WhatsApp Cloud API")?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();

        if !status.is_success() {
            bail!("Meta WhatsApp Cloud API returned HTTP {status}: {body}");
        }

        info!(
            listing_id = %deal.listing_id,
            skin = %deal.market_hash_name,
            mode = ?self.cfg.mode,
            "WhatsApp alert delivered via Meta Cloud API"
        );
        Ok(())
    }
}
