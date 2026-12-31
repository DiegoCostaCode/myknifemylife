use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::config::ItemScope;

/// Known CS2 knife archetypes (used to distinguish knives from ★ Gloves / Hand Wraps).
const KNIFE_ARCHETYPES: &[&str] = &[
    "Bayonet",
    "Bowie Knife",
    "Butterfly Knife",
    "Classic Knife",
    "Falchion Knife",
    "Flip Knife",
    "Gut Knife",
    "Huntsman Knife",
    "Karambit",
    "Kukri Knife",
    "M9 Bayonet",
    "Navaja Knife",
    "Nomad Knife",
    "Paracord Knife",
    "Shadow Daggers",
    "Skeleton Knife",
    "Stiletto Knife",
    "Survival Knife",
    "Talon Knife",
    "Ursus Knife",
];

const LOW_LIQUIDITY_WEARS: &[&str] = &["Well-Worn", "Battle-Scarred"];

/// 0.00–0.08 float-capped knife finishes where Minimal Wear (0.07–0.08) is notoriously slow to resell.
const FLOAT_CAPPED_MW_TRAP_FINISHES: &[&str] = &["Doppler", "Marble Fade", "Fade", "Tiger Tooth"];

/// 0.06–0.80 float-capped knife finishes where Factory New (0.06–0.07) is an illiquid collector niche.
const FLOAT_CAPPED_FN_TRAP_FINISHES: &[&str] = &[
    "Crimson Web",
    "Ultraviolet",
    "Night",
    "Night Stripe",
    "Safari Mesh",
    "Boreal Forest",
    "Forest DDPAT",
    "Urban Masked",
    "Scorched",
];

/// Pattern-dominated finishes prone to adverse selection in generic Buy Orders
/// (historical median is inflated by blue-gem overpay, while generic BO fills deliver worst patterns).
const PATTERN_TRAP_FINISHES: &[&str] = &["Case Hardened", "Heat Treated"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemKind {
    Knife,
    Glove,
    WeaponSkin,
}

impl ItemKind {
    pub fn icon(self) -> &'static str {
        match self {
            ItemKind::Knife => "🔪",
            ItemKind::Glove => "🧤",
            ItemKind::WeaponSkin => "🔫",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ItemKind::Knife => "Faca",
            ItemKind::Glove => "Luva",
            ItemKind::WeaponSkin => "Skin",
        }
    }

    pub fn short_code(self) -> &'static str {
        match self {
            ItemKind::Knife => "knife",
            ItemKind::Glove => "glove",
            ItemKind::WeaponSkin => "skin",
        }
    }
}

/// Raw CSFloat listing model (tolerant of optional/evolving fields).
#[derive(Debug, Clone, Deserialize)]
pub struct Listing {
    pub id: String,
    #[serde(rename = "type", default)]
    pub listing_type: Option<String>,
    /// Listing price in USD cents (e.g., 45000 = $450.00).
    pub price: u64,
    /// Minimum bargain offer in USD cents configured by seller (absent or 0 if bargaining disabled).
    #[serde(default)]
    pub min_offer_price: Option<u64>,
    /// Maximum bargain discount percentage configured by seller.
    #[serde(default)]
    pub max_offer_discount: Option<u32>,
    pub item: ListingItem,
    #[serde(default)]
    pub reference: Option<PriceReference>,
    #[serde(default)]
    pub seller: Option<Seller>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ListingItem {
    pub market_hash_name: String,
    #[serde(default)]
    pub wear_name: Option<String>,
    #[serde(default)]
    pub float_value: Option<f64>,
    #[serde(default)]
    pub paint_seed: Option<u32>,
    #[serde(default)]
    pub is_stattrak: Option<bool>,
    #[serde(default)]
    pub is_souvenir: Option<bool>,
    // Fallbacks in case CSFloat exposes reference pricing fields nested inside `item`
    #[serde(default)]
    pub base_price: Option<u64>,
    #[serde(default)]
    pub predicted_price: Option<u64>,
    #[serde(default)]
    pub quantity: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PriceReference {
    #[serde(default)]
    pub base_price: Option<u64>,
    #[serde(default)]
    pub predicted_price: Option<u64>,
    #[serde(default)]
    pub quantity: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Seller {
    #[serde(default)]
    pub statistics: Option<SellerStats>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SellerStats {
    #[serde(default)]
    pub median_trade_time: Option<u64>,
    #[serde(default)]
    pub total_verified_trades: Option<u64>,
    #[serde(default)]
    pub total_avoided_trades: Option<u64>,
    #[serde(default)]
    pub total_failed_trades: Option<u64>,
}

/// Active standing Buy Order returned by `/api/v1/listings/{id}/buy-orders`.
#[derive(Debug, Clone, Deserialize)]
pub struct BuyOrderEntry {
    pub price: u64,
    #[serde(default)]
    pub qty: Option<u32>,
    #[serde(default)]
    pub quantity: Option<u32>,
    #[serde(default)]
    pub expression: Option<String>,
}

impl BuyOrderEntry {
    /// Generic market_hash_name buy orders have no custom float/pattern expression.
    pub fn is_generic(&self) -> bool {
        self.expression
            .as_deref()
            .map(|e| e.trim().is_empty())
            .unwrap_or(true)
    }

    pub fn effective_qty(&self) -> u32 {
        self.qty.or(self.quantity).unwrap_or(1)
    }
}

/// Qualified Buy Order ("encomenda") opportunity backed by real historical fills and order-book gap.
#[derive(Debug, Clone, Serialize)]
pub struct BuyOrderOpportunity {
    pub listing_id: String,
    pub kind: ItemKind,
    pub market_hash_name: String,
    pub floor_usd: f64,
    pub floor_min_offer_usd: Option<f64>,
    pub floor_float_value: Option<f64>,
    pub median_sale_usd: f64,
    pub fair_resale_usd: f64,
    pub target_bid_usd: f64,
    pub top_buy_order_usd: Option<f64>,
    pub top_buy_order_qty: Option<u32>,
    pub suggested_bid_usd: f64,
    pub suggested_bid_brl: f64,
    pub gross_discount_pct: f64,
    pub net_profit_brl: f64,
    pub net_margin_pct: f64,
    pub fills_at_target_30d: u32,
    pub fills_at_target_7d: u32,
    pub avg_fill_usd: f64,
    pub min_real_sale_usd: f64,
    pub p10_real_sale_usd: f64,
    pub sales_7d: u32,
    pub sales_30d: u32,
    pub trend_3v10_pct: Option<f64>,
    pub ref_quantity: u32,
    pub item_url: String,
}

/// Skin evaluated for Buy Orders that did not qualify (kept for LLM visibility).
#[derive(Debug, Clone, Serialize)]
pub struct BuyOrderMiss {
    pub listing_id: String,
    pub kind: ItemKind,
    pub market_hash_name: String,
    pub fair_resale_usd: f64,
    pub top_buy_order_usd: Option<f64>,
    pub fills_at_target_30d: u32,
    pub min_real_sale_usd: Option<f64>,
    pub sales_7d: u32,
    pub trend_3v10_pct: Option<f64>,
    pub reason: String,
}

/// Full Buy Order research report.
#[derive(Debug, Clone, Serialize)]
pub struct BuyOrderReport {
    pub generated_at: String,
    pub usd_brl: f64,
    pub scope: String,
    pub min_budget_brl: f64,
    pub max_budget_brl: f64,
    pub target_discount_pct: f64,
    pub min_sales_7d: u32,
    pub skins_checked: usize,
    pub opportunities: Vec<BuyOrderOpportunity>,
    pub misses: Vec<BuyOrderMiss>,
}

/// Float/filter constraints attached to a CSFloat hybrid Buy Order (`/api/v1/me/buy-orders`).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HybridProperties {
    #[serde(default)]
    pub min_float: Option<f64>,
    #[serde(default)]
    pub max_float: Option<f64>,
}

/// One of the authenticated user's own active Buy Orders returned by `GET /api/v1/me/buy-orders`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MyBuyOrder {
    pub id: String,
    pub price: u64,
    #[serde(default)]
    pub qty: Option<u32>,
    #[serde(default)]
    pub market_hash_name: Option<String>,
    #[serde(default)]
    pub expression: Option<String>,
    #[serde(default)]
    pub hybrid_properties: Option<HybridProperties>,
    #[serde(default)]
    pub created_at: Option<String>,
}

impl MyBuyOrder {
    pub fn float_range_label(&self) -> Option<String> {
        let hp = self.hybrid_properties.as_ref()?;
        match (hp.min_float, hp.max_float) {
            (Some(min), Some(max)) => Some(format!("{min:.2}-{max:.3}")),
            (None, Some(max)) => Some(format!("<={max:.3}")),
            (Some(min), None) => Some(format!(">={min:.2}")),
            (None, None) => None,
        }
    }
}

/// Actionable verdict for one of the user's standing Buy Orders (`my-bo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MyBuyOrderVerdict {
    /// Currently #1 (or tied for #1) in the matching Buy Order book.
    TopOfBook,
    /// Outbid, and raising to the next valid tick still clears min net margin without falling knife risk.
    WorthOutbidding,
    /// Outbid, but raising would yield tight/negative margin or the skin is dropping sharply.
    HoldOrCancel,
}

impl MyBuyOrderVerdict {
    pub fn code(self) -> &'static str {
        match self {
            MyBuyOrderVerdict::TopOfBook => "TOP_1",
            MyBuyOrderVerdict::WorthOutbidding => "OUTBID_OK",
            MyBuyOrderVerdict::HoldOrCancel => "HOLD_OR_CANCEL",
        }
    }

    pub fn label_pt(self) -> &'static str {
        match self {
            MyBuyOrderVerdict::TopOfBook => "🟢 #1 NA FILA",
            MyBuyOrderVerdict::WorthOutbidding => "🟢 VALE COBRIR",
            MyBuyOrderVerdict::HoldOrCancel => "🔴 NÃO COBRIR",
        }
    }
}

/// Evaluated live status of one of the user's own Buy Orders (`my-bo`).
#[derive(Debug, Clone, Serialize)]
pub struct MyBuyOrderStatus {
    pub order_id: String,
    pub market_hash_name: String,
    pub float_filter: Option<String>,
    pub my_bid_usd: f64,
    pub my_bid_brl: f64,
    pub queue_rank: usize,
    pub top_bo_usd: Option<f64>,
    pub floor_usd: Option<f64>,
    pub median_sale_usd: Option<f64>,
    pub fair_resale_usd: Option<f64>,
    pub trend_3v10_pct: Option<f64>,
    pub sales_7d: u32,
    pub next_bid_to_win_usd: Option<f64>,
    pub next_bid_to_win_brl: Option<f64>,
    pub net_profit_brl_if_outbid: Option<f64>,
    pub net_margin_pct_if_outbid: Option<f64>,
    pub verdict: MyBuyOrderVerdict,
    pub reason: String,
    pub item_url: Option<String>,
}

/// Full on-demand report for `my-bo`.
#[derive(Debug, Clone, Serialize)]
pub struct MyBuyOrdersReport {
    pub generated_at: String,
    pub usd_brl: f64,
    pub min_net_margin_pct: f64,
    pub orders: Vec<MyBuyOrderStatus>,
}

/// Kind of autonomous Buy Order action executed (or simulated in dry-run).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BoActionKind {
    Raised,
    Lowered,
    Created,
    Cancelled,
}

impl BoActionKind {
    pub fn label_pt(self) -> &'static str {
        match self {
            BoActionKind::Raised => "⬆️ Subida (#1)",
            BoActionKind::Lowered => "⬇️ Reduzida (proteção)",
            BoActionKind::Created => "✅ Criada",
            BoActionKind::Cancelled => "🗑️ Cancelada",
        }
    }
}

/// Record of an autonomous (or simulated) Buy Order mutation for alerting & audit logging.
#[derive(Debug, Clone, Serialize)]
pub struct BoActionExecution {
    pub action: BoActionKind,
    pub order_id: String,
    pub market_hash_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ItemKind>,
    pub float_filter: Option<String>,
    pub old_price_usd: Option<f64>,
    pub new_price_usd: Option<f64>,
    pub new_price_brl: Option<f64>,
    pub floor_usd: Option<f64>,
    pub median_sale_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_profit_brl: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gross_discount_pct: Option<f64>,
    pub expected_roi_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sales_7d: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trend_3v10_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fills_summary: Option<String>,
    pub reason: String,
    pub item_url: Option<String>,
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_latency_ms: Option<u64>,
}

/// Record of an autonomous (or simulated) instant `buy_now` purchase attempt for alerting & audit logging.
#[derive(Debug, Clone, Serialize)]
pub struct AutoBuyExecution {
    pub listing_id: String,
    pub kind: ItemKind,
    pub market_hash_name: String,
    pub float_value: Option<f64>,
    pub price_usd: f64,
    pub price_brl: f64,
    pub benchmark_usd: f64,
    pub net_profit_brl: f64,
    pub net_margin_pct: f64,
    pub sales_7d: Option<u32>,
    pub trend_3v10_pct: Option<f64>,
    pub buy_url: String,
    pub balance_after_usd: Option<f64>,
    pub dry_run: bool,
    /// Final outcome of this execution attempt: `true` if bought (or still buyable in dry-run), `false` otherwise.
    pub bought: bool,
    /// Optional reason when `bought == false` (e.g., already sold, insufficient balance, daily cap, API error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_latency_ms: Option<u64>,
    /// Populated during `dry-run` by probing `GET /api/v1/listings/{id}` at execution time
    /// to verify whether the snipe was still available and at the expected price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_available_at_exec: Option<bool>,
}

/// Completed historical sale entry from `/api/v1/history/{market_hash_name}/sales`.
#[derive(Debug, Clone, Deserialize)]
pub struct SaleRecord {
    pub price: u64,
    #[serde(default)]
    pub sold_at: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// Aggregated real-world liquidity, median sale price, price distribution, and short-term trend.
#[derive(Debug, Clone, Serialize)]
pub struct SalesSummary {
    pub sales_7d: u32,
    pub sales_30d: u32,
    pub median_recent_price_cents: Option<u64>,
    pub median_last3_price_cents: Option<u64>,
    pub min_sale_30d_cents: Option<u64>,
    pub p10_sale_30d_cents: Option<u64>,
    /// Percentage delta between median of the 3 most recent sales vs the last 10 sales.
    pub trend_3v10_pct: Option<f64>,
    pub sampled_sales: usize,
    /// Raw 30-day sale prices (USD cents) + whether each happened within last 7 days, for target fill counts.
    #[serde(skip)]
    pub prices_30d: Vec<(u64, bool)>,
}

impl SalesSummary {
    pub fn from_records(records: &[SaleRecord], now: DateTime<Utc>) -> Self {
        let cutoff_7d = now - Duration::days(7);
        let cutoff_30d = now - Duration::days(30);

        let mut sales_7d: u32 = 0;
        let mut sales_30d: u32 = 0;
        let mut recent10: Vec<u64> = Vec::new();
        let mut recent3: Vec<u64> = Vec::new();
        let mut prices_30d: Vec<(u64, bool)> = Vec::new();

        for rec in records {
            if rec.price == 0 {
                continue;
            }
            if recent3.len() < 3 {
                recent3.push(rec.price);
            }
            if recent10.len() < 10 {
                recent10.push(rec.price);
            }
            let ts_str = rec.sold_at.as_deref().or(rec.created_at.as_deref());
            if let Some(ts) = ts_str.and_then(|s| DateTime::parse_from_rfc3339(s).ok()) {
                let utc = ts.with_timezone(&Utc);
                let is_7d = utc >= cutoff_7d;
                if is_7d {
                    sales_7d += 1;
                }
                if utc >= cutoff_30d {
                    sales_30d += 1;
                    prices_30d.push((rec.price, is_7d));
                }
            } else {
                // If timestamp is absent, still preserve sample for distribution stats.
                prices_30d.push((rec.price, false));
            }
        }

        let median_recent_price_cents = compute_median_u64(&mut recent10);
        let median_last3_price_cents = if recent3.len() >= 3 {
            compute_median_u64(&mut recent3)
        } else {
            None
        };

        let mut sorted_30d: Vec<u64> = prices_30d.iter().map(|(p, _)| *p).collect();
        sorted_30d.sort_unstable();
        let min_sale_30d_cents = sorted_30d.first().copied();
        let p10_sale_30d_cents = if sorted_30d.is_empty() {
            None
        } else {
            let idx = ((sorted_30d.len() as f64) * 0.10).floor() as usize;
            sorted_30d.get(idx.min(sorted_30d.len() - 1)).copied()
        };

        let trend_3v10_pct = match (median_last3_price_cents, median_recent_price_cents) {
            (Some(m3), Some(m10)) if m10 > 0 => {
                Some(((m3 as f64 - m10 as f64) / m10 as f64) * 100.0)
            }
            _ => None,
        };

        Self {
            sales_7d,
            sales_30d,
            median_recent_price_cents,
            median_last3_price_cents,
            min_sale_30d_cents,
            p10_sale_30d_cents,
            trend_3v10_pct,
            sampled_sales: records.len(),
            prices_30d,
        }
    }

    /// Counts how many completed sales in the 30d (and 7d) sample filled at or below `max_cents`,
    /// along with the average realized price (USD cents) of those qualifying fills.
    pub fn fill_stats_at_or_below(&self, max_cents: u64) -> (u32, u32, Option<u64>) {
        let mut fills_30d = 0u32;
        let mut fills_7d = 0u32;
        let mut sum_cents = 0u128;
        for &(price, is_7d) in &self.prices_30d {
            if price <= max_cents {
                fills_30d += 1;
                sum_cents += price as u128;
                if is_7d {
                    fills_7d += 1;
                }
            }
        }
        let avg_cents = if fills_30d > 0 {
            Some((sum_cents / fills_30d as u128) as u64)
        } else {
            None
        };
        (fills_30d, fills_7d, avg_cents)
    }
}

fn compute_median_u64(values: &mut [u64]) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        Some((values[mid - 1] + values[mid]) / 2)
    }
}

/// Qualified CS2 skin opportunity ready for reporting / WhatsApp delivery / LLM analysis.
#[derive(Debug, Clone, Serialize)]
pub struct KnifeDeal {
    pub listing_id: String,
    pub kind: ItemKind,
    pub market_hash_name: String,
    pub wear_name: String,
    pub float_value: Option<f64>,
    pub low_float_tier: bool,
    pub paint_seed: Option<u32>,
    pub price_usd: f64,
    pub price_brl: f64,
    pub min_offer_usd: Option<f64>,
    pub benchmark_usd: f64,
    pub benchmark_brl: f64,
    pub floor_usd: Option<f64>,
    pub median_sale_usd: Option<f64>,
    pub trend_3v10_pct: Option<f64>,
    pub sales_7d: Option<u32>,
    pub sales_30d: Option<u32>,
    pub ref_quantity: u32,
    pub gross_discount_pct: f64,
    pub net_profit_brl: f64,
    pub net_margin_pct: f64,
    pub buy_url: String,
    pub seller_median_trade_mins: Option<u64>,
    pub seller_reliability_pct: Option<f64>,
}

/// Candidate that passed Pass 1 but was filtered out in Pass 2 — kept for qualitative LLM review
/// (e.g., low-float FT/MW gems or skins slightly below the strict ROI cutoff).
#[derive(Debug, Clone, Serialize)]
pub struct NearMiss {
    pub listing_id: String,
    pub kind: ItemKind,
    pub market_hash_name: String,
    pub float_value: Option<f64>,
    pub low_float_tier: bool,
    pub price_usd: f64,
    pub price_brl: f64,
    pub ref_usd: f64,
    pub floor_usd: Option<f64>,
    pub median_sale_usd: Option<f64>,
    pub trend_3v10_pct: Option<f64>,
    pub sales_7d: Option<u32>,
    pub gross_discount_pct: f64,
    pub net_margin_pct: f64,
    pub seller_reliability_pct: Option<f64>,
    pub seller_median_trade_mins: Option<u64>,
    pub reason: String,
}

/// Full cycle report consumed by console, token-optimized LLM TSV, or JSON formatters.
#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    pub generated_at: String,
    pub usd_brl: f64,
    pub scope: String,
    pub min_budget_brl: f64,
    pub max_budget_brl: f64,
    pub min_discount_pct: f64,
    pub min_net_margin_pct: f64,
    pub min_sales_7d: u32,
    pub raw_scanned: usize,
    pub pass1_unique_skins: usize,
    pub pass2_checked: usize,
    pub deals: Vec<KnifeDeal>,
    pub near_misses: Vec<NearMiss>,
}

impl Listing {
    pub fn buy_url(&self) -> String {
        format!("https://csfloat.com/item/{}", self.id)
    }

    /// Minimum valid bargain offer in USD cents when the seller has bargaining enabled below list price.
    pub fn bargain_min_offer_cents(&self) -> Option<u64> {
        if let Some(min_p) = self.min_offer_price.filter(|&p| p > 0 && p < self.price) {
            return Some(min_p);
        }
        let disc = self.max_offer_discount.filter(|&d| d > 0 && d < 100)?;
        let computed = ((self.price as f64) * (1.0 - disc as f64 / 100.0)).round() as u64;
        (computed > 0 && computed < self.price).then_some(computed)
    }

    pub fn is_stattrak(&self) -> bool {
        self.item.is_stattrak.unwrap_or(false)
            || self.item.market_hash_name.contains("StatTrak")
    }

    pub fn is_souvenir(&self) -> bool {
        self.item.is_souvenir.unwrap_or(false)
            || self.item.market_hash_name.contains("Souvenir")
    }

    /// Classifies tradeable skins (Knife, Glove, WeaponSkin). Returns `None` for non-skins
    /// such as cases, stickers, patches, agents, music kits, or capsules.
    pub fn item_kind(&self) -> Option<ItemKind> {
        let name = &self.item.market_hash_name;
        if is_knife_market_hash_name(name) {
            return Some(ItemKind::Knife);
        }
        if is_glove_market_hash_name(name) {
            return Some(ItemKind::Glove);
        }
        if self.item.float_value.is_some() {
            return Some(ItemKind::WeaponSkin);
        }
        None
    }

    pub fn matches_scope(&self, scope: ItemScope) -> Option<ItemKind> {
        let kind = self.item_kind()?;
        let allowed = match scope {
            ItemScope::All => true,
            ItemScope::KnivesAndGloves => matches!(kind, ItemKind::Knife | ItemKind::Glove),
            ItemScope::Knives => kind == ItemKind::Knife,
            ItemScope::Gloves => kind == ItemKind::Glove,
        };
        allowed.then_some(kind)
    }

    pub fn wear_label(&self) -> String {
        if let Some(wear) = &self.item.wear_name {
            if !wear.trim().is_empty() {
                return wear.clone();
            }
        }
        extract_wear_from_name(&self.item.market_hash_name)
            .unwrap_or("Vanilla / N/A")
            .to_string()
    }

    pub fn is_low_liquidity_wear(&self) -> bool {
        let wear = self.wear_label();
        LOW_LIQUIDITY_WEARS
            .iter()
            .any(|w| wear.eq_ignore_ascii_case(w))
    }

    /// Flags desirable low-float items within their wear tier (often command real resale overpay).
    pub fn is_low_float_tier(&self) -> bool {
        let Some(f) = self.item.float_value else {
            return false;
        };
        if f <= 0.00001 {
            return false;
        }
        let wear = self.wear_label();
        if wear.eq_ignore_ascii_case("Factory New") {
            f < 0.015
        } else if wear.eq_ignore_ascii_case("Minimal Wear") {
            f < 0.085
        } else if wear.eq_ignore_ascii_case("Field-Tested") {
            f < 0.180
        } else {
            false
        }
    }

    /// Detects notorious float-capped knife wears that look discounted on paper but have slow turnover.
    pub fn is_float_capped_trap(&self) -> bool {
        if self.item_kind() != Some(ItemKind::Knife) {
            return false;
        }
        let wear = self.wear_label();
        let finish = extract_finish_from_name(&self.item.market_hash_name);

        if wear.eq_ignore_ascii_case("Minimal Wear") {
            return FLOAT_CAPPED_MW_TRAP_FINISHES
                .iter()
                .any(|f| finish.contains(f));
        }

        if wear.eq_ignore_ascii_case("Factory New") {
            return FLOAT_CAPPED_FN_TRAP_FINISHES
                .iter()
                .any(|f| finish.contains(f));
        }

        false
    }

    /// Detects pattern-dominated finishes (e.g., Case Hardened, Heat Treated) unsuitable for
    /// generic Buy Orders or blind Auto-Buy due to adverse selection.
    pub fn is_pattern_trap(&self) -> bool {
        is_pattern_trap_name(&self.item.market_hash_name)
    }

    pub fn ref_base_price_cents(&self) -> Option<u64> {
        self.reference
            .as_ref()
            .and_then(|r| r.base_price)
            .or(self.item.base_price)
            .filter(|&p| p > 0)
    }

    pub fn ref_predicted_price_cents(&self) -> Option<u64> {
        self.reference
            .as_ref()
            .and_then(|r| r.predicted_price)
            .or(self.item.predicted_price)
            .filter(|&p| p > 0)
    }

    pub fn conservative_ref_cents(&self) -> Option<u64> {
        match (self.ref_base_price_cents(), self.ref_predicted_price_cents()) {
            (Some(base), Some(pred)) => Some(base.min(pred)),
            (Some(base), None) => Some(base),
            (None, Some(pred)) => Some(pred),
            (None, None) => None,
        }
    }

    pub fn ref_quantity(&self) -> u32 {
        self.reference
            .as_ref()
            .and_then(|r| r.quantity)
            .or(self.item.quantity)
            .unwrap_or(0)
    }

    pub fn seller_median_trade_mins(&self) -> Option<u64> {
        self.seller
            .as_ref()
            .and_then(|s| s.statistics.as_ref())
            .and_then(|st| st.median_trade_time)
            .map(|secs| secs / 60)
    }

    /// Seller completion reliability (%) = verified / (verified + avoided + failed).
    pub fn seller_reliability_pct(&self) -> Option<f64> {
        let stats = self.seller.as_ref()?.statistics.as_ref()?;
        let verified = stats.total_verified_trades.unwrap_or(0);
        let avoided = stats.total_avoided_trades.unwrap_or(0);
        let failed = stats.total_failed_trades.unwrap_or(0);
        let total = verified + avoided + failed;
        if total == 0 {
            return None;
        }
        Some((verified as f64 / total as f64) * 100.0)
    }
}

/// Returns `true` only for genuine CS2 knives (excludes ★ Gloves / Hand Wraps).
pub fn is_knife_market_hash_name(name: &str) -> bool {
    if !name.contains('★') {
        return false;
    }
    if is_glove_market_hash_name(name) {
        return false;
    }
    KNIFE_ARCHETYPES.iter().any(|knife| name.contains(knife))
}

/// Infers `ItemKind` purely from a canonical `market_hash_name` (used in Buy Order cards).
pub fn infer_item_kind_from_name(name: &str) -> ItemKind {
    if is_knife_market_hash_name(name) {
        ItemKind::Knife
    } else if is_glove_market_hash_name(name) {
        ItemKind::Glove
    } else {
        ItemKind::WeaponSkin
    }
}

/// Returns `true` for CS2 Gloves and Hand Wraps.
pub fn is_glove_market_hash_name(name: &str) -> bool {
    name.contains('★') && (name.contains("Gloves") || name.contains("Hand Wraps"))
}

/// Normalizes casual user skin input into CSFloat's canonical `market_hash_name`:
/// - Expands wear shortcuts: `(FN)`, `(MW)`, `(FT)`, `(WW)`, `(BS)`
/// - Prepends `★ ` automatically for known knife/glove names if omitted.
pub fn normalize_market_hash_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let expanded = replace_wear_shortcut(trimmed);

    let needs_star = !expanded.contains('★')
        && (KNIFE_ARCHETYPES.iter().any(|k| expanded.contains(k))
            || expanded.contains("Gloves")
            || expanded.contains("Hand Wraps"));

    if needs_star {
        format!("★ {expanded}")
    } else {
        expanded
    }
}

/// Shortens full wear names for compact mobile notifications (e.g., `(Minimal Wear)` -> `(MW)`).
pub fn shorten_wear_in_name(name: &str) -> String {
    name.replace("(Factory New)", "(FN)")
        .replace("(Minimal Wear)", "(MW)")
        .replace("(Field-Tested)", "(FT)")
        .replace("(Well-Worn)", "(WW)")
        .replace("(Battle-Scarred)", "(BS)")
}

/// Detects pattern-dominated finishes (Case Hardened, Heat Treated) by market_hash_name.
pub fn is_pattern_trap_name(market_hash_name: &str) -> bool {
    let finish = extract_finish_from_name(market_hash_name);
    PATTERN_TRAP_FINISHES
        .iter()
        .any(|f| finish.eq_ignore_ascii_case(f) || finish.contains(f))
}

/// Returns structured CSFloat `HybridProperties` float bounds for autonomous Buy Order creation.
/// Leaves Knife/Weapon FN and Vanilla skins unconstrained so generic orders fill faster.
pub fn recommended_hybrid_properties(
    kind: ItemKind,
    market_hash_name: &str,
) -> Option<HybridProperties> {
    let wear = extract_wear_from_name(market_hash_name)?;
    if wear.eq_ignore_ascii_case("Factory New") {
        match kind {
            ItemKind::Glove => Some(HybridProperties {
                min_float: Some(0.06),
                max_float: Some(0.068),
            }),
            ItemKind::Knife | ItemKind::WeaponSkin => None,
        }
    } else if wear.eq_ignore_ascii_case("Minimal Wear") {
        let max_f = match kind {
            ItemKind::Glove | ItemKind::Knife => 0.135,
            ItemKind::WeaponSkin => 0.130,
        };
        Some(HybridProperties {
            min_float: Some(0.07),
            max_float: Some(max_f),
        })
    } else if wear.eq_ignore_ascii_case("Field-Tested") {
        let max_f = match kind {
            ItemKind::Glove | ItemKind::Knife => 0.330,
            ItemKind::WeaponSkin => 0.300,
        };
        Some(HybridProperties {
            min_float: Some(0.15),
            max_float: Some(max_f),
        })
    } else {
        None
    }
}

/// Returns a ready-to-type CSFloat Buy Order float range recommendation by item kind & wear.
pub fn recommended_buy_order_float_filter(kind: ItemKind, market_hash_name: &str) -> &'static str {
    let Some(wear) = extract_wear_from_name(market_hash_name) else {
        return "Sem filtro (Vanilla)";
    };
    if wear.eq_ignore_ascii_case("Factory New") {
        match kind {
            ItemKind::Glove => "0.06 - 0.068",
            ItemKind::Knife => "Livre (ou <= 0.05)",
            ItemKind::WeaponSkin => "Livre (ou <= 0.06)",
        }
    } else if wear.eq_ignore_ascii_case("Minimal Wear") {
        match kind {
            ItemKind::Glove | ItemKind::Knife => "0.07 - 0.135",
            ItemKind::WeaponSkin => "0.07 - 0.130",
        }
    } else if wear.eq_ignore_ascii_case("Field-Tested") {
        match kind {
            ItemKind::Glove | ItemKind::Knife => "0.15 - 0.330",
            ItemKind::WeaponSkin => "0.15 - 0.300",
        }
    } else {
        "Livre (evitar max float)"
    }
}

/// Returns an explicit reminder when a finish's resale depends heavily on pattern.
pub fn buy_order_pattern_hint(market_hash_name: &str) -> Option<&'static str> {
    let finish = extract_finish_from_name(market_hash_name);
    let sensitive = [
        "Fade",
        "Doppler",
        "Gamma Doppler",
        "Marble Fade",
        "Slaughter",
        "Crimson Web",
        "Case Hardened",
        "Heat Treated",
    ];
    if sensitive.iter().any(|f| finish.contains(f)) {
        Some("Livre (considerar menor anúncio)")
    } else {
        None
    }
}

fn replace_wear_shortcut(name: &str) -> String {
    let shortcuts = [
        ("(FN)", "(Factory New)"),
        ("(MW)", "(Minimal Wear)"),
        ("(FT)", "(Field-Tested)"),
        ("(WW)", "(Well-Worn)"),
        ("(BS)", "(Battle-Scarred)"),
    ];
    let upper_tail = name
        .rfind('(')
        .map(|idx| (idx, name[idx..].to_ascii_uppercase()));
    if let Some((idx, tail_upper)) = upper_tail {
        for (short, full) in shortcuts {
            if tail_upper == short {
                return format!("{}{}", &name[..idx], full);
            }
        }
    }
    name.to_string()
}

fn extract_wear_from_name(name: &str) -> Option<&str> {
    let start = name.rfind('(')?;
    let end = name.rfind(')')?;
    if end > start + 1 {
        Some(&name[start + 1..end])
    } else {
        None
    }
}

fn extract_finish_from_name(name: &str) -> &str {
    let after_pipe = name.split('|').nth(1).unwrap_or("");
    after_pipe.split('(').next().unwrap_or(after_pipe).trim()
}

#[cfg(test)]
mod tests {
    use super::{
        ItemKind, Listing, ListingItem, SalesSummary, buy_order_pattern_hint,
        normalize_market_hash_name, recommended_buy_order_float_filter, shorten_wear_in_name,
    };

    #[test]
    fn normalizes_shortcuts_and_prepends_star_for_knives_and_gloves() {
        assert_eq!(
            normalize_market_hash_name("Bayonet | Black Laminate (WW)"),
            "★ Bayonet | Black Laminate (Well-Worn)"
        );
        assert_eq!(
            normalize_market_hash_name("Sport Gloves | Omega (mw)"),
            "★ Sport Gloves | Omega (Minimal Wear)"
        );
        assert_eq!(
            normalize_market_hash_name("AK-47 | Vulcan (FT)"),
            "AK-47 | Vulcan (Field-Tested)"
        );
        assert_eq!(
            normalize_market_hash_name("★ Flip Knife | Fade (FN)"),
            "★ Flip Knife | Fade (Factory New)"
        );
    }

    #[test]
    fn detects_pattern_traps_and_shortens_wear_labels() {
        let make = |name: &str| Listing {
            id: "1".to_string(),
            listing_type: Some("buy_now".to_string()),
            price: 10_000,
            min_offer_price: Some(9_000),
            max_offer_discount: Some(10),
            item: ListingItem {
                market_hash_name: name.to_string(),
                wear_name: None,
                float_value: Some(0.03),
                paint_seed: Some(123),
                is_stattrak: Some(false),
                is_souvenir: Some(false),
                base_price: None,
                predicted_price: None,
                quantity: None,
            },
            reference: None,
            seller: None,
        };

        assert!(make("★ Kukri Knife | Case Hardened (Factory New)").is_pattern_trap());
        assert!(make("Desert Eagle | Heat Treated (Minimal Wear)").is_pattern_trap());
        assert!(!make("★ Hand Wraps | CAUTION! (Minimal Wear)").is_pattern_trap());

        assert_eq!(
            shorten_wear_in_name("★ Hand Wraps | CAUTION! (Minimal Wear)"),
            "★ Hand Wraps | CAUTION! (MW)"
        );
        assert_eq!(
            recommended_buy_order_float_filter(
                ItemKind::Glove,
                "★ Hand Wraps | CAUTION! (Minimal Wear)"
            ),
            "0.07 - 0.135"
        );
        assert_eq!(
            recommended_buy_order_float_filter(
                ItemKind::Knife,
                "★ Bayonet | Autotronic (Field-Tested)"
            ),
            "0.15 - 0.330"
        );
        assert_eq!(
            recommended_buy_order_float_filter(ItemKind::Knife, "★ Bayonet"),
            "Sem filtro (Vanilla)"
        );
        assert!(buy_order_pattern_hint("★ Flip Knife | Doppler (Factory New)").is_some());
        assert!(buy_order_pattern_hint("★ Hand Wraps | CAUTION! (Minimal Wear)").is_none());
    }

    #[test]
    fn computes_fill_count_and_average_fill_price() {
        let summary = SalesSummary {
            sales_7d: 18,
            sales_30d: 30,
            median_recent_price_cents: Some(16_500),
            median_last3_price_cents: Some(16_500),
            min_sale_30d_cents: Some(14_000),
            p10_sale_30d_cents: Some(14_500),
            trend_3v10_pct: Some(0.0),
            sampled_sales: 4,
            prices_30d: vec![
                (14_000, true),
                (15_000, false),
                (16_000, true),
                (17_000, true),
            ],
        };
        let (f30, f7, avg) = summary.fill_stats_at_or_below(15_500);
        assert_eq!(f30, 2);
        assert_eq!(f7, 1);
        assert_eq!(avg, Some(14_500));
    }
}
