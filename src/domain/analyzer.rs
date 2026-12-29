use crate::config::ItemScope;
use crate::domain::knife::{
    BuyOrderEntry, BuyOrderMiss, BuyOrderOpportunity, KnifeDeal, Listing, NearMiss, SalesSummary,
};

/// CSFloat standard marketplace selling fee (2%).
pub const CSFLOAT_SELL_FEE_RATE: f64 = 0.02;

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
pub fn evaluate_buy_order(
    listing: &Listing,
    floor_cents: u64,
    sales: &SalesSummary,
    buy_orders: &[BuyOrderEntry],
    criteria: &DealCriteria,
    target_discount_pct: f64,
    min_historical_fills: u32,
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

    let (fills_30d, fills_7d) = sales.count_fills_at_or_below(target_bid_cents);
    let min_sale_usd = sales.min_sale_30d_cents.map(|c| c as f64 / 100.0);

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

    if fills_30d < min_historical_fills {
        return Some(miss(format!(
            "no_hist_fills_at_{:.0}%({}<{})",
            target_discount_pct, fills_30d, min_historical_fills
        )));
    }

    // CSFloat Buy Orders only accept whole-dollar USD amounts (no $0.01 outbidding).
    // Compute the smallest whole-dollar bid strictly above the current top Buy Order,
    // or floor(min(p10, target)) to whole dollars when the book is empty.
    let next_whole_dollar_above = |cents: u64| (cents / 100 + 1) * 100;
    let floor_whole_dollar = |cents: u64| (cents / 100) * 100;

    let suggested_bid_cents = match top_bo_cents {
        Some(top) => {
            let outbid_cents = next_whole_dollar_above(top);
            if outbid_cents > target_bid_cents {
                return Some(miss(format!(
                    "top_bo_above_target(need_${:.0}>${:.2},top=${:.2})",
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
            let whole = floor_whole_dollar(raw);
            if whole == 0 {
                return Some(miss("target_below_$1".to_string()));
            }
            whole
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
}
