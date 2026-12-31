use anyhow::{Context, Result};
use chrono::Utc;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Client, Method, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::sleep;
use tracing::{debug, info, warn};

use crate::domain::knife::{
    BuyOrderEntry, HybridProperties, Listing, MyBuyOrder, SaleRecord, SalesSummary,
};

const CSFLOAT_LISTINGS_URL: &str = "https://csfloat.com/api/v1/listings";
const CSFLOAT_LISTINGS_BUY_URL: &str = "https://csfloat.com/api/v1/listings/buy";
const CSFLOAT_HISTORY_BASE_URL: &str = "https://csfloat.com/api/v1/history";
const CSFLOAT_ME_URL: &str = "https://csfloat.com/api/v1/me";
const CSFLOAT_ME_BUY_ORDERS_URL: &str = "https://csfloat.com/api/v1/me/buy-orders";
const CSFLOAT_BUY_ORDERS_URL: &str = "https://csfloat.com/api/v1/buy-orders";
const MAX_RATE_LIMIT_SLEEP_SECS: u64 = 90;

#[derive(Debug, Deserialize)]
struct MeUser {
    #[serde(default)]
    balance: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct MeResponse {
    #[serde(default)]
    user: Option<MeUser>,
    #[serde(default)]
    balance: Option<u64>,
}

#[derive(Debug, Serialize)]
struct BuyListingRequest<'a> {
    contract_ids: Vec<&'a str>,
    total_price: u64,
}

#[derive(Debug, Serialize)]
struct CreateBuyOrderRequest<'a> {
    market_hash_name: &'a str,
    max_price: u64,
    quantity: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    hybrid_properties: Option<&'a HybridProperties>,
}

#[derive(Debug, Serialize)]
struct PatchBuyOrderRequest {
    max_price: u64,
    quantity: u32,
    min_float: Option<f64>,
    max_float: Option<f64>,
}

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

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum MyBuyOrdersEnvelope {
    Orders { orders: Vec<MyBuyOrder> },
    Data { data: Vec<MyBuyOrder> },
    Array(Vec<MyBuyOrder>),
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
        let listings = self.fetch_cheapest_listings(market_hash_name, 5).await?;
        let floor = listings
            .into_iter()
            .filter(|l| l.id != exclude_listing_id)
            .map(|l| l.price)
            .min();

        Ok(floor)
    }

    /// Fetches the cheapest active Normal-category `buy_now` listings for an exact `market_hash_name`.
    pub async fn fetch_cheapest_listings(
        &self,
        market_hash_name: &str,
        limit: usize,
    ) -> Result<Vec<Listing>> {
        let params: Vec<(&str, String)> = vec![
            ("limit", limit.clamp(1, 20).to_string()),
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
            .context("Failed to deserialize CSFloat cheapest listings response")?;

        let listings = match envelope {
            ListingsEnvelope::Paginated { data, .. } => data,
            ListingsEnvelope::Array(data) => data,
        };
        Ok(listings)
    }

    /// Fetches the authenticated user's own active standing Buy Orders (`GET /api/v1/me/buy-orders`).
    pub async fn fetch_my_buy_orders(&self) -> Result<Vec<MyBuyOrder>> {
        let resp = self
            .get_with_rate_limit(CSFLOAT_ME_BUY_ORDERS_URL, &[])
            .await?;
        let envelope: MyBuyOrdersEnvelope = resp
            .json()
            .await
            .context("Failed to deserialize CSFloat /me/buy-orders response")?;

        let orders = match envelope {
            MyBuyOrdersEnvelope::Orders { orders } => orders,
            MyBuyOrdersEnvelope::Data { data } => data,
            MyBuyOrdersEnvelope::Array(arr) => arr,
        };
        Ok(orders)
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

    /// Checks a single listing by ID (`GET /api/v1/listings/{id}`).
    /// Returns `Ok(Some(listing))` when still active, or `Ok(None)` when already sold/removed (HTTP 404/410)
    /// or its state is no longer `listed`. Used in `dry-run` to measure real snipe survivability!
    pub async fn fetch_listing_if_active(&self, listing_id: &str) -> Result<Option<Listing>> {
        let url = format!("{CSFLOAT_LISTINGS_URL}/{listing_id}");
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .context("CSFloat HTTP GET listing by id failed")?;

        if resp.status() == StatusCode::NOT_FOUND || resp.status() == StatusCode::GONE {
            return Ok(None);
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("CSFloat API GET {url} returned HTTP {status}: {body}");
        }

        let raw: serde_json::Value = resp
            .json()
            .await
            .context("Failed to parse listing-by-id JSON")?;
        if let Some(state) = raw.get("state").and_then(|v| v.as_str()) {
            if state != "listed" {
                return Ok(None);
            }
        }
        let listing: Listing = serde_json::from_value(raw)
            .context("Failed to deserialize CSFloat Listing by id")?;
        Ok(Some(listing))
    }

    /// Fetches the authenticated user's live CSFloat wallet balance in USD cents (`GET /api/v1/me`).
    pub async fn fetch_my_balance_cents(&self) -> Result<u64> {
        let resp = self.get_with_rate_limit(CSFLOAT_ME_URL, &[]).await?;
        let parsed: MeResponse = resp
            .json()
            .await
            .context("Failed to deserialize CSFloat /me response")?;
        let balance = parsed
            .user
            .and_then(|u| u.balance)
            .or(parsed.balance)
            .context("CSFloat /me response did not include wallet balance")?;
        Ok(balance)
    }

    /// Purchases a single `buy_now` listing directly from CSFloat balance (`POST /api/v1/listings/buy`).
    /// CSFloat strictly validates `price_cents` server-side and rejects if the price changed.
    pub async fn buy_listing(&self, listing_id: &str, price_cents: u64) -> Result<String> {
        let payload = BuyListingRequest {
            contract_ids: vec![listing_id],
            total_price: price_cents,
        };
        let resp = self
            .send_json_with_rate_limit(Method::POST, CSFLOAT_LISTINGS_BUY_URL, Some(&payload))
            .await?;
        let body = resp.text().await.unwrap_or_default();
        Ok(body)
    }

    /// Creates a new standing Buy Order (`POST /api/v1/buy-orders`), optionally with float constraints.
    pub async fn create_buy_order(
        &self,
        market_hash_name: &str,
        max_price_cents: u64,
        quantity: u32,
        hybrid_properties: Option<&HybridProperties>,
    ) -> Result<MyBuyOrder> {
        let payload = CreateBuyOrderRequest {
            market_hash_name,
            max_price: max_price_cents,
            quantity: quantity.max(1),
            hybrid_properties,
        };
        let resp = self
            .send_json_with_rate_limit(Method::POST, CSFLOAT_BUY_ORDERS_URL, Some(&payload))
            .await?;
        let created: MyBuyOrder = resp
            .json()
            .await
            .context("Failed to deserialize created CSFloat Buy Order response")?;
        Ok(created)
    }

    /// Cancels an active Buy Order (`DELETE /api/v1/buy-orders/{id}`).
    pub async fn delete_buy_order(&self, order_id: &str) -> Result<()> {
        let url = format!("{CSFLOAT_BUY_ORDERS_URL}/{order_id}");
        let _ = self
            .send_json_with_rate_limit::<serde_json::Value>(Method::DELETE, &url, None)
            .await?;
        Ok(())
    }

    /// Updates an active Buy Order's price while strictly preserving its float constraints (`hybrid_properties`).
    ///
    /// Tries `PATCH /api/v1/buy-orders/{id}` with explicit flat float bounds first; if the server
    /// rejects PATCH or drops float constraints, safely falls back to `DELETE` + `POST` with the
    /// exact original `hybrid_properties`.
    pub async fn update_buy_order_price(
        &self,
        existing: &MyBuyOrder,
        new_price_cents: u64,
    ) -> Result<MyBuyOrder> {
        let qty = existing.qty.unwrap_or(1).max(1);
        let url = format!("{CSFLOAT_BUY_ORDERS_URL}/{}", existing.id);
        let (min_float, max_float) = match &existing.hybrid_properties {
            Some(hp) => (hp.min_float, hp.max_float),
            None => (None, None),
        };
        let patch_body = PatchBuyOrderRequest {
            max_price: new_price_cents,
            quantity: qty,
            min_float,
            max_float,
        };

        let patch_attempt = self
            .send_json_with_rate_limit(Method::PATCH, &url, Some(&patch_body))
            .await;

        if let Ok(resp) = patch_attempt {
            if let Ok(updated) = resp.json::<MyBuyOrder>().await {
                let float_preserved = match &existing.hybrid_properties {
                    None => true,
                    Some(orig) => updated
                        .hybrid_properties
                        .as_ref()
                        .map(|u| u.min_float == orig.min_float && u.max_float == orig.max_float)
                        .unwrap_or(false),
                };
                if float_preserved && updated.price == new_price_cents {
                    return Ok(updated);
                }
                warn!(
                    order_id = %existing.id,
                    float_preserved,
                    returned_price = updated.price,
                    expected_price = new_price_cents,
                    "PATCH did not preserve expected Buy Order fields; recreating cleanly via DELETE + POST"
                );
                let name = existing
                    .market_hash_name
                    .as_deref()
                    .context("Cannot recreate Buy Order without market_hash_name")?;
                self.delete_buy_order(&updated.id).await?;
                return self
                    .create_buy_order(
                        name,
                        new_price_cents,
                        qty,
                        existing.hybrid_properties.as_ref(),
                    )
                    .await;
            }
        }

        // Fallback: atomic-style DELETE followed by POST preserving exact hybrid_properties.
        let name = existing
            .market_hash_name
            .as_deref()
            .context("Cannot replace Buy Order without market_hash_name")?;
        info!(
            order_id = %existing.id,
            skin = %name,
            new_price_cents,
            "Falling back to DELETE + POST for Buy Order update"
        );
        self.delete_buy_order(&existing.id).await?;
        sleep(Duration::from_millis(300)).await;
        self.create_buy_order(
            name,
            new_price_cents,
            qty,
            existing.hybrid_properties.as_ref(),
        )
        .await
    }

    async fn send_json_with_rate_limit<T: Serialize + ?Sized>(
        &self,
        method: Method,
        url: &str,
        body: Option<&T>,
    ) -> Result<Response> {
        for attempt in 1..=2 {
            let mut req = self.http.request(method.clone(), url);
            if let Some(payload) = body {
                req = req.json(payload);
            }
            let resp = req
                .send()
                .await
                .with_context(|| format!("CSFloat HTTP {method} request failed"))?;

            let remaining = parse_header_u64(&resp, "x-ratelimit-remaining");
            let reset_unix = parse_header_u64(&resp, "x-ratelimit-reset");
            debug!(
                method = %method,
                status = %resp.status(),
                ?remaining,
                ?reset_unix,
                "CSFloat API mutation response"
            );

            if resp.status() == StatusCode::TOO_MANY_REQUESTS && attempt == 1 {
                let wait_secs = compute_reset_wait_secs(reset_unix).unwrap_or(15);
                warn!(
                    wait_secs,
                    "CSFloat rate limit reached (429) on mutation; backing off before retry"
                );
                sleep(Duration::from_secs(wait_secs)).await;
                continue;
            }

            if !resp.status().is_success() {
                let status = resp.status();
                let err_body = resp.text().await.unwrap_or_default();
                anyhow::bail!("CSFloat API {method} {url} returned HTTP {status}: {err_body}");
            }

            return Ok(resp);
        }

        anyhow::bail!("CSFloat API {method} request exhausted retries after rate limiting")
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
