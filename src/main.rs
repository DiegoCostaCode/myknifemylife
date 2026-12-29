mod adapters;
mod config;
mod domain;
mod ports;

use anyhow::Result;
use chrono::Utc;
use clap::Parser;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::time::sleep;
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::adapters::csfloat::CsFloatClient;
use crate::adapters::fx::fetch_usd_brl_rate;
use crate::adapters::notifier::console::ConsoleNotifier;
use crate::adapters::notifier::rabbitmq::RabbitMqNotifier;
use crate::adapters::notifier::sound::SoundNotifier;
use crate::adapters::notifier::whatsapp::WhatsAppCloudNotifier;
use crate::adapters::report::{
    print_buy_orders_console, render_buy_orders_json, render_buy_orders_llm_tsv, render_json,
    render_llm_tsv,
};
use crate::adapters::store_json::JsonSeenStore;
use crate::config::{Cli, Command, OutputFormat};
use crate::domain::analyzer::{
    CSFLOAT_SELL_FEE_RATE, DealCriteria, diagnose_listing, evaluate_buy_order, evaluate_listing,
};
use crate::domain::knife::{
    BuyOrderMiss, BuyOrderOpportunity, BuyOrderReport, ItemKind, KnifeDeal, Listing, NearMiss,
    SalesSummary, ScanReport, normalize_market_hash_name,
};
use crate::ports::notifier::Notifier;
use crate::ports::store::SeenStore;

#[tokio::main]
async fn main() -> Result<()> {
    // Load local `.env` if present (silently ignored in production/Docker where env vars are injected).
    let _ = dotenvy::dotenv();

    let cli = Cli::parse();
    cli.validate()?;

    // When emitting structured output (`llm` or `json`), send logs to stderr so stdout stays 100% pure.
    let default_log = match cli.format {
        OutputFormat::Console => "info,my_knife_my_life=debug",
        OutputFormat::Llm | OutputFormat::Json => "warn",
    };
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_log));

    if matches!(cli.format, OutputFormat::Llm | OutputFormat::Json) {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(env_filter)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(env_filter).init();
    }

    match cli.command {
        Command::TestSound => {
            info!(volume = cli.sound_volume, "Playing subtle plim preview...");
            SoundNotifier::new(cli.sound_volume).play_plim().await?;
            Ok(())
        }
        Command::TestWhatsapp => run_test_whatsapp(&cli).await,
        Command::TestRabbitmq => run_test_rabbitmq(&cli).await,
        Command::Scan => {
            let api_key = cli.require_csfloat_api_key()?;
            let mut store = JsonSeenStore::load(cli.seen_store_path.clone())?;
            let client = CsFloatClient::new(Some(&api_key))?;
            let notifiers = build_notifiers(&cli)?;
            run_scan_cycle(&cli, &client, &mut store, &notifiers).await
        }
        Command::BuyOrders {
            target_discount_pct,
            min_historical_fills,
            max_skins,
        } => {
            let api_key = cli.require_csfloat_api_key()?;
            let client = CsFloatClient::new(Some(&api_key))?;
            run_buy_orders_scan(
                &cli,
                &client,
                target_discount_pct,
                min_historical_fills,
                max_skins,
            )
            .await
        }
        Command::Check {
            ref skin,
            price_brl,
            extra_fee_pct,
            target_roi_pct,
        } => {
            let api_key = cli.require_csfloat_api_key()?;
            let client = CsFloatClient::new(Some(&api_key))?;
            run_p2p_check(&cli, &client, skin, price_brl, extra_fee_pct, target_roi_pct).await
        }
        Command::Watch { interval_secs } => {
            let api_key = cli.require_csfloat_api_key()?;
            let mut store = JsonSeenStore::load(cli.seen_store_path.clone())?;
            let client = CsFloatClient::new(Some(&api_key))?;
            let notifiers = build_notifiers(&cli)?;

            info!(
                interval_secs,
                min_brl = cli.min_budget_brl,
                max_brl = cli.max_budget_brl,
                "Starting My Knife, My Life radar in watch mode (press Ctrl+C to stop)"
            );

            loop {
                if let Err(err) = run_scan_cycle(&cli, &client, &mut store, &notifiers).await {
                    error!(%err, "Scan cycle failed; will retry on next interval");
                }

                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {
                        info!("Shutdown signal received; exiting cleanly.");
                        break;
                    }
                    _ = sleep(Duration::from_secs(interval_secs)) => {}
                }
            }
            Ok(())
        }
    }
}

fn build_notifiers(cli: &Cli) -> Result<Vec<Box<dyn Notifier>>> {
    let mut list: Vec<Box<dyn Notifier>> = Vec::new();
    if cli.format == OutputFormat::Console {
        list.push(Box::new(ConsoleNotifier));
    }
    if cli.sound && !cli.dry_run && cli.format == OutputFormat::Console {
        list.push(Box::new(SoundNotifier::new(cli.sound_volume)));
    }
    if let Some(rmq_cfg) = cli.rabbitmq_config() {
        list.push(Box::new(RabbitMqNotifier::new(rmq_cfg)));
    }
    if let Some(wa_cfg) = cli.whatsapp_config()? {
        list.push(Box::new(WhatsAppCloudNotifier::new(wa_cfg)?));
    }
    Ok(list)
}

async fn run_scan_cycle(
    cli: &Cli,
    client: &CsFloatClient,
    store: &mut dyn SeenStore,
    notifiers: &[Box<dyn Notifier>],
) -> Result<()> {
    let usd_brl = fetch_usd_brl_rate(cli.usd_brl_fallback).await;
    let criteria = DealCriteria {
        item_scope: cli.item_scope,
        min_budget_brl: cli.min_budget_brl,
        max_budget_brl: cli.max_budget_brl,
        min_discount_pct: cli.min_discount_pct,
        min_net_margin_pct: cli.min_net_margin_pct,
        min_ref_qty: cli.min_ref_qty,
        min_sales_7d: cli.min_sales_7d,
        exclude_low_liquidity_wears: cli.exclude_low_liquidity_wears,
        exclude_float_capped_traps: cli.exclude_float_capped_traps,
        usd_brl_rate: usd_brl,
    };

    let (min_cents, max_cents) = criteria.usd_cents_range();
    info!(
        usd_brl,
        scope = ?criteria.item_scope,
        min_brl = criteria.min_budget_brl,
        max_brl = criteria.max_budget_brl,
        min_usd = min_cents as f64 / 100.0,
        max_usd = max_cents as f64 / 100.0,
        min_discount_pct = criteria.min_discount_pct,
        min_sales_7d = criteria.min_sales_7d,
        pages = cli.scan_pages,
        "Scanning CSFloat listings for liquid skins"
    );

    // Query CSFloat either globally or targeted per specific `def_index` (e.g., M9, Karambit, Butterfly).
    let def_indices = cli.resolved_def_indices()?;
    let target_defs: Vec<Option<u32>> = if def_indices.is_empty() {
        vec![None]
    } else {
        def_indices.into_iter().map(Some).collect()
    };

    let mut raw_listings: Vec<Listing> = Vec::new();
    let mut seen_in_cycle: HashSet<String> = HashSet::new();

    for def_index in target_defs {
        for (sort_by, pages) in [("best_deal", cli.scan_pages), ("most_recent", 1usize)] {
            let mut cursor: Option<String> = None;
            for page_idx in 0..pages {
                let page = client
                    .fetch_listings_page(
                        min_cents,
                        max_cents,
                        criteria.min_ref_qty,
                        sort_by,
                        def_index,
                        cursor.as_deref(),
                    )
                    .await?;

                let count = page.listings.len();
                for listing in page.listings {
                    if seen_in_cycle.insert(listing.id.clone()) {
                        raw_listings.push(listing);
                    }
                }

                if count == 0 || page.next_cursor.is_none() {
                    break;
                }
                cursor = page.next_cursor;
                if page_idx + 1 < pages {
                    sleep(Duration::from_millis(300)).await;
                }
            }
            sleep(Duration::from_millis(250)).await;
        }
    }

    let raw_scanned = raw_listings.len();

    // Pass 1: fast local filtering (scope, non-StatTrak, float-capped trap filter, conservative ref).
    // Keep only the cheapest listing per `market_hash_name` — a more expensive duplicate of the
    // exact same skin can never beat its cheaper sibling in the Pass 2 active-floor check.
    let mut best_per_skin: HashMap<String, (Listing, KnifeDeal)> = HashMap::new();
    for listing in raw_listings.into_iter().filter(|l| !store.is_seen(&l.id)) {
        if let Some(deal) = evaluate_listing(&listing, &criteria, None, None) {
            let key = listing.item.market_hash_name.clone();
            let replace = match best_per_skin.get(&key) {
                Some((existing, _)) => listing.price < existing.price,
                None => true,
            };
            if replace {
                best_per_skin.insert(key, (listing, deal));
            }
        }
    }

    let mut preliminary: Vec<(Listing, KnifeDeal)> = best_per_skin.into_values().collect();
    let pass1_unique_skins = preliminary.len();

    // Prioritize highest net margin first before spending rate-limit budget on Pass 2 checks.
    preliminary.sort_by(|a, b| {
        b.1.net_margin_pct
            .partial_cmp(&a.1.net_margin_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    info!(
        candidates = pass1_unique_skins,
        pass2_cap = cli.max_floor_checks,
        "Pass 1 complete; verifying competing floor and real sales history"
    );

    // Pass 2: cross-check each candidate against competing active floor AND recent realized sales.
    let mut sales_cache: HashMap<String, Option<SalesSummary>> = HashMap::new();
    let mut verified_deals: Vec<KnifeDeal> = Vec::new();
    let mut near_misses: Vec<NearMiss> = Vec::new();
    let mut pass2_checked: usize = 0;

    for (listing, _) in preliminary.into_iter().take(cli.max_floor_checks) {
        pass2_checked += 1;
        let floor_cents = match client
            .fetch_competing_floor_cents(&listing.item.market_hash_name, &listing.id)
            .await
        {
            Ok(floor) => floor,
            Err(err) => {
                warn!(
                    listing_id = %listing.id,
                    %err,
                    "Floor cross-check failed; continuing with reference & sales data"
                );
                None
            }
        };

        // Short-circuit before fetching sales history if the active floor already disqualifies the deal.
        if let Some(Err(miss)) = diagnose_listing(&listing, &criteria, floor_cents, None) {
            debug!(
                skin = %listing.item.market_hash_name,
                price_usd = listing.price as f64 / 100.0,
                floor_usd = ?floor_cents.map(|c| c as f64 / 100.0),
                reason = %miss.reason,
                "Rejected by competing active floor"
            );
            near_misses.push(miss);
            sleep(Duration::from_millis(250)).await;
            continue;
        }

        let name = listing.item.market_hash_name.clone();
        if !sales_cache.contains_key(&name) {
            sleep(Duration::from_millis(250)).await;
            let fetched = match client.fetch_recent_sales(&name).await {
                Ok(summary) => Some(summary),
                Err(err) => {
                    warn!(skin = %name, %err, "Sales history lookup failed; falling back to ref+floor");
                    None
                }
            };
            sales_cache.insert(name.clone(), fetched);
        }

        let sales = sales_cache.get(&name).and_then(|opt| opt.as_ref());
        match diagnose_listing(&listing, &criteria, floor_cents, sales) {
            Some(Ok(verified)) => verified_deals.push(verified),
            Some(Err(miss)) => {
                debug!(
                    skin = %name,
                    reason = %miss.reason,
                    sales_7d = ?miss.sales_7d,
                    median_sale_usd = ?miss.median_sale_usd,
                    "Rejected by real sales turnover or median realized price"
                );
                near_misses.push(miss);
            }
            None => {}
        }

        sleep(Duration::from_millis(250)).await;
    }

    verified_deals.sort_by(|a, b| {
        b.net_margin_pct
            .partial_cmp(&a.net_margin_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // Rank near-misses by low-float potential + closest ROI so qualitative review sees the best gems first.
    near_misses.sort_by(|a, b| {
        let score = |m: &NearMiss| m.net_margin_pct + if m.low_float_tier { 2.5 } else { 0.0 };
        score(b)
            .partial_cmp(&score(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    near_misses.truncate(cli.near_misses_limit);

    let report = ScanReport {
        generated_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        usd_brl,
        scope: format!("{:?}", criteria.item_scope),
        min_budget_brl: criteria.min_budget_brl,
        max_budget_brl: criteria.max_budget_brl,
        min_discount_pct: criteria.min_discount_pct,
        min_net_margin_pct: criteria.min_net_margin_pct,
        min_sales_7d: criteria.min_sales_7d,
        raw_scanned,
        pass1_unique_skins,
        pass2_checked,
        deals: verified_deals.clone(),
        near_misses,
    };

    match cli.format {
        OutputFormat::Llm => print!("{}", render_llm_tsv(&report)),
        OutputFormat::Json => println!("{}", render_json(&report)?),
        OutputFormat::Console => {
            if verified_deals.is_empty() {
                info!(
                    "No new qualifying opportunities passed floor + sales verification in this cycle."
                );
            } else {
                info!(
                    count = verified_deals.len(),
                    dry_run = cli.dry_run,
                    "Verified liquid opportunities found!"
                );
            }
        }
    }

    for deal in &verified_deals {
        let mut all_delivered = true;
        for notifier in notifiers {
            if let Err(err) = notifier.notify_deal(deal).await {
                error!(
                    notifier = notifier.name(),
                    listing_id = %deal.listing_id,
                    %err,
                    "Failed to deliver alert"
                );
                all_delivered = false;
            }
        }

        if all_delivered && !cli.dry_run {
            store.mark_seen(&deal.listing_id);
        }
    }

    if !cli.dry_run && !verified_deals.is_empty() {
        store.persist()?;
    }

    Ok(())
}

async fn run_buy_orders_scan(
    cli: &Cli,
    client: &CsFloatClient,
    target_discount_pct: f64,
    min_historical_fills: u32,
    max_skins: usize,
) -> Result<()> {
    let usd_brl = fetch_usd_brl_rate(cli.usd_brl_fallback).await;
    let criteria = DealCriteria {
        item_scope: cli.item_scope,
        min_budget_brl: cli.min_budget_brl,
        max_budget_brl: cli.max_budget_brl,
        min_discount_pct: target_discount_pct,
        min_net_margin_pct: cli.min_net_margin_pct,
        min_ref_qty: cli.min_ref_qty,
        min_sales_7d: cli.min_sales_7d,
        exclude_low_liquidity_wears: cli.exclude_low_liquidity_wears,
        exclude_float_capped_traps: cli.exclude_float_capped_traps,
        usd_brl_rate: usd_brl,
    };

    // Widen listing search slightly upward (+12%) so a skin selling at R$ 3,200 can still yield
    // a R$ 2,950 buy order within your R$ 3,000 budget!
    let (min_cents, raw_max_cents) = criteria.usd_cents_range();
    let max_cents = ((raw_max_cents as f64) * 1.12).ceil() as u64;

    let def_indices = cli.resolved_def_indices()?;
    let target_defs: Vec<Option<u32>> = if def_indices.is_empty() {
        vec![None]
    } else {
        def_indices.into_iter().map(Some).collect()
    };

    info!(
        usd_brl,
        scope = ?criteria.item_scope,
        min_brl = criteria.min_budget_brl,
        max_brl = criteria.max_budget_brl,
        target_discount_pct,
        min_sales_7d = criteria.min_sales_7d,
        max_skins,
        "Scanning CSFloat for high-liquidity Buy Order opportunities"
    );

    let mut raw_listings: Vec<Listing> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for def_index in target_defs {
        let mut cursor: Option<String> = None;
        for page_idx in 0..cli.scan_pages {
            let page = client
                .fetch_listings_page(
                    min_cents,
                    max_cents,
                    criteria.min_ref_qty,
                    "best_deal",
                    def_index,
                    cursor.as_deref(),
                )
                .await?;

            let count = page.listings.len();
            for listing in page.listings {
                if seen_ids.insert(listing.id.clone()) {
                    raw_listings.push(listing);
                }
            }
            if count == 0 || page.next_cursor.is_none() {
                break;
            }
            cursor = page.next_cursor;
            if page_idx + 1 < cli.scan_pages {
                sleep(Duration::from_millis(300)).await;
            }
        }
    }

    // Deduplicate by `market_hash_name`, keeping the lowest-priced listing as floor proxy & listing_id.
    let mut by_skin: HashMap<String, Listing> = HashMap::new();
    for listing in raw_listings {
        if listing.matches_scope(criteria.item_scope).is_none()
            || listing.is_stattrak()
            || listing.is_souvenir()
            || (criteria.exclude_low_liquidity_wears && listing.is_low_liquidity_wear())
            || (criteria.exclude_float_capped_traps && listing.is_float_capped_trap())
            || listing.ref_quantity() < criteria.min_ref_qty
        {
            continue;
        }
        let key = listing.item.market_hash_name.clone();
        let replace = match by_skin.get(&key) {
            Some(existing) => listing.price < existing.price,
            None => true,
        };
        if replace {
            by_skin.insert(key, listing);
        }
    }

    // Rank candidates by highest reference quantity first (liquidity = faster buy-order fill!).
    let mut candidates: Vec<Listing> = by_skin.into_values().collect();
    candidates.sort_by(|a, b| b.ref_quantity().cmp(&a.ref_quantity()));

    info!(
        unique_liquid_skins = candidates.len(),
        inspecting = candidates.len().min(max_skins),
        "Inspecting sales history and active Buy Order books"
    );

    let mut opportunities: Vec<BuyOrderOpportunity> = Vec::new();
    let mut misses: Vec<BuyOrderMiss> = Vec::new();
    let mut skins_checked = 0usize;

    for listing in candidates.into_iter().take(max_skins) {
        skins_checked += 1;
        let name = listing.item.market_hash_name.clone();

        // Confirm real active floor price on CSFloat.
        let floor_cents = match client
            .fetch_competing_floor_cents(&name, "")
            .await
        {
            Ok(Some(f)) => f.min(listing.price),
            _ => listing.price,
        };
        sleep(Duration::from_millis(250)).await;

        let sales = match client.fetch_recent_sales(&name).await {
            Ok(s) => s,
            Err(err) => {
                warn!(skin = %name, %err, "Sales history lookup failed; skipping skin");
                continue;
            }
        };
        sleep(Duration::from_millis(250)).await;

        let buy_orders = match client.fetch_listing_buy_orders(&listing.id).await {
            Ok(orders) => orders,
            Err(err) => {
                warn!(skin = %name, listing_id = %listing.id, %err, "Buy orders lookup failed; skipping skin");
                continue;
            }
        };

        match evaluate_buy_order(
            &listing,
            floor_cents,
            &sales,
            &buy_orders,
            &criteria,
            target_discount_pct,
            min_historical_fills,
        ) {
            Some(Ok(opp)) => opportunities.push(opp),
            Some(Err(miss)) => misses.push(miss),
            None => {}
        }

        sleep(Duration::from_millis(250)).await;
    }

    // Rank opportunities by fill probability (fills_30d) * net margin!
    opportunities.sort_by(|a, b| {
        let score = |o: &BuyOrderOpportunity| {
            o.net_margin_pct * (1.0 + (o.fills_at_target_30d as f64).ln_1p())
        };
        score(b)
            .partial_cmp(&score(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    misses.sort_by(|a, b| b.fills_at_target_30d.cmp(&a.fills_at_target_30d));
    misses.truncate(cli.near_misses_limit);

    let report = BuyOrderReport {
        generated_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        usd_brl,
        scope: format!("{:?}", criteria.item_scope),
        min_budget_brl: criteria.min_budget_brl,
        max_budget_brl: criteria.max_budget_brl,
        target_discount_pct,
        min_sales_7d: criteria.min_sales_7d,
        skins_checked,
        opportunities,
        misses,
    };

    match cli.format {
        OutputFormat::Llm => print!("{}", render_buy_orders_llm_tsv(&report)),
        OutputFormat::Json => println!("{}", render_buy_orders_json(&report)?),
        OutputFormat::Console => print_buy_orders_console(&report),
    }

    Ok(())
}

async fn run_p2p_check(
    cli: &Cli,
    client: &CsFloatClient,
    raw_skin: &str,
    asking_brl: f64,
    extra_fee_pct: f64,
    target_roi_pct: f64,
) -> Result<()> {
    if asking_brl <= 0.0 {
        anyhow::bail!("--price-brl must be > 0");
    }

    let market_hash_name = normalize_market_hash_name(raw_skin);
    let usd_brl = fetch_usd_brl_rate(cli.usd_brl_fallback).await;

    let sales = client.fetch_recent_sales(&market_hash_name).await?;
    let floor_cents = match client
        .fetch_competing_floor_cents(&market_hash_name, "")
        .await
    {
        Ok(f) => f,
        Err(err) => {
            warn!(%err, "Active floor lookup skipped (rate limit or error); using sales history only");
            None
        }
    };

    let median_cents = sales.median_recent_price_cents.ok_or_else(|| {
        anyhow::anyhow!(
            "No recent sales found on CSFloat for '{market_hash_name}'. Check exact English skin name."
        )
    })?;

    let fair_cents = match floor_cents.filter(|&f| f > 0) {
        Some(floor) => median_cents.min(floor),
        None => median_cents,
    };

    let median_usd = median_cents as f64 / 100.0;
    let floor_usd = floor_cents.map(|c| c as f64 / 100.0);
    let fair_usd = fair_cents as f64 / 100.0;
    let fair_brl = fair_usd * usd_brl;

    let fee_mult = 1.0 + (extra_fee_pct / 100.0);
    let total_cost_brl = asking_brl * fee_mult;
    let net_resale_brl = fair_brl * (1.0 - CSFLOAT_SELL_FEE_RATE);
    let net_profit_brl = net_resale_brl - total_cost_brl;
    let net_roi_pct = (net_profit_brl / total_cost_brl) * 100.0;

    // Maximum asking price (before middleman fee) to hit `target_roi_pct` net on CSFloat resale.
    let max_total_for_target = net_resale_brl / (1.0 + target_roi_pct / 100.0);
    let max_counter_offer_brl = max_total_for_target / fee_mult;

    let verdict = if net_roi_pct >= target_roi_pct && sales.sales_7d >= 3 {
        "BUY"
    } else if net_roi_pct >= 2.0 && sales.sales_7d >= 3 {
        "TIGHT_MARGIN"
    } else {
        "AVOID"
    };

    match cli.format {
        OutputFormat::Llm => {
            let floor_str = floor_usd
                .map(|f| format!("{f:.2}"))
                .unwrap_or_else(|| "-".to_string());
            let trend_str = sales
                .trend_3v10_pct
                .map(|t| format!("{t:+.1}%"))
                .unwrap_or_else(|| "-".to_string());
            println!("# P2P_CHECK usd_brl={usd_brl:.4} extra_fee={extra_fee_pct:.1}% target_roi={target_roi_pct:.1}%");
            println!(
                "skin\task_brl\ttotal_cost_brl\tfair_brl\tmed10_usd\tfloor_usd\tnet_resale_brl\tnet_profit_brl\troi%\ts7d\ttrend3v10\tmax_counter_brl\tverdict"
            );
            println!(
                "{market_hash_name}\t{asking_brl:.2}\t{total_cost_brl:.2}\t{fair_brl:.2}\t{median_usd:.2}\t{floor_str}\t{net_resale_brl:.2}\t{net_profit_brl:+.2}\t{net_roi_pct:+.1}\t{}\t{trend_str}\t{max_counter_offer_brl:.0}\t{verdict}",
                sales.sales_7d
            );
        }
        OutputFormat::Json => {
            let payload = serde_json::json!({
                "skin": market_hash_name,
                "usd_brl": usd_brl,
                "asking_brl": asking_brl,
                "extra_fee_pct": extra_fee_pct,
                "total_cost_brl": total_cost_brl,
                "median_sale_usd": median_usd,
                "floor_usd": floor_usd,
                "fair_resale_brl": fair_brl,
                "net_resale_brl": net_resale_brl,
                "net_profit_brl": net_profit_brl,
                "net_roi_pct": net_roi_pct,
                "sales_7d": sales.sales_7d,
                "sales_30d": sales.sales_30d,
                "trend_3v10_pct": sales.trend_3v10_pct,
                "max_counter_offer_brl": max_counter_offer_brl,
                "verdict": verdict,
            });
            println!("{}", serde_json::to_string(&payload)?);
        }
        OutputFormat::Console => {
            let badge = match verdict {
                "BUY" => "🟢 COMPRAR",
                "TIGHT_MARGIN" => "🟡 MARGEM APERTADA",
                _ => "🔴 EVITAR / FURADA",
            };
            let floor_str = floor_usd
                .map(|f| format!("${f:.2} (R$ {:.2})", f * usd_brl))
                .unwrap_or_else(|| "N/A".to_string());
            let trend_str = sales
                .trend_3v10_pct
                .map(|t| format!("{t:+.1}%"))
                .unwrap_or_else(|| "N/A".to_string());

            println!("==================================================================");
            println!("🔎 [CHECK P2P] {market_hash_name}  →  {badge}");
            println!(
                "   Oferta P2P:      R$ {:.2} (+{:.1}% taxa = R$ {:.2} custo total)",
                asking_brl, extra_fee_pct, total_cost_brl
            );
            println!(
                "   CSFloat real:    Mediana 10v ${:.2} (R$ {:.2}) | Floor {}",
                median_usd,
                median_usd * usd_brl,
                floor_str
            );
            println!(
                "   Revenda (-2%):   R$ {:.2} | Resultado: {:+.2} ({:+.1}% ROI líq.)",
                net_resale_brl, net_profit_brl, net_roi_pct
            );
            println!(
                "   Liquidez:        {} vendas em 7d / {} em 30d | Tendência 3v10: {}",
                sales.sales_7d, sales.sales_30d, trend_str
            );
            println!(
                "   Contraproposta:  máx. R$ {:.0} no P2P para lucrar +{:.0}% líq. (já com {:.1}% taxa)",
                max_counter_offer_brl, target_roi_pct, extra_fee_pct
            );
            println!("==================================================================");
        }
    }

    Ok(())
}

async fn run_test_whatsapp(cli: &Cli) -> Result<()> {
    let wa_cfg = cli.whatsapp_config()?.ok_or_else(|| {
        anyhow::anyhow!(
            "Set WHATSAPP_MODE=text (or template) and fill WHATSAPP_PHONE_NUMBER_ID, \
             WHATSAPP_ACCESS_TOKEN, WHATSAPP_TO_NUMBER in .env before running test-whatsapp."
        )
    })?;

    let sample = KnifeDeal {
        listing_id: "999999999999999999".to_string(),
        kind: ItemKind::Knife,
        market_hash_name: "★ Bayonet | Autotronic (Field-Tested)".to_string(),
        wear_name: "Field-Tested".to_string(),
        float_value: Some(0.16842),
        low_float_tier: true,
        paint_seed: Some(420),
        price_usd: 410.00,
        price_brl: 2378.00,
        benchmark_usd: 468.00,
        benchmark_brl: 2714.40,
        floor_usd: Some(468.00),
        median_sale_usd: Some(470.00),
        trend_3v10_pct: Some(1.2),
        sales_7d: Some(9),
        sales_30d: Some(34),
        ref_quantity: 47,
        gross_discount_pct: 12.39,
        net_profit_brl: 282.11,
        net_margin_pct: 11.86,
        buy_url: "https://csfloat.com/item/999999999999999999".to_string(),
        seller_median_trade_mins: Some(8),
        seller_reliability_pct: Some(99.0),
    };

    let console = ConsoleNotifier;
    console.notify_deal(&sample).await?;

    let wa = WhatsAppCloudNotifier::new(wa_cfg)?;
    wa.notify_deal(&sample).await?;
    info!("Sample WhatsApp alert sent successfully!");
    Ok(())
}

async fn run_test_rabbitmq(cli: &Cli) -> Result<()> {
    let rmq_cfg = cli.rabbitmq_config().ok_or_else(|| {
        anyhow::anyhow!(
            "Set RABBITMQ_URL in .env (e.g., amqp://notify:notify123@localhost:5672/) before running test-rabbitmq."
        )
    })?;

    let sample = KnifeDeal {
        listing_id: "1057209663810046580".to_string(),
        kind: ItemKind::Glove,
        market_hash_name: "★ Specialist Gloves | Mogul (Minimal Wear)".to_string(),
        wear_name: "Minimal Wear".to_string(),
        float_value: Some(0.11842),
        low_float_tier: false,
        paint_seed: Some(420),
        price_usd: 117.00,
        price_brl: 664.33,
        benchmark_usd: 126.87,
        benchmark_brl: 720.37,
        floor_usd: Some(127.78),
        median_sale_usd: Some(126.87),
        trend_3v10_pct: Some(5.4),
        sales_7d: Some(31),
        sales_30d: Some(40),
        ref_quantity: 120,
        gross_discount_pct: 7.78,
        net_profit_brl: 41.63,
        net_margin_pct: 6.27,
        buy_url: "https://csfloat.com/item/1057209663810046580".to_string(),
        seller_median_trade_mins: Some(5),
        seller_reliability_pct: Some(99.0),
    };

    let console = ConsoleNotifier;
    console.notify_deal(&sample).await?;

    let rmq = RabbitMqNotifier::new(rmq_cfg);
    rmq.notify_deal(&sample).await?;
    info!("Sample RabbitMQ event published successfully!");
    Ok(())
}
