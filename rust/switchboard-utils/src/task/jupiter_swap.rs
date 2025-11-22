use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use crate::utils::handle_reqwest_err;
use reqwest;
use rust_decimal::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use switchboard_common::error::SbError;

fn deserialize_u64_from_string<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    s.parse::<u64>().map_err(serde::de::Error::custom)
}

#[derive(Serialize, Deserialize, Default, PartialEq, Clone, Debug)]
pub enum SwapMode {
    #[default]
    ExactIn,
    ExactOut,
}
impl FromStr for SwapMode {
    type Err = SbError;

    fn from_str(s: &str) -> Result<Self, SbError> {
        match s {
            "ExactIn" => Ok(Self::ExactIn),
            "ExactOut" => Ok(Self::ExactOut),
            _ => Err(SbError::CustomMessage(format!(
                "Failed to parse SwapMode enum ({})",
                s
            ))),
        }
    }
}
impl std::fmt::Display for SwapMode {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match *self {
            Self::ExactIn => write!(f, "ExactIn"),
            Self::ExactOut => write!(f, "ExactOut"),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JupiterSwapQuoteResponse {
    pub input_mint: String,
    #[serde(deserialize_with = "deserialize_u64_from_string")]
    pub in_amount: u64,
    pub output_mint: String,
    #[serde(deserialize_with = "deserialize_u64_from_string")]
    pub out_amount: u64,
    #[serde(deserialize_with = "deserialize_u64_from_string")]
    pub other_amount_threshold: u64,
    pub swap_mode: SwapMode,

    pub slippage_bps: u64,
    pub platform_fee: Option<u64>,

    pub price_impact_pct: Option<String>,
    pub context_slot: Option<u64>,
    pub time_taken: Option<f64>,
    // pub route_plan: Vec<JupiterRoutePlan>,
}

pub struct JupiterSwapClient {
    pub api_key: String,
}

pub struct TokenInput {
    pub address: String,
    pub decimals: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JupiterTokenMetadata {
    pub address: String,
    pub decimals: u32,
}

fn parse_decimals(value: &Value) -> Option<u32> {
    if let Some(u) = value.as_u64() {
        return Some(u as u32);
    }
    if let Some(s) = value.as_str() {
        if let Ok(u) = s.parse::<u32>() {
            return Some(u);
        }
    }
    None
}

fn collect_token_metadata(
    value: &Value,
    key_hint: Option<&str>,
    address_hint: Option<String>,
    targets: &HashSet<String>,
    found: &mut HashMap<String, u32>,
) {
    match value {
        Value::Array(arr) => {
            for v in arr {
                collect_token_metadata(v, None, address_hint.clone(), targets, found);
                if found.len() == targets.len() {
                    return;
                }
            }
        }
        Value::Object(map) => {
            let mut current_address = map
                .get("address")
                .and_then(|a| a.as_str())
                .map(|s| s.to_string())
                .or_else(|| map.get("mint").and_then(|a| a.as_str()).map(|s| s.to_string()))
                .or_else(|| key_hint.map(|k| k.to_string()))
                .or(address_hint.clone());
            if let Some(addr) = current_address.clone() {
                if targets.contains(&addr) {
                    if let Some(dec) = map
                        .get("decimals")
                        .and_then(|d| parse_decimals(d))
                    {
                        found.insert(addr, dec);
                    }
                }
            }

            for (k, v) in map {
                let key_as_addr = k.to_string();
                let mut next_address_hint = current_address.clone();
                if next_address_hint.is_none() && targets.contains(&key_as_addr) {
                    next_address_hint = Some(key_as_addr.clone());
                }
                if targets.contains(&key_as_addr) {
                    if let Some(dec) = v.get("decimals").and_then(|d| parse_decimals(d)) {
                        found.insert(key_as_addr.clone(), dec);
                    }
                }
                collect_token_metadata(
                    v,
                    Some(k.as_str()),
                    next_address_hint,
                    targets,
                    found,
                );
                if found.len() == targets.len() {
                    return;
                }
            }
        }
        _ => {}
    }
}

impl JupiterSwapClient {
    pub fn new(api_key: Option<String>) -> Self {
        let mut jupiter_api_key = api_key.unwrap_or(String::new());

        if jupiter_api_key.is_empty() {
            let jupiter_api_key_env =
                std::env::var("JUPITER_SWAP_API_KEY").unwrap_or(String::new());
            if !jupiter_api_key_env.is_empty() {
                jupiter_api_key = jupiter_api_key_env;
            }
        }
        Self {
            api_key: jupiter_api_key,
        }
    }

    fn get_swap_url(&self) -> String {
        std::env::var("JUPITER_SWAP_URL")
            .unwrap_or("https://lite-api.jup.ag/swap/v1".to_string())
    }

    fn get_tokens_url(&self) -> String {
        std::env::var("JUPITER_TOKENS_URL")
            .unwrap_or("https://lite-api.jup.ag/tokens/v2/tag?query=verified".to_string())
    }

    pub fn get_url(
        &self,
        in_token_address: &str,
        out_token_address: &str,
        amount: &str,
        slippage_bps: Option<f64>,
    ) -> String {
        let base_url = self.get_swap_url();
        let base_with_path = if base_url.ends_with("/quote") {
            base_url
        } else {
            format!("{}/quote", base_url)
        };
        let mut url = format!(
            "{base_url}?inputMint={}&outputMint={}&amount={}&slippageBps={}&onlyDirectRoutes=false",
            in_token_address,
            out_token_address,
            amount,
            slippage_bps.unwrap_or(100.0),
            base_url = base_with_path
        );
        let jupiter_api_key = std::env::var("JUPITER_SWAP_API_KEY").unwrap_or(String::new());
        if !jupiter_api_key.is_empty() {
            url = format!("{}&token={}", url, jupiter_api_key);
        }
        url
    }

    async fn fetch_token_metadata_map_with_url(
        &self,
        url: &str,
        mint_addresses: &[String],
    ) -> Result<HashMap<String, JupiterTokenMetadata>, SbError> {
        let response = reqwest::get(url)
            .await
            .map_err(handle_reqwest_err)?
            .error_for_status()
            .map_err(handle_reqwest_err)?;

        if response.status() != 200 {
            return Err(SbError::CustomMessage(format!(
                "Jupiter Swap API returned status code {} when fetching tokens",
                response.status()
            )));
        }

        let text = response.text().await.map_err(handle_reqwest_err)?;

        let value: Value = serde_json::from_str(&text).map_err(|e| SbError::CustomError {
            message: "Failed to deserialize Jupiter token metadata".to_string(),
            source: std::sync::Arc::new(e),
        })?;

        let targets: HashSet<String> = mint_addresses.iter().cloned().collect();
        let mut found_decimals: HashMap<String, u32> = HashMap::new();
        collect_token_metadata(&value, None, None, &targets, &mut found_decimals);

        let mut token_map = HashMap::new();
        for (address, decimals) in found_decimals {
            token_map.insert(
                address.clone(),
                JupiterTokenMetadata {
                    address,
                    decimals,
                },
            );
        }
        Ok(token_map)
    }

    async fn fetch_token_metadata_map(
        &self,
        mint_addresses: &[String],
    ) -> Result<HashMap<String, JupiterTokenMetadata>, SbError> {
        let primary_url = self.get_tokens_url();
        self.fetch_token_metadata_map_with_url(&primary_url, mint_addresses)
            .await
    }

    fn known_decimals(mint: &str) -> Option<u32> {
        match mint {
            "So11111111111111111111111111111111111111112" => Some(9), // SOL
            "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v" => Some(6), // USDC
            "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB" => Some(6), // USDT
            _ => None,
        }
    }

    async fn get_token_decimals(
        &self,
        mint_addresses: &[String],
    ) -> Result<HashMap<String, u32>, SbError> {
        let token_map = self.fetch_token_metadata_map(mint_addresses).await?;

        let mut decimals_map: HashMap<String, u32> = HashMap::new();
        for mint in mint_addresses {
            if let Some(dec) = Self::known_decimals(mint) {
                decimals_map.insert(mint.clone(), dec);
                continue;
            }

            if let Some(token) = token_map.get(mint) {
                decimals_map.insert(mint.clone(), token.decimals);
                continue;
            }

            return Err(SbError::CustomMessage(format!(
                "Failed to find token decimals for mint {}",
                mint
            )));
        }

        Ok(decimals_map)
    }

    pub async fn get_quote(
        &self,
        in_token: &TokenInput,
        out_token: &TokenInput,
        amount: &str,
        slippage_bps: Option<f64>,
    ) -> Result<JupiterSwapQuoteResponse, SbError> {
        let in_token_address = in_token.address.clone();
        let out_token_address = out_token.address.clone();

        let url = self.get_url(&in_token_address, &out_token_address, amount, slippage_bps);

        let response = reqwest::get(url)
            .await
            .map_err(handle_reqwest_err)?
            .error_for_status()
            .map_err(handle_reqwest_err)?;

        if response.status() != 200 {
            return Err(SbError::CustomMessage(format!(
                "Jupiter Swap API returned status code {}",
                response.status()
            )));
        }

        // Get the response text as a string
        let text = response.text().await.map_err(handle_reqwest_err)?;

        let response: JupiterSwapQuoteResponse =
            serde_json::from_str(&text).map_err(|e| SbError::CustomError {
                message: "Failed to deserialize Jupiter quote response".to_string(),
                source: std::sync::Arc::new(e),
            })?;

        Ok(response)
    }
}

pub async fn jupiter_swap_task(
    in_token_address: &str,
    out_token_address: &str,
    amount: &str,
    slippage_bps: Option<f64>,
) -> Result<Value, SbError> {
    let jupiter = JupiterSwapClient::new(None);

    let mint_addresses = vec![in_token_address.to_string(), out_token_address.to_string()];

    let decimals_map = jupiter.get_token_decimals(&mint_addresses).await;
    let (quote, out_decimals) = match decimals_map {
        Ok(map) => {
            let in_decimals = *map
                .get(in_token_address)
                .ok_or_else(|| SbError::CustomMessage("Missing input token decimals".to_string()))?;
            let out_decimals = *map.get(out_token_address).ok_or_else(|| {
                SbError::CustomMessage("Missing output token decimals".to_string())
            })?;

            let normalized_in_amount = convert_amount_to_base_units(amount, in_decimals)?;

            let quote = jupiter
                .get_quote(
                    &TokenInput {
                        address: in_token_address.to_string(),
                        decimals: in_decimals,
                    },
                    &TokenInput {
                        address: out_token_address.to_string(),
                        decimals: out_decimals,
                    },
                    &normalized_in_amount.to_string(),
                    slippage_bps,
                )
                .await?;

            (quote, out_decimals)
        }
        Err(_) => {
            // Fallback to legacy behavior: assume 9 decimals, send raw amount, and do not normalize output
            let quote = jupiter
                .get_quote(
                    &TokenInput {
                        address: in_token_address.to_string(),
                        decimals: 9,
                    },
                    &TokenInput {
                        address: out_token_address.to_string(),
                        decimals: 9,
                    },
                    amount,
                    slippage_bps,
                )
                .await?;
            (quote, 0)
        }
    };

    let result: f64 = normalize_and_convert_to_f64(quote.out_amount, out_decimals);
    let serde_number = Number::from_f64(result).unwrap();

    Ok(Value::Number(serde_number))
}

fn convert_amount_to_base_units(amount: &str, decimals: u32) -> Result<u64, SbError> {
    let amount_decimal = Decimal::from_str(amount).map_err(|e| SbError::CustomError {
        message: format!("Failed to parse amount ({})", amount),
        source: std::sync::Arc::new(e),
    })?;

    let multiplier =
        Decimal::from_u128(10u128.pow(decimals)).ok_or_else(|| SbError::CustomMessage(format!(
            "Failed to compute multiplier for decimals {}",
            decimals
        )))?;

    let scaled_amount = amount_decimal
        .checked_mul(multiplier)
        .ok_or_else(|| SbError::CustomMessage("Failed to scale amount".to_string()))?;

    if !scaled_amount.fract().is_zero() {
        return Err(SbError::CustomMessage(format!(
            "Amount {} has more precision than supported decimals {}",
            amount, decimals
        )));
    }

    scaled_amount
        .to_u64()
        .ok_or_else(|| SbError::CustomMessage("Scaled amount is too large".to_string()))
}

fn normalize_and_convert_to_f64(value: u64, decimal_places: u32) -> f64 {
    let divisor = 10u64.pow(decimal_places) as f64;
    (value as f64) / divisor
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
    const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

    #[tokio::test]
    async fn test_jupiter_swap_task_normalizes_amounts() {
        let result = jupiter_swap_task(SOL_MINT, USDC_MINT, "0.5", Some(100.0))
            .await
            .unwrap();

        assert!(result.as_f64().unwrap() > 0.0);
    }

    #[test]
    fn test_convert_amount_to_base_units_rejects_extra_precision() {
        let result = convert_amount_to_base_units("0.000000001", 8);
        assert!(result.is_err());
    }
}
