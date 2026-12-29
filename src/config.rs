use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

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
