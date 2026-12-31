use anyhow::Result;
use async_trait::async_trait;

use crate::domain::knife::{
    AutoBuyExecution, BoActionExecution, BuyOrderOpportunity, KnifeDeal,
};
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

    async fn notify_buy_order(&self, opp: &BuyOrderOpportunity) -> Result<()> {
        let top_bo = opp
            .top_buy_order_usd
            .map(|p| format!("${p:.2} (qty {})", opp.top_buy_order_qty.unwrap_or(1)))
            .unwrap_or_else(|| "nenhuma".to_string());
        let trend = opp
            .trend_3v10_pct
            .map(|t| format!("{t:+.1}%"))
            .unwrap_or_else(|| "N/A".to_string());

        println!("==================================================================");
        println!("{} [ENCOMENDA] {}", opp.kind.icon(), opp.market_hash_name);
        println!(
            "   Lance #1:   R$ {:.2} (${:.2}) | Maior BO: {}",
            opp.suggested_bid_brl, opp.suggested_bid_usd, top_bo
        );
        println!(
            "   Revenda:    ${:.2} (floor ${:.2} | med10 ${:.2} | tend. {})",
            opp.fair_resale_usd, opp.floor_usd, opp.median_sale_usd, trend
        );
        println!(
            "   Retorno:    {:.1}% bruto | +R$ {:.2} (+{:.1}% ROI líq. -2%)",
            opp.gross_discount_pct, opp.net_profit_brl, opp.net_margin_pct
        );
        println!(
            "   Fills hist: {} em 30d ({} em 7d) | P10 ${:.2} | mín ${:.2} | giro: {} em 7d",
            opp.fills_at_target_30d,
            opp.fills_at_target_7d,
            opp.p10_real_sale_usd,
            opp.min_real_sale_usd,
            opp.sales_7d
        );
        println!("   Floor URL:  {}", opp.item_url);
        println!("==================================================================");

        Ok(())
    }

    async fn notify_auto_buy(&self, exec: &AutoBuyExecution) -> Result<()> {
        let mode = if exec.dry_run { " [DRY-RUN]" } else { "" };
        let status = if exec.bought {
            "✅ Comprou: SIM".to_string()
        } else {
            match &exec.outcome_reason {
                Some(r) => format!("❌ Comprou: NÃO ({r})"),
                None => "❌ Comprou: NÃO".to_string(),
            }
        };
        let bal = exec
            .balance_after_usd
            .filter(|_| exec.bought)
            .map(|b| format!(" | Saldo aprox.: ${b:.2}"))
            .unwrap_or_default();
        println!("==================================================================");
        println!(
            "⚡ [AUTO-BUY{mode}] {} {}  →  {status}",
            exec.kind.icon(),
            exec.market_hash_name
        );
        println!(
            "   Preço:      R$ {:.2} (${:.2}) | Bench: ${:.2}{bal}",
            exec.price_brl, exec.price_usd, exec.benchmark_usd
        );
        println!(
            "   Lucro est.: +R$ {:.2} (+{:.1}% líq. -2%)",
            exec.net_profit_brl, exec.net_margin_pct
        );
        if let Some(total_ms) = exec.total_latency_ms {
            let q = exec.queue_latency_ms.unwrap_or(0);
            println!("   Latência:   {total_ms}ms (fila {q}ms)");
        }
        println!("   Item URL:   {}", exec.buy_url);
        println!("==================================================================");
        Ok(())
    }

    async fn notify_bo_action(&self, exec: &BoActionExecution) -> Result<()> {
        let mode = if exec.dry_run { " [DRY-RUN]" } else { "" };
        let flt = exec.float_filter.as_deref().unwrap_or("livre");
        let price_line = match (exec.old_price_usd, exec.new_price_usd, exec.new_price_brl) {
            (Some(old), Some(new), Some(brl)) => {
                format!("${old:.2} -> ${new:.2} (R$ {brl:.0})")
            }
            (None, Some(new), Some(brl)) => format!("${new:.2} (R$ {brl:.0})"),
            (Some(old), None, _) => format!("${old:.2} -> CANCELADA"),
            _ => "-".to_string(),
        };
        let roi_line = exec
            .expected_roi_pct
            .map(|r| format!(" | ROI líq.: {r:+.1}%"))
            .unwrap_or_default();
        println!("==================================================================");
        println!(
            "🤖 [AUTO-BO {}{mode}] {} (float: {flt})",
            exec.action.label_pt(),
            exec.market_hash_name
        );
        println!("   Valor:      {price_line}{roi_line}");
        println!("   Motivo:     {}", exec.reason);
        if let Some(total_ms) = exec.total_latency_ms {
            let q = exec.queue_latency_ms.unwrap_or(0);
            println!("   Latência:   {total_ms}ms (fila {q}ms)");
        }
        if let Some(url) = &exec.item_url {
            println!("   Floor URL:  {url}");
        }
        println!("==================================================================");
        Ok(())
    }
}
