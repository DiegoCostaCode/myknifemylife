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

use crate::adapters::action_bus::{ActionPublisher, ExecutorGuardrails, run_executor_worker};
use crate::adapters::csfloat::CsFloatClient;
use crate::adapters::fx::fetch_usd_brl_rate;
use crate::adapters::notifier::console::ConsoleNotifier;
use crate::adapters::notifier::rabbitmq::RabbitMqNotifier;
use crate::adapters::notifier::sound::SoundNotifier;
use crate::adapters::notifier::whatsapp::WhatsAppCloudNotifier;
use crate::adapters::report::{
    print_buy_orders_console, print_my_buy_orders_console, render_buy_orders_json,
    render_buy_orders_llm_tsv, render_json, render_llm_tsv, render_my_buy_orders_json,
    render_my_buy_orders_llm_tsv,
};
use crate::adapters::store_json::JsonSeenStore;
use crate::adapters::trade_store::TradeStateStore;
use crate::config::{Cli, Command, OutputFormat};
use crate::domain::action::{ActionCommand, ActionPayload, ActionsMode};
use crate::domain::analyzer::{
    AutoBoPolicy, AutoBuyDecision, AutoBuyPolicy, BoManagementAction, CSFLOAT_SELL_FEE_RATE,
    DealCriteria, decide_bo_action, diagnose_listing, evaluate_auto_buy,
    evaluate_buy_order_with_trend, evaluate_listing, evaluate_my_buy_order,
};
use crate::domain::knife::{
    AutoBuyExecution, BoActionExecution, BoActionKind, BuyOrderMiss, BuyOrderOpportunity,
    BuyOrderReport, ItemKind, KnifeDeal, Listing, MyBuyOrderStatus, MyBuyOrdersReport, NearMiss,
    SalesSummary, ScanReport, infer_item_kind_from_name, is_pattern_trap_name,
    normalize_market_hash_name, recommended_hybrid_properties,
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
            let mut trade_store = TradeStateStore::load(
                cli.trade_state_path.clone(),
                cli.trade_audit_path.clone(),
            )?;
            let client = CsFloatClient::new(Some(&api_key))?;
            let notifiers = build_notifiers(&cli)?;
            run_scan_cycle(&cli, &client, &mut store, &mut trade_store, &notifiers).await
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
        Command::WatchBo {
            interval_secs,
            target_discount_pct,
            min_historical_fills,
            min_historical_fills_7d,
            max_skins,
            min_trend_pct,
            cooldown_hours,
            ref seen_bo_store_path,
        } => {
            let api_key = cli.require_csfloat_api_key()?;
            let mut store = JsonSeenStore::load_with_ttl(
                seen_bo_store_path.clone(),
                chrono::Duration::hours(cooldown_hours.max(1)),
            )?;
            let mut trade_store = TradeStateStore::load(
                cli.trade_state_path.clone(),
                cli.trade_audit_path.clone(),
            )?;
            let client = CsFloatClient::new(Some(&api_key))?;
            let notifiers = build_notifiers(&cli)?;

            info!(
                interval_secs,
                min_brl = cli.min_budget_brl,
                max_brl = cli.max_budget_brl,
                target_discount_pct,
                min_historical_fills,
                min_historical_fills_7d,
                max_skins,
                min_trend_pct,
                cooldown_hours,
                auto_bo_create = cli.auto_bo_create,
                "Starting My Knife, My Life Buy Order opportunity radar (watch-bo; press Ctrl+C to stop)"
            );

            loop {
                if let Err(err) = run_watch_bo_cycle(
                    &cli,
                    &client,
                    &mut store,
                    &mut trade_store,
                    &notifiers,
                    target_discount_pct,
                    min_historical_fills,
                    min_historical_fills_7d,
                    max_skins,
                    min_trend_pct,
                )
                .await
                {
                    error!(%err, "Buy Order watch cycle failed; will retry on next interval");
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
        Command::MyBo { min_trend_pct } => {
            let api_key = cli.require_csfloat_api_key()?;
            let client = CsFloatClient::new(Some(&api_key))?;
            run_my_buy_orders(&cli, &client, min_trend_pct).await
        }
        Command::ManageBo {
            min_trend_pct,
            min_sales_7d_raise,
            min_roi_raise_pct,
            min_profit_brl_raise,
        } => {
            let api_key = cli.require_csfloat_api_key()?;
            let mut trade_store = TradeStateStore::load(
                cli.trade_state_path.clone(),
                cli.trade_audit_path.clone(),
            )?;
            let client = CsFloatClient::new(Some(&api_key))?;
            let notifiers = build_notifiers(&cli)?;
            run_manage_bo_cycle(
                &cli,
                &client,
                &mut trade_store,
                &notifiers,
                min_trend_pct,
                min_sales_7d_raise,
                min_roi_raise_pct,
                min_profit_brl_raise,
            )
            .await
        }
        Command::WatchManageBo {
            interval_secs,
            min_trend_pct,
            min_sales_7d_raise,
            min_roi_raise_pct,
            min_profit_brl_raise,
        } => {
            let api_key = cli.require_csfloat_api_key()?;
            let mut trade_store = TradeStateStore::load(
                cli.trade_state_path.clone(),
                cli.trade_audit_path.clone(),
            )?;
            let client = CsFloatClient::new(Some(&api_key))?;
            let notifiers = build_notifiers(&cli)?;

            info!(
                interval_secs,
                auto_bo = cli.auto_bo,
                dry_run = cli.dry_run,
                min_net_margin_pct = cli.min_net_margin_pct,
                min_roi_raise_pct,
                min_profit_brl_raise,
                min_trend_pct,
                cancel_trend_pct = cli.auto_bo_cancel_trend_pct,
                "Starting autonomous Buy Order manager (watch-manage-bo; press Ctrl+C to stop)"
            );

            loop {
                if let Err(err) = run_manage_bo_cycle(
                    &cli,
                    &client,
                    &mut trade_store,
                    &notifiers,
                    min_trend_pct,
                    min_sales_7d_raise,
                    min_roi_raise_pct,
                    min_profit_brl_raise,
                )
                .await
                {
                    error!(%err, "Buy Order management cycle failed; will retry on next interval");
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
            let mut trade_store = TradeStateStore::load(
                cli.trade_state_path.clone(),
                cli.trade_audit_path.clone(),
            )?;
            let client = CsFloatClient::new(Some(&api_key))?;
            let notifiers = build_notifiers(&cli)?;

            info!(
                interval_secs,
                min_brl = cli.min_budget_brl,
                max_brl = cli.max_budget_brl,
                auto_buy = cli.auto_buy,
                "Starting My Knife, My Life radar in watch mode (press Ctrl+C to stop)"
            );

            loop {
                if let Err(err) =
                    run_scan_cycle(&cli, &client, &mut store, &mut trade_store, &notifiers).await
                {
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
        Command::Executor => {
            let api_key = cli.require_csfloat_api_key()?;
            let bus_cfg = cli.action_bus_config()?;
            let mut trade_store = TradeStateStore::load(
                cli.trade_state_path.clone(),
                cli.trade_audit_path.clone(),
            )?;
            let client = CsFloatClient::new(Some(&api_key))?;
            let notifiers = build_notifiers(&cli)?;
            let guardrails = ExecutorGuardrails {
                mode: cli.executor_mode,
                auto_buy_policy: AutoBuyPolicy {
                    enabled: true,
                    max_price_brl: cli.auto_buy_max_price_brl.unwrap_or(cli.max_budget_brl),
                    min_net_margin_pct: cli.auto_buy_min_net_margin_pct,
                    min_sales_7d: cli.auto_buy_min_sales_7d,
                    min_trend_pct: cli.auto_buy_min_trend_pct,
                    min_seller_reliability_pct: cli.auto_buy_min_seller_reliability_pct,
                    max_buys_per_day: cli.auto_buy_max_per_day,
                    block_pattern_traps: cli.exclude_pattern_traps,
                },
                auto_bo_max_active: cli.auto_bo_max_active,
                auto_bo_max_edits_per_day: cli.auto_bo_max_edits_per_day,
                block_pattern_traps: cli.exclude_pattern_traps,
            };
            run_executor_worker(&bus_cfg, &guardrails, &client, &mut trade_store, &notifiers).await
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
    trade_store: &mut TradeStateStore,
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

    let auto_buy_policy = AutoBuyPolicy {
        enabled: cli.auto_buy,
        max_price_brl: cli.auto_buy_max_price_brl.unwrap_or(cli.max_budget_brl),
        min_net_margin_pct: cli.auto_buy_min_net_margin_pct,
        min_sales_7d: cli.auto_buy_min_sales_7d,
        min_trend_pct: cli.auto_buy_min_trend_pct,
        min_seller_reliability_pct: cli.auto_buy_min_seller_reliability_pct,
        max_buys_per_day: cli.auto_buy_max_per_day,
        block_pattern_traps: cli.exclude_pattern_traps,
    };

    let use_action_bus = cli.auto_buy && cli.actions_mode == ActionsMode::Rabbitmq && !cli.dry_run;
    let use_direct_buy = cli.auto_buy && cli.actions_mode != ActionsMode::Rabbitmq && cli.actions_mode != ActionsMode::Off;
    let action_publisher = if use_action_bus {
        cli.action_bus_config().ok().map(ActionPublisher::new)
    } else {
        None
    };

    // Fetch live wallet balance only in direct mode (in RabbitMQ mode, trade-executor owns wallet checks).
    let mut live_balance_cents = if use_direct_buy && !verified_deals.is_empty() {
        match client.fetch_my_balance_cents().await {
            Ok(bal) => {
                info!(balance_usd = bal as f64 / 100.0, "Fetched live CSFloat balance for Auto-Buy");
                Some(bal)
            }
            Err(err) => {
                error!(%err, "Failed to fetch /api/v1/me balance; Auto-Buy disabled for this cycle");
                None
            }
        }
    } else {
        None
    };

    for deal in &verified_deals {
        // Mode A: Publish agnostic BuyListing command to RabbitMQ `actions.topic` for `trade-executor`.
        if let Some(ref publisher) = action_publisher {
            let price_cents = (deal.price_usd * 100.0).round() as u64;
            // Pre-check non-wallet guardrails so we only enqueue genuinely qualifying snipes.
            match evaluate_auto_buy(deal, &auto_buy_policy, u64::MAX, 0, false) {
                AutoBuyDecision::Buy => {
                    let now = Utc::now();
                    let cmd = ActionCommand {
                        command_id: format!("buy:{}", deal.listing_id),
                        source: "radar".to_string(),
                        created_at: now,
                        expires_at: Some(now + chrono::Duration::seconds(20)),
                        action: ActionPayload::BuyListing {
                            listing_id: deal.listing_id.clone(),
                            kind: deal.kind,
                            market_hash_name: deal.market_hash_name.clone(),
                            float_value: deal.float_value,
                            price_cents,
                            price_brl: deal.price_brl,
                            benchmark_usd: deal.benchmark_usd,
                            net_profit_brl: deal.net_profit_brl,
                            net_margin_pct: deal.net_margin_pct,
                            sales_7d: deal.sales_7d,
                            trend_3v10_pct: deal.trend_3v10_pct,
                            seller_reliability_pct: deal.seller_reliability_pct,
                            buy_url: deal.buy_url.clone(),
                        },
                    };
                    if let Err(err) = publisher.publish(&cmd).await {
                        error!(listing_id = %deal.listing_id, %err, "Failed to publish BuyListing ActionCommand");
                    }
                }
                AutoBuyDecision::Skip(reason) => {
                    info!(
                        listing_id = %deal.listing_id,
                        skin = %deal.market_hash_name,
                        reason,
                        "BuyListing not enqueued to actions bus (guardrail)"
                    );
                }
            }
        }

        // Mode B: Direct inline purchase (standalone CLI without RabbitMQ).
        if let Some(bal) = live_balance_cents {
            let buys_today = trade_store.real_buys_last_24h();
            let already_bought = trade_store.was_listing_bought(&deal.listing_id);
            match evaluate_auto_buy(deal, &auto_buy_policy, bal, buys_today, already_bought) {
                AutoBuyDecision::Buy => {
                    let price_cents = (deal.price_usd * 100.0).round() as u64;
                    if cli.dry_run {
                        let exec = AutoBuyExecution {
                            listing_id: deal.listing_id.clone(),
                            kind: deal.kind,
                            market_hash_name: deal.market_hash_name.clone(),
                            float_value: deal.float_value,
                            price_usd: deal.price_usd,
                            price_brl: deal.price_brl,
                            benchmark_usd: deal.benchmark_usd,
                            net_profit_brl: deal.net_profit_brl,
                            net_margin_pct: deal.net_margin_pct,
                            sales_7d: deal.sales_7d,
                            trend_3v10_pct: deal.trend_3v10_pct,
                            buy_url: deal.buy_url.clone(),
                            balance_after_usd: Some((bal.saturating_sub(price_cents)) as f64 / 100.0),
                            dry_run: true,
                            bought: true,
                            outcome_reason: None,
                            queue_latency_ms: None,
                            total_latency_ms: None,
                            still_available_at_exec: None,
                        };
                        let _ = trade_store.record_auto_buy(&exec);
                        for notifier in notifiers {
                            let _ = notifier.notify_auto_buy(&exec).await;
                        }
                    } else {
                        match client.buy_listing(&deal.listing_id, price_cents).await {
                            Ok(_) => {
                                let new_bal = bal.saturating_sub(price_cents);
                                live_balance_cents = Some(new_bal);
                                let exec = AutoBuyExecution {
                                    listing_id: deal.listing_id.clone(),
                                    kind: deal.kind,
                                    market_hash_name: deal.market_hash_name.clone(),
                                    float_value: deal.float_value,
                                    price_usd: deal.price_usd,
                                    price_brl: deal.price_brl,
                                    benchmark_usd: deal.benchmark_usd,
                                    net_profit_brl: deal.net_profit_brl,
                                    net_margin_pct: deal.net_margin_pct,
                                    sales_7d: deal.sales_7d,
                                    trend_3v10_pct: deal.trend_3v10_pct,
                                    buy_url: deal.buy_url.clone(),
                                    balance_after_usd: Some(new_bal as f64 / 100.0),
                                    dry_run: false,
                                    bought: true,
                                    outcome_reason: None,
                                    queue_latency_ms: None,
                                    total_latency_ms: None,
                                    still_available_at_exec: Some(true),
                                };
                                info!(
                                    listing_id = %deal.listing_id,
                                    skin = %deal.market_hash_name,
                                    price_usd = deal.price_usd,
                                    "AUTONOMOUS BUY EXECUTED SUCCESSFULLY!"
                                );
                                if let Err(err) = trade_store.record_auto_buy(&exec) {
                                    error!(%err, "Failed to persist auto-buy audit record");
                                }
                                store.mark_seen(&deal.listing_id);
                                for notifier in notifiers {
                                    if let Err(err) = notifier.notify_auto_buy(&exec).await {
                                        error!(notifier = notifier.name(), %err, "Failed to notify auto-buy");
                                    }
                                }
                                continue;
                            }
                            Err(err) => {
                                error!(
                                    listing_id = %deal.listing_id,
                                    skin = %deal.market_hash_name,
                                    %err,
                                    "Auto-Buy HTTP execution failed; falling back to standard alert"
                                );
                            }
                        }
                    }
                }
                AutoBuyDecision::Skip(reason) => {
                    info!(
                        listing_id = %deal.listing_id,
                        skin = %deal.market_hash_name,
                        reason,
                        "Auto-Buy skipped by guardrail; delivering standard deal alert"
                    );
                }
            }
        }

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
    let report = collect_buy_order_report(
        cli,
        client,
        target_discount_pct,
        min_historical_fills,
        0,
        max_skins,
        None,
        None,
    )
    .await?;

    match cli.format {
        OutputFormat::Llm => print!("{}", render_buy_orders_llm_tsv(&report)),
        OutputFormat::Json => println!("{}", render_buy_orders_json(&report)?),
        OutputFormat::Console => print_buy_orders_console(&report),
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_watch_bo_cycle(
    cli: &Cli,
    client: &CsFloatClient,
    store: &mut dyn SeenStore,
    trade_store: &mut TradeStateStore,
    notifiers: &[Box<dyn Notifier>],
    target_discount_pct: f64,
    min_historical_fills: u32,
    min_historical_fills_7d: u32,
    max_skins: usize,
    min_trend_pct: f64,
) -> Result<()> {
    let report = collect_buy_order_report(
        cli,
        client,
        target_discount_pct,
        min_historical_fills,
        min_historical_fills_7d,
        max_skins,
        Some(min_trend_pct),
        Some(store),
    )
    .await?;

    info!(
        checked = report.skins_checked,
        new_opportunities = report.opportunities.len(),
        "Buy Order watch cycle finished"
    );

    let use_action_bus =
        cli.auto_bo_create && cli.actions_mode == ActionsMode::Rabbitmq && !cli.dry_run;
    let use_direct_create =
        cli.auto_bo_create && cli.actions_mode != ActionsMode::Rabbitmq && cli.actions_mode != ActionsMode::Off;
    let action_publisher = if use_action_bus {
        cli.action_bus_config().ok().map(ActionPublisher::new)
    } else {
        None
    };

    // If direct autonomous Buy Order creation is enabled, load live balance & active orders once.
    let (live_balance_cents, mut active_names, mut active_count) =
        if use_direct_create && !report.opportunities.is_empty() {
            let bal = client.fetch_my_balance_cents().await.ok();
            let my_orders = client.fetch_my_buy_orders().await.unwrap_or_default();
            let names: HashSet<String> = my_orders
                .iter()
                .filter_map(|o| o.market_hash_name.clone())
                .collect();
            let count = my_orders.len();
            (bal, names, count)
        } else {
            (None, HashSet::new(), 0usize)
        };

    let mut notified_any = false;
    for opp in &report.opportunities {
        let mut auto_created = false;
        let bid_cents = (opp.suggested_bid_usd * 100.0).round() as u64;
        let hybrid = recommended_hybrid_properties(opp.kind, &opp.market_hash_name);
        let pattern_ok = !(cli.exclude_pattern_traps && is_pattern_trap_name(&opp.market_hash_name));

        // Mode A: Publish agnostic BoCreate command to RabbitMQ `actions.topic` for `trade-executor`.
        // The executor delivers the unified Encomenda card with its action section (avoids duplicate BO cards!).
        if let Some(ref publisher) = action_publisher {
            if pattern_ok {
                let now = Utc::now();
                let fills_summary = format!(
                    "{}x/30d ({}x/7d) · méd ${:.2}",
                    opp.fills_at_target_30d, opp.fills_at_target_7d, opp.avg_fill_usd
                );
                let cmd = ActionCommand {
                    command_id: format!("bo:create:{}:{bid_cents}", opp.market_hash_name),
                    source: "radar-bo".to_string(),
                    created_at: now,
                    expires_at: Some(now + chrono::Duration::minutes(10)),
                    action: ActionPayload::BoCreate {
                        market_hash_name: opp.market_hash_name.clone(),
                        max_price_cents: bid_cents,
                        max_price_brl: opp.suggested_bid_brl,
                        quantity: 1,
                        hybrid_properties: hybrid.clone(),
                        floor_usd: opp.floor_usd,
                        median_sale_usd: opp.median_sale_usd,
                        net_profit_brl: Some(opp.net_profit_brl),
                        gross_discount_pct: Some(opp.gross_discount_pct),
                        expected_roi_pct: opp.net_margin_pct,
                        sales_7d: Some(opp.sales_7d),
                        trend_3v10_pct: opp.trend_3v10_pct,
                        fills_summary: Some(fills_summary),
                        reason: format!(
                            "Oportunidade detectada ({}x fechamentos/30d, giro {}/7d)",
                            opp.fills_at_target_30d, opp.sales_7d
                        ),
                        item_url: Some(opp.item_url.clone()),
                    },
                };
                match publisher.publish(&cmd).await {
                    Ok(()) => {
                        store.mark_seen(&bo_seen_key(&opp.market_hash_name));
                        notified_any = true;
                        auto_created = true;
                    }
                    Err(err) => {
                        error!(skin = %opp.market_hash_name, %err, "Failed to publish BoCreate ActionCommand");
                    }
                }
            }
        }

        // Mode B: Direct inline creation (standalone CLI).
        if use_direct_create {
            let already_have = active_names.contains(&opp.market_hash_name);
            let within_slot_cap = active_count < cli.auto_bo_max_active;
            let enough_balance = live_balance_cents.map(|b| bid_cents <= b).unwrap_or(false);

            if !already_have && within_slot_cap && enough_balance && pattern_ok {
                let float_label = hybrid.as_ref().and_then(|hp| {
                    match (hp.min_float, hp.max_float) {
                        (Some(min), Some(max)) => Some(format!("{min:.2}-{max:.3}")),
                        _ => None,
                    }
                });

                if cli.dry_run {
                    let exec = BoActionExecution {
                        action: BoActionKind::Created,
                        order_id: "dry-run".to_string(),
                        market_hash_name: opp.market_hash_name.clone(),
                        kind: Some(opp.kind),
                        float_filter: float_label,
                        old_price_usd: None,
                        new_price_usd: Some(opp.suggested_bid_usd),
                        new_price_brl: Some(opp.suggested_bid_brl),
                        floor_usd: Some(opp.floor_usd),
                        median_sale_usd: Some(opp.median_sale_usd),
                        net_profit_brl: Some(opp.net_profit_brl),
                        gross_discount_pct: Some(opp.gross_discount_pct),
                        expected_roi_pct: Some(opp.net_margin_pct),
                        sales_7d: Some(opp.sales_7d),
                        trend_3v10_pct: opp.trend_3v10_pct,
                        fills_summary: Some(format!(
                            "{}x/30d ({}x/7d) · méd ${:.2}",
                            opp.fills_at_target_30d, opp.fills_at_target_7d, opp.avg_fill_usd
                        )),
                        reason: format!(
                            "Oportunidade detectada ({}x fechamentos/30d, giro {}/7d)",
                            opp.fills_at_target_30d, opp.sales_7d
                        ),
                        item_url: Some(opp.item_url.clone()),
                        dry_run: true,
                        queue_latency_ms: None,
                        total_latency_ms: None,
                    };
                    let _ = trade_store.record_bo_action(&exec);
                    for notifier in notifiers {
                        let _ = notifier.notify_bo_action(&exec).await;
                    }
                    auto_created = true;
                } else {
                    match client
                        .create_buy_order(&opp.market_hash_name, bid_cents, 1, hybrid.as_ref())
                        .await
                    {
                        Ok(created) => {
                            active_names.insert(opp.market_hash_name.clone());
                            active_count += 1;
                            let exec = BoActionExecution {
                                action: BoActionKind::Created,
                                order_id: created.id.clone(),
                                market_hash_name: opp.market_hash_name.clone(),
                                kind: Some(opp.kind),
                                float_filter: created.float_range_label().or(float_label),
                                old_price_usd: None,
                                new_price_usd: Some(created.price as f64 / 100.0),
                                new_price_brl: Some(opp.suggested_bid_brl),
                                floor_usd: Some(opp.floor_usd),
                                median_sale_usd: Some(opp.median_sale_usd),
                                net_profit_brl: Some(opp.net_profit_brl),
                                gross_discount_pct: Some(opp.gross_discount_pct),
                                expected_roi_pct: Some(opp.net_margin_pct),
                                sales_7d: Some(opp.sales_7d),
                                trend_3v10_pct: opp.trend_3v10_pct,
                                fills_summary: Some(format!(
                                    "{}x/30d ({}x/7d) · méd ${:.2}",
                                    opp.fills_at_target_30d, opp.fills_at_target_7d, opp.avg_fill_usd
                                )),
                                reason: format!(
                                    "Criada automaticamente ({}x fechamentos/30d, giro {}/7d)",
                                    opp.fills_at_target_30d, opp.sales_7d
                                ),
                                item_url: Some(opp.item_url.clone()),
                                dry_run: false,
                                queue_latency_ms: None,
                                total_latency_ms: None,
                            };
                            info!(
                                order_id = %created.id,
                                skin = %opp.market_hash_name,
                                price_usd = created.price as f64 / 100.0,
                                "AUTONOMOUS BUY ORDER CREATED!"
                            );
                            if let Err(err) = trade_store.record_bo_action(&exec) {
                                error!(%err, "Failed to persist BO creation audit record");
                            }
                            for notifier in notifiers {
                                if let Err(err) = notifier.notify_bo_action(&exec).await {
                                    error!(notifier = notifier.name(), %err, "Failed to notify BO creation");
                                }
                            }
                            store.mark_seen(&bo_seen_key(&opp.market_hash_name));
                            notified_any = true;
                            auto_created = true;
                        }
                        Err(err) => {
                            error!(
                                skin = %opp.market_hash_name,
                                %err,
                                "Autonomous Buy Order creation failed; falling back to alert"
                            );
                        }
                    }
                }
            } else {
                debug!(
                    skin = %opp.market_hash_name,
                    already_have,
                    within_slot_cap,
                    enough_balance,
                    pattern_ok,
                    "Skipped autonomous BO creation due to guardrail"
                );
            }
        }

        if auto_created {
            continue;
        }

        let mut delivered = false;
        for notifier in notifiers {
            match notifier.notify_buy_order(opp).await {
                Ok(()) => delivered = true,
                Err(err) => {
                    error!(
                        notifier = notifier.name(),
                        skin = %opp.market_hash_name,
                        %err,
                        "Failed to deliver Buy Order alert"
                    );
                }
            }
        }
        if delivered && !cli.dry_run {
            store.mark_seen(&bo_seen_key(&opp.market_hash_name));
            notified_any = true;
        }
    }

    if !cli.dry_run && notified_any {
        store.persist()?;
    }

    Ok(())
}

fn bo_seen_key(market_hash_name: &str) -> String {
    format!("bo:{market_hash_name}")
}

/// Quota-aware Buy Order opportunity collector shared by `buy-orders` and `watch-bo`.
///
/// To protect CSFloat's 200 req/h `/listings` budget when running alongside `watch`:
/// 1. Checks `/history/{item}/sales` (separate quota) and rejects low-liquidity / falling-knife skins early.
/// 2. Checks `/listings/{id}/buy-orders` (separate quota) and pre-evaluates using `listing.price` as floor proxy.
/// 3. Only spends 1 `/listings` floor check when a skin actually passes pre-evaluation, then re-validates
///    using the confirmed active floor price and links directly to the cheapest floor listing.
#[allow(clippy::too_many_arguments)]
async fn collect_buy_order_report(
    cli: &Cli,
    client: &CsFloatClient,
    target_discount_pct: f64,
    min_historical_fills: u32,
    min_historical_fills_7d: u32,
    max_skins: usize,
    min_trend_pct: Option<f64>,
    seen_store: Option<&dyn SeenStore>,
) -> Result<BuyOrderReport> {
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

    // Widen listing search slightly upward (+12%) so a skin selling at R$ 1,070 can still yield
    // a R$ 950 buy order within your R$ 960 budget!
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
            || (cli.exclude_pattern_traps && listing.is_pattern_trap())
            || listing.ref_quantity() < criteria.min_ref_qty
        {
            continue;
        }
        if let Some(store) = seen_store {
            if store.is_seen(&bo_seen_key(&listing.item.market_hash_name)) {
                continue;
            }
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

        // Step 1 (separate quota): sales history & liquidity/trend check.
        let sales = match client.fetch_recent_sales(&name).await {
            Ok(s) => s,
            Err(err) => {
                warn!(skin = %name, %err, "Sales history lookup failed; skipping skin");
                continue;
            }
        };
        sleep(Duration::from_millis(250)).await;

        // Fast-reject illiquid or falling-knife skins before touching /buy-orders or /listings!
        if sales.sales_7d < criteria.min_sales_7d
            || min_trend_pct
                .zip(sales.trend_3v10_pct)
                .map(|(min_t, t)| t <= min_t)
                .unwrap_or(false)
        {
            if let Some(Err(miss)) = evaluate_buy_order_with_trend(
                &listing,
                listing.price,
                &sales,
                &[],
                &criteria,
                target_discount_pct,
                min_historical_fills,
                min_historical_fills_7d,
                min_trend_pct,
            ) {
                misses.push(miss);
            }
            continue;
        }

        // Step 2 (separate quota): active Buy Order book.
        let buy_orders = match client.fetch_listing_buy_orders(&listing.id).await {
            Ok(orders) => orders,
            Err(err) => {
                warn!(skin = %name, listing_id = %listing.id, %err, "Buy orders lookup failed; skipping skin");
                continue;
            }
        };
        sleep(Duration::from_millis(250)).await;

        // Pre-evaluate using listing.price as upper-bound floor proxy — saves /listings quota on misses!
        match evaluate_buy_order_with_trend(
            &listing,
            listing.price,
            &sales,
            &buy_orders,
            &criteria,
            target_discount_pct,
            min_historical_fills,
            min_historical_fills_7d,
            min_trend_pct,
        ) {
            Some(Ok(_)) => {
                // Step 3 (1 /listings req ONLY for pre-qualified winners): confirm real active floor,
                // capture its bargain `min_offer_price` + float, and point `item_url` at the cheapest floor listing.
                let (confirmed_floor_cents, floor_listing_id, floor_min_offer_usd, floor_float_value) =
                    match client.fetch_cheapest_listings(&name, 5).await {
                        Ok(cheapest) => {
                            if let Some(first) = cheapest.into_iter().min_by_key(|l| l.price) {
                                if first.price <= listing.price {
                                    (
                                        first.price,
                                        first.id.clone(),
                                        first.bargain_min_offer_cents().map(|c| c as f64 / 100.0),
                                        first.item.float_value,
                                    )
                                } else {
                                    (
                                        listing.price,
                                        listing.id.clone(),
                                        listing.bargain_min_offer_cents().map(|c| c as f64 / 100.0),
                                        listing.item.float_value,
                                    )
                                }
                            } else {
                                (
                                    listing.price,
                                    listing.id.clone(),
                                    listing.bargain_min_offer_cents().map(|c| c as f64 / 100.0),
                                    listing.item.float_value,
                                )
                            }
                        }
                        Err(err) => {
                            warn!(skin = %name, %err, "Floor confirmation failed; using scanned listing price");
                            (
                                listing.price,
                                listing.id.clone(),
                                listing.bargain_min_offer_cents().map(|c| c as f64 / 100.0),
                                listing.item.float_value,
                            )
                        }
                    };
                sleep(Duration::from_millis(250)).await;

                match evaluate_buy_order_with_trend(
                    &listing,
                    confirmed_floor_cents,
                    &sales,
                    &buy_orders,
                    &criteria,
                    target_discount_pct,
                    min_historical_fills,
                    min_historical_fills_7d,
                    min_trend_pct,
                ) {
                    Some(Ok(mut opp)) => {
                        opp.listing_id = floor_listing_id.clone();
                        opp.item_url = format!("https://csfloat.com/item/{floor_listing_id}");
                        opp.floor_min_offer_usd = floor_min_offer_usd;
                        opp.floor_float_value = floor_float_value;
                        opportunities.push(opp);
                    }
                    Some(Err(miss)) => misses.push(miss),
                    None => {}
                }
            }
            Some(Err(miss)) => misses.push(miss),
            None => {}
        }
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

    Ok(BuyOrderReport {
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
    })
}

async fn run_my_buy_orders(
    cli: &Cli,
    client: &CsFloatClient,
    min_trend_pct: f64,
) -> Result<()> {
    let usd_brl = fetch_usd_brl_rate(cli.usd_brl_fallback).await;
    let my_orders = client.fetch_my_buy_orders().await?;

    info!(
        usd_brl,
        active_orders = my_orders.len(),
        "Auditing your active CSFloat Buy Orders"
    );

    let mut statuses: Vec<MyBuyOrderStatus> = Vec::new();
    for order in &my_orders {
        let Some(name) = order.market_hash_name.as_deref().filter(|s| !s.is_empty()) else {
            warn!(order_id = %order.id, "Skipping custom-expression Buy Order without market_hash_name");
            continue;
        };

        let cheapest = match client.fetch_cheapest_listings(name, 8).await {
            Ok(list) => list,
            Err(err) => {
                warn!(skin = %name, %err, "Failed to fetch floor listings for Buy Order");
                Vec::new()
            }
        };
        sleep(Duration::from_millis(250)).await;

        let floor_listing = cheapest.iter().min_by_key(|l| l.price);
        let floor_cents = floor_listing.map(|l| l.price);
        let item_url = floor_listing.map(|l| l.buy_url());

        // Prefer a listing whose float satisfies the user's hybrid float filter so their own order
        // appears accurately in `/listings/{id}/buy-orders`.
        let matching_listing = cheapest
            .iter()
            .find(|l| {
                let Some(hp) = &order.hybrid_properties else {
                    return true;
                };
                let Some(flt) = l.item.float_value else {
                    return false;
                };
                let min_ok = hp.min_float.map(|min| flt >= min).unwrap_or(true);
                let max_ok = hp.max_float.map(|max| flt <= max).unwrap_or(true);
                min_ok && max_ok
            })
            .or(floor_listing);

        let book = if let Some(target) = matching_listing {
            let res = match client.fetch_listing_buy_orders(&target.id).await {
                Ok(b) => b,
                Err(err) => {
                    warn!(skin = %name, listing_id = %target.id, %err, "Failed to fetch Buy Order book");
                    Vec::new()
                }
            };
            sleep(Duration::from_millis(250)).await;
            res
        } else {
            Vec::new()
        };

        let sales = match client.fetch_recent_sales(name).await {
            Ok(s) => s,
            Err(err) => {
                warn!(skin = %name, %err, "Failed to fetch sales history for Buy Order");
                SalesSummary::from_records(&[], Utc::now())
            }
        };
        sleep(Duration::from_millis(250)).await;

        statuses.push(evaluate_my_buy_order(
            order,
            floor_cents,
            &sales,
            &book,
            usd_brl,
            cli.min_net_margin_pct,
            min_trend_pct,
            item_url,
        ));
    }

    let report = MyBuyOrdersReport {
        generated_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        usd_brl,
        min_net_margin_pct: cli.min_net_margin_pct,
        orders: statuses,
    };

    match cli.format {
        OutputFormat::Llm => print!("{}", render_my_buy_orders_llm_tsv(&report)),
        OutputFormat::Json => println!("{}", render_my_buy_orders_json(&report)?),
        OutputFormat::Console => print_my_buy_orders_console(&report),
    }

    Ok(())
}

/// Autonomous Buy Order management cycle (`manage-bo` / `watch-manage-bo`).
/// Audits all active BOs against live floor, order book, sales history, and wallet balance,
/// then applies `Raise`, `Lower`, or `Cancel` actions when `cli.auto_bo && !cli.dry_run`.
#[allow(clippy::too_many_arguments)]
async fn run_manage_bo_cycle(
    cli: &Cli,
    client: &CsFloatClient,
    trade_store: &mut TradeStateStore,
    notifiers: &[Box<dyn Notifier>],
    min_trend_pct: f64,
    min_sales_7d_raise: u32,
    min_roi_raise_pct: f64,
    min_profit_brl_raise: f64,
) -> Result<()> {
    let usd_brl = fetch_usd_brl_rate(cli.usd_brl_fallback).await;
    let balance_cents = client.fetch_my_balance_cents().await?;
    let my_orders = client.fetch_my_buy_orders().await?;
    let use_action_bus = cli.auto_bo && cli.actions_mode == ActionsMode::Rabbitmq && !cli.dry_run;
    let execute_live = cli.auto_bo && cli.actions_mode == ActionsMode::Direct && !cli.dry_run;
    let action_publisher = if use_action_bus {
        Some(ActionPublisher::new(cli.action_bus_config()?))
    } else {
        None
    };

    let policy = AutoBoPolicy {
        min_budget_brl: cli.min_budget_brl,
        max_budget_brl: cli.max_budget_brl,
        min_net_margin_pct: cli.min_net_margin_pct,
        min_net_margin_pct_raise: min_roi_raise_pct,
        min_profit_brl_raise,
        min_trend_pct,
        cancel_trend_pct: cli.auto_bo_cancel_trend_pct,
        min_sales_7d_raise,
        max_edits_per_skin_per_day: cli.auto_bo_max_edits_per_day,
        min_downbid_savings_cents: (cli.auto_bo_min_downbid_savings_usd * 100.0).round().max(10.0)
            as u64,
        allow_smart_downbid: true,
        cancel_on_falling_knife: true,
        block_pattern_traps: cli.exclude_pattern_traps,
    };

    info!(
        usd_brl,
        balance_usd = balance_cents as f64 / 100.0,
        active_orders = my_orders.len(),
        actions_mode = ?cli.actions_mode,
        execute_live,
        use_action_bus,
        "Running autonomous Buy Order management cycle"
    );

    let mut actions_taken = 0usize;

    for order in &my_orders {
        let Some(name) = order.market_hash_name.as_deref().filter(|s| !s.is_empty()) else {
            warn!(order_id = %order.id, "Skipping custom-expression Buy Order without market_hash_name");
            continue;
        };

        let cheapest = match client.fetch_cheapest_listings(name, 8).await {
            Ok(list) => list,
            Err(err) => {
                warn!(skin = %name, %err, "Failed to fetch floor listings for BO management");
                continue;
            }
        };
        sleep(Duration::from_millis(250)).await;

        let floor_listing = cheapest.iter().min_by_key(|l| l.price);
        let floor_cents = floor_listing.map(|l| l.price);
        let item_url = floor_listing.map(|l| l.buy_url());

        let matching_listing = cheapest
            .iter()
            .find(|l| {
                let Some(hp) = &order.hybrid_properties else {
                    return true;
                };
                let Some(flt) = l.item.float_value else {
                    return false;
                };
                let min_ok = hp.min_float.map(|min| flt >= min).unwrap_or(true);
                let max_ok = hp.max_float.map(|max| flt <= max).unwrap_or(true);
                min_ok && max_ok
            })
            .or(floor_listing);

        let book = if let Some(target) = matching_listing {
            let res = match client.fetch_listing_buy_orders(&target.id).await {
                Ok(b) => b,
                Err(err) => {
                    warn!(skin = %name, listing_id = %target.id, %err, "Failed to fetch BO book");
                    Vec::new()
                }
            };
            sleep(Duration::from_millis(250)).await;
            res
        } else {
            Vec::new()
        };

        let sales = match client.fetch_recent_sales(name).await {
            Ok(s) => s,
            Err(err) => {
                warn!(skin = %name, %err, "Failed to fetch sales history for BO management");
                SalesSummary::from_records(&[], Utc::now())
            }
        };
        sleep(Duration::from_millis(250)).await;

        let status = evaluate_my_buy_order(
            order,
            floor_cents,
            &sales,
            &book,
            usd_brl,
            policy.min_net_margin_pct,
            policy.min_trend_pct,
            item_url.clone(),
        );

        let edits_today = trade_store.real_bo_edits_last_24h(name);
        let decision = decide_bo_action(
            order,
            &status,
            &book,
            &policy,
            usd_brl,
            balance_cents,
            edits_today,
        );

        match decision {
            BoManagementAction::Keep { reason } => {
                info!(
                    skin = %name,
                    rank = status.queue_rank,
                    my_usd = status.my_bid_usd,
                    %reason,
                    "BO kept unchanged"
                );
            }
            BoManagementAction::Raise {
                new_price_cents,
                expected_roi_pct,
                reason,
            }
            | BoManagementAction::Lower {
                new_price_cents,
                expected_roi_pct,
                reason,
            } => {
                let kind = if new_price_cents > order.price {
                    BoActionKind::Raised
                } else {
                    BoActionKind::Lowered
                };
                let new_usd = new_price_cents as f64 / 100.0;
                let new_brl = new_usd * usd_brl;
                let (net_profit_brl, gross_discount_pct) = match status.fair_resale_usd {
                    Some(fair) if fair > 0.0 => {
                        let net_usd = fair * (1.0 - CSFLOAT_SELL_FEE_RATE) - new_usd;
                        let disc = ((fair - new_usd) / fair) * 100.0;
                        (Some(net_usd * usd_brl), Some(disc))
                    }
                    _ => (None, None),
                };

                // Mode A: Publish agnostic BoUpdate command to RabbitMQ `actions.topic` for `trade-executor`.
                if let Some(ref publisher) = action_publisher {
                    let now = Utc::now();
                    let cmd = ActionCommand {
                        command_id: format!("bo:update:{}:{new_price_cents}", order.id),
                        source: "bo-manager".to_string(),
                        created_at: now,
                        expires_at: Some(now + chrono::Duration::minutes(10)),
                        action: ActionPayload::BoUpdate {
                            order_id: order.id.clone(),
                            market_hash_name: name.to_string(),
                            old_price_cents: order.price,
                            new_price_cents,
                            new_price_brl: new_brl,
                            quantity: order.qty.unwrap_or(1).max(1),
                            hybrid_properties: order.hybrid_properties.clone(),
                            floor_usd: status.floor_usd,
                            median_sale_usd: status.median_sale_usd,
                            net_profit_brl,
                            gross_discount_pct,
                            expected_roi_pct,
                            sales_7d: Some(status.sales_7d),
                            trend_3v10_pct: status.trend_3v10_pct,
                            reason,
                            item_url,
                        },
                    };
                    if let Err(err) = publisher.publish(&cmd).await {
                        error!(skin = %name, order_id = %order.id, %err, "Failed to publish BoUpdate ActionCommand");
                    } else {
                        actions_taken += 1;
                    }
                    continue;
                }

                let resulting_order_id = if execute_live {
                    match client.update_buy_order_price(order, new_price_cents).await {
                        Ok(updated) => {
                            info!(
                                skin = %name,
                                old_usd = status.my_bid_usd,
                                new_usd,
                                order_id = %updated.id,
                                "AUTONOMOUS BO PRICE UPDATED!"
                            );
                            updated.id
                        }
                        Err(err) => {
                            error!(skin = %name, order_id = %order.id, %err, "Failed to update Buy Order via CSFloat API");
                            continue;
                        }
                    }
                } else {
                    order.id.clone()
                };

                let exec = BoActionExecution {
                    action: kind,
                    order_id: resulting_order_id,
                    market_hash_name: name.to_string(),
                    kind: Some(infer_item_kind_from_name(name)),
                    float_filter: order.float_range_label(),
                    old_price_usd: Some(status.my_bid_usd),
                    new_price_usd: Some(new_usd),
                    new_price_brl: Some(new_brl),
                    floor_usd: status.floor_usd,
                    median_sale_usd: status.median_sale_usd,
                    net_profit_brl,
                    gross_discount_pct,
                    expected_roi_pct: Some(expected_roi_pct),
                    sales_7d: Some(status.sales_7d),
                    trend_3v10_pct: status.trend_3v10_pct,
                    fills_summary: None,
                    reason,
                    item_url,
                    dry_run: !execute_live,
                    queue_latency_ms: None,
                    total_latency_ms: None,
                };
                actions_taken += 1;
                if let Err(err) = trade_store.record_bo_action(&exec) {
                    error!(%err, "Failed to persist BO edit audit record");
                }
                for notifier in notifiers {
                    if let Err(err) = notifier.notify_bo_action(&exec).await {
                        error!(notifier = notifier.name(), %err, "Failed to notify BO action");
                    }
                }
            }
            BoManagementAction::Cancel { reason } => {
                // Mode A: Publish agnostic BoCancel command to RabbitMQ `actions.topic` for `trade-executor`.
                if let Some(ref publisher) = action_publisher {
                    let now = Utc::now();
                    let cmd = ActionCommand {
                        command_id: format!("bo:cancel:{}", order.id),
                        source: "bo-manager".to_string(),
                        created_at: now,
                        expires_at: Some(now + chrono::Duration::minutes(10)),
                        action: ActionPayload::BoCancel {
                            order_id: order.id.clone(),
                            market_hash_name: name.to_string(),
                            old_price_cents: order.price,
                            float_filter: order.float_range_label(),
                            floor_usd: status.floor_usd,
                            median_sale_usd: status.median_sale_usd,
                            sales_7d: Some(status.sales_7d),
                            trend_3v10_pct: status.trend_3v10_pct,
                            reason,
                            item_url,
                        },
                    };
                    if let Err(err) = publisher.publish(&cmd).await {
                        error!(skin = %name, order_id = %order.id, %err, "Failed to publish BoCancel ActionCommand");
                    } else {
                        actions_taken += 1;
                    }
                    continue;
                }

                if execute_live {
                    if let Err(err) = client.delete_buy_order(&order.id).await {
                        error!(skin = %name, order_id = %order.id, %err, "Failed to cancel Buy Order via CSFloat API");
                        continue;
                    }
                    info!(skin = %name, order_id = %order.id, %reason, "AUTONOMOUS BO CANCELLED!");
                }

                let exec = BoActionExecution {
                    action: BoActionKind::Cancelled,
                    order_id: order.id.clone(),
                    market_hash_name: name.to_string(),
                    kind: Some(infer_item_kind_from_name(name)),
                    float_filter: order.float_range_label(),
                    old_price_usd: Some(status.my_bid_usd),
                    new_price_usd: None,
                    new_price_brl: None,
                    floor_usd: status.floor_usd,
                    median_sale_usd: status.median_sale_usd,
                    net_profit_brl: None,
                    gross_discount_pct: None,
                    expected_roi_pct: None,
                    sales_7d: Some(status.sales_7d),
                    trend_3v10_pct: status.trend_3v10_pct,
                    fills_summary: None,
                    reason,
                    item_url,
                    dry_run: !execute_live,
                    queue_latency_ms: None,
                    total_latency_ms: None,
                };
                actions_taken += 1;
                if let Err(err) = trade_store.record_bo_action(&exec) {
                    error!(%err, "Failed to persist BO cancel audit record");
                }
                for notifier in notifiers {
                    if let Err(err) = notifier.notify_bo_action(&exec).await {
                        error!(notifier = notifier.name(), %err, "Failed to notify BO cancellation");
                    }
                }
            }
        }
    }

    info!(
        active_orders = my_orders.len(),
        actions_taken,
        execute_live,
        "Buy Order management cycle finished"
    );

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
        min_offer_usd: Some(389.50),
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
        min_offer_usd: Some(111.15),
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

    let sample_bo = crate::domain::knife::BuyOrderOpportunity {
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
    rmq.notify_buy_order(&sample_bo).await?;

    let sample_auto_buy_yes = AutoBuyExecution {
        listing_id: "1057209663810046580".to_string(),
        kind: ItemKind::Glove,
        market_hash_name: "★ Sport Gloves | Bronze Morph (Minimal Wear)".to_string(),
        float_value: Some(0.11842),
        price_usd: 108.00,
        price_brl: 617.37,
        benchmark_usd: 118.50,
        net_profit_brl: 46.47,
        net_margin_pct: 7.53,
        sales_7d: Some(39),
        trend_3v10_pct: Some(0.8),
        buy_url: "https://csfloat.com/item/1057209663810046580".to_string(),
        balance_after_usd: Some(61.63),
        dry_run: true,
        bought: true,
        outcome_reason: None,
        queue_latency_ms: Some(24),
        total_latency_ms: Some(186),
        still_available_at_exec: Some(true),
    };
    rmq.notify_auto_buy(&sample_auto_buy_yes).await?;

    let sample_auto_buy_no = AutoBuyExecution {
        listing_id: "1057436002169262069".to_string(),
        kind: ItemKind::Glove,
        market_hash_name: "★ Sport Gloves | Frosty (Field-Tested)".to_string(),
        float_value: Some(0.16210),
        price_usd: 143.36,
        price_brl: 819.50,
        benchmark_usd: 158.00,
        net_profit_brl: 65.62,
        net_margin_pct: 8.01,
        sales_7d: Some(40),
        trend_3v10_pct: Some(-1.2),
        buy_url: "https://csfloat.com/item/1057436002169262069".to_string(),
        balance_after_usd: Some(169.63),
        dry_run: true,
        bought: false,
        outcome_reason: Some("já vendido antes do disparo".to_string()),
        queue_latency_ms: Some(29),
        total_latency_ms: Some(212),
        still_available_at_exec: Some(false),
    };
    rmq.notify_auto_buy(&sample_auto_buy_no).await?;

    let sample_bo_action = BoActionExecution {
        action: BoActionKind::Raised,
        order_id: "sample-bo-id".to_string(),
        market_hash_name: "★ Sport Gloves | Bronze Morph (Minimal Wear)".to_string(),
        kind: Some(ItemKind::Glove),
        float_filter: Some("0.07 - 0.135".to_string()),
        old_price_usd: Some(106.00),
        new_price_usd: Some(108.00),
        new_price_brl: Some(617.37),
        floor_usd: Some(114.93),
        median_sale_usd: Some(136.13),
        net_profit_brl: Some(26.47),
        gross_discount_pct: Some(6.03),
        expected_roi_pct: Some(4.3),
        sales_7d: Some(39),
        trend_3v10_pct: Some(-0.7),
        fills_summary: None,
        reason: "Retomando #1 em $108.00 (+4.3% líq., giro 39/7d)".to_string(),
        item_url: Some("https://csfloat.com/item/1058502426459508169".to_string()),
        dry_run: true,
        queue_latency_ms: Some(19),
        total_latency_ms: Some(142),
    };
    rmq.notify_bo_action(&sample_bo_action).await?;

    info!("Sample SNIPE + BUY ORDER + AUTO-BUY (SIM/NÃO) + AUTO-BO RabbitMQ events published successfully!");
    Ok(())
}
