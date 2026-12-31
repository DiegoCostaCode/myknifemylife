use anyhow::{Context, Result};
use chrono::Utc;
use lapin::{
    BasicProperties, Channel, Connection, ConnectionProperties, ExchangeKind,
    message::{Delivery, DeliveryResult},
    options::{
        BasicAckOptions, BasicConsumeOptions, BasicNackOptions, BasicPublishOptions,
        BasicQosOptions, ConfirmSelectOptions, ExchangeDeclareOptions, QueueBindOptions,
        QueueDeclareOptions,
    },
    types::{AMQPValue, FieldTable},
};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::sleep;
use tracing::{error, info, warn};

use crate::adapters::csfloat::CsFloatClient;
use crate::adapters::trade_store::TradeStateStore;
use crate::config::ActionBusConfig;
use crate::domain::action::{ActionCommand, ActionPayload, ExecutorMode};
use crate::domain::analyzer::{AutoBuyDecision, AutoBuyPolicy, evaluate_auto_buy};
use crate::domain::knife::{
    AutoBuyExecution, BoActionExecution, BoActionKind, KnifeDeal, MyBuyOrder,
    infer_item_kind_from_name, is_pattern_trap_name,
};
use crate::ports::notifier::Notifier;

/// Declares the durable actions topology (`actions.dlx`, `csfloat.actions.dlq`,
/// `actions.topic`, and `csfloat.actions.execute` bound to `csfloat.action.#`).
pub async fn declare_action_topology(channel: &Channel, cfg: &ActionBusConfig) -> Result<()> {
    channel
        .exchange_declare(
            &cfg.dlx,
            ExchangeKind::Topic,
            ExchangeDeclareOptions {
                durable: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .with_context(|| format!("Failed to declare action DLX '{}'", cfg.dlx))?;

    channel
        .queue_declare(
            &cfg.dlq,
            QueueDeclareOptions {
                durable: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .with_context(|| format!("Failed to declare action DLQ '{}'", cfg.dlq))?;

    channel
        .queue_bind(
            &cfg.dlq,
            &cfg.dlx,
            "#",
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await
        .with_context(|| format!("Failed to bind action DLQ '{}'", cfg.dlq))?;

    channel
        .exchange_declare(
            &cfg.exchange,
            ExchangeKind::Topic,
            ExchangeDeclareOptions {
                durable: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .with_context(|| format!("Failed to declare action exchange '{}'", cfg.exchange))?;

    let mut queue_args = FieldTable::default();
    queue_args.insert(
        "x-dead-letter-exchange".into(),
        AMQPValue::LongString(cfg.dlx.clone().into()),
    );

    channel
        .queue_declare(
            &cfg.queue,
            QueueDeclareOptions {
                durable: true,
                ..Default::default()
            },
            queue_args,
        )
        .await
        .with_context(|| format!("Failed to declare action queue '{}'", cfg.queue))?;

    channel
        .queue_bind(
            &cfg.queue,
            &cfg.exchange,
            &cfg.binding_key,
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await
        .with_context(|| {
            format!(
                "Failed to bind action queue '{}' to '{}' with '{}'",
                cfg.queue, cfg.exchange, cfg.binding_key
            )
        })?;

    Ok(())
}

/// Publishes agnostic `ActionCommand` messages to RabbitMQ `actions.topic` with publisher confirms.
pub struct ActionPublisher {
    cfg: ActionBusConfig,
}

impl ActionPublisher {
    pub fn new(cfg: ActionBusConfig) -> Self {
        Self { cfg }
    }

    pub async fn publish(&self, cmd: &ActionCommand) -> Result<()> {
        let routing_key = cmd.routing_key();
        let payload = serde_json::to_vec(cmd)
            .context("Failed to serialize ActionCommand for RabbitMQ")?;

        let conn = Connection::connect(&self.cfg.rabbitmq_url, ConnectionProperties::default())
            .await
            .context("Failed to connect to RabbitMQ for ActionPublisher")?;
        let channel = conn
            .create_channel()
            .await
            .context("Failed to open RabbitMQ channel for ActionPublisher")?;

        channel
            .confirm_select(ConfirmSelectOptions::default())
            .await
            .context("Failed to enable publisher confirms on ActionPublisher")?;

        declare_action_topology(&channel, &self.cfg).await?;

        let confirm = channel
            .basic_publish(
                &self.cfg.exchange,
                routing_key,
                BasicPublishOptions::default(),
                &payload,
                BasicProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await
            .context("Failed to publish ActionCommand to RabbitMQ")?
            .await
            .context("RabbitMQ did not confirm ActionCommand publish")?;

        if confirm.is_nack() {
            anyhow::bail!("RabbitMQ broker NACKed ActionCommand '{}'", cmd.command_id);
        }

        info!(
            exchange = %self.cfg.exchange,
            routing_key,
            command_id = %cmd.command_id,
            source = %cmd.source,
            "ActionCommand published to actions bus"
        );

        let _ = conn.close(200, "published").await;
        Ok(())
    }
}

/// Runtime guardrails enforced centrally by the serialized `trade-executor` worker.
#[derive(Debug, Clone)]
pub struct ExecutorGuardrails {
    pub mode: ExecutorMode,
    pub auto_buy_policy: AutoBuyPolicy,
    pub auto_bo_max_active: usize,
    pub auto_bo_max_edits_per_day: u32,
    pub block_pattern_traps: bool,
}

/// Runs the serialized `trade-executor` worker (`prefetch = 1`) consuming `csfloat.actions.execute`.
///
/// Controlled by `EXECUTOR_MODE`:
/// - `off`: stays idle without consuming messages so queued commands stay untouched.
/// - `dry-run`: consumes commands live, measures queue + total latency, verifies live listing
///   availability on CSFloat, logs audit entries, and alerts Telegram WITHOUT spending real funds.
/// - `on`: executes real CSFloat API mutations (`POST /listings/buy`, `POST/PATCH/DELETE /buy-orders`).
pub async fn run_executor_worker(
    bus_cfg: &ActionBusConfig,
    guardrails: &ExecutorGuardrails,
    client: &CsFloatClient,
    trade_store: &mut TradeStateStore,
    notifiers: &[Box<dyn Notifier>],
) -> Result<()> {
    if guardrails.mode == ExecutorMode::Off {
        warn!(
            "EXECUTOR_MODE=off — trade-executor is paused (idle) and will NOT consume or execute actions. \
             Set EXECUTOR_MODE=dry-run or EXECUTOR_MODE=on to activate."
        );
        tokio::signal::ctrl_c().await?;
        info!("Shutdown signal received; exiting trade-executor cleanly.");
        return Ok(());
    }

    info!(
        mode = ?guardrails.mode,
        exchange = %bus_cfg.exchange,
        queue = %bus_cfg.queue,
        binding = %bus_cfg.binding_key,
        max_buys_per_day = guardrails.auto_buy_policy.max_buys_per_day,
        min_auto_buy_roi = guardrails.auto_buy_policy.min_net_margin_pct,
        "Starting serialized trade-executor worker (prefetch=1; press Ctrl+C to stop)"
    );

    let mut backoff_secs = 2u64;

    loop {
        match connect_and_consume(bus_cfg, guardrails, client, trade_store, notifiers).await {
            Ok(ConsumerExit::Shutdown) => {
                info!("Shutdown signal received; exiting trade-executor cleanly.");
                return Ok(());
            }
            Ok(ConsumerExit::Disconnected) => {
                warn!(
                    backoff_secs,
                    "RabbitMQ consumer stream closed; reconnecting..."
                );
            }
            Err(err) => {
                error!(
                    %err,
                    backoff_secs,
                    "trade-executor RabbitMQ connection error; retrying..."
                );
            }
        }

        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("Shutdown signal received during reconnect backoff; exiting.");
                return Ok(());
            }
            _ = sleep(Duration::from_secs(backoff_secs)) => {}
        }
        backoff_secs = (backoff_secs * 2).min(30);
    }
}

enum ConsumerExit {
    Shutdown,
    Disconnected,
}

async fn connect_and_consume(
    bus_cfg: &ActionBusConfig,
    guardrails: &ExecutorGuardrails,
    client: &CsFloatClient,
    trade_store: &mut TradeStateStore,
    notifiers: &[Box<dyn Notifier>],
) -> Result<ConsumerExit> {
    let conn = Connection::connect(&bus_cfg.rabbitmq_url, ConnectionProperties::default())
        .await
        .context("Failed to connect trade-executor to RabbitMQ")?;
    let channel = conn
        .create_channel()
        .await
        .context("Failed to open RabbitMQ channel for trade-executor")?;

    declare_action_topology(&channel, bus_cfg).await?;

    // Strict serialization: 1 command in flight at a time -> zero wallet/file race conditions.
    channel
        .basic_qos(1, BasicQosOptions::default())
        .await
        .context("Failed to set basic_qos(1) on trade-executor")?;

    let consumer = channel
        .basic_consume(
            &bus_cfg.queue,
            "mkml-trade-executor",
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await
        .with_context(|| format!("Failed to start consuming '{}'", bus_cfg.queue))?;

    let (tx, mut rx) = mpsc::channel::<Delivery>(16);
    consumer.set_delegate(move |delivery: DeliveryResult| {
        let tx = tx.clone();
        async move {
            match delivery {
                Ok(Some(d)) => {
                    let _ = tx.send(d).await;
                }
                Ok(None) => {
                    // Broker cancelled consumer; dropping tx closes the receiver loop.
                }
                Err(err) => {
                    error!(%err, "RabbitMQ delivery error in trade-executor delegate");
                }
            }
        }
    });

    info!(
        queue = %bus_cfg.queue,
        mode = ?guardrails.mode,
        "trade-executor connected and awaiting ActionCommand messages"
    );

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                let _ = conn.close(200, "shutdown").await;
                return Ok(ConsumerExit::Shutdown);
            }
            maybe_delivery = rx.recv() => {
                let Some(delivery) = maybe_delivery else {
                    return Ok(ConsumerExit::Disconnected);
                };
                handle_delivery(delivery, guardrails, client, trade_store, notifiers).await;
            }
        }
    }
}

async fn handle_delivery(
    delivery: Delivery,
    guardrails: &ExecutorGuardrails,
    client: &CsFloatClient,
    trade_store: &mut TradeStateStore,
    notifiers: &[Box<dyn Notifier>],
) {
    let cmd: ActionCommand = match serde_json::from_slice(&delivery.data) {
        Ok(c) => c,
        Err(err) => {
            error!(%err, "Malformed ActionCommand JSON; NACKing to DLQ");
            let _ = delivery
                .nack(BasicNackOptions {
                    multiple: false,
                    requeue: false,
                })
                .await;
            return;
        }
    };

    let received_at = Utc::now();
    let queue_latency_ms = cmd.queue_latency_ms(received_at);
    let is_dry_run = guardrails.mode == ExecutorMode::DryRun;
    // Namespace idempotency keys by mode so switching from `dry-run` -> `on` never skips real execution!
    let idem_key = if is_dry_run {
        format!("dry:{}", cmd.command_id)
    } else {
        format!("live:{}", cmd.command_id)
    };

    if trade_store.was_command_processed(&idem_key) {
        info!(
            command_id = %cmd.command_id,
            mode = ?guardrails.mode,
            "Duplicate ActionCommand skipped by idempotency guard"
        );
        let _ = delivery.ack(BasicAckOptions::default()).await;
        return;
    }

    if cmd.is_expired(received_at) {
        warn!(
            command_id = %cmd.command_id,
            queue_latency_ms,
            "ActionCommand expired before execution; dropping safely"
        );
        let _ = trade_store.record_command_skipped(&cmd.command_id, "expired", queue_latency_ms);
        let _ = delivery.ack(BasicAckOptions::default()).await;
        return;
    }

    info!(
        command_id = %cmd.command_id,
        source = %cmd.source,
        routing_key = cmd.routing_key(),
        queue_latency_ms,
        mode = ?guardrails.mode,
        "Processing ActionCommand"
    );

    let outcome = execute_command(
        &cmd,
        guardrails,
        is_dry_run,
        queue_latency_ms,
        client,
        trade_store,
        notifiers,
    )
    .await;

    match outcome {
        Ok(()) => {
            if let Err(err) = trade_store.mark_command_processed(&idem_key) {
                error!(%err, command_id = %cmd.command_id, "Failed to persist command idempotency key");
            }
            if let Err(err) = delivery.ack(BasicAckOptions::default()).await {
                error!(%err, command_id = %cmd.command_id, "Failed to ACK ActionCommand");
            }
        }
        Err(err) => {
            error!(
                %err,
                command_id = %cmd.command_id,
                "ActionCommand execution failed; sending to DLQ (no blind requeue for financial safety)"
            );
            let _ = trade_store.record_command_skipped(
                &cmd.command_id,
                &format!("failed: {err}"),
                queue_latency_ms,
            );
            let _ = delivery
                .nack(BasicNackOptions {
                    multiple: false,
                    requeue: false,
                })
                .await;
        }
    }
}

async fn execute_command(
    cmd: &ActionCommand,
    guardrails: &ExecutorGuardrails,
    is_dry_run: bool,
    queue_latency_ms: u64,
    client: &CsFloatClient,
    trade_store: &mut TradeStateStore,
    notifiers: &[Box<dyn Notifier>],
) -> Result<()> {
    match &cmd.action {
        ActionPayload::BuyListing {
            listing_id,
            kind,
            market_hash_name,
            float_value,
            price_cents,
            price_brl,
            benchmark_usd,
            net_profit_brl,
            net_margin_pct,
            sales_7d,
            trend_3v10_pct,
            seller_reliability_pct,
            buy_url,
        } => {
            let balance_cents = client.fetch_my_balance_cents().await?;
            let deal = KnifeDeal {
                listing_id: listing_id.clone(),
                kind: *kind,
                market_hash_name: market_hash_name.clone(),
                wear_name: String::new(),
                float_value: *float_value,
                low_float_tier: false,
                paint_seed: None,
                price_usd: *price_cents as f64 / 100.0,
                price_brl: *price_brl,
                min_offer_usd: None,
                benchmark_usd: *benchmark_usd,
                benchmark_brl: *benchmark_usd * (*price_brl / (*price_cents as f64 / 100.0).max(0.01)),
                floor_usd: Some(*benchmark_usd),
                median_sale_usd: Some(*benchmark_usd),
                trend_3v10_pct: *trend_3v10_pct,
                sales_7d: *sales_7d,
                sales_30d: None,
                ref_quantity: 0,
                gross_discount_pct: *net_margin_pct + 2.0,
                net_profit_brl: *net_profit_brl,
                net_margin_pct: *net_margin_pct,
                buy_url: buy_url.clone(),
                seller_median_trade_mins: None,
                seller_reliability_pct: *seller_reliability_pct,
            };

            let mut policy = guardrails.auto_buy_policy.clone();
            policy.enabled = true; // Executor itself enforces mode (DryRun vs On).
            let buys_today = trade_store.real_buys_last_24h();
            let already_bought = trade_store.was_listing_bought(listing_id);

            let (bought, outcome_reason, still_available_at_exec) =
                match evaluate_auto_buy(&deal, &policy, balance_cents, buys_today, already_bought) {
                    AutoBuyDecision::Skip(reason) => {
                        warn!(
                            command_id = %cmd.command_id,
                            skin = %market_hash_name,
                            %reason,
                            "trade-executor blocked BuyListing via guardrail"
                        );
                        (false, Some(reason), None)
                    }
                    AutoBuyDecision::Buy => {
                        if is_dry_run {
                            match client.fetch_listing_if_active(listing_id).await {
                                Ok(Some(live)) if live.price <= *price_cents => {
                                    (true, None, Some(true))
                                }
                                Ok(Some(live)) => (
                                    false,
                                    Some(format!(
                                        "preço subiu p/ ${:.2}",
                                        live.price as f64 / 100.0
                                    )),
                                    Some(false),
                                ),
                                Ok(None) => (
                                    false,
                                    Some("já vendido antes do disparo".to_string()),
                                    Some(false),
                                ),
                                Err(err) => {
                                    warn!(%err, listing_id, "Dry-run availability probe failed");
                                    (false, Some("falha ao checar disponibilidade".to_string()), None)
                                }
                            }
                        } else {
                            match client.buy_listing(listing_id, *price_cents).await {
                                Ok(_) => (true, None, Some(true)),
                                Err(err) => {
                                    error!(%err, listing_id, "Real buy_listing HTTP request failed");
                                    (
                                        false,
                                        Some(format!("erro CSFloat: {err}")),
                                        Some(false),
                                    )
                                }
                            }
                        }
                    }
                };

            let total_latency_ms = cmd.queue_latency_ms(Utc::now());
            let balance_after = if bought {
                Some(balance_cents.saturating_sub(*price_cents) as f64 / 100.0)
            } else {
                Some(balance_cents as f64 / 100.0)
            };

            let exec = AutoBuyExecution {
                listing_id: listing_id.clone(),
                kind: *kind,
                market_hash_name: market_hash_name.clone(),
                float_value: *float_value,
                price_usd: *price_cents as f64 / 100.0,
                price_brl: *price_brl,
                benchmark_usd: *benchmark_usd,
                net_profit_brl: *net_profit_brl,
                net_margin_pct: *net_margin_pct,
                sales_7d: *sales_7d,
                trend_3v10_pct: *trend_3v10_pct,
                buy_url: buy_url.clone(),
                balance_after_usd: balance_after,
                dry_run: is_dry_run,
                bought,
                outcome_reason,
                queue_latency_ms: Some(queue_latency_ms),
                total_latency_ms: Some(total_latency_ms),
                still_available_at_exec,
            };

            info!(
                skin = %market_hash_name,
                price_usd = exec.price_usd,
                dry_run = is_dry_run,
                bought,
                queue_latency_ms,
                total_latency_ms,
                ?still_available_at_exec,
                "BuyListing processed by trade-executor"
            );

            trade_store.record_auto_buy(&exec)?;
            for notifier in notifiers {
                if let Err(err) = notifier.notify_auto_buy(&exec).await {
                    error!(notifier = notifier.name(), %err, "Failed to notify auto-buy");
                }
            }
            Ok(())
        }

        ActionPayload::BoCreate {
            market_hash_name,
            max_price_cents,
            max_price_brl,
            quantity,
            hybrid_properties,
            floor_usd,
            median_sale_usd,
            net_profit_brl,
            gross_discount_pct,
            expected_roi_pct,
            sales_7d,
            trend_3v10_pct,
            fills_summary,
            reason,
            item_url,
        } => {
            if guardrails.block_pattern_traps && is_pattern_trap_name(market_hash_name) {
                warn!(skin = %market_hash_name, "Blocked BoCreate for pattern trap");
                let _ = trade_store.record_command_skipped(
                    &cmd.command_id,
                    "pattern_trap_blocked",
                    queue_latency_ms,
                );
                return Ok(());
            }

            let balance_cents = client.fetch_my_balance_cents().await?;
            if *max_price_cents > balance_cents {
                let skip_reason = format!(
                    "insufficient_balance(${:.2}>${:.2})",
                    *max_price_cents as f64 / 100.0,
                    balance_cents as f64 / 100.0
                );
                warn!(skin = %market_hash_name, %skip_reason, "Skipping BoCreate");
                let _ = trade_store.record_command_skipped(
                    &cmd.command_id,
                    &skip_reason,
                    queue_latency_ms,
                );
                return Ok(());
            }

            let active_orders = client.fetch_my_buy_orders().await?;
            if active_orders.len() >= guardrails.auto_bo_max_active {
                let skip_reason = format!(
                    "max_active_bo_reached({}/{})",
                    active_orders.len(),
                    guardrails.auto_bo_max_active
                );
                warn!(skin = %market_hash_name, %skip_reason, "Skipping BoCreate");
                let _ = trade_store.record_command_skipped(
                    &cmd.command_id,
                    &skip_reason,
                    queue_latency_ms,
                );
                return Ok(());
            }
            if active_orders
                .iter()
                .any(|o| o.market_hash_name.as_deref() == Some(market_hash_name.as_str()))
            {
                let _ = trade_store.record_command_skipped(
                    &cmd.command_id,
                    "duplicate_active_bo",
                    queue_latency_ms,
                );
                return Ok(());
            }

            let float_label = hybrid_properties.as_ref().and_then(|hp| {
                match (hp.min_float, hp.max_float) {
                    (Some(min), Some(max)) => Some(format!("{min:.2}-{max:.3}")),
                    _ => None,
                }
            });

            let order_id = if is_dry_run {
                "dry-run".to_string()
            } else {
                let created = client
                    .create_buy_order(
                        market_hash_name,
                        *max_price_cents,
                        *quantity,
                        hybrid_properties.as_ref(),
                    )
                    .await?;
                created.id
            };

            let total_latency_ms = cmd.queue_latency_ms(Utc::now());
            let exec = BoActionExecution {
                action: BoActionKind::Created,
                order_id,
                market_hash_name: market_hash_name.clone(),
                kind: Some(infer_item_kind_from_name(market_hash_name)),
                float_filter: float_label,
                old_price_usd: None,
                new_price_usd: Some(*max_price_cents as f64 / 100.0),
                new_price_brl: Some(*max_price_brl),
                floor_usd: Some(*floor_usd),
                median_sale_usd: Some(*median_sale_usd),
                net_profit_brl: *net_profit_brl,
                gross_discount_pct: *gross_discount_pct,
                expected_roi_pct: Some(*expected_roi_pct),
                sales_7d: *sales_7d,
                trend_3v10_pct: *trend_3v10_pct,
                fills_summary: fills_summary.clone(),
                reason: reason.clone(),
                item_url: item_url.clone(),
                dry_run: is_dry_run,
                queue_latency_ms: Some(queue_latency_ms),
                total_latency_ms: Some(total_latency_ms),
            };

            trade_store.record_bo_action(&exec)?;
            for notifier in notifiers {
                if let Err(err) = notifier.notify_bo_action(&exec).await {
                    error!(notifier = notifier.name(), %err, "Failed to notify BO creation");
                }
            }
            Ok(())
        }

        ActionPayload::BoUpdate {
            order_id,
            market_hash_name,
            old_price_cents,
            new_price_cents,
            new_price_brl,
            quantity,
            hybrid_properties,
            floor_usd,
            median_sale_usd,
            net_profit_brl,
            gross_discount_pct,
            expected_roi_pct,
            sales_7d,
            trend_3v10_pct,
            reason,
            item_url,
        } => {
            let edits_today = trade_store.real_bo_edits_last_24h(market_hash_name);
            if edits_today >= guardrails.auto_bo_max_edits_per_day {
                let skip_reason = format!(
                    "daily_edit_cap({edits_today}/{})",
                    guardrails.auto_bo_max_edits_per_day
                );
                warn!(skin = %market_hash_name, %skip_reason, "Skipping BoUpdate");
                let _ = trade_store.record_command_skipped(
                    &cmd.command_id,
                    &skip_reason,
                    queue_latency_ms,
                );
                return Ok(());
            }

            let balance_cents = client.fetch_my_balance_cents().await?;
            if *new_price_cents > balance_cents {
                let skip_reason = format!(
                    "insufficient_balance(${:.2}>${:.2})",
                    *new_price_cents as f64 / 100.0,
                    balance_cents as f64 / 100.0
                );
                warn!(skin = %market_hash_name, %skip_reason, "Skipping BoUpdate");
                let _ = trade_store.record_command_skipped(
                    &cmd.command_id,
                    &skip_reason,
                    queue_latency_ms,
                );
                return Ok(());
            }

            let existing = MyBuyOrder {
                id: order_id.clone(),
                price: *old_price_cents,
                qty: Some(*quantity),
                market_hash_name: Some(market_hash_name.clone()),
                expression: None,
                hybrid_properties: hybrid_properties.clone(),
                created_at: None,
            };

            let resulting_id = if is_dry_run {
                order_id.clone()
            } else {
                let updated = client
                    .update_buy_order_price(&existing, *new_price_cents)
                    .await?;
                updated.id
            };

            let kind = if *new_price_cents > *old_price_cents {
                BoActionKind::Raised
            } else {
                BoActionKind::Lowered
            };
            let total_latency_ms = cmd.queue_latency_ms(Utc::now());
            let exec = BoActionExecution {
                action: kind,
                order_id: resulting_id,
                market_hash_name: market_hash_name.clone(),
                kind: Some(infer_item_kind_from_name(market_hash_name)),
                float_filter: existing.float_range_label(),
                old_price_usd: Some(*old_price_cents as f64 / 100.0),
                new_price_usd: Some(*new_price_cents as f64 / 100.0),
                new_price_brl: Some(*new_price_brl),
                floor_usd: *floor_usd,
                median_sale_usd: *median_sale_usd,
                net_profit_brl: *net_profit_brl,
                gross_discount_pct: *gross_discount_pct,
                expected_roi_pct: Some(*expected_roi_pct),
                sales_7d: *sales_7d,
                trend_3v10_pct: *trend_3v10_pct,
                fills_summary: None,
                reason: reason.clone(),
                item_url: item_url.clone(),
                dry_run: is_dry_run,
                queue_latency_ms: Some(queue_latency_ms),
                total_latency_ms: Some(total_latency_ms),
            };

            trade_store.record_bo_action(&exec)?;
            for notifier in notifiers {
                if let Err(err) = notifier.notify_bo_action(&exec).await {
                    error!(notifier = notifier.name(), %err, "Failed to notify BO update");
                }
            }
            Ok(())
        }

        ActionPayload::BoCancel {
            order_id,
            market_hash_name,
            old_price_cents,
            float_filter,
            floor_usd,
            median_sale_usd,
            sales_7d,
            trend_3v10_pct,
            reason,
            item_url,
        } => {
            if !is_dry_run {
                client.delete_buy_order(order_id).await?;
            }

            let total_latency_ms = cmd.queue_latency_ms(Utc::now());
            let exec = BoActionExecution {
                action: BoActionKind::Cancelled,
                order_id: order_id.clone(),
                market_hash_name: market_hash_name.clone(),
                kind: Some(infer_item_kind_from_name(market_hash_name)),
                float_filter: float_filter.clone(),
                old_price_usd: Some(*old_price_cents as f64 / 100.0),
                new_price_usd: None,
                new_price_brl: None,
                floor_usd: *floor_usd,
                median_sale_usd: *median_sale_usd,
                net_profit_brl: None,
                gross_discount_pct: None,
                expected_roi_pct: None,
                sales_7d: *sales_7d,
                trend_3v10_pct: *trend_3v10_pct,
                fills_summary: None,
                reason: reason.clone(),
                item_url: item_url.clone(),
                dry_run: is_dry_run,
                queue_latency_ms: Some(queue_latency_ms),
                total_latency_ms: Some(total_latency_ms),
            };

            trade_store.record_bo_action(&exec)?;
            for notifier in notifiers {
                if let Err(err) = notifier.notify_bo_action(&exec).await {
                    error!(notifier = notifier.name(), %err, "Failed to notify BO cancel");
                }
            }
            Ok(())
        }
    }
}
