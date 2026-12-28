use anyhow::Result;
use async_trait::async_trait;

use crate::domain::knife::KnifeDeal;
use crate::ports::notifier::Notifier;

pub struct ConsoleNotifier;

#[async_trait]
impl Notifier for ConsoleNotifier {
    fn name(&self) -> &'static str {
        "console"
    }

    async fn notify_deal(&self, deal: &KnifeDeal) -> Result<()> {
        let float_str = deal
            .float_value
            .map(|f| format!("{f:.5}"))
            .unwrap_or_else(|| "N/A".to_string());
        let floor_str = deal
            .floor_usd
            .map(|f| format!("${f:.2}"))
            .unwrap_or_else(|| "N/A".to_string());
        let median_sale_str = deal
            .median_sale_usd
            .map(|m| format!("${m:.2}"))
            .unwrap_or_else(|| "N/A".to_string());
        let sales_str = match (deal.sales_7d, deal.sales_30d) {
            (Some(s7), Some(s30)) => format!("{s7} em 7d / {s30} em 30d"),
            _ => "N/A".to_string(),
        };
        let trend_str = deal
            .trend_3v10_pct
            .map(|t| format!("{t:+.1}%"))
            .unwrap_or_else(|| "N/A".to_string());
        let seller_str = match (deal.seller_reliability_pct, deal.seller_median_trade_mins) {
            (Some(ok), Some(m)) => format!("{ok:.0}% ok / {m} min"),
            (None, Some(m)) => format!("{m} min"),
            (Some(ok), None) => format!("{ok:.0}% ok"),
            (None, None) => "N/A".to_string(),
        };
        let low_flt_badge = if deal.low_float_tier { " [★LOW FLOAT]" } else { "" };

        println!("==================================================================");
        println!(
            "{} [{}] {}{}",
            deal.kind.icon(),
            deal.kind.label(),
            deal.market_hash_name,
            low_flt_badge
        );
        println!(
            "   Preço:      R$ {:.2} (${:.2}) | Bench: R$ {:.2} (${:.2} | floor {} | med10 {} | tend. 3v10 {})",
            deal.price_brl,
            deal.price_usd,
            deal.benchmark_brl,
            deal.benchmark_usd,
            floor_str,
            median_sale_str,
            trend_str
        );
        println!(
            "   Desconto:   {:.1}% bruto | Lucro líq. (-2%): +R$ {:.2} (+{:.1}% ROI)",
            deal.gross_discount_pct, deal.net_profit_brl, deal.net_margin_pct
        );
        println!(
            "   Liquidez:   {} | Ref qty: {} | Float: {} | Vendedor: {}",
            sales_str, deal.ref_quantity, float_str, seller_str
        );
        println!("   Comprar:    {}", deal.buy_url);
        println!("==================================================================");

        Ok(())
    }
}
