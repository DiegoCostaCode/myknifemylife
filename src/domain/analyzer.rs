use crate::config::ItemScope;
use crate::domain::knife::{
    BuyOrderEntry, BuyOrderMiss, BuyOrderOpportunity, KnifeDeal, Listing, MyBuyOrder,
    MyBuyOrderStatus, MyBuyOrderVerdict, NearMiss, SalesSummary, is_pattern_trap_name,
};

/// CSFloat standard marketplace selling fee (2%).
pub const CSFLOAT_SELL_FEE_RATE: f64 = 0.02;

/// Smallest valid CSFloat Buy Order bid strictly above `cents`:
/// - Below $100 (`< 10_000` cents): $0.10 increments (e.g. `$86.10 -> $86.20`, `$99.90 -> $100.00`).
/// - From $100 (`>= 10_000` cents): $1.00 whole-dollar increments (e.g. `$154.00 -> $155.00`).
pub fn next_csfloat_bid_above(cents: u64) -> u64 {
    if cents < 10_000 {
        (cents / 10 + 1) * 10
    } else {
        (cents / 100 + 1) * 100
    }
}

/// Floors a candidate USD cent amount down to the nearest valid CSFloat Buy Order tick.
pub fn floor_csfloat_bid(cents: u64) -> u64 {
    if cents < 10_000 {
        (cents / 10) * 10
    } else {
        (cents / 100) * 100
    }
}

#[derive(Debug, Clone)]
pub struct DealCriteria {
    pub item_scope: ItemScope,
    pub min_budget_brl: f64,
    pub max_budget_brl: f64,
    pub min_discount_pct: f64,
    pub min_net_margin_pct: f64,
    pub min_ref_qty: u32,
    pub min_sales_7d: u32,
    pub exclude_low_liquidity_wears: bool,
    pub exclude_float_capped_traps: bool,
    pub usd_brl_rate: f64,
}

impl DealCriteria {
    /// Converts the BRL budget window into CSFloat's integer USD cents.
    pub fn usd_cents_range(&self) -> (u64, u64) {
        let min_usd = self.min_budget_brl / self.usd_brl_rate;
        let max_usd = self.max_budget_brl / self.usd_brl_rate;
        let min_cents = (min_usd * 100.0).floor().max(1.0) as u64;
        let max_cents = (max_usd * 100.0).ceil().max(min_cents as f64) as u64;
        (min_cents, max_cents)
    }
}

/// Evaluates whether a listing passes item-scope, liquidity, float-capped trap, budget,
/// and 3-way conservative pricing checks (`reference`, competing `active_floor`, and real `sales`).
pub fn evaluate_listing(
    listing: &Listing,
    criteria: &DealCriteria,
    active_floor_cents: Option<u64>,
    sales: Option<&SalesSummary>,
) -> Option<KnifeDeal> {
    diagnose_listing(listing, criteria, active_floor_cents, sales)
        .and_then(Result::ok)
}

/// Full diagnostic evaluation returning:
/// - `None` if the item fails hard Pass 1 structural filters (wrong scope, StatTrak, budget, traps).
/// - `Some(Ok(KnifeDeal))` if it qualifies as a verified opportunity.
/// - `Some(Err(NearMiss))` if it passed structural filters but missed Pass 2 floor/sales/margin gates.
pub fn diagnose_listing(
    listing: &Listing,
    criteria: &DealCriteria,
    active_floor_cents: Option<u64>,
    sales: Option<&SalesSummary>,
) -> Option<Result<KnifeDeal, NearMiss>> {
    // 1. Structural & scope filters.
    let kind = listing.matches_scope(criteria.item_scope)?;
    if listing.is_stattrak() || listing.is_souvenir() {
        return None;
    }
    if let Some(t) = &listing.listing_type {
        if t != "buy_now" {
            return None;
        }
    }
    if criteria.exclude_low_liquidity_wears && listing.is_low_liquidity_wear() {
        return None;
    }
    if criteria.exclude_float_capped_traps && listing.is_float_capped_trap() {
        return None;
    }

    // 2. BRL budget window.
    let price_usd = listing.price as f64 / 100.0;
    let price_brl = price_usd * criteria.usd_brl_rate;
    if price_brl < criteria.min_budget_brl || price_brl > criteria.max_budget_brl {
        return None;
    }

    // 3. Base reference liquidity & price.
    let ref_qty = listing.ref_quantity();
    if ref_qty < criteria.min_ref_qty {
        return None;
    }
    let conservative_ref_cents = listing.conservative_ref_cents()?;
    let ref_usd = conservative_ref_cents as f64 / 100.0;

    // 4. 3-way conservative benchmark.
    let mut benchmark_cents = conservative_ref_cents;
    let mut limiting_factor = "ref";
    if let Some(floor) = active_floor_cents.filter(|&f| f > 0) {
        if floor < benchmark_cents {
            benchmark_cents = floor;
            limiting_factor = "floor";
        }
    }
    if let Some(median_sale) = sales.and_then(|s| s.median_recent_price_cents).filter(|&m| m > 0) {
        if median_sale < benchmark_cents {
            benchmark_cents = median_sale;
            limiting_factor = "median_sales";
        }
    }

    let benchmark_usd = benchmark_cents as f64 / 100.0;
    let benchmark_brl = benchmark_usd * criteria.usd_brl_rate;
    let gross_discount_pct = if benchmark_usd > 0.0 {
        ((benchmark_usd - price_usd) / benchmark_usd) * 100.0
    } else {
        0.0
    };
    let net_resale_usd = benchmark_usd * (1.0 - CSFLOAT_SELL_FEE_RATE);
    let net_profit_usd = net_resale_usd - price_usd;
    let net_profit_brl = net_profit_usd * criteria.usd_brl_rate;
    let net_margin_pct = if price_usd > 0.0 {
        (net_profit_usd / price_usd) * 100.0
    } else {
        0.0
    };

    let build_near_miss = |reason: String| {
        Err(NearMiss {
            listing_id: listing.id.clone(),
            kind,
            market_hash_name: listing.item.market_hash_name.clone(),
            float_value: listing.item.float_value,
            low_float_tier: listing.is_low_float_tier(),
            price_usd,
            price_brl,
            ref_usd,
            floor_usd: active_floor_cents.map(|c| c as f64 / 100.0),
            median_sale_usd: sales
                .and_then(|s| s.median_recent_price_cents)
                .map(|c| c as f64 / 100.0),
            trend_3v10_pct: sales.and_then(|s| s.trend_3v10_pct),
            sales_7d: sales.map(|s| s.sales_7d),
            gross_discount_pct,
            net_margin_pct,
            seller_reliability_pct: listing.seller_reliability_pct(),
            seller_median_trade_mins: listing.seller_median_trade_mins(),
            reason,
        })
    };

    if let Some(summary) = sales {
        if summary.sales_7d < criteria.min_sales_7d {
            return Some(build_near_miss(format!(
                "low_sales_7d({}<{})",
                summary.sales_7d, criteria.min_sales_7d
            )));
        }
    }

    if benchmark_cents <= listing.price {
        return Some(build_near_miss(format!("{limiting_factor}_below_price")));
    }

    if gross_discount_pct < criteria.min_discount_pct || net_margin_pct < criteria.min_net_margin_pct
    {
        return Some(build_near_miss(format!(
            "{limiting_factor}_tight_margin"
        )));
    }

    Some(Ok(KnifeDeal {
        listing_id: listing.id.clone(),
        kind,
        market_hash_name: listing.item.market_hash_name.clone(),
        wear_name: listing.wear_label(),
        float_value: listing.item.float_value,
        low_float_tier: listing.is_low_float_tier(),
        paint_seed: listing.item.paint_seed,
        price_usd,
        price_brl,
        min_offer_usd: listing.bargain_min_offer_cents().map(|c| c as f64 / 100.0),
        benchmark_usd,
        benchmark_brl,
        floor_usd: active_floor_cents.map(|c| c as f64 / 100.0),
        median_sale_usd: sales
            .and_then(|s| s.median_recent_price_cents)
            .map(|c| c as f64 / 100.0),
        trend_3v10_pct: sales.and_then(|s| s.trend_3v10_pct),
        sales_7d: sales.map(|s| s.sales_7d),
        sales_30d: sales.map(|s| s.sales_30d),
        ref_quantity: ref_qty,
        gross_discount_pct,
        net_profit_brl,
        net_margin_pct,
        buy_url: listing.buy_url(),
        seller_median_trade_mins: listing.seller_median_trade_mins(),
        seller_reliability_pct: listing.seller_reliability_pct(),
    }))
}

/// Evaluates a liquid skin as a Buy Order ("encomenda") opportunity by crossing:
/// 1) Real historical sales filling at `>= target_discount_pct` below conservative resale value;
/// 2) Current standing CSFloat buy-order book (checks if we can become #1 in queue below target);
/// 3) Net profit after CSFloat's 2% selling fee.
#[cfg(test)]
pub fn evaluate_buy_order(
    listing: &Listing,
    floor_cents: u64,
    sales: &SalesSummary,
    buy_orders: &[BuyOrderEntry],
    criteria: &DealCriteria,
    target_discount_pct: f64,
    min_historical_fills: u32,
) -> Option<Result<BuyOrderOpportunity, BuyOrderMiss>> {
    evaluate_buy_order_with_trend(
        listing,
        floor_cents,
        sales,
        buy_orders,
        criteria,
        target_discount_pct,
        min_historical_fills,
        0,
        None,
    )
}

/// Same as [`evaluate_buy_order`], with recent 7d fill floor (`min_historical_fills_7d`) and
/// optional short-term trend floor (`min_trend_3v10_pct`, e.g. `-5.0`) to reject cold or
/// "falling knife" skins automatically in continuous `watch-bo` alerts.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_buy_order_with_trend(
    listing: &Listing,
    floor_cents: u64,
    sales: &SalesSummary,
    buy_orders: &[BuyOrderEntry],
    criteria: &DealCriteria,
    target_discount_pct: f64,
    min_historical_fills: u32,
    min_historical_fills_7d: u32,
    min_trend_3v10_pct: Option<f64>,
) -> Option<Result<BuyOrderOpportunity, BuyOrderMiss>> {
    let kind = listing.matches_scope(criteria.item_scope)?;
    let median_cents = sales.median_recent_price_cents?;
    if median_cents == 0 || floor_cents == 0 {
        return None;
    }

    // Conservative resale value = min(active floor, recent 10-sale median)
    let fair_resale_cents = floor_cents.min(median_cents);
    let fair_resale_usd = fair_resale_cents as f64 / 100.0;
    let target_bid_cents =
        ((fair_resale_cents as f64) * (1.0 - target_discount_pct / 100.0)).floor() as u64;

    // Pick highest generic standing buy order (fallback to highest overall if all have expressions).
    let top_bo = buy_orders
        .iter()
        .filter(|o| o.is_generic() && o.price > 0)
        .max_by_key(|o| o.price)
        .or_else(|| buy_orders.iter().filter(|o| o.price > 0).max_by_key(|o| o.price));
    let top_bo_cents = top_bo.map(|o| o.price);
    let top_bo_qty = top_bo.map(|o| o.effective_qty());

    let (fills_30d, fills_7d, avg_fill_cents) = sales.fill_stats_at_or_below(target_bid_cents);
    let min_sale_usd = sales.min_sale_30d_cents.map(|c| c as f64 / 100.0);
    let avg_fill_usd = avg_fill_cents
        .map(|c| c as f64 / 100.0)
        .unwrap_or_else(|| min_sale_usd.unwrap_or(fair_resale_usd));

    let miss = |reason: String| {
        Err(BuyOrderMiss {
            listing_id: listing.id.clone(),
            kind,
            market_hash_name: listing.item.market_hash_name.clone(),
            fair_resale_usd,
            top_buy_order_usd: top_bo_cents.map(|c| c as f64 / 100.0),
            fills_at_target_30d: fills_30d,
            min_real_sale_usd: min_sale_usd,
            sales_7d: sales.sales_7d,
            trend_3v10_pct: sales.trend_3v10_pct,
            reason,
        })
    };

    if sales.sales_7d < criteria.min_sales_7d {
        return Some(miss(format!(
            "low_sales_7d({}<{})",
            sales.sales_7d, criteria.min_sales_7d
        )));
    }

    if let (Some(min_trend), Some(trend)) = (min_trend_3v10_pct, sales.trend_3v10_pct) {
        if trend <= min_trend {
            return Some(miss(format!(
                "falling_trend({:+.1}%<={:+.1}%)",
                trend, min_trend
            )));
        }
    }

    if fills_30d < min_historical_fills {
        return Some(miss(format!(
            "no_hist_fills_at_{:.0}%({}<{})",
            target_discount_pct, fills_30d, min_historical_fills
        )));
    }

    if fills_7d < min_historical_fills_7d {
        return Some(miss(format!(
            "no_recent_fills_7d({}<{})",
            fills_7d, min_historical_fills_7d
        )));
    }

    // Respect CSFloat's live Buy Order tick sizes ($0.10 below $100, $1.00 from $100).
    let suggested_bid_cents = match top_bo_cents {
        Some(top) => {
            let outbid_cents = next_csfloat_bid_above(top);
            if outbid_cents > target_bid_cents {
                return Some(miss(format!(
                    "top_bo_above_target(need_${:.2}>${:.2},top=${:.2})",
                    outbid_cents as f64 / 100.0,
                    target_bid_cents as f64 / 100.0,
                    top as f64 / 100.0
                )));
            }
            outbid_cents
        }
        None => {
            let raw = sales
                .p10_sale_30d_cents
                .unwrap_or(target_bid_cents)
                .min(target_bid_cents);
            let valid = floor_csfloat_bid(raw);
            if valid == 0 {
                return Some(miss("target_below_min_tick".to_string()));
            }
            valid
        }
    };

    let suggested_bid_usd = suggested_bid_cents as f64 / 100.0;
    let suggested_bid_brl = suggested_bid_usd * criteria.usd_brl_rate;
    if suggested_bid_brl < criteria.min_budget_brl || suggested_bid_brl > criteria.max_budget_brl {
        return Some(miss(format!(
            "bid_out_of_budget(R${:.0})",
            suggested_bid_brl
        )));
    }

    let gross_discount_pct = ((fair_resale_usd - suggested_bid_usd) / fair_resale_usd) * 100.0;
    let net_resale_usd = fair_resale_usd * (1.0 - CSFLOAT_SELL_FEE_RATE);
    let net_profit_usd = net_resale_usd - suggested_bid_usd;
    let net_profit_brl = net_profit_usd * criteria.usd_brl_rate;
    let net_margin_pct = (net_profit_usd / suggested_bid_usd) * 100.0;

    if net_margin_pct < criteria.min_net_margin_pct {
        return Some(miss(format!("tight_net_roi({:.1}%)", net_margin_pct)));
    }

    Some(Ok(BuyOrderOpportunity {
        listing_id: listing.id.clone(),
        kind,
        market_hash_name: listing.item.market_hash_name.clone(),
        floor_usd: floor_cents as f64 / 100.0,
        floor_min_offer_usd: listing.bargain_min_offer_cents().map(|c| c as f64 / 100.0),
        floor_float_value: listing.item.float_value,
        median_sale_usd: median_cents as f64 / 100.0,
        fair_resale_usd,
        target_bid_usd: target_bid_cents as f64 / 100.0,
        top_buy_order_usd: top_bo_cents.map(|c| c as f64 / 100.0),
        top_buy_order_qty: top_bo_qty,
        suggested_bid_usd,
        suggested_bid_brl,
        gross_discount_pct,
        net_profit_brl,
        net_margin_pct,
        fills_at_target_30d: fills_30d,
        fills_at_target_7d: fills_7d,
        avg_fill_usd,
        min_real_sale_usd: min_sale_usd.unwrap_or(suggested_bid_usd),
        p10_real_sale_usd: sales
            .p10_sale_30d_cents
            .map(|c| c as f64 / 100.0)
            .unwrap_or(suggested_bid_usd),
        sales_7d: sales.sales_7d,
        sales_30d: sales.sales_30d,
        trend_3v10_pct: sales.trend_3v10_pct,
        ref_quantity: listing.ref_quantity(),
        item_url: listing.buy_url(),
    }))
}

/// Evaluates one of the user's own active Buy Orders (`my-bo`) against the current matching
/// order book, floor listing, and sales history.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_my_buy_order(
    order: &MyBuyOrder,
    floor_cents: Option<u64>,
    sales: &SalesSummary,
    book: &[BuyOrderEntry],
    usd_brl_rate: f64,
    min_net_margin_pct: f64,
    min_trend_3v10_pct: f64,
    item_url: Option<String>,
) -> MyBuyOrderStatus {
    let market_hash_name = order
        .market_hash_name
        .clone()
        .unwrap_or_else(|| "(custom expression)".to_string());
    let my_bid_usd = order.price as f64 / 100.0;
    let my_bid_brl = my_bid_usd * usd_brl_rate;

    // Count how many strictly higher price levels sit ahead of our bid.
    let higher_levels = book.iter().filter(|e| e.price > order.price).count();
    let queue_rank = higher_levels + 1;
    let top_bo_cents = book.iter().map(|e| e.price).max();
    let top_bo_usd = top_bo_cents.map(|c| c as f64 / 100.0);

    let floor_usd = floor_cents.filter(|&c| c > 0).map(|c| c as f64 / 100.0);
    let median_sale_usd = sales
        .median_recent_price_cents
        .filter(|&c| c > 0)
        .map(|c| c as f64 / 100.0);
    let fair_resale_usd = match (floor_usd, median_sale_usd) {
        (Some(f), Some(m)) => Some(f.min(m)),
        (Some(f), None) => Some(f),
        (None, Some(m)) => Some(m),
        (None, None) => None,
    };

    let (next_bid_to_win_usd, next_bid_to_win_brl, net_profit_brl_if_outbid, net_margin_pct_if_outbid, verdict, reason) =
        if queue_rank == 1 {
            (
                None,
                None,
                None,
                None,
                MyBuyOrderVerdict::TopOfBook,
                "Você está em #1 da fila".to_string(),
            )
        } else {
            let top = top_bo_cents.unwrap_or(order.price);
            let next_cents = next_csfloat_bid_above(top);
            let next_usd = next_cents as f64 / 100.0;
            let next_brl = next_usd * usd_brl_rate;

            let (profit_brl, margin_pct) = match fair_resale_usd {
                Some(fair) if next_usd > 0.0 => {
                    let net_resale = fair * (1.0 - CSFLOAT_SELL_FEE_RATE);
                    let profit_usd = net_resale - next_usd;
                    (
                        Some(profit_usd * usd_brl_rate),
                        Some((profit_usd / next_usd) * 100.0),
                    )
                }
                _ => (None, None),
            };

            let falling = sales
                .trend_3v10_pct
                .map(|t| t <= min_trend_3v10_pct)
                .unwrap_or(false);

            let (verdict, reason) = if falling {
                (
                    MyBuyOrderVerdict::HoldOrCancel,
                    format!(
                        "Queda recente ({:+.1}%) — não cobrir",
                        sales.trend_3v10_pct.unwrap_or(0.0)
                    ),
                )
            } else if let Some(roi) = margin_pct {
                if roi >= min_net_margin_pct {
                    (
                        MyBuyOrderVerdict::WorthOutbidding,
                        format!("Subir p/ ${next_usd:.2} ainda rende +{roi:.1}% líq."),
                    )
                } else {
                    (
                        MyBuyOrderVerdict::HoldOrCancel,
                        format!("Subir p/ ${next_usd:.2} deixaria só {roi:+.1}% líq."),
                    )
                }
            } else {
                (
                    MyBuyOrderVerdict::HoldOrCancel,
                    "Sem referência de floor/vendas para validar margem".to_string(),
                )
            };

            (
                Some(next_usd),
                Some(next_brl),
                profit_brl,
                margin_pct,
                verdict,
                reason,
            )
        };

    MyBuyOrderStatus {
        order_id: order.id.clone(),
        market_hash_name,
        float_filter: order.float_range_label(),
        my_bid_usd,
        my_bid_brl,
        queue_rank,
        top_bo_usd,
        floor_usd,
        median_sale_usd,
        fair_resale_usd,
        trend_3v10_pct: sales.trend_3v10_pct,
        sales_7d: sales.sales_7d,
        next_bid_to_win_usd,
        next_bid_to_win_brl,
        net_profit_brl_if_outbid,
        net_margin_pct_if_outbid,
        verdict,
        reason,
        item_url,
    }
}

/// Conservative guardrail policy for autonomous instant snipe purchases (`POST /api/v1/listings/buy`).
#[derive(Debug, Clone)]
pub struct AutoBuyPolicy {
    pub enabled: bool,
    pub max_price_brl: f64,
    pub min_net_margin_pct: f64,
    pub min_sales_7d: u32,
    pub min_trend_pct: f64,
    pub min_seller_reliability_pct: f64,
    pub max_buys_per_day: u32,
    pub block_pattern_traps: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoBuyDecision {
    Buy,
    Skip(String),
}

/// Evaluates whether a verified `KnifeDeal` passes every conservative Auto-Buy safety gate.
pub fn evaluate_auto_buy(
    deal: &KnifeDeal,
    policy: &AutoBuyPolicy,
    balance_cents: u64,
    buys_last_24h: u32,
    already_executed: bool,
) -> AutoBuyDecision {
    if !policy.enabled {
        return AutoBuyDecision::Skip("auto_buy_disabled".to_string());
    }
    if already_executed {
        return AutoBuyDecision::Skip("already_executed".to_string());
    }
    if policy.max_buys_per_day > 0 && buys_last_24h >= policy.max_buys_per_day {
        return AutoBuyDecision::Skip(format!(
            "daily_cap_reached({buys_last_24h}/{})",
            policy.max_buys_per_day
        ));
    }
    if policy.block_pattern_traps && is_pattern_trap_name(&deal.market_hash_name) {
        return AutoBuyDecision::Skip("pattern_trap_blocked".to_string());
    }
    if deal.price_brl > policy.max_price_brl {
        return AutoBuyDecision::Skip(format!(
            "exceeds_max_brl(R${:.0}>R${:.0})",
            deal.price_brl, policy.max_price_brl
        ));
    }
    let price_cents = (deal.price_usd * 100.0).round() as u64;
    if price_cents > balance_cents {
        return AutoBuyDecision::Skip(format!(
            "insufficient_balance(${:.2}>${:.2})",
            deal.price_usd,
            balance_cents as f64 / 100.0
        ));
    }
    if deal.net_margin_pct < policy.min_net_margin_pct {
        return AutoBuyDecision::Skip(format!(
            "roi_below_auto_buy({:.1}%<{:.1}%)",
            deal.net_margin_pct, policy.min_net_margin_pct
        ));
    }
    let s7d = deal.sales_7d.unwrap_or(0);
    if s7d < policy.min_sales_7d {
        return AutoBuyDecision::Skip(format!("low_sales_7d({s7d}<{})", policy.min_sales_7d));
    }
    match deal.trend_3v10_pct {
        Some(t) if t < policy.min_trend_pct => {
            return AutoBuyDecision::Skip(format!(
                "trend_below_min({t:+.1}%<{:+.1}%)",
                policy.min_trend_pct
            ));
        }
        None => {
            return AutoBuyDecision::Skip("missing_trend_data".to_string());
        }
        _ => {}
    }
    match deal.seller_reliability_pct {
        Some(rel) if rel < policy.min_seller_reliability_pct => {
            return AutoBuyDecision::Skip(format!(
                "low_seller_reliability({rel:.0}%<{:.0}%)",
                policy.min_seller_reliability_pct
            ));
        }
        None => {
            return AutoBuyDecision::Skip("missing_seller_reliability".to_string());
        }
        _ => {}
    }

    AutoBuyDecision::Buy
}

/// Autonomous Buy Order management policy (`manage-bo` / `watch-manage-bo`).
#[derive(Debug, Clone)]
pub struct AutoBoPolicy {
    pub min_budget_brl: f64,
    pub max_budget_brl: f64,
    /// Minimum net margin (%) required to keep an active #1 BO without lowering it (default 3.0%).
    pub min_net_margin_pct: f64,
    /// Stricter net margin (%) required before proactively raising a BO to win #1 (default 4.0%).
    pub min_net_margin_pct_raise: f64,
    /// Minimum net profit in BRL required before proactively raising a BO (avoids $0.10 penny wars).
    pub min_profit_brl_raise: f64,
    pub min_trend_pct: f64,
    pub cancel_trend_pct: f64,
    pub min_sales_7d_raise: u32,
    pub max_edits_per_skin_per_day: u32,
    pub min_downbid_savings_cents: u64,
    pub allow_smart_downbid: bool,
    pub cancel_on_falling_knife: bool,
    pub block_pattern_traps: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BoManagementAction {
    Raise {
        new_price_cents: u64,
        expected_roi_pct: f64,
        reason: String,
    },
    Lower {
        new_price_cents: u64,
        expected_roi_pct: f64,
        reason: String,
    },
    Cancel {
        reason: String,
    },
    Keep {
        reason: String,
    },
}

/// Computes the exact autonomous action for one standing Buy Order given live market data,
/// wallet balance, and anti-bidding-war daily edit count.
pub fn decide_bo_action(
    order: &MyBuyOrder,
    status: &MyBuyOrderStatus,
    book: &[BuyOrderEntry],
    policy: &AutoBoPolicy,
    usd_brl_rate: f64,
    balance_cents: u64,
    edits_today: u32,
) -> BoManagementAction {
    let fair_usd = status.fair_resale_usd;
    let my_usd = order.price as f64 / 100.0;

    // 1. Falling knife protection: cancel immediately to avoid filling into a crash.
    if policy.cancel_on_falling_knife {
        if let Some(trend) = status.trend_3v10_pct {
            if trend <= policy.cancel_trend_pct {
                return BoManagementAction::Cancel {
                    reason: format!(
                        "Queda forte ({trend:+.1}% <= {:+.1}%) — cancelando para proteger caixa",
                        policy.cancel_trend_pct
                    ),
                };
            }
        }
    }

    let current_roi_pct = fair_usd.filter(|&f| f > 0.0 && my_usd > 0.0).map(|fair| {
        let net_resale = fair * (1.0 - CSFLOAT_SELL_FEE_RATE);
        ((net_resale - my_usd) / my_usd) * 100.0
    });

    // 2. If we are #1 (or tied), protect against squeezed margins and unnecessary overbidding.
    if status.queue_rank == 1 {
        // 2a. Margin squeezed below minimum acceptable ROI -> lower bid to safe floor margin.
        if let (Some(fair), Some(roi)) = (fair_usd, current_roi_pct) {
            if roi < policy.min_net_margin_pct {
                let net_resale_usd = fair * (1.0 - CSFLOAT_SELL_FEE_RATE);
                let safe_usd = net_resale_usd / (1.0 + policy.min_net_margin_pct / 100.0);
                let safe_cents = floor_csfloat_bid((safe_usd * 100.0).floor().max(0.0) as u64);
                let safe_brl = (safe_cents as f64 / 100.0) * usd_brl_rate;

                if safe_cents > 0 && safe_cents < order.price && safe_brl >= policy.min_budget_brl {
                    if edits_today >= policy.max_edits_per_skin_per_day {
                        return BoManagementAction::Keep {
                            reason: format!(
                                "Margem apertada ({roi:+.1}%), mas limite diário de edições ({edits_today}/{}) atingido",
                                policy.max_edits_per_skin_per_day
                            ),
                        };
                    }
                    let new_usd = safe_cents as f64 / 100.0;
                    let new_roi = ((net_resale_usd - new_usd) / new_usd) * 100.0;
                    return BoManagementAction::Lower {
                        new_price_cents: safe_cents,
                        expected_roi_pct: new_roi,
                        reason: format!(
                            "Margem atual caiu p/ {roi:+.1}% (< {:.1}%) — reduzindo p/ ${new_usd:.2} ({new_roi:+.1}% líq.)",
                            policy.min_net_margin_pct
                        ),
                    };
                } else if roi < 0.0 {
                    return BoManagementAction::Cancel {
                        reason: format!(
                            "Margem negativa ({roi:+.1}%) sem espaço para reduzir dentro do orçamento"
                        ),
                    };
                }
            }
        }

        // 2b. Smart down-bid: only when our exact price appears in the queried book (or order has no float filter),
        // so we never misfire when the floor listing had a float outside our hybrid filter.
        if policy.allow_smart_downbid && edits_today < policy.max_edits_per_skin_per_day {
            let book_reflects_our_queue =
                order.hybrid_properties.is_none() || book.iter().any(|e| e.price == order.price);
            if book_reflects_our_queue {
                // Only lower if we are strictly the sole bid at `order.price` (qty == 1) and there is a clear gap below us.
                let tied_qty: u32 = book
                    .iter()
                    .filter(|e| e.price == order.price)
                    .map(|e| e.effective_qty())
                    .sum();
                let second_price = book
                    .iter()
                    .filter(|e| e.price < order.price && e.price > 0)
                    .map(|e| e.price)
                    .max();

                if tied_qty <= order.qty.unwrap_or(1) {
                    if let Some(second) = second_price {
                        let optimal_cents = next_csfloat_bid_above(second);
                        if optimal_cents < order.price
                            && order.price - optimal_cents >= policy.min_downbid_savings_cents
                        {
                            let new_usd = optimal_cents as f64 / 100.0;
                            let expected_roi = fair_usd
                                .map(|fair| {
                                    ((fair * (1.0 - CSFLOAT_SELL_FEE_RATE) - new_usd) / new_usd)
                                        * 100.0
                                })
                                .unwrap_or(0.0);
                            return BoManagementAction::Lower {
                                new_price_cents: optimal_cents,
                                expected_roi_pct: expected_roi,
                                reason: format!(
                                    "#2 caiu p/ ${:.2} — economizando ${:.2} continuando em #1",
                                    second as f64 / 100.0,
                                    (order.price - optimal_cents) as f64 / 100.0
                                ),
                            };
                        }
                    }
                }
            }
        }

        return BoManagementAction::Keep {
            reason: match current_roi_pct {
                Some(roi) => format!("#1 saudável ({roi:+.1}% líq.)"),
                None => "#1 na fila".to_string(),
            },
        };
    }

    // 3. Behind #1: consider raising if WorthOutbidding and all guardrails pass.
    if status.verdict == MyBuyOrderVerdict::WorthOutbidding {
        if policy.block_pattern_traps && is_pattern_trap_name(&status.market_hash_name) {
            return BoManagementAction::Keep {
                reason: "Pattern trap bloqueada para auto-raise".to_string(),
            };
        }
        if edits_today >= policy.max_edits_per_skin_per_day {
            return BoManagementAction::Keep {
                reason: format!(
                    "Limite anti-guerra de bots atingido ({edits_today}/{}/dia)",
                    policy.max_edits_per_skin_per_day
                ),
            };
        }
        if status.sales_7d < policy.min_sales_7d_raise {
            return BoManagementAction::Keep {
                reason: format!(
                    "Giro insuficiente para subir ({}<{} vendas/7d)",
                    status.sales_7d, policy.min_sales_7d_raise
                ),
            };
        }
        if let Some(trend) = status.trend_3v10_pct {
            if trend < policy.min_trend_pct {
                return BoManagementAction::Keep {
                    reason: format!(
                        "Tendência fraca ({trend:+.1}% < {:+.1}%) — não subir",
                        policy.min_trend_pct
                    ),
                };
            }
        }
        if let (Some(next_usd), Some(next_brl), Some(roi)) = (
            status.next_bid_to_win_usd,
            status.next_bid_to_win_brl,
            status.net_margin_pct_if_outbid,
        ) {
            let next_cents = (next_usd * 100.0).round() as u64;
            if next_brl > policy.max_budget_brl {
                return BoManagementAction::Keep {
                    reason: format!(
                        "Novo lance R${next_brl:.0} excede teto R${:.0}",
                        policy.max_budget_brl
                    ),
                };
            }
            if next_cents > balance_cents {
                return BoManagementAction::Keep {
                    reason: format!(
                        "Saldo insuficiente (${:.2} < ${next_usd:.2})",
                        balance_cents as f64 / 100.0
                    ),
                };
            }
            let min_roi_raise = policy.min_net_margin_pct_raise.max(policy.min_net_margin_pct);
            if roi < min_roi_raise {
                return BoManagementAction::Keep {
                    reason: format!(
                        "Retorno +{roi:.1}% abaixo do piso p/ subir ({min_roi_raise:.1}%)"
                    ),
                };
            }
            if let Some(profit_brl) = status.net_profit_brl_if_outbid {
                if profit_brl < policy.min_profit_brl_raise {
                    return BoManagementAction::Keep {
                        reason: format!(
                            "Lucro +R${profit_brl:.0} abaixo do mínimo p/ subir (R${:.0})",
                            policy.min_profit_brl_raise
                        ),
                    };
                }
            }
            if next_cents > order.price {
                return BoManagementAction::Raise {
                    new_price_cents: next_cents,
                    expected_roi_pct: roi,
                    reason: format!(
                        "Retomando #1 em ${next_usd:.2} (+{roi:.1}% líq., giro {}/7d)",
                        status.sales_7d
                    ),
                };
            }
        }
    }

    // 4. Otherwise keep passively (do not cancel healthy standing bids just because someone overbid temporarily).
    BoManagementAction::Keep {
        reason: status.reason.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::knife::{ItemKind, ListingItem, PriceReference, SaleRecord, Seller, SellerStats};
    use chrono::Utc;

    fn sample_criteria(scope: ItemScope) -> DealCriteria {
        DealCriteria {
            item_scope: scope,
            min_budget_brl: 1000.0,
            max_budget_brl: 3000.0,
            min_discount_pct: 5.0,
            min_net_margin_pct: 2.5,
            min_ref_qty: 15,
            min_sales_7d: 3,
            exclude_low_liquidity_wears: true,
            exclude_float_capped_traps: true,
            usd_brl_rate: 5.80,
        }
    }

    fn make_listing(
        name: &str,
        float_value: Option<f64>,
        price_cents: u64,
        base_cents: u64,
        pred_cents: u64,
        qty: u32,
    ) -> Listing {
        Listing {
            id: "123456789".to_string(),
            listing_type: Some("buy_now".to_string()),
            price: price_cents,
            min_offer_price: None,
            max_offer_discount: None,
            item: ListingItem {
                market_hash_name: name.to_string(),
                wear_name: None,
                float_value,
                paint_seed: Some(420),
                is_stattrak: Some(name.contains("StatTrak")),
                is_souvenir: Some(false),
                base_price: None,
                predicted_price: None,
                quantity: None,
            },
            reference: Some(PriceReference {
                base_price: Some(base_cents),
                predicted_price: Some(pred_cents),
                quantity: Some(qty),
            }),
            seller: Some(Seller {
                statistics: Some(SellerStats {
                    median_trade_time: Some(180),
                    total_verified_trades: Some(98),
                    total_avoided_trades: Some(1),
                    total_failed_trades: Some(1),
                }),
            }),
        }
    }

    fn healthy_sales(median_cents: u64, sales_7d: u32) -> SalesSummary {
        SalesSummary {
            sales_7d,
            sales_30d: sales_7d * 4,
            median_recent_price_cents: Some(median_cents),
            median_last3_price_cents: Some(median_cents),
            min_sale_30d_cents: Some((median_cents as f64 * 0.92) as u64),
            p10_sale_30d_cents: Some((median_cents as f64 * 0.93) as u64),
            trend_3v10_pct: Some(0.0),
            sampled_sales: 10,
            prices_30d: vec![
                ((median_cents as f64 * 0.91) as u64, true),
                ((median_cents as f64 * 0.92) as u64, true),
                (median_cents, true),
            ],
        }
    }

    #[test]
    fn buy_order_opportunity_finds_gap_backed_by_historical_fills() {
        let listing = make_listing(
            "★ Bayonet | Damascus Steel (Field-Tested)",
            Some(0.21),
            36_000,
            36_500,
            36_500,
            50,
        );
        let sales = healthy_sales(36_500, 12);
        // Fair resale = min($360, $365) = $360. Target at -6% = $338.40.
        // Current top buy order is $332 -> CSFloat requires whole-dollar bids, so we bid $333!
        let book = vec![BuyOrderEntry {
            price: 33_200,
            qty: Some(2),
            quantity: None,
            expression: None,
        }];
        let opp = evaluate_buy_order(
            &listing,
            36_000,
            &sales,
            &book,
            &sample_criteria(ItemScope::KnivesAndGloves),
            6.0,
            1,
        )
        .unwrap()
        .unwrap();

        assert!((opp.suggested_bid_usd - 333.00).abs() < 0.001);
        assert!(opp.fills_at_target_30d >= 2);
        assert!(opp.net_margin_pct > 5.0);

        // Fractional top buy order ($332.50) also rounds up to the next whole dollar ($333.00).
        let fractional_book = vec![BuyOrderEntry {
            price: 33_250,
            qty: Some(1),
            quantity: None,
            expression: None,
        }];
        let opp_frac = evaluate_buy_order(
            &listing,
            36_000,
            &sales,
            &fractional_book,
            &sample_criteria(ItemScope::KnivesAndGloves),
            6.0,
            1,
        )
        .unwrap()
        .unwrap();
        assert!((opp_frac.suggested_bid_usd - 333.00).abs() < 0.001);

        // Top buy order at $338.00 leaves $0.40 under $338.40, but next whole dollar ($339.00)
        // exceeds the target so it must be rejected.
        let edge_book = vec![BuyOrderEntry {
            price: 33_800,
            qty: Some(1),
            quantity: None,
            expression: None,
        }];
        let edge_miss = evaluate_buy_order(
            &listing,
            36_000,
            &sales,
            &edge_book,
            &sample_criteria(ItemScope::KnivesAndGloves),
            6.0,
            1,
        )
        .unwrap()
        .unwrap_err();
        assert!(edge_miss.reason.starts_with("top_bo_above_target"));

        // If top buy order is already $350 (>= $338.40 target), it must be rejected!
        let crowded_book = vec![BuyOrderEntry {
            price: 35_000,
            qty: Some(1),
            quantity: None,
            expression: None,
        }];
        let miss = evaluate_buy_order(
            &listing,
            36_000,
            &sales,
            &crowded_book,
            &sample_criteria(ItemScope::KnivesAndGloves),
            6.0,
            1,
        )
        .unwrap()
        .unwrap_err();
        assert!(miss.reason.starts_with("top_bo_above_target"));
    }

    #[test]
    fn accepts_liquid_knife_with_real_sales_low_float_and_seller_reliability() {
        let listing = make_listing(
            "★ Bayonet | Autotronic (Field-Tested)",
            Some(0.1623),
            40_000,
            46_000,
            47_500,
            42,
        );
        let sales = healthy_sales(45_000, 8);
        let deal =
            evaluate_listing(&listing, &sample_criteria(ItemScope::All), Some(45_500), Some(&sales))
                .unwrap();
        assert_eq!(deal.kind, ItemKind::Knife);
        assert!(deal.low_float_tier);
        assert_eq!(deal.seller_reliability_pct, Some(98.0));
        assert!((deal.benchmark_usd - 450.0).abs() < 0.01);
        assert_eq!(deal.sales_7d, Some(8));
    }

    #[test]
    fn rejects_float_capped_illiquid_knife_traps() {
        let cw_fn = make_listing(
            "★ Huntsman Knife | Crimson Web (Factory New)",
            Some(0.064),
            40_000,
            55_000,
            55_000,
            20,
        );
        let mf_mw = make_listing(
            "★ Bayonet | Marble Fade (Minimal Wear)",
            Some(0.077),
            40_000,
            50_000,
            50_000,
            25,
        );
        let uv_fn = make_listing(
            "★ Stiletto Knife | Ultraviolet (Factory New)",
            Some(0.065),
            40_000,
            48_000,
            48_000,
            20,
        );
        let slaughter_mw = make_listing(
            "★ Bayonet | Slaughter (Minimal Wear)",
            Some(0.10),
            40_000,
            46_000,
            46_000,
            30,
        );

        let criteria = sample_criteria(ItemScope::All);
        assert!(evaluate_listing(&cw_fn, &criteria, None, None).is_none());
        assert!(evaluate_listing(&mf_mw, &criteria, None, None).is_none());
        assert!(evaluate_listing(&uv_fn, &criteria, None, None).is_none());
        assert!(evaluate_listing(&slaughter_mw, &criteria, None, None).is_some());
    }

    #[test]
    fn diagnose_captures_near_miss_reasons_accurately() {
        let listing = make_listing(
            "★ Skeleton Knife | Case Hardened (Factory New)",
            Some(0.012),
            40_000,
            46_000,
            48_000,
            44,
        );
        let criteria = sample_criteria(ItemScope::All);

        let slow = healthy_sales(46_000, 1);
        let miss = diagnose_listing(&listing, &criteria, Some(47_000), Some(&slow))
            .unwrap()
            .unwrap_err();
        assert_eq!(miss.reason, "low_sales_7d(1<3)");
        assert!(miss.low_float_tier);

        let overpriced = healthy_sales(39_500, 10);
        let miss2 = diagnose_listing(&listing, &criteria, Some(47_000), Some(&overpriced))
            .unwrap()
            .unwrap_err();
        assert_eq!(miss2.reason, "median_sales_below_price");
    }

    #[test]
    fn sales_summary_computes_7d_count_median_and_trend_3v10() {
        let now = Utc::now();
        let recent_ts = (now - chrono::Duration::days(2)).to_rfc3339();
        let old_ts = (now - chrono::Duration::days(15)).to_rfc3339();

        // Last 3 sales dropped to $400 vs older sales around $460 -> negative trend!
        let records = vec![
            SaleRecord { price: 40_000, sold_at: Some(recent_ts.clone()), created_at: None },
            SaleRecord { price: 40_000, sold_at: Some(recent_ts.clone()), created_at: None },
            SaleRecord { price: 40_000, sold_at: Some(recent_ts), created_at: None },
            SaleRecord { price: 46_000, sold_at: Some(old_ts.clone()), created_at: None },
            SaleRecord { price: 46_000, sold_at: Some(old_ts.clone()), created_at: None },
            SaleRecord { price: 46_000, sold_at: Some(old_ts.clone()), created_at: None },
            SaleRecord { price: 46_000, sold_at: Some(old_ts), created_at: None },
        ];

        let summary = SalesSummary::from_records(&records, now);
        assert_eq!(summary.sales_7d, 3);
        assert_eq!(summary.sales_30d, 7);
        assert_eq!(summary.median_last3_price_cents, Some(40_000));
        assert_eq!(summary.median_recent_price_cents, Some(46_000));
        assert!(summary.trend_3v10_pct.unwrap() < -10.0);
    }

    #[test]
    fn csfloat_buy_order_tick_sizes_match_platform_rules() {
        assert_eq!(next_csfloat_bid_above(8_610), 8_620); // $86.10 -> $86.20 ($0.10 below $100)
        assert_eq!(next_csfloat_bid_above(8_614), 8_620);
        assert_eq!(next_csfloat_bid_above(9_990), 10_000); // $99.90 -> $100.00
        assert_eq!(next_csfloat_bid_above(10_000), 10_100); // $100.00 -> $101.00 ($1.00 from $100)
        assert_eq!(next_csfloat_bid_above(15_400), 15_500);
        assert_eq!(floor_csfloat_bid(8_619), 8_610);
        assert_eq!(floor_csfloat_bid(15_499), 15_400);
    }

    #[test]
    fn watch_bo_rejects_falling_knife_trend() {
        let listing = make_listing(
            "★ Sport Gloves | Bronze Morph (Minimal Wear)",
            Some(0.12),
            12_000,
            12_500,
            12_500,
            60,
        );
        let mut falling_sales = healthy_sales(12_000, 15);
        falling_sales.trend_3v10_pct = Some(-10.3);

        let book = vec![BuyOrderEntry {
            price: 10_600,
            qty: Some(1),
            quantity: None,
            expression: None,
        }];
        let mut criteria = sample_criteria(ItemScope::KnivesAndGloves);
        criteria.min_budget_brl = 350.0;
        criteria.max_budget_brl = 1000.0;

        let res = evaluate_buy_order_with_trend(
            &listing,
            12_000,
            &falling_sales,
            &book,
            &criteria,
            6.0,
            1,
            0,
            Some(-5.0),
        )
        .unwrap()
        .unwrap_err();
        assert!(res.reason.starts_with("falling_trend"));
    }

    #[test]
    fn watch_bo_rejects_zero_recent_7d_fills() {
        let listing = make_listing(
            "★ Moto Gloves | Blood Pressure (Minimal Wear)",
            Some(0.12),
            17_800,
            18_000,
            18_000,
            60,
        );
        let mut cold_sales = healthy_sales(18_700, 21);
        // 4 historical fills in 30d, but 0 in the last 7d -> must be rejected when min_fills_7d=1.
        cold_sales.prices_30d = vec![
            (15_500, false),
            (15_800, false),
            (16_000, false),
            (16_200, false),
        ];
        let book = vec![BuyOrderEntry {
            price: 16_500,
            qty: Some(1),
            quantity: None,
            expression: None,
        }];
        let mut criteria = sample_criteria(ItemScope::KnivesAndGloves);
        criteria.min_budget_brl = 350.0;
        criteria.max_budget_brl = 1000.0;

        let res = evaluate_buy_order_with_trend(
            &listing,
            17_800,
            &cold_sales,
            &book,
            &criteria,
            6.0,
            4,
            1,
            Some(-5.0),
        )
        .unwrap()
        .unwrap_err();
        assert!(res.reason.starts_with("no_recent_fills_7d"));
    }

    #[test]
    fn evaluate_my_buy_order_classifies_top_outbid_ok_and_hold() {
        let order = MyBuyOrder {
            id: "bo-1".to_string(),
            price: 15_300,
            qty: Some(1),
            market_hash_name: Some("★ Hand Wraps | CAUTION! (Minimal Wear)".to_string()),
            expression: None,
            hybrid_properties: Some(crate::domain::knife::HybridProperties {
                min_float: Some(0.07),
                max_float: Some(0.135),
            }),
            created_at: None,
        };
        let sales = healthy_sales(16_589, 18);

        // Case 1: Outbid by $154 -> raising to $155 vs $165.89 fair yields +4.9% net ROI -> WorthOutbidding!
        let book_outbid = vec![
            BuyOrderEntry { price: 15_400, qty: Some(1), quantity: None, expression: None },
            BuyOrderEntry { price: 15_300, qty: Some(1), quantity: None, expression: None },
        ];
        let st = evaluate_my_buy_order(&order, Some(16_620), &sales, &book_outbid, 5.68, 3.0, -5.0, None);
        assert_eq!(st.queue_rank, 2);
        assert_eq!(st.next_bid_to_win_usd, Some(155.0));
        assert_eq!(st.verdict, MyBuyOrderVerdict::WorthOutbidding);

        // Case 2: Already #1 -> TopOfBook
        let book_top = vec![
            BuyOrderEntry { price: 15_300, qty: Some(1), quantity: None, expression: None },
            BuyOrderEntry { price: 15_200, qty: Some(1), quantity: None, expression: None },
        ];
        let st_top = evaluate_my_buy_order(&order, Some(16_620), &sales, &book_top, 5.68, 3.0, -5.0, None);
        assert_eq!(st_top.queue_rank, 1);
        assert_eq!(st_top.verdict, MyBuyOrderVerdict::TopOfBook);

        // Case 3: Outbid near floor ($162) -> HoldOrCancel
        let book_tight = vec![
            BuyOrderEntry { price: 16_200, qty: Some(1), quantity: None, expression: None },
            BuyOrderEntry { price: 15_300, qty: Some(1), quantity: None, expression: None },
        ];
        let st_hold = evaluate_my_buy_order(&order, Some(16_620), &sales, &book_tight, 5.68, 3.0, -5.0, None);
        assert_eq!(st_hold.verdict, MyBuyOrderVerdict::HoldOrCancel);
    }

    fn sample_deal(name: &str, price_usd: f64, net_margin_pct: f64, s7d: u32, trend: f64, rel: f64) -> KnifeDeal {
        KnifeDeal {
            listing_id: "listing-999".to_string(),
            kind: ItemKind::Glove,
            market_hash_name: name.to_string(),
            wear_name: "Minimal Wear".to_string(),
            float_value: Some(0.115),
            low_float_tier: false,
            paint_seed: Some(123),
            price_usd,
            price_brl: price_usd * 5.70,
            min_offer_usd: None,
            benchmark_usd: price_usd * 1.09,
            benchmark_brl: price_usd * 1.09 * 5.70,
            floor_usd: Some(price_usd * 1.09),
            median_sale_usd: Some(price_usd * 1.10),
            trend_3v10_pct: Some(trend),
            sales_7d: Some(s7d),
            sales_30d: Some(s7d * 3),
            ref_quantity: 120,
            gross_discount_pct: net_margin_pct + 2.0,
            net_profit_brl: 45.0,
            net_margin_pct,
            buy_url: "https://csfloat.com/item/listing-999".to_string(),
            seller_median_trade_mins: Some(5),
            seller_reliability_pct: Some(rel),
        }
    }

    #[test]
    fn auto_buy_guardrails_enforce_conservative_policy() {
        let policy = AutoBuyPolicy {
            enabled: true,
            max_price_brl: 960.0,
            min_net_margin_pct: 5.0,
            min_sales_7d: 15,
            min_trend_pct: -2.0,
            min_seller_reliability_pct: 95.0,
            max_buys_per_day: 1,
            block_pattern_traps: true,
        };

        let good = sample_deal("★ Sport Gloves | Bronze Morph (Minimal Wear)", 120.0, 6.2, 25, 0.5, 98.0);
        assert_eq!(evaluate_auto_buy(&good, &policy, 17_000, 0, false), AutoBuyDecision::Buy);

        // Daily cap reached
        assert!(matches!(
            evaluate_auto_buy(&good, &policy, 17_000, 1, false),
            AutoBuyDecision::Skip(r) if r.contains("daily_cap_reached")
        ));

        // Insufficient balance
        assert!(matches!(
            evaluate_auto_buy(&good, &policy, 10_000, 0, false),
            AutoBuyDecision::Skip(r) if r.contains("insufficient_balance")
        ));

        // Pattern trap blocked
        let ch = sample_deal("★ Kukri Knife | Case Hardened (Factory New)", 120.0, 8.0, 25, 1.0, 99.0);
        assert!(matches!(
            evaluate_auto_buy(&ch, &policy, 17_000, 0, false),
            AutoBuyDecision::Skip(r) if r.contains("pattern_trap_blocked")
        ));

        // Low ROI / low sales / falling trend / unreliable seller
        let low_roi = sample_deal("★ Sport Gloves | Bronze Morph (Minimal Wear)", 120.0, 4.2, 25, 0.5, 98.0);
        assert!(matches!(evaluate_auto_buy(&low_roi, &policy, 17_000, 0, false), AutoBuyDecision::Skip(_)));

        let falling = sample_deal("★ Sport Gloves | Bronze Morph (Minimal Wear)", 120.0, 6.2, 25, -3.5, 98.0);
        assert!(matches!(evaluate_auto_buy(&falling, &policy, 17_000, 0, false), AutoBuyDecision::Skip(_)));

        let bad_seller = sample_deal("★ Sport Gloves | Bronze Morph (Minimal Wear)", 120.0, 6.2, 25, 0.5, 90.0);
        assert!(matches!(evaluate_auto_buy(&bad_seller, &policy, 17_000, 0, false), AutoBuyDecision::Skip(_)));
    }

    #[test]
    fn decide_bo_action_handles_raise_lower_smart_downbid_and_cancel() {
        let policy = AutoBoPolicy {
            min_budget_brl: 350.0,
            max_budget_brl: 960.0,
            min_net_margin_pct: 3.0,
            min_net_margin_pct_raise: 4.0,
            min_profit_brl_raise: 20.0,
            min_trend_pct: -3.0,
            cancel_trend_pct: -5.0,
            min_sales_7d_raise: 10,
            max_edits_per_skin_per_day: 3,
            min_downbid_savings_cents: 100,
            allow_smart_downbid: true,
            cancel_on_falling_knife: true,
            block_pattern_traps: true,
        };

        let order = MyBuyOrder {
            id: "bo-1".to_string(),
            price: 10_600,
            qty: Some(1),
            market_hash_name: Some("★ Sport Gloves | Bronze Morph (Minimal Wear)".to_string()),
            expression: None,
            hybrid_properties: Some(crate::domain::knife::HybridProperties {
                min_float: Some(0.07),
                max_float: Some(0.135),
            }),
            created_at: None,
        };
        let sales = healthy_sales(12_000, 30);

        // 1. Outbid profitably -> Raise to $108
        let book_outbid = vec![
            BuyOrderEntry { price: 10_700, qty: Some(1), quantity: None, expression: None },
            BuyOrderEntry { price: 10_600, qty: Some(1), quantity: None, expression: None },
        ];
        let st_outbid = evaluate_my_buy_order(&order, Some(11_500), &sales, &book_outbid, 5.71, 3.0, -3.0, None);
        assert!(matches!(
            decide_bo_action(&order, &st_outbid, &book_outbid, &policy, 5.71, 17_000, 0),
            BoManagementAction::Raise { new_price_cents: 10_800, .. }
        ));

        // 2. Hit anti-bidding-war daily edit cap -> Keep
        assert!(matches!(
            decide_bo_action(&order, &st_outbid, &book_outbid, &policy, 5.71, 17_000, 3),
            BoManagementAction::Keep { .. }
        ));

        // 3. #1 with squeezed margin (<3%) -> Lower to safe price
        let squeezed_order = MyBuyOrder { price: 7_290, ..order.clone() };
        let squeezed_sales = healthy_sales(7_900, 30);
        let book_top = vec![BuyOrderEntry { price: 7_290, qty: Some(1), quantity: None, expression: None }];
        let st_sq = evaluate_my_buy_order(&squeezed_order, Some(7_500), &squeezed_sales, &book_top, 5.71, 3.0, -3.0, None);
        assert!(matches!(
            decide_bo_action(&squeezed_order, &st_sq, &book_top, &policy, 5.71, 17_000, 0),
            BoManagementAction::Lower { new_price_cents, .. } if new_price_cents < 7_290
        ));

        // 4. Smart down-bid when #2 is far below ($158 vs our $168) -> Lower to $159
        let gap_order = MyBuyOrder { price: 16_800, hybrid_properties: None, ..order.clone() };
        let gap_sales = healthy_sales(18_200, 24);
        let book_gap = vec![
            BuyOrderEntry { price: 16_800, qty: Some(1), quantity: None, expression: None },
            BuyOrderEntry { price: 15_800, qty: Some(1), quantity: None, expression: None },
        ];
        let st_gap = evaluate_my_buy_order(&gap_order, Some(18_000), &gap_sales, &book_gap, 5.71, 3.0, -3.0, None);
        assert!(matches!(
            decide_bo_action(&gap_order, &st_gap, &book_gap, &policy, 5.71, 17_000, 0),
            BoManagementAction::Lower { new_price_cents: 15_900, .. }
        ));

        // 5. Falling knife (trend <= -5.0%) -> Cancel
        let mut crash_sales = healthy_sales(12_000, 30);
        crash_sales.trend_3v10_pct = Some(-6.5);
        let st_crash = evaluate_my_buy_order(&order, Some(11_500), &crash_sales, &book_outbid, 5.71, 3.0, -3.0, None);
        assert!(matches!(
            decide_bo_action(&order, &st_crash, &book_outbid, &policy, 5.71, 17_000, 0),
            BoManagementAction::Cancel { .. }
        ));

        // 6. Low-profit penny war ($63.90 -> $64.20 = +R$11 < R$20 / +3.2% < 4.0%) -> Keep
        let small_order = MyBuyOrder {
            id: "bo-small".to_string(),
            price: 6_390,
            qty: Some(1),
            market_hash_name: Some("★ Huntsman Knife | Freehand (Factory New)".to_string()),
            expression: None,
            hybrid_properties: None,
            created_at: None,
        };
        let small_sales = healthy_sales(6_860, 37);
        let small_book = vec![
            BuyOrderEntry { price: 6_410, qty: Some(1), quantity: None, expression: None },
            BuyOrderEntry { price: 6_390, qty: Some(1), quantity: None, expression: None },
        ];
        let st_small = evaluate_my_buy_order(&small_order, Some(6_759), &small_sales, &small_book, 5.71, 3.0, -3.0, None);
        assert!(matches!(
            decide_bo_action(&small_order, &st_small, &small_book, &policy, 5.71, 17_000, 0),
            BoManagementAction::Keep { .. }
        ));
    }
}
