use reqwest::Client;
use serde::Deserialize;
use std::time::Duration;
use tracing::{info, warn};

const AWESOME_API_USD_BRL: &str = "https://economia.awesomeapi.com.br/json/last/USD-BRL";

#[derive(Debug, Deserialize)]
struct AwesomeApiResponse {
    #[serde(rename = "USDBRL")]
    usd_brl: AwesomeQuote,
}

#[derive(Debug, Deserialize)]
struct AwesomeQuote {
    bid: String,
}

/// Fetches the current USD/BRL exchange rate, falling back cleanly if the FX endpoint is unavailable.
pub async fn fetch_usd_brl_rate(fallback: f64) -> f64 {
    let client = match Client::builder().timeout(Duration::from_secs(8)).build() {
        Ok(c) => c,
        Err(_) => return fallback,
    };

    match client.get(AWESOME_API_USD_BRL).send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<AwesomeApiResponse>().await {
            Ok(parsed) => match parsed.usd_brl.bid.parse::<f64>() {
                Ok(rate) if rate > 1.0 && rate < 20.0 => {
                    info!(usd_brl = rate, "Live USD/BRL rate fetched (AwesomeAPI)");
                    rate
                }
                _ => {
                    warn!(fallback, "Unexpected USD/BRL quote value; using fallback");
                    fallback
                }
            },
            Err(err) => {
                warn!(%err, fallback, "Failed to parse USD/BRL response; using fallback");
                fallback
            }
        },
        Ok(resp) => {
            warn!(status = %resp.status(), fallback, "FX API returned non-200; using fallback");
            fallback
        }
        Err(err) => {
            warn!(%err, fallback, "FX API unreachable; using fallback");
            fallback
        }
    }
}
