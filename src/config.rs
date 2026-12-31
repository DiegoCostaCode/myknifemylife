use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

use crate::domain::action::{ActionsMode, ExecutorMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ItemScope {
    /// Any liquid CS2 skin: knives, gloves, and weapon skins (excludes cases/stickers/agents)
    All,
    /// Only ★ Knives and ★ Gloves
    KnivesAndGloves,
    /// Only ★ Knives
    Knives,
    /// Only ★ Gloves / Hand Wraps
    Gloves,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// Human-readable terminal cards (default)
    Console,
    /// Token-optimized TSV dossier (# META / # DEALS / # NEAR_MISSES) for LLM analysis (~70% fewer tokens than JSON)
    Llm,
    /// Compact minified JSON report for integrations
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "my-knife-my-life",
    version,
    about = "CSFloat liquid skin & knife deal radar with Meta WhatsApp Cloud API alerts"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// CSFloat Developer API key (header Authorization, bare string)
    #[arg(long, env = "CSFLOAT_API_KEY", hide_env_values = true)]
    pub csfloat_api_key: Option<String>,

    /// Which CS2 item classes to scan
    #[arg(long, value_enum, env = "ITEM_SCOPE", default_value_t = ItemScope::All)]
    pub item_scope: ItemScope,

    /// Optional comma-separated knife models or raw CS2 def_index integers to target directly
    /// (e.g., `m9,karambit,butterfly` or `507,508,515`). Queries each model directly on CSFloat!
    #[arg(long, env = "TARGET_KNIVES", value_delimiter = ',')]
    pub knives: Vec<String>,

    /// Minimum budget in BRL
    #[arg(long, env = "MIN_BUDGET_BRL", default_value_t = 2000.0)]
    pub min_budget_brl: f64,

    /// Maximum budget in BRL
    #[arg(long, env = "MAX_BUDGET_BRL", default_value_t = 3000.0)]
    pub max_budget_brl: f64,

    /// Minimum gross discount (%) relative to baseline market price
    #[arg(long, env = "MIN_DISCOUNT_PCT", default_value_t = 5.0)]
    pub min_discount_pct: f64,

    /// Minimum net profit margin (%) after CSFloat 2% selling fee
    #[arg(long, env = "MIN_NET_MARGIN_PCT", default_value_t = 2.5)]
    pub min_net_margin_pct: f64,

    /// Minimum CSFloat reference quantity (liquidity guard)
    #[arg(long, env = "MIN_REF_QTY", default_value_t = 15)]
    pub min_ref_qty: u32,

    /// Minimum completed sales in the last 7 days on CSFloat (real turnover guard)
    #[arg(long, env = "MIN_SALES_7D", default_value_t = 3)]
    pub min_sales_7d: u32,

    /// Skip Well-Worn and Battle-Scarred items for faster resale liquidity
    #[arg(
        long,
        env = "EXCLUDE_LOW_LIQUIDITY_WEARS",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    pub exclude_low_liquidity_wears: bool,

    /// Skip notorious slow-moving float-capped combinations (e.g., Doppler/Fade MW, Crimson Web/Ultraviolet FN)
    #[arg(
        long,
        env = "EXCLUDE_FLOAT_CAPPED_TRAPS",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    pub exclude_float_capped_traps: bool,

    /// Skip pattern-dominated finishes (Case Hardened, Heat Treated) in Buy Orders due to adverse selection
    #[arg(
        long,
        env = "EXCLUDE_PATTERN_TRAPS",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    pub exclude_pattern_traps: bool,

    /// Number of CSFloat pages (50 items each) to scan per cycle
    #[arg(long, env = "SCAN_PAGES", default_value_t = 3)]
    pub scan_pages: usize,

    /// Max candidate knives to cross-check against lowest active listing price
    #[arg(long, env = "MAX_FLOOR_CHECKS", default_value_t = 12)]
    pub max_floor_checks: usize,

    /// Fallback USD/BRL exchange rate if live FX lookup fails
    #[arg(long, env = "USD_BRL_FALLBACK", default_value_t = 5.80)]
    pub usd_brl_fallback: f64,

    /// Path to JSON file storing already-alerted listing IDs
    #[arg(long, env = "SEEN_STORE_PATH", default_value = "data/seen_listings.json")]
    pub seen_store_path: PathBuf,

    /// Notification channel mode
    #[arg(long, value_enum, env = "WHATSAPP_MODE", default_value_t = WhatsAppMode::Console)]
    pub whatsapp_mode: WhatsAppMode,

    /// Print results to console without sending WhatsApp messages or marking listings as seen
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,

    /// Output format for scan results
    #[arg(long, value_enum, env = "OUTPUT_FORMAT", default_value_t = OutputFormat::Console)]
    pub format: OutputFormat,

    /// Max near-miss skins to include in `llm`/`json` dossier reports
    #[arg(long, env = "NEAR_MISSES_LIMIT", default_value_t = 6)]
    pub near_misses_limit: usize,

    /// Play a subtle "plim" chime on Windows speakers when a verified deal is found
    #[arg(
        long,
        env = "ENABLE_SOUND",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    pub sound: bool,

    /// Subtle chime volume (0.05 to 1.0; default 0.22 is soft and unobtrusive)
    #[arg(long, env = "SOUND_VOLUME", default_value_t = 0.22)]
    pub sound_volume: f64,

    /// Meta Graph API version (e.g., v22.0)
    #[arg(long, env = "WHATSAPP_API_VERSION", default_value = "v22.0")]
    pub whatsapp_api_version: String,

    /// Meta WhatsApp Business Phone Number ID
    #[arg(long, env = "WHATSAPP_PHONE_NUMBER_ID")]
    pub whatsapp_phone_number_id: Option<String>,

    /// Meta WhatsApp Cloud API Bearer Access Token
    #[arg(long, env = "WHATSAPP_ACCESS_TOKEN", hide_env_values = true)]
    pub whatsapp_access_token: Option<String>,

    /// Recipient phone number in E.164 digits without '+' (e.g., 5511999998888)
    #[arg(long, env = "WHATSAPP_TO_NUMBER")]
    pub whatsapp_to_number: Option<String>,

    /// Approved Meta template name (used when whatsapp_mode = template)
    #[arg(long, env = "WHATSAPP_TEMPLATE_NAME", default_value = "knife_deal_alert")]
    pub whatsapp_template_name: String,

    /// Approved Meta template language code (e.g., pt_BR, en_US)
    #[arg(long, env = "WHATSAPP_TEMPLATE_LANG", default_value = "pt_BR")]
    pub whatsapp_template_lang: String,

    /// Optional RabbitMQ AMQP URL to publish deal events (e.g., amqp://notify:notify123@localhost:5672/)
    #[arg(long, env = "RABBITMQ_URL", hide_env_values = true)]
    pub rabbitmq_url: Option<String>,

    /// RabbitMQ Topic Exchange where notification events are published
    #[arg(long, env = "RABBITMQ_EXCHANGE", default_value = "notifications.topic")]
    pub rabbitmq_exchange: String,

    /// RabbitMQ routing key used for verified CSFloat deal alerts
    #[arg(long, env = "RABBITMQ_ROUTING_KEY", default_value = "csfloat.deal.found")]
    pub rabbitmq_routing_key: String,

    // --- Autonomous Auto-Buy Guardrails (disabled by default until explicitly enabled) ---
    /// Enable autonomous instant buying (`POST /api/v1/listings/buy`) on qualifying snipes without approval
    #[arg(
        long,
        env = "AUTO_BUY_ENABLED",
        default_value_t = false,
        action = clap::ArgAction::Set
    )]
    pub auto_buy: bool,

    /// Optional hard cap per autonomous purchase in BRL (defaults to MAX_BUDGET_BRL)
    #[arg(long, env = "AUTO_BUY_MAX_PRICE_BRL")]
    pub auto_buy_max_price_brl: Option<f64>,

    /// Minimum net profit margin (%) after CSFloat 2% fee required for Auto-Buy (conservative default: 5.0%)
    #[arg(long, env = "AUTO_BUY_MIN_NET_MARGIN_PCT", default_value_t = 5.0)]
    pub auto_buy_min_net_margin_pct: f64,

    /// Minimum completed CSFloat sales in the last 7 days required for Auto-Buy (conservative default: 15)
    #[arg(long, env = "AUTO_BUY_MIN_SALES_7D", default_value_t = 15)]
    pub auto_buy_min_sales_7d: u32,

    /// Minimum 3-vs-10 sale trend (%) required for Auto-Buy (conservative default: -2.0%)
    #[arg(
        long,
        env = "AUTO_BUY_MIN_TREND_PCT",
        default_value_t = -2.0,
        allow_hyphen_values = true
    )]
    pub auto_buy_min_trend_pct: f64,

    /// Minimum seller completion reliability (%) required for Auto-Buy (conservative default: 95%)
    #[arg(long, env = "AUTO_BUY_MIN_SELLER_RELIABILITY_PCT", default_value_t = 95.0)]
    pub auto_buy_min_seller_reliability_pct: f64,

    /// Maximum autonomous purchases allowed per rolling 24h window (default: 1)
    #[arg(long, env = "AUTO_BUY_MAX_PER_DAY", default_value_t = 1)]
    pub auto_buy_max_per_day: u32,

    // --- Autonomous Buy Order Management & Creation Guardrails ---
    /// Enable autonomous Buy Order editing/cancelling (`PATCH`/`DELETE`/`POST /api/v1/buy-orders`)
    #[arg(
        long,
        env = "AUTO_BO_ENABLED",
        default_value_t = false,
        action = clap::ArgAction::Set
    )]
    pub auto_bo: bool,

    /// Enable autonomous Buy Order creation in `watch-bo` when new opportunities qualify
    #[arg(
        long,
        env = "AUTO_BO_CREATE_ENABLED",
        default_value_t = false,
        action = clap::ArgAction::Set
    )]
    pub auto_bo_create: bool,

    /// Maximum total active Buy Orders allowed when auto-creating new orders (default: 10)
    #[arg(long, env = "AUTO_BO_MAX_ACTIVE", default_value_t = 10)]
    pub auto_bo_max_active: usize,

    /// Maximum autonomous price edits per skin per 24h (anti-bidding-war circuit breaker)
    #[arg(long, env = "AUTO_BO_MAX_EDITS_PER_DAY", default_value_t = 3)]
    pub auto_bo_max_edits_per_day: u32,

    /// Automatically cancel an active Buy Order when 3-vs-10 trend drops at or below this % (falling knife guard)
    #[arg(
        long,
        env = "AUTO_BO_CANCEL_TREND_PCT",
        default_value_t = -5.0,
        allow_hyphen_values = true
    )]
    pub auto_bo_cancel_trend_pct: f64,

    /// Minimum USD savings vs #2 bid required before triggering a smart down-bid
    #[arg(long, env = "AUTO_BO_MIN_DOWNBID_SAVINGS_USD", default_value_t = 1.0)]
    pub auto_bo_min_downbid_savings_usd: f64,

    /// Persistent guardrail state file (tracks 24h buy counts and anti-bidding-war edit counts)
    #[arg(long, env = "TRADE_STATE_PATH", default_value = "data/trade_state.json")]
    pub trade_state_path: PathBuf,

    /// Append-only JSONL audit log for all autonomous trade & Buy Order actions
    #[arg(long, env = "TRADE_AUDIT_PATH", default_value = "data/trade_audit.jsonl")]
    pub trade_audit_path: PathBuf,

    // --- Event-Driven Actions Bus (`actions.topic` -> `trade-executor`) ---
    /// Master execution mode for the `trade-executor` worker: `off`, `dry-run`, or `on`
    #[arg(
        long,
        value_enum,
        env = "EXECUTOR_MODE",
        default_value_t = ExecutorMode::DryRun
    )]
    pub executor_mode: ExecutorMode,

    /// How producers (`radar`, `radar-bo`, `bo-manager`) dispatch autonomous actions: `off`, `direct`, or `rabbitmq`
    #[arg(
        long,
        value_enum,
        env = "ACTIONS_MODE",
        default_value_t = ActionsMode::Off
    )]
    pub actions_mode: ActionsMode,

    /// RabbitMQ Topic Exchange for agnostic autonomous action commands
    #[arg(long, env = "ACTIONS_EXCHANGE", default_value = "actions.topic")]
    pub actions_exchange: String,

    /// Durable RabbitMQ queue consumed serially (`prefetch=1`) by `trade-executor`
    #[arg(long, env = "ACTIONS_QUEUE", default_value = "csfloat.actions.execute")]
    pub actions_queue: String,

    /// Binding key routing CSFloat action commands into `ACTIONS_QUEUE`
    #[arg(long, env = "ACTIONS_BINDING_KEY", default_value = "csfloat.action.#")]
    pub actions_binding_key: String,

    /// Dead-letter exchange for failed action commands
    #[arg(long, env = "ACTIONS_DLX", default_value = "actions.dlx")]
    pub actions_dlx: String,

    /// Dead-letter queue for failed action commands
    #[arg(long, env = "ACTIONS_DLQ", default_value = "csfloat.actions.dlq")]
    pub actions_dlq: String,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run a single CSFloat scan and alert on qualifying knife deals
    Scan,
    /// Continuously poll CSFloat on an interval and alert on new qualifying knife deals
    Watch {
        /// Polling interval in seconds
        #[arg(long, env = "WATCH_INTERVAL_SECS", default_value_t = 120)]
        interval_secs: u64,
    },
    /// Analyze historical low-ball fills vs active CSFloat buy-order books to find high-ROI Buy Order targets
    BuyOrders {
        /// Target discount (%) below conservative resale value (default 6.0%)
        #[arg(long, default_value_t = 6.0)]
        target_discount_pct: f64,
        /// Minimum historical sales that actually filled at or below target discount
        #[arg(long, default_value_t = 1)]
        min_historical_fills: u32,
        /// Max unique liquid skins to inspect (floor + sales history + buy-order book)
        #[arg(long, default_value_t = 15)]
        max_skins: usize,
    },
    /// Continuously poll CSFloat for real high-ROI Buy Order opportunities and alert via Telegram/RabbitMQ/Sound
    WatchBo {
        /// Polling interval in seconds (default 300s = 5 min, safe alongside `watch`)
        #[arg(long, env = "WATCH_BO_INTERVAL_SECS", default_value_t = 300)]
        interval_secs: u64,
        /// Target discount (%) below conservative resale value
        #[arg(long, env = "BO_TARGET_DISCOUNT_PCT", default_value_t = 6.0)]
        target_discount_pct: f64,
        /// Minimum historical sales (30d) that actually filled at or below target discount
        #[arg(long, env = "BO_MIN_HISTORICAL_FILLS", default_value_t = 4)]
        min_historical_fills: u32,
        /// Minimum recent sales (last 7d) that actually filled at or below target discount
        #[arg(long, env = "BO_MIN_HISTORICAL_FILLS_7D", default_value_t = 1)]
        min_historical_fills_7d: u32,
        /// Max unique liquid skins to inspect per cycle (keep <= 12 to respect 20/min buy-orders rate limit)
        #[arg(long, env = "BO_MAX_SKINS", default_value_t = 10)]
        max_skins: usize,
        /// Reject skins whose 3-vs-10 sale trend is at or below this % (anti-falling-knife guard)
        #[arg(long, env = "BO_MIN_TREND_PCT", default_value_t = -5.0, allow_hyphen_values = true)]
        min_trend_pct: f64,
        /// Cooldown hours before re-alerting the same skin Buy Order opportunity (anti-spam)
        #[arg(long, env = "BO_COOLDOWN_HOURS", default_value_t = 6)]
        cooldown_hours: i64,
        /// Path to JSON file storing already-alerted Buy Order opportunities
        #[arg(long, env = "SEEN_BO_STORE_PATH", default_value = "data/seen_buy_orders.json")]
        seen_bo_store_path: PathBuf,
    },
    /// On-demand audit of your own active CSFloat Buy Orders (`/api/v1/me/buy-orders`)
    MyBo {
        /// Reject recommending an outbid when 3-vs-10 sale trend is at or below this %
        #[arg(long, env = "BO_MIN_TREND_PCT", default_value_t = -5.0, allow_hyphen_values = true)]
        min_trend_pct: f64,
    },
    /// Run a single autonomous Buy Order management cycle (raise/lower/cancel active BOs per guardrails)
    ManageBo {
        /// Reject raising a Buy Order when 3-vs-10 sale trend is below this %
        #[arg(long, env = "BO_MANAGE_MIN_TREND_PCT", default_value_t = -3.0, allow_hyphen_values = true)]
        min_trend_pct: f64,
        /// Minimum 7-day sales required before automatically raising an outbid Buy Order
        #[arg(long, env = "BO_MANAGE_MIN_SALES_7D", default_value_t = 10)]
        min_sales_7d_raise: u32,
        /// Minimum net ROI (%) required before proactively raising a BO to win #1 (avoids tight bidding wars)
        #[arg(long, env = "BO_MANAGE_MIN_ROI_RAISE_PCT", default_value_t = 4.0)]
        min_roi_raise_pct: f64,
        /// Minimum net profit in BRL required before proactively raising a BO (avoids $0.10 penny wars)
        #[arg(long, env = "BO_MANAGE_MIN_PROFIT_BRL", default_value_t = 20.0)]
        min_profit_brl_raise: f64,
    },
    /// Continuously manage your active Buy Orders on an interval (raise/lower/cancel autonomously)
    WatchManageBo {
        /// Polling interval in seconds (default 600s = 10 min, quota-safe alongside `watch` + `watch-bo`)
        #[arg(long, env = "BO_MANAGE_INTERVAL_SECS", default_value_t = 600)]
        interval_secs: u64,
        /// Reject raising a Buy Order when 3-vs-10 sale trend is below this %
        #[arg(long, env = "BO_MANAGE_MIN_TREND_PCT", default_value_t = -3.0, allow_hyphen_values = true)]
        min_trend_pct: f64,
        /// Minimum 7-day sales required before automatically raising an outbid Buy Order
        #[arg(long, env = "BO_MANAGE_MIN_SALES_7D", default_value_t = 10)]
        min_sales_7d_raise: u32,
        /// Minimum net ROI (%) required before proactively raising a BO to win #1 (avoids tight bidding wars)
        #[arg(long, env = "BO_MANAGE_MIN_ROI_RAISE_PCT", default_value_t = 4.0)]
        min_roi_raise_pct: f64,
        /// Minimum net profit in BRL required before proactively raising a BO (avoids $0.10 penny wars)
        #[arg(long, env = "BO_MANAGE_MIN_PROFIT_BRL", default_value_t = 20.0)]
        min_profit_brl_raise: f64,
    },
    /// Serialized RabbitMQ worker (`prefetch=1`) consuming `actions.topic` and executing CSFloat mutations (`EXECUTOR_MODE=off|dry-run|on`)
    Executor,
    /// Quick P2P / group-offer checker: compare a BRL offer against live CSFloat sales & floor
    Check {
        /// Skin name (shortcuts supported, e.g. "Bayonet | Black Laminate (WW)" — ★ and wear expand automatically)
        skin: String,
        /// Seller's asking price in BRL
        #[arg(long)]
        price_brl: f64,
        /// Extra fee (%) such as P2P middleman fee (e.g., 5.0)
        #[arg(long, default_value_t = 0.0)]
        extra_fee_pct: f64,
        /// Desired net profit (%) to compute max counter-offer price in BRL
        #[arg(long, default_value_t = 6.0)]
        target_roi_pct: f64,
    },
    /// Send a sample knife deal alert via Meta WhatsApp Cloud API to verify credentials
    TestWhatsapp,
    /// Publish a sample deal event to RabbitMQ (notifications.topic) to verify broker & notify-hub delivery
    TestRabbitmq,
    /// Play the subtle "plim" notification chime to preview volume & tone
    TestSound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WhatsAppMode {
    /// Terminal output only (no WhatsApp API call)
    Console,
    /// Free-form text message (requires an active 24h customer-service window on WhatsApp)
    Text,
    /// Approved Utility template message (works proactively outside the 24h window)
    Template,
}

#[derive(Debug, Clone)]
pub struct RabbitMqConfig {
    pub url: String,
    pub exchange: String,
    pub routing_key: String,
}

#[derive(Debug, Clone)]
pub struct ActionBusConfig {
    pub rabbitmq_url: String,
    pub exchange: String,
    pub queue: String,
    pub binding_key: String,
    pub dlx: String,
    pub dlq: String,
}

#[derive(Debug, Clone)]
pub struct WhatsAppConfig {
    pub mode: WhatsAppMode,
    pub api_version: String,
    pub phone_number_id: String,
    pub access_token: String,
    pub to_number: String,
    pub template_name: String,
    pub template_lang: String,
}

impl Cli {
    pub fn validate(&self) -> Result<()> {
        if self.min_budget_brl <= 0.0 || self.max_budget_brl <= self.min_budget_brl {
            bail!(
                "Invalid BRL budget range: min ({}) must be > 0 and < max ({})",
                self.min_budget_brl,
                self.max_budget_brl
            );
        }
        if self.usd_brl_fallback <= 0.0 {
            bail!("USD_BRL_FALLBACK must be > 0");
        }
        if self.scan_pages == 0 {
            bail!("SCAN_PAGES must be >= 1");
        }
        Ok(())
    }

    pub fn resolved_def_indices(&self) -> Result<Vec<u32>> {
        let mut out = Vec::new();
        for raw in &self.knives {
            let token = raw.trim().to_ascii_lowercase();
            if token.is_empty() {
                continue;
            }
            let id = if let Ok(num) = token.parse::<u32>() {
                num
            } else {
                match token.as_str() {
                    "bayonet" => 500,
                    "classic" => 503,
                    "flip" => 505,
                    "gut" => 506,
                    "karambit" | "kara" => 507,
                    "m9" | "m9-bayonet" => 508,
                    "huntsman" => 509,
                    "falchion" => 512,
                    "bowie" => 514,
                    "butterfly" | "bfk" => 515,
                    "daggers" | "shadow-daggers" => 516,
                    "paracord" => 517,
                    "survival" => 518,
                    "ursus" => 519,
                    "navaja" => 520,
                    "nomad" => 521,
                    "stiletto" => 522,
                    "talon" => 523,
                    "skeleton" => 525,
                    "kukri" => 526,
                    other => bail!(
                        "Unknown knife alias '{other}'. Use e.g. m9,karambit,butterfly,bayonet,talon,skeleton,stiletto or numeric def_index."
                    ),
                }
            };
            if !out.contains(&id) {
                out.push(id);
            }
        }
        Ok(out)
    }

    pub fn require_csfloat_api_key(&self) -> Result<String> {
        self.csfloat_api_key
            .clone()
            .filter(|s| !s.trim().is_empty())
            .context(
                "CSFLOAT_API_KEY is required to search CSFloat listings. \
                 Generate one at https://csfloat.com/profile -> Developers -> New Key \
                 and set CSFLOAT_API_KEY in `.env`.",
            )
    }

    pub fn rabbitmq_config(&self) -> Option<RabbitMqConfig> {
        if self.dry_run {
            return None;
        }
        let url = self
            .rabbitmq_url
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())?;
        Some(RabbitMqConfig {
            url,
            exchange: self.rabbitmq_exchange.clone(),
            routing_key: self.rabbitmq_routing_key.clone(),
        })
    }

    pub fn action_bus_config(&self) -> Result<ActionBusConfig> {
        let rabbitmq_url = self
            .rabbitmq_url
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .context("RABBITMQ_URL is required when using RabbitMQ actions bus or `executor`")?;
        Ok(ActionBusConfig {
            rabbitmq_url,
            exchange: self.actions_exchange.clone(),
            queue: self.actions_queue.clone(),
            binding_key: self.actions_binding_key.clone(),
            dlx: self.actions_dlx.clone(),
            dlq: self.actions_dlq.clone(),
        })
    }

    pub fn whatsapp_config(&self) -> Result<Option<WhatsAppConfig>> {
        if self.dry_run || self.whatsapp_mode == WhatsAppMode::Console {
            return Ok(None);
        }

        let phone_number_id = self
            .whatsapp_phone_number_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .context("WHATSAPP_PHONE_NUMBER_ID is required when WHATSAPP_MODE is text/template")?;
        let access_token = self
            .whatsapp_access_token
            .clone()
            .filter(|s| !s.trim().is_empty())
            .context("WHATSAPP_ACCESS_TOKEN is required when WHATSAPP_MODE is text/template")?;
        let to_number = self
            .whatsapp_to_number
            .clone()
            .filter(|s| !s.trim().is_empty())
            .context("WHATSAPP_TO_NUMBER is required when WHATSAPP_MODE is text/template")?;

        Ok(Some(WhatsAppConfig {
            mode: self.whatsapp_mode,
            api_version: self.whatsapp_api_version.clone(),
            phone_number_id,
            access_token,
            to_number,
            template_name: self.whatsapp_template_name.clone(),
            template_lang: self.whatsapp_template_lang.clone(),
        }))
    }
}
