use anyhow::{Context, Result};
use chrono::Utc;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Client, Response, StatusCode};
use serde::Deserialize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::sleep;
use tracing::{debug, warn};

use crate::domain::knife::{BuyOrderEntry, Listing, SaleRecord, SalesSummary};

const CSFLOAT_LISTINGS_URL: &str = "https://csfloat.com/api/v1/listings";
const CSFLOAT_HISTORY_BASE_URL: &str = "https://csfloat.com/api/v1/history";
const MAX_RATE_LIMIT_SLEEP_SECS: u64 = 90;

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ListingsEnvelope {
    Paginated {
        data: Vec<Listing>,
        #[serde(default)]
        cursor: Option<String>,
    },
    Array(Vec<Listing>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SalesEnvelope {
    Paginated { data: Vec<SaleRecord> },
    Array(Vec<SaleRecord>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum BuyOrdersEnvelope {
    Orders { orders: Vec<BuyOrderEntry> },
    Data { data: Vec<BuyOrderEntry> },
    Array(Vec<BuyOrderEntry>),
}

#[derive(Debug, Clone)]
pub struct ListingsPage {
    pub listings: Vec<Listing>,
    pub next_cursor: Option<String>,
}

pub struct CsFloatClient {
    http: Client,
}

impl CsFloatClient {
    pub fn new(api_key: Option<&str>) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(
            USER_AGENT,
            HeaderValue::from_static("my-knife-my-life/0.1 (+https://github.com/DiegoCostaCode)"),
        );

        if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
            // CSFloat expects the raw API key in Authorization (no "Bearer " prefix).
            let auth_value = HeaderValue::from_str(key)
                .context("CSFLOAT_API_KEY contains invalid HTTP header characters")?;
            headers.insert(AUTHORIZATION, auth_value);
        } else {
            warn!(
                "CSFLOAT_API_KEY not set — querying public listings anonymously (lower rate limits)."
            );
        }

        let http = Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs(20))
            .build()
            .context("Failed to initialize CSFloat HTTP client")?;

        Ok(Self { http })
    }

    /// Fetches a page of buy_now Normal-category listings in the given USD cent range,
    /// optionally scoped to a single CS2 `def_index` (e.g., 507 Karambit, 508 M9, 515 Butterfly).
    pub async fn fetch_listings_page(
        &self,
        min_price_cents: u64,
        max_price_cents: u64,
        min_ref_qty: u32,
        sort_by: &str,
        def_index: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<ListingsPage> {
        let mut params: Vec<(&str, String)> = vec![
            ("limit", "50".to_string()),
            ("type", "buy_now".to_string()),
            ("category", "1".to_string()), // 1 = Normal (excludes StatTrak & Souvenir)
            ("sort_by", sort_by.to_string()),
            ("min_price", min_price_cents.to_string()),
            ("max_price", max_price_cents.to_string()),
            ("min_ref_qty", min_ref_qty.to_string()),
        ];

        if let Some(def) = def_index {
            params.push(("def_index", def.to_string()));
        }
        if let Some(c) = cursor {
            params.push(("cursor", c.to_string()));
        }

        let resp = self
            .get_with_rate_limit(CSFLOAT_LISTINGS_URL, &params)
            .await?;
        let envelope: ListingsEnvelope = resp
            .json()
            .await
            .context("Failed to deserialize CSFloat listings response")?;

        match envelope {
            ListingsEnvelope::Paginated { data, cursor } => Ok(ListingsPage {
                listings: data,
                next_cursor: cursor.filter(|c| !c.is_empty()),
            }),
            ListingsEnvelope::Array(listings) => Ok(ListingsPage {
                listings,
                next_cursor: None,
            }),
        }
    }

    /// Cross-checks the cheapest competing active `buy_now` listing for a specific item name
    /// (excluding `exclude_listing_id`) to validate that the deal beats the real market floor.
    pub async fn fetch_competing_floor_cents(
        &self,
        market_hash_name: &str,
        exclude_listing_id: &str,
    ) -> Result<Option<u64>> {
        let params: Vec<(&str, String)> = vec![
            ("limit", "5".to_string()),
            ("type", "buy_now".to_string()),
            ("category", "1".to_string()),
            ("sort_by", "lowest_price".to_string()),
            ("market_hash_name", market_hash_name.to_string()),
        ];

        let resp = self
            .get_with_rate_limit(CSFLOAT_LISTINGS_URL, &params)
            .await?;
        let envelope: ListingsEnvelope = resp
            .json()
            .await
            .context("Failed to deserialize CSFloat floor check response")?;

        let listings = match envelope {
            ListingsEnvelope::Paginated { data, .. } => data,
            ListingsEnvelope::Array(data) => data,
        };

        let floor = listings
            .into_iter()
            .filter(|l| l.id != exclude_listing_id)
            .map(|l| l.price)
            .min();

        Ok(floor)
    }

    /// Fetches the up to 40 most recent completed sales for `market_hash_name` to measure
    /// genuine 7d/30d turnover and median realized price.
    pub async fn fetch_recent_sales(&self, market_hash_name: &str) -> Result<SalesSummary> {
        let encoded = encode_path_segment(market_hash_name);
        let url = format!("{CSFLOAT_HISTORY_BASE_URL}/{encoded}/sales");

        let resp = self.get_with_rate_limit(&url, &[]).await?;
        let envelope: SalesEnvelope = resp
            .json()
            .await
            .context("Failed to deserialize CSFloat sales history response")?;

        let records = match envelope {
            SalesEnvelope::Paginated { data } => data,
            SalesEnvelope::Array(data) => data,
        };

        Ok(SalesSummary::from_records(&records, Utc::now()))
    }

    /// Fetches active standing Buy Orders matching a given listing ID (`GET /api/v1/listings/{id}/buy-orders`).
    pub async fn fetch_listing_buy_orders(&self, listing_id: &str) -> Result<Vec<BuyOrderEntry>> {
        let url = format!("{CSFLOAT_LISTINGS_URL}/{listing_id}/buy-orders");
        let params = vec![("limit", "10".to_string())];
        let resp = self.get_with_rate_limit(&url, &params).await?;
        let envelope: BuyOrdersEnvelope = resp
            .json()
            .await
            .context("Failed to deserialize CSFloat buy-orders response")?;

        let orders = match envelope {
            BuyOrdersEnvelope::Orders { orders } => orders,
            BuyOrdersEnvelope::Data { data } => data,
            BuyOrdersEnvelope::Array(arr) => arr,
        };
        Ok(orders)
    }

    async fn get_with_rate_limit(&self, url: &str, params: &[(&str, String)]) -> Result<Response> {
        for attempt in 1..=2 {
            let mut req = self.http.get(url);
            if !params.is_empty() {
                req = req.query(params);
            }
            let resp = req.send().await.context("CSFloat HTTP request failed")?;

            let remaining = parse_header_u64(&resp, "x-ratelimit-remaining");
            let reset_unix = parse_header_u64(&resp, "x-ratelimit-reset");
            debug!(
                status = %resp.status(),
                ?remaining,
                ?reset_unix,
                "CSFloat API response"
            );

            if resp.status() == StatusCode::TOO_MANY_REQUESTS && attempt == 1 {
                let wait_secs = compute_reset_wait_secs(reset_unix).unwrap_or(15);
                warn!(
                    wait_secs,
                    "CSFloat rate limit reached (429); backing off before retry"
                );
                sleep(Duration::from_secs(wait_secs)).await;
                continue;
            }

            if !resp.status().is_success() {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                anyhow::bail!("CSFloat API returned HTTP {status}: {body}");
            }

            // Proactive pacing when remaining quota is nearly exhausted.
            if let Some(rem) = remaining {
                if rem <= 2 {
                    let wait_secs = compute_reset_wait_secs(reset_unix).unwrap_or(5);
                    warn!(
                        remaining = rem,
                        wait_secs,
                        "CSFloat rate limit nearly exhausted; pausing proactively"
                    );
                    sleep(Duration::from_secs(wait_secs)).await;
                }
            }

            return Ok(resp);
        }

        anyhow::bail!("CSFloat API request exhausted retries after rate limiting")
    }
}

/// Percent-encodes a single URL path segment per RFC 3986 (handles ★, |, spaces, parens, etc.).
pub fn encode_path_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

fn parse_header_u64(resp: &Response, name: &str) -> Option<u64> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
}

fn compute_reset_wait_secs(reset_unix: Option<u64>) -> Option<u64> {
    let reset = reset_unix?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let diff = reset.saturating_sub(now).saturating_add(1);
    Some(diff.clamp(1, MAX_RATE_LIMIT_SLEEP_SECS))
}

#[cfg(test)]
mod tests {
    use super::encode_path_segment;

    #[test]
    fn encodes_cs2_market_hash_name_for_path_segment() {
        let encoded = encode_path_segment("★ Bayonet | Autotronic (Field-Tested)");
        assert_eq!(
            encoded,
            "%E2%98%85%20Bayonet%20%7C%20Autotronic%20%28Field-Tested%29"
        );
    }
}
