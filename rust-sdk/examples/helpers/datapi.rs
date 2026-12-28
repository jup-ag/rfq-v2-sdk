use serde::Deserialize;
use std::collections::HashMap;
use std::error::Error;
use std::time::Duration;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenPriceData {
    pub usd_price: Option<f64>,
    /// The block the price was computed at
    pub block_id: Option<u64>,
}

/// Prices by mint; a token without a reliable price is missing or empty
pub type DatapiResponse = HashMap<String, Option<TokenPriceData>>;

pub struct DatapiClient {
    client: reqwest::Client,
    host: String,
}

impl DatapiClient {
    pub fn new(url: &str) -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()?,
            host: url.to_string(),
        })
    }

    pub async fn fetch_prices(
        &self,
        token_ids: &[String],
    ) -> Result<DatapiResponse, Box<dyn Error + Send + Sync>> {
        let ids = token_ids.join(",");
        let url = format!("{}/v1/prices?ids={}", self.host, ids);

        tracing::debug!("fetching prices for tokens {:?}", token_ids);

        let response = self
            .client
            .get(&url)
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("{e:?}"))?;

        if !response.status().is_success() {
            return Err(format!("HTTP error: {}", response.status()).into());
        }

        let price_response: DatapiResponse = response.json().await.map_err(|e| format!("{e:?}"))?;
        Ok(price_response)
    }
}
