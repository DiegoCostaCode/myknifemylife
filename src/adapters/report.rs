use anyhow::Result;
use std::fmt::Write;

use crate::domain::knife::{
    BuyOrderReport, MyBuyOrdersReport, ScanReport, recommended_buy_order_float_filter,
};

/// Renders a token-optimized TSV dossier (~70% fewer tokens than pretty JSON).
///
/// Design choices for minimal token count + maximum LLM analytical accuracy:
/// - Single header line per section (zero repeated JSON keys per row).
/// - TAB (`\t`) delimiter (1 token, never collides with `|` or `,` in CS2 skin names).
/// - Base URL declared once in `# META` so each row carries only the listing `id`.
pub fn render_llm_tsv(report: &ScanReport) -> String {
    let mut out = String::with_capacity(1024);

    let _ = writeln!(
        out,
        "# META ts={} usd_brl={:.4} scope={} budget={:.0}-{:.0} min_disc={:.1}% min_roi={:.1}% min_s7d={} scanned={} pass1={} pass2={} deals={} near_misses={} base_url=https://csfloat.com/item/",
        report.generated_at,
        report.usd_brl,
        report.scope,
        report.min_budget_brl,
        report.max_budget_brl,
        report.min_discount_pct,
        report.min_net_margin_pct,
        report.min_sales_7d,
        report.raw_scanned,
        report.pass1_unique_skins,
        report.pass2_checked,
        report.deals.len(),
        report.near_misses.len(),
    );

    let _ = writeln!(out, "# DEALS");
    if report.deals.is_empty() {
        let _ = writeln!(out, "(none)");
    } else {
        let _ = writeln!(
            out,
            "kind\tskin\tbrl\tusd\tbench\tfloor\tmed10\ttrend3v10\tdisc%\tnet_brl\troi%\ts7d\ts30d\tfloat\tlow_flt\tseller_ok%\ttrade_m\tid"
        );
        for d in &report.deals {
            let _ = writeln!(
                out,
                "{}\t{}\t{:.0}\t{:.2}\t{:.2}\t{}\t{}\t{}\t{:.1}\t{:.0}\t{:.1}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                d.kind.short_code(),
                sanitize_tsv(&d.market_hash_name),
                d.price_brl,
                d.price_usd,
                d.benchmark_usd,
                opt_usd(d.floor_usd),
                opt_usd(d.median_sale_usd),
                opt_signed_pct(d.trend_3v10_pct),
                d.gross_discount_pct,
                d.net_profit_brl,
                d.net_margin_pct,
                opt_u32(d.sales_7d),
                opt_u32(d.sales_30d),
                opt_float(d.float_value),
                if d.low_float_tier { "1" } else { "0" },
                opt_pct(d.seller_reliability_pct),
                opt_u64(d.seller_median_trade_mins),
                d.listing_id,
            );
        }
    }

    let _ = writeln!(out, "# NEAR_MISSES");
    if report.near_misses.is_empty() {
        let _ = writeln!(out, "(none)");
    } else {
        let _ = writeln!(
            out,
            "kind\tskin\tbrl\tusd\tref\tfloor\tmed10\ttrend3v10\tdisc%\troi%\ts7d\tfloat\tlow_flt\tseller_ok%\ttrade_m\treason\tid"
        );
        for m in &report.near_misses {
            let _ = writeln!(
                out,
                "{}\t{}\t{:.0}\t{:.2}\t{:.2}\t{}\t{}\t{}\t{:.1}\t{:.1}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                m.kind.short_code(),
                sanitize_tsv(&m.market_hash_name),
                m.price_brl,
                m.price_usd,
                m.ref_usd,
                opt_usd(m.floor_usd),
                opt_usd(m.median_sale_usd),
                opt_signed_pct(m.trend_3v10_pct),
                m.gross_discount_pct,
                m.net_margin_pct,
                opt_u32(m.sales_7d),
                opt_float(m.float_value),
                if m.low_float_tier { "1" } else { "0" },
                opt_pct(m.seller_reliability_pct),
                opt_u64(m.seller_median_trade_mins),
                sanitize_tsv(&m.reason),
                m.listing_id,
            );
        }
    }

    out
}

/// Renders a compact minified JSON report (for external tools / scripts / dashboards).
pub fn render_json(report: &ScanReport) -> Result<String> {
    Ok(serde_json::to_string(report)?)
}

/// Renders a token-optimized TSV Buy Order research dossier for LLM analysis.
pub fn render_buy_orders_llm_tsv(report: &BuyOrderReport) -> String {
    let mut out = String::with_capacity(1024);

    let _ = writeln!(
        out,
        "# META mode=buy_orders ts={} usd_brl={:.4} scope={} budget={:.0}-{:.0} target_disc={:.1}% min_s7d={} checked={} opps={} misses={} base_url=https://csfloat.com/item/",
        report.generated_at,
        report.usd_brl,
        report.scope,
        report.min_budget_brl,
        report.max_budget_brl,
        report.target_discount_pct,
        report.min_sales_7d,
        report.skins_checked,
        report.opportunities.len(),
        report.misses.len(),
    );

    let _ = writeln!(out, "# BUY_ORDER_OPPS");
    if report.opportunities.is_empty() {
        let _ = writeln!(out, "(none)");
    } else {
        let _ = writeln!(
            out,
            "kind\tskin\tbid_brl\tbid_usd\ttop_bo\tbo_qty\tfair\tfloor\tmed10\tdisc%\tnet_brl\troi%\tfills30d\tfills7d\tmin30d\tp10\ts7d\ttrend3v10\tid"
        );
        for o in &report.opportunities {
            let _ = writeln!(
                out,
                "{}\t{}\t{:.0}\t{:.2}\t{}\t{}\t{:.2}\t{:.2}\t{:.2}\t{:.1}\t{:.0}\t{:.1}\t{}\t{}\t{:.2}\t{:.2}\t{}\t{}\t{}",
                o.kind.short_code(),
                sanitize_tsv(&o.market_hash_name),
                o.suggested_bid_brl,
                o.suggested_bid_usd,
                opt_usd(o.top_buy_order_usd),
                opt_u32(o.top_buy_order_qty),
                o.fair_resale_usd,
                o.floor_usd,
                o.median_sale_usd,
                o.gross_discount_pct,
                o.net_profit_brl,
                o.net_margin_pct,
                o.fills_at_target_30d,
                o.fills_at_target_7d,
                o.min_real_sale_usd,
                o.p10_real_sale_usd,
                o.sales_7d,
                opt_signed_pct(o.trend_3v10_pct),
                o.listing_id,
            );
        }
    }

    let _ = writeln!(out, "# BUY_ORDER_MISSES");
    if report.misses.is_empty() {
        let _ = writeln!(out, "(none)");
    } else {
        let _ = writeln!(
            out,
            "kind\tskin\tfair\ttop_bo\tfills30d\tmin30d\ts7d\ttrend3v10\treason\tid"
        );
        for m in &report.misses {
            let _ = writeln!(
                out,
                "{}\t{}\t{:.2}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                m.kind.short_code(),
                sanitize_tsv(&m.market_hash_name),
                m.fair_resale_usd,
                opt_usd(m.top_buy_order_usd),
                m.fills_at_target_30d,
                opt_usd(m.min_real_sale_usd),
                m.sales_7d,
                opt_signed_pct(m.trend_3v10_pct),
                sanitize_tsv(&m.reason),
                m.listing_id,
            );
        }
    }

    out
}

pub fn render_buy_orders_json(report: &BuyOrderReport) -> Result<String> {
    Ok(serde_json::to_string(report)?)
}

pub fn print_buy_orders_console(report: &BuyOrderReport) {
    if report.opportunities.is_empty() {
        println!(
            "Nenhuma oportunidade de Buy Order qualificada (alvo {:.1}% | skins analisadas: {}).",
            report.target_discount_pct, report.skins_checked
        );
        return;
    }

    for o in &report.opportunities {
        let top_bo = o
            .top_buy_order_usd
            .map(|p| format!("${p:.2} (qty {})", o.top_buy_order_qty.unwrap_or(1)))
            .unwrap_or_else(|| "nenhuma".to_string());
        let trend = opt_signed_pct(o.trend_3v10_pct);

        println!("==================================================================");
        println!(
            "{} [ENCOMENDA] {}",
            o.kind.icon(),
            o.market_hash_name
        );
        println!(
            "   Encomenda sugerida (#1 fila): R$ {:.2} (${:.2}) | Float ideal: {} | Maior BO: {}",
            o.suggested_bid_brl,
            o.suggested_bid_usd,
            recommended_buy_order_float_filter(o.kind, &o.market_hash_name),
            top_bo
        );
        println!(
            "   Revenda conservadora:         ${:.2} (floor ${:.2} | med10 ${:.2} | tend. {})",
            o.fair_resale_usd, o.floor_usd, o.median_sale_usd, trend
        );
        println!(
            "   Retorno estimado (-2% taxa):  {:.1}% bruto | +R$ {:.2} (+{:.1}% ROI líq.)",
            o.gross_discount_pct, o.net_profit_brl, o.net_margin_pct
        );
        println!(
            "   Prova histórica (<= alvo):    {} fills em 30d ({} em 7d) | mín. ${:.2} | P10 ${:.2} | giro: {} em 7d",
            o.fills_at_target_30d,
            o.fills_at_target_7d,
            o.min_real_sale_usd,
            o.p10_real_sale_usd,
            o.sales_7d
        );
        println!("   Abrir no CSFloat:             {}", o.item_url);
        println!("==================================================================");
    }
}

pub fn render_my_buy_orders_llm_tsv(report: &MyBuyOrdersReport) -> String {
    let mut out = String::with_capacity(512);
    let _ = writeln!(
        out,
        "# META mode=my_buy_orders ts={} usd_brl={:.4} min_roi={:.1}% active_orders={}",
        report.generated_at,
        report.usd_brl,
        report.min_net_margin_pct,
        report.orders.len(),
    );
    let _ = writeln!(out, "# MY_BUY_ORDERS");
    if report.orders.is_empty() {
        let _ = writeln!(out, "(none)");
    } else {
        let _ = writeln!(
            out,
            "verdict\trank\tskin\tflt\tmy_usd\ttop_bo\tnext_usd\tfloor\tmed10\ttrend3v10\ts7d\tnet_brl\troi%\treason\turl"
        );
        for o in &report.orders {
            let _ = writeln!(
                out,
                "{}\t#{}\t{}\t{}\t{:.2}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                o.verdict.code(),
                o.queue_rank,
                sanitize_tsv(&o.market_hash_name),
                o.float_filter.as_deref().unwrap_or("-"),
                o.my_bid_usd,
                opt_usd(o.top_bo_usd),
                opt_usd(o.next_bid_to_win_usd),
                opt_usd(o.floor_usd),
                opt_usd(o.median_sale_usd),
                opt_signed_pct(o.trend_3v10_pct),
                o.sales_7d,
                o.net_profit_brl_if_outbid
                    .map(|p| format!("{p:+.0}"))
                    .unwrap_or_else(|| "-".to_string()),
                opt_signed_pct(o.net_margin_pct_if_outbid),
                sanitize_tsv(&o.reason),
                o.item_url.as_deref().unwrap_or("-"),
            );
        }
    }
    out
}

pub fn render_my_buy_orders_json(report: &MyBuyOrdersReport) -> Result<String> {
    Ok(serde_json::to_string(report)?)
}

pub fn print_my_buy_orders_console(report: &MyBuyOrdersReport) {
    if report.orders.is_empty() {
        println!("Você não tem nenhuma Buy Order ativa no CSFloat.");
        return;
    }

    println!(
        "=== Suas Buy Orders Ativas ({}) | USD/BRL R$ {:.4} ===",
        report.orders.len(),
        report.usd_brl
    );
    for o in &report.orders {
        let flt = o.float_filter.as_deref().unwrap_or("geralzão");
        let top = opt_usd(o.top_bo_usd);
        let floor = opt_usd(o.floor_usd);
        let med10 = opt_usd(o.median_sale_usd);
        let trend = opt_signed_pct(o.trend_3v10_pct);

        println!("------------------------------------------------------------------");
        println!("{} | {} [float: {}]", o.verdict.label_pt(), o.market_hash_name, flt);
        println!(
            "   Posição: #{} | Sua BO: ${:.2} (R$ {:.2}) | Topo #1: ${}",
            o.queue_rank, o.my_bid_usd, o.my_bid_brl, top
        );
        println!(
            "   Mercado: floor ${} | med10 ${} | giro 7d: {} | tend.: {}",
            floor, med10, o.sales_7d, trend
        );
        if let Some(next_usd) = o.next_bid_to_win_usd {
            let next_brl = o.next_bid_to_win_brl.unwrap_or(0.0);
            let roi = opt_signed_pct(o.net_margin_pct_if_outbid);
            let profit = o
                .net_profit_brl_if_outbid
                .map(|p| format!("{p:+.2}"))
                .unwrap_or_else(|| "-".to_string());
            println!(
                "   Se cobrir -> ${:.2} (R$ {:.2}): R$ {} ({} líq. -2%) | {}",
                next_usd, next_brl, profit, roi, o.reason
            );
        } else {
            println!("   Status:  {}", o.reason);
        }
        if let Some(url) = &o.item_url {
            println!("   Floor:   {url}");
        }
    }
    println!("------------------------------------------------------------------");
}

fn sanitize_tsv(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn opt_usd(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.2}")).unwrap_or_else(|| "-".to_string())
}

fn opt_signed_pct(v: Option<f64>) -> String {
    v.map(|x| format!("{x:+.1}%"))
        .unwrap_or_else(|| "-".to_string())
}

fn opt_pct(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.0}")).unwrap_or_else(|| "-".to_string())
}

fn opt_float(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.4}")).unwrap_or_else(|| "-".to_string())
}

fn opt_u32(v: Option<u32>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "-".to_string())
}

fn opt_u64(v: Option<u64>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "-".to_string())
}

#[cfg(test)]
mod tests {
    use super::render_llm_tsv;
    use crate::domain::knife::{ItemKind, KnifeDeal, NearMiss, ScanReport};

    #[test]
    fn renders_compact_tsv_with_single_headers_and_base_url() {
        let report = ScanReport {
            generated_at: "2026-12-27T20:15:00Z".to_string(),
            usd_brl: 5.6487,
            scope: "All".to_string(),
            min_budget_brl: 1000.0,
            max_budget_brl: 3000.0,
            min_discount_pct: 4.0,
            min_net_margin_pct: 1.5,
            min_sales_7d: 3,
            raw_scanned: 200,
            pass1_unique_skins: 18,
            pass2_checked: 15,
            deals: vec![KnifeDeal {
                listing_id: "1057177417480799210".to_string(),
                kind: ItemKind::WeaponSkin,
                market_hash_name: "AK-47 | AUTOEXEC (Field-Tested)".to_string(),
                wear_name: "Field-Tested".to_string(),
                float_value: Some(0.30626),
                low_float_tier: false,
                paint_seed: Some(12),
                price_usd: 405.0,
                price_brl: 2287.72,
                min_offer_usd: None,
                benchmark_usd: 428.12,
                benchmark_brl: 2418.32,
                floor_usd: Some(428.12),
                median_sale_usd: Some(470.19),
                trend_3v10_pct: Some(-4.2),
                sales_7d: Some(40),
                sales_30d: Some(40),
                ref_quantity: 73,
                gross_discount_pct: 5.4,
                net_profit_brl: 82.23,
                net_margin_pct: 3.6,
                buy_url: "https://csfloat.com/item/1057177417480799210".to_string(),
                seller_median_trade_mins: Some(2),
                seller_reliability_pct: Some(99.0),
            }],
            near_misses: vec![NearMiss {
                listing_id: "1056092839655637420".to_string(),
                kind: ItemKind::Knife,
                market_hash_name: "★ Skeleton Knife | Case Hardened (Factory New)".to_string(),
                float_value: Some(0.0365),
                low_float_tier: false,
                price_usd: 450.73,
                price_brl: 2546.04,
                ref_usd: 478.02,
                floor_usd: Some(532.73),
                median_sale_usd: Some(415.41),
                trend_3v10_pct: Some(-6.5),
                sales_7d: Some(1),
                gross_discount_pct: -8.5,
                net_margin_pct: -9.7,
                seller_reliability_pct: Some(100.0),
                seller_median_trade_mins: Some(1),
                reason: "low_sales_7d(1<3)".to_string(),
            }],
        };

        let tsv = render_llm_tsv(&report);
        assert!(tsv.contains("# META "));
        assert!(tsv.contains("base_url=https://csfloat.com/item/"));
        assert!(tsv.contains("# DEALS\nkind\tskin\t"));
        assert!(tsv.contains("AK-47 | AUTOEXEC (Field-Tested)\t2288\t405.00\t428.12\t428.12\t470.19\t-4.2%"));
        assert!(tsv.contains("# NEAR_MISSES\nkind\tskin\t"));
        assert!(tsv.contains("low_sales_7d(1<3)\t1056092839655637420"));
    }
}
