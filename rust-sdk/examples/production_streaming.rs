//! Production-ready streaming example with DatAPI price feeds and volume-based pricing
//! Also demonstrates swap streaming with transaction signing
//! Uses integer arithmetic for precise financial calculations
mod helpers;
use crate::helpers::datapi::DatapiClient;
use base64::prelude::*;
use fill_decoder::{DecodedMessage, LookupTableMap, Side};
use market_maker_client_sdk::{
    ClientConfig, MarketMakerClient, MarketMakerQuote, MarketMakerSwap, SwapMessageType, UpdateType,
};
use market_maker_client_sdk::{MarketMakerError, PriceLevel};
use solana_sdk::{
    signature::{Keypair, Signer},
    transaction::VersionedTransaction,
};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::time::{sleep, Duration};
use tracing::{error, info, warn, Level};

#[derive(Debug)]
struct SolanaTokens;

impl SolanaTokens {
    const SOL: &'static str = "So11111111111111111111111111111111111111112"; // Wrapped SOL
    const USDC: &'static str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"; // USDC
    const SPL_TOKEN: &'static str = "A3QAoKnf3jFcCfTGvEpE7KVBMZqXQJwvwt6Uc4UExkDp"; // Custom SPL Token
}

// Precision constants
const PRICE_DECIMALS: u32 = 6; // 6 decimal places for USDC price (1 USDC = 1_000_000 units)
const SOL_DECIMALS: u32 = 9; // 9 decimal places for SOL (1 SOL = 1_000_000_000 lamports)
const SPL_TOKEN_DECIMALS: u32 = 6; // 6 decimal places for the custom SPL token
const PRICE_SCALE: u64 = 10_u64.pow(PRICE_DECIMALS);
const SOL_SCALE: u64 = 10_u64.pow(SOL_DECIMALS);
const BASIS_POINTS_SCALE: u64 = 10_000; // 10,000 basis points = 100%
const PRICE_IMPROVEMENT_BP: u64 = 7; // 7 BPS improvement per side

/// Volume tiers for SOL trading with corresponding spread in basis points
/// Format: (volume_in_lamports, spread_basis_points)
/// Spreads must exceed twice the price improvement, otherwise the book is crossed
const VOLUME_TIERS: &[(u64, u64)] = &[
    (SOL_SCALE, 20),        // 1 SOL - 20 BPS spread
    (10 * SOL_SCALE, 25),   // 10 SOL - 25 BPS spread
    (100 * SOL_SCALE, 30),  // 100 SOL - 30 BPS spread
    (1000 * SOL_SCALE, 40), // 1000 SOL - 40 BPS spread
    (5000 * SOL_SCALE, 60), // 5000 SOL - 60 BPS spread
];

/// Fetch USD prices for SOL and SPL token via DatAPI, returned as integers
/// scaled by PRICE_SCALE (i.e. $1.23 => 1_230_000).
/// Returns (sol_price, spl_token_price); an error if either is missing.
async fn fetch_token_prices(
    datapi_client: &DatapiClient,
) -> Result<(u64, u64), Box<dyn std::error::Error + Send + Sync>> {
    let token_ids = vec![
        SolanaTokens::SOL.to_string(),
        SolanaTokens::SPL_TOKEN.to_string(),
    ];
    let response = datapi_client.fetch_prices(&token_ids).await?;

    let sol_price = response
        .get(SolanaTokens::SOL)
        .map(|d| (d.usd_price * PRICE_SCALE as f64).round() as u64)
        .ok_or("SOL price not found in DatAPI response")?;

    let spl_price = response
        .get(SolanaTokens::SPL_TOKEN)
        .map(|d| (d.usd_price * PRICE_SCALE as f64).round() as u64)
        .ok_or("MCT price not found in DatAPI response")?;

    Ok((sol_price, spl_price))
}

/// Convert integer price to display format
fn price_to_display(price: u64) -> String {
    let whole = price / PRICE_SCALE;
    let fractional = price % PRICE_SCALE;
    format!("{}.{:06}", whole, fractional)
}

/// Helper to load environment variable with warning if not set
fn load_env_or_default(key: &str, default: &str, warn_msg: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| {
        warn!("{}", warn_msg);
        default.to_string()
    })
}

/// Read a required environment variable
fn require_env(key: &str) -> Result<String, Box<dyn std::error::Error>> {
    std::env::var(key).map_err(|_| format!("{key} must be set").into())
}

/// Load the maker keypair from SOLANA_PRIVATE_KEY (base58)
fn load_keypair() -> Result<Keypair, Box<dyn std::error::Error>> {
    let private_key_str = require_env("SOLANA_PRIVATE_KEY")?;
    let bytes = bs58::decode(private_key_str.trim())
        .into_vec()
        .map_err(|e| format!("SOLANA_PRIVATE_KEY is not valid base58: {e}"))?;
    let keypair = Keypair::try_from(&bytes[..])
        .map_err(|e| format!("SOLANA_PRIVATE_KEY is not a valid keypair: {e}"))?;

    info!("Loaded keypair with public key: {}", keypair.pubkey());
    Ok(keypair)
}

/// The levels last sent for one pair, used to vet swap transactions before signing
#[derive(Debug, Clone)]
struct LiveBook {
    base_mint: String,
    quote_mint: String,
    base_decimals: u32,
    bids: Vec<PriceLevel>,
    asks: Vec<PriceLevel>,
}

impl LiveBook {
    fn from_quote(quote: &MarketMakerQuote) -> Self {
        let pair = &quote.token_pair;
        Self {
            base_mint: pair.base_token.address.clone(),
            quote_mint: pair.quote_token.address.clone(),
            base_decimals: pair.base_token.decimals,
            bids: quote.bid_levels.clone(),
            asks: quote.ask_levels.clone(),
        }
    }
}

/// 30 s quote expiry (builder default) plus 5 s of clock slack
const MAX_FILL_EXPIRY_SECS: u64 = 35;
/// Absorbs the server rounding our price to ticks; never taken from the transaction
const PRICE_TOLERANCE_BP: u128 = 1;
const SYSTEM_PROGRAM_ID: &str = "11111111111111111111111111111111";

/// Shared between the quote loop (writer) and the swap loop (reader)
type LiveBooks = Arc<Mutex<Vec<LiveBook>>>;

fn lock_books(books: &LiveBooks) -> std::sync::MutexGuard<'_, Vec<LiveBook>> {
    books.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Replace the live levels for a pair with the ones just sent
fn set_live_book(books: &LiveBooks, book: LiveBook) {
    let mut books = lock_books(books);
    books.retain(|b| (&b.base_mint, &b.quote_mint) != (&book.base_mint, &book.quote_mint));
    books.push(book);
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Decide whether `maker` may sign this transaction. Returns the refusal reason otherwise.
fn check_fill_policy(
    msg: &DecodedMessage,
    maker: &str,
    books: &[LiveBook],
    now: u64,
) -> Result<(), String> {
    if msg
        .instructions
        .iter()
        .any(|ix| ix.program_id == SYSTEM_PROGRAM_ID && ix.data.starts_with(&[4, 0, 0, 0]))
    {
        return Err("durable nonce transactions are not signed".to_string());
    }

    let mut fills = msg
        .instructions
        .iter()
        .filter_map(|ix| ix.fill.as_ref().map(|fill| (ix, fill)));
    let (Some((ix, (fill, _))), None) = (fills.next(), fills.next()) else {
        return Err("expected exactly one fill instruction".to_string());
    };

    if fill.params.expire_at > now.saturating_add(MAX_FILL_EXPIRY_SECS) {
        return Err(format!(
            "fill expires too far in the future: {}",
            fill.params.expire_at
        ));
    }

    let report = fill_decoder::check_fill_exclusivity(msg, maker);
    if !report.is_exclusive() {
        return Err(format!("maker is not exclusive to the fill: {report}"));
    }

    let authority = ix
        .accounts
        .iter()
        .find(|a| a.label.as_deref() == Some("fill_authority"));
    if authority.map(|a| a.pubkey.as_str()) != Some(maker) {
        return Err("fill_authority is not the maker key".to_string());
    }

    let mints = ix.fill_mints.as_ref().ok_or("fill mints not decoded")?;
    if mints.base_mint.starts_with("Lookup") || mints.quote_mint.starts_with("Lookup") {
        return Err("fill mints could not be resolved".to_string());
    }
    let book = books
        .iter()
        .find(|b| b.base_mint == mints.base_mint && b.quote_mint == mints.quote_mint)
        .ok_or_else(|| format!("not quoting {}/{}", mints.base_mint, mints.quote_mint))?;

    check_fill_levels(fill, book)?;

    let required = usize::from(msg.header.num_required_signatures);
    if !msg.account_keys.iter().take(required).any(|k| k == maker) {
        return Err("maker key is not a required signer".to_string());
    }
    Ok(())
}

/// Walk the fill's levels against our live levels on the side the taker consumes,
/// so every slice of base volume is priced against the tier of ours that would serve it.
fn check_fill_levels(
    fill: &fill_decoder::FillExactInInstruction,
    book: &LiveBook,
) -> Result<(), String> {
    const OVERFLOW: &str = "fill arithmetic overflow";
    let bp_scale = u128::from(BASIS_POINTS_SCALE);
    let base_unit = 10u128
        .checked_pow(book.base_decimals)
        .ok_or("base decimals out of range")?;
    let lot_size = u128::from(fill.params.lot_size_base);
    if lot_size == 0 {
        return Err("fill lot_size_base is zero".to_string());
    }
    if fill.params.levels.is_empty() {
        return Err("fill has no levels".to_string());
    }

    // (price in quote atoms per whole base token, base atoms left), best first for us
    let mut ours: Vec<(u128, u128)> = match fill.taker_side {
        Side::Bid => book.asks.iter(),
        Side::Ask => book.bids.iter(),
    }
    .map(|l| (u128::from(l.price), u128::from(l.volume)))
    .collect();
    ours.sort_by_key(|&(price, _)| price);
    if fill.taker_side == Side::Ask {
        ours.reverse();
    }

    let mut tier = 0;
    for level in &fill.params.levels {
        let price = u128::from(level.px_ticks)
            .checked_mul(u128::from(fill.params.tick_size_qpb))
            .and_then(|v| v.checked_mul(base_unit))
            .map(|v| v / lot_size)
            .ok_or(OVERFLOW)?;
        let mut need = u128::from(level.qty_lots) * lot_size;

        while need > 0 {
            while ours.get(tier).is_some_and(|&(_, left)| left == 0) {
                tier += 1;
            }
            let Some((our_price, left)) = ours.get_mut(tier) else {
                return Err("fill exceeds our live volume".to_string());
            };

            let fill_scaled = price.checked_mul(bp_scale).ok_or(OVERFLOW)?;
            let acceptable = match fill.taker_side {
                Side::Bid => our_price
                    .checked_mul(bp_scale - PRICE_TOLERANCE_BP)
                    .is_some_and(|floor| fill_scaled >= floor),
                Side::Ask => our_price
                    .checked_mul(bp_scale + PRICE_TOLERANCE_BP)
                    .is_some_and(|cap| fill_scaled <= cap),
            };
            if !acceptable {
                return Err(format!(
                    "fill price {price} is worse for us than our live price {our_price}"
                ));
            }

            let take = need.min(*left);
            *left -= take;
            need -= take;
        }
    }
    Ok(())
}

/// Fetch and parse address lookup tables; every table must be found
async fn fetch_lookup_tables(
    http: &reqwest::Client,
    rpc_url: &str,
    addresses: &[String],
) -> Result<LookupTableMap, Box<dyn std::error::Error + Send + Sync>> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "getMultipleAccounts",
        "params": [addresses, { "encoding": "base64" }],
    });
    // without_url: the RPC URL may carry an API key
    let resp: serde_json::Value = async {
        http.post(rpc_url)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }
    .await
    .map_err(|e: reqwest::Error| e.without_url())?;

    if let Some(err) = resp.get("error") {
        return Err(format!("RPC error: {err}").into());
    }
    let values = resp["result"]["value"]
        .as_array()
        .filter(|v| v.len() == addresses.len())
        .ok_or("unexpected getMultipleAccounts response")?;

    let mut tables = LookupTableMap::new();
    for (address, value) in addresses.iter().zip(values) {
        let data = value["data"][0]
            .as_str()
            .ok_or_else(|| format!("lookup table {address} not found"))?;
        let raw = BASE64_STANDARD.decode(data)?;
        tables.insert(
            address.clone(),
            fill_decoder::parse_lookup_table_addresses(&raw)?,
        );
    }
    Ok(tables)
}

/// Verify an unsigned transaction against our live quotes, then sign only our own slot
async fn process_and_sign_transaction(
    swap_uuid: &str,
    unsigned_tx_base64: &str,
    keypair: &Keypair,
    live_books: &LiveBooks,
    http: &reqwest::Client,
    rpc_url: &str,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    info!("Processing transaction for swap UUID: {}", swap_uuid);

    let mut decoded = fill_decoder::decode_transaction_base64(unsigned_tx_base64)?;
    let table_keys: Vec<String> = decoded
        .message
        .address_table_lookups
        .iter()
        .map(|lookup| lookup.account_key.clone())
        .collect();
    if !table_keys.is_empty() {
        let tables = fetch_lookup_tables(http, rpc_url, &table_keys).await?;
        fill_decoder::resolve_address_lookups(&mut decoded.message, &tables);
    }

    let maker = keypair.pubkey();
    check_fill_policy(
        &decoded.message,
        &maker.to_string(),
        &lock_books(live_books),
        now_secs(),
    )?;

    let mut transaction: VersionedTransaction =
        bincode::deserialize(&BASE64_STANDARD.decode(unsigned_tx_base64)?)?;
    let required = usize::from(transaction.message.header().num_required_signatures);
    let slot = transaction
        .message
        .static_account_keys()
        .get(..required)
        .and_then(|signers| signers.iter().position(|key| *key == maker))
        .ok_or("maker key is not a required signer")?;
    let signature = keypair.sign_message(&transaction.message.serialize());
    *transaction
        .signatures
        .get_mut(slot)
        .ok_or("transaction has no signature slot for the maker")? = signature;

    let signed_tx_base64 = BASE64_STANDARD.encode(bincode::serialize(&transaction)?);
    info!("Transaction verified, signed and encoded successfully");

    Ok(signed_tx_base64)
}

/// How long the swap stream may sit idle before it is considered unhealthy
const SWAP_INACTIVITY_TIMEOUT: Duration = Duration::from_secs(120);

/// Run the swap streaming loop; only ever returns an error, since the loop must not end
async fn run_swap_stream(
    mut swap_stream: market_maker_client_sdk::streaming::SwapStreamHandle,
    keypair: &Keypair,
    live_books: &LiveBooks,
    http: &reqwest::Client,
    rpc_url: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut swap_count = 0;
    let mut health_check_counter = 0;
    let mut last_ping_time = tokio::time::Instant::now();
    let ping_interval = Duration::from_secs(10);

    info!("Swap stream started with keep-alive monitoring");

    let end_reason = loop {
        // Send periodic pings to keep connection alive
        if last_ping_time.elapsed() >= ping_interval {
            let ping_message = MarketMakerSwap {
                message_type: SwapMessageType::Ping as i32,
                swap_uuid: String::default(),
                signed_transaction: String::default(),
            };

            match swap_stream.send(ping_message).await {
                Ok(_) => {
                    info!("Sent ping to server");
                    last_ping_time = tokio::time::Instant::now();
                }
                Err(e) => {
                    error!("Failed to send ping: {}", e);
                    break format!("failed to send ping: {e}");
                }
            }
        }

        // Receive updates with timeout
        match tokio::time::timeout(Duration::from_millis(100), swap_stream.receive_update()).await {
            Ok(Ok(Some(update))) => {
                health_check_counter += 1;

                // Control messages `continue` so a burst of them cannot delay a
                // queued SWAP_AVAILABLE behind the pacing sleep at the bottom.
                match SwapMessageType::try_from(update.message_type) {
                    Ok(SwapMessageType::Pong) => {
                        info!("Received pong from server");
                        continue;
                    }
                    Ok(SwapMessageType::ConnectionReady) => {
                        info!(
                            "Swap stream connection established: {}",
                            update.status_message.as_deref().unwrap_or("Ready")
                        );
                        continue;
                    }
                    Ok(SwapMessageType::Error) => {
                        error!(
                            "Swap stream error: {}",
                            update.status_message.as_deref().unwrap_or("Unknown error")
                        );
                        continue;
                    }
                    Ok(SwapMessageType::TransactionConfirmed) => {
                        info!(
                            "Transaction confirmed - UUID: {:?}, Signature: {:?}",
                            update.swap_uuid, update.transaction_signature
                        );
                        continue;
                    }
                    Ok(SwapMessageType::SwapAvailable) => {
                        let (Some(swap_uuid), Some(unsigned_tx)) =
                            (&update.swap_uuid, &update.unsigned_transaction)
                        else {
                            warn!("Received swap available message but missing swap details");
                            continue;
                        };

                        swap_count += 1;
                        info!("Swap #{}: {}", swap_count, swap_uuid);

                        match process_and_sign_transaction(
                            swap_uuid,
                            unsigned_tx,
                            keypair,
                            live_books,
                            http,
                            rpc_url,
                        )
                        .await
                        {
                            Ok(signed_tx) => {
                                let submit = MarketMakerSwap {
                                    message_type: SwapMessageType::SwapSubmit as i32,
                                    swap_uuid: swap_uuid.clone(),
                                    signed_transaction: signed_tx,
                                };
                                if let Err(e) = swap_stream.send(submit).await {
                                    error!("Failed to send signed tx: {}", e);
                                    break format!("failed to send signed tx: {e}");
                                }
                            }
                            Err(e) => error!("Refusing to sign swap {}: {}", swap_uuid, e),
                        }
                    }
                    // Client -> server only; the server should never send these.
                    Ok(kind @ (SwapMessageType::Ping | SwapMessageType::SwapSubmit)) => {
                        warn!("Unexpected inbound swap message type: {:?}", kind)
                    }
                    Err(_) => warn!("Unknown swap message_type={}", update.message_type),
                }
            }
            Ok(Ok(None)) => {
                info!("Swap stream closed by server");
                break "swap stream closed by server".to_string();
            }
            Ok(Err(e)) => {
                error!("Swap stream error: {}", e);
                break format!("swap stream error: {e}");
            }
            Err(_) => {
                // Timeout occurred, continue loop
            }
        }

        // Periodic health check
        if health_check_counter >= 10 {
            if !swap_stream.is_healthy(SWAP_INACTIVITY_TIMEOUT).await {
                warn!("Swap stream health check failed - possible connection issue");
            }
            health_check_counter = 0;
        }

        sleep(Duration::from_millis(50)).await;
    };

    info!("Swap stream completed: {} swaps processed", swap_count);

    // Display final statistics
    let final_stats = swap_stream.get_stats().await;
    info!(
        "Swap stats: {} sent, {} received, {} errors, uptime {:?}",
        final_stats.messages_sent,
        final_stats.updates_received,
        final_stats.errors_encountered,
        final_stats.connected_at.elapsed()
    );

    // Close stream
    swap_stream.close().await;

    Err(end_reason.into())
}

/// Build volume-tier levels for a given base price.
/// Returns (quote_builder, min_bid, max_ask) with all tiers added.
fn build_volume_tiers(
    mut quote_builder: market_maker_client_sdk::builders::MarketMakerQuoteBuilder,
    base_price: u64,
) -> (
    market_maker_client_sdk::builders::MarketMakerQuoteBuilder,
    u64,
    u64,
) {
    let mut min_bid_price = u64::MAX;
    let mut max_ask_price = 0u64;

    for (volume, spread_bp) in VOLUME_TIERS {
        // Apply half the spread to each side, then add price improvement
        // Improvement pushes bid UP and ask DOWN (we lose edge to be competitive)
        let half_spread = base_price.saturating_mul(*spread_bp) / (BASIS_POINTS_SCALE * 2);
        let improvement = base_price.saturating_mul(PRICE_IMPROVEMENT_BP) / BASIS_POINTS_SCALE;
        let final_bid = base_price
            .saturating_sub(half_spread)
            .saturating_add(improvement);
        let final_ask = base_price
            .saturating_add(half_spread)
            .saturating_sub(improvement);

        if final_bid >= final_ask {
            continue;
        }

        if final_bid < min_bid_price && final_bid > 0 {
            min_bid_price = final_bid;
        }
        if final_ask > max_ask_price {
            max_ask_price = final_ask;
        }

        quote_builder = quote_builder
            .bid_level(*volume, final_bid)
            .ask_level(*volume, final_ask);
    }

    (quote_builder, min_bid_price, max_ask_price)
}

/// Create the TokenPair for the custom SPL token quoted against USDC
fn spl_token_usdc_pair() -> market_maker_client_sdk::types::TokenPair {
    use market_maker_client_sdk::types::{Token, TokenPair};
    TokenPair::new(
        Token::new(
            SolanaTokens::SPL_TOKEN,
            SPL_TOKEN_DECIMALS,
            "MCT",
            "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
        ),
        Token::new(
            SolanaTokens::USDC,
            PRICE_DECIMALS,
            "USDC",
            "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
        ),
    )
}

/// Drain all pending QuoteUpdate messages from the server, logging each one verbosely.
/// This must be called between sends to prevent unconsumed responses from causing
/// gRPC flow-control back-pressure which can lead to connection drops.
async fn drain_quote_updates(
    stream: &mut market_maker_client_sdk::streaming::QuoteStreamHandle,
) -> Result<(), MarketMakerError> {
    loop {
        match stream
            .receive_update_timeout(Duration::from_millis(200))
            .await
        {
            Ok(Some(update)) => {
                log_quote_update(&update);
            }
            Ok(None) => {
                warn!("Quote stream closed by server while draining updates");
                break;
            }
            // Timeout — no more pending updates
            Err(MarketMakerError::Timeout(_)) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Log a QuoteUpdate with full detail depending on its type
fn log_quote_update(update: &market_maker_client_sdk::QuoteUpdate) {
    match UpdateType::try_from(update.update_type) {
        Ok(UpdateType::New) => info!("Server ACK: quote accepted (NEW)"),
        Ok(UpdateType::Updated) => info!("Server ACK: quote accepted (UPDATED)"),
        Ok(UpdateType::Expired) => warn!("Server: quote EXPIRED"),
        Ok(UpdateType::Rejected) => error!(
            "Server REJECTED quote — reason: {}",
            update
                .status_message
                .as_deref()
                .unwrap_or("no reason provided")
        ),
        Ok(UpdateType::Unspecified) => info!("Server heartbeat received"),
        Err(_) => warn!(
            "Unknown update_type={}, status_message={:?}",
            update.update_type, update.status_message
        ),
    }
}

/// Run the quote streaming loop — sends orderbooks for both USDC/SOL and USDC/SPL pairs
async fn run_quote_stream(
    mut stream: market_maker_client_sdk::streaming::QuoteStreamHandle,
    mut next_sequence: u64,
    maker_id: &str,
    maker_address: &str,
    datapi_client: &DatapiClient,
    live_books: &LiveBooks,
    (mut sol_price, mut spl_token_price): (u64, u64),
) -> Result<(), Box<dyn std::error::Error>> {
    let mut quote_counter = 0;
    let mut price_refresh_counter = 0;
    let price_refresh_interval = 5;

    let spl_pair = spl_token_usdc_pair();

    let end_reason = loop {
        // Refresh prices periodically from DatAPI
        if price_refresh_counter >= price_refresh_interval {
            match fetch_token_prices(datapi_client).await {
                Ok((new_sol_price, new_spl_price)) => {
                    if new_sol_price != sol_price {
                        info!(
                            "Updated SOL price: ${} -> ${}",
                            price_to_display(sol_price),
                            price_to_display(new_sol_price)
                        );
                    }
                    if new_spl_price != spl_token_price {
                        info!(
                            "Updated MCT price: ${} -> ${}",
                            price_to_display(spl_token_price),
                            price_to_display(new_spl_price)
                        );
                    }
                    sol_price = new_sol_price;
                    spl_token_price = new_spl_price;
                    price_refresh_counter = 0;
                }
                Err(e) => {
                    // Stale prices are worse than no quotes; retry on the next pass.
                    warn!(
                        "Failed to refresh prices from DatAPI, sending no quotes: {}",
                        e
                    );
                    lock_books(live_books).clear();
                    drain_quote_updates(&mut stream).await?;
                    sleep(Duration::from_secs(10)).await;
                    continue;
                }
            }
        }

        // --- Quote 1: SOL/USDC ---
        let sol_quote_builder = MarketMakerQuote::builder()
            .maker_id(maker_id)
            .sol_usdc_pair()
            .sequence_number(next_sequence)
            .expiry_time_secs(60)
            .maker_address(maker_address.to_string())
            .lot_size_base(10u64.pow(3));

        let (sol_quote_builder, sol_min_bid, sol_max_ask) =
            build_volume_tiers(sol_quote_builder, sol_price);

        let sol_quote = sol_quote_builder.build()?;
        let sol_book = LiveBook::from_quote(&sol_quote);
        match stream.send(sol_quote).await {
            Ok(_) => {
                set_live_book(live_books, sol_book);
                info!(
                    "SOL/USDC  Quote #{} sent (seq: {}) - {} levels, ${}-${}",
                    quote_counter + 1,
                    next_sequence,
                    VOLUME_TIERS.len(),
                    price_to_display(sol_min_bid),
                    price_to_display(sol_max_ask)
                );
                next_sequence += 1;
                quote_counter += 1;
            }
            Err(e) => {
                error!("Failed to send SOL/USDC quote: {}", e);
                break format!("failed to send SOL/USDC quote: {e}");
            }
        }

        // Drain server responses before sending the next orderbook to prevent
        // back-pressure from causing the gRPC stream to be dropped.
        drain_quote_updates(&mut stream).await?;

        // Small delay between orderbook sends to avoid overwhelming the server
        sleep(Duration::from_millis(100)).await;

        // --- Quote 2: SPL Token / USDC ---
        let spl_quote_builder = MarketMakerQuote::builder()
            .maker_id(maker_id)
            .token_pair(spl_pair.clone())
            .sequence_number(next_sequence)
            .expiry_time_secs(60)
            .maker_address(maker_address.to_string())
            .lot_size_base(10u64.pow(SPL_TOKEN_DECIMALS - PRICE_DECIMALS)); // 10^(base_decimals - quote_decimals)

        let (spl_quote_builder, spl_min_bid, spl_max_ask) =
            build_volume_tiers(spl_quote_builder, spl_token_price);

        let spl_quote = spl_quote_builder.build()?;
        let spl_book = LiveBook::from_quote(&spl_quote);
        match stream.send(spl_quote).await {
            Ok(_) => {
                set_live_book(live_books, spl_book);
                info!(
                    "MCT/USDC  Quote #{} sent (seq: {}) - {} levels, ${}-${}",
                    quote_counter + 1,
                    next_sequence,
                    VOLUME_TIERS.len(),
                    price_to_display(spl_min_bid),
                    price_to_display(spl_max_ask)
                );
                next_sequence += 1;
                quote_counter += 1;
            }
            Err(e) => {
                error!("Failed to send MCT/USDC quote: {}", e);
                break format!("failed to send MCT/USDC quote: {e}");
            }
        }

        // Drain server responses after the second orderbook as well
        drain_quote_updates(&mut stream).await?;

        price_refresh_counter += 1;
        sleep(Duration::from_secs(10)).await;

        // Handle any remaining incoming updates
        drain_quote_updates(&mut stream).await?;
    };

    // Drain remaining updates
    info!("Draining quote stream...");
    let drain_start = tokio::time::Instant::now();
    while drain_start.elapsed() < Duration::from_secs(3) {
        match stream
            .receive_update_timeout(Duration::from_millis(200))
            .await
        {
            Ok(Some(update)) => {
                log_quote_update(&update);
            }
            Ok(None) => break,
            Err(MarketMakerError::Timeout(_)) => continue,
            Err(_) => break,
        }
    }

    // Display final statistics
    let final_stats = stream.get_stats().await;
    info!(
        "Quote stats: {} sent, {} received, {} errors, uptime {:?}",
        final_stats.messages_sent,
        final_stats.updates_received,
        final_stats.errors_encountered,
        final_stats.connected_at.elapsed()
    );

    // Close stream
    stream.close().await;

    Err(end_reason.into())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize the default crypto provider for rustls (must match the SDK's)
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Initialize structured logging
    tracing_subscriber::fmt()
        .with_max_level(Level::INFO)
        .with_target(false)
        .init();

    info!("Production Streaming Example - RFQv2 SDK");

    // Everything below is required; fail before connecting if anything is missing
    let keypair = load_keypair()?;
    let auth_token = require_env("MM_AUTH_TOKEN")?;
    let maker_id = require_env("MM_MAKER_ID")?;
    let rpc_url = require_env("SOLANA_RPC_URL")?;
    let endpoint = require_env("RFQ_ENDPOINT")?;

    // Initialize DatAPI client for price fetching
    let datapi_url = load_env_or_default(
        "DATAPI_URL",
        "https://datapi.jup.ag",
        "DATAPI_URL not set - using default https://datapi.jup.ag",
    );
    let datapi_client = DatapiClient::new(&datapi_url)?;
    let rpc_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;

    // Fetch initial prices from DatAPI; no fallback prices
    let (sol_price, spl_token_price) = fetch_token_prices(&datapi_client)
        .await
        .map_err(|e| format!("failed to fetch initial prices from DatAPI: {e}"))?;
    info!("SOL price: ${}", price_to_display(sol_price));
    info!("MCT price: ${}", price_to_display(spl_token_price));

    info!(
        "Streaming orderbooks for: SOL/USDC (${}) and MCT/USDC (${})",
        price_to_display(sol_price),
        price_to_display(spl_token_price)
    );

    // Configure the client with production settings for HTTPS with HTTP/2 and ALPN
    info!("Connecting to RFQv2 service...");

    let config = ClientConfig::new(endpoint)
        .with_timeout(30)
        .with_auth_token(auth_token);

    let mut client = match MarketMakerClient::connect_with_config(config).await {
        Ok(client) => {
            info!("Connected successfully");
            client
        }
        Err(e) => {
            error!("Connection failed: {}", e);
            return Err(e.into());
        }
    };

    // Start streaming with sequence synchronization
    // Note: maker_id is still passed for sequence tracking
    // auth_token is now configured in ClientConfig
    info!("Starting quote streaming for maker: {}...", maker_id);
    let (stream, next_sequence) = match client
        .start_streaming_with_sync(
            maker_id.clone(),
            client.config().auth_token.clone().unwrap_or_default(),
        )
        .await
    {
        Ok((stream, seq)) => {
            info!("Quote streaming started (sequence: {})", seq);
            (stream, seq)
        }
        Err(e) => {
            error!("Failed to start streaming: {}", e);
            return Err(e.into());
        }
    };

    // Without the swap stream nobody signs fills, so failing to start it is fatal
    let swap_stream = client.start_swap_streaming().await?;

    let live_books: LiveBooks = Arc::default();
    let maker_address = keypair.pubkey().to_string();

    // Run both loops together; each only ever ends with an error
    let result = tokio::select! {
        r = run_quote_stream(
            stream,
            next_sequence,
            &maker_id,
            &maker_address,
            &datapi_client,
            &live_books,
            (sol_price, spl_token_price),
        ) => r,
        r = run_swap_stream(swap_stream, &keypair, &live_books, &rpc_http, &rpc_url) => {
            r.map_err(|e| e as Box<dyn std::error::Error>)
        }
    };
    result?;

    Err("a stream loop ended unexpectedly".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real mainnet fill from fill-decoder's tests: the taker sells 4 lots (4 MCT) at
    // 199_990 ticks (tick 1, lot 1_000_000, base decimals 6). Maker 917Y... signs in slot 1;
    // the quote mint is `LookupReadonly[1]`, i.e. entry 40 of the lookup table below.
    const FILL_TX_BASE64: &str = "AlPlBOM0/PJtMdGe0Umk2ZL+l83VLIZlnto+clZr77+LZpMHjFOMhyn8d9paVwW2MUB5yfiVF9rQoqDX+HdVZgQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAIBBQuWmpufqjVYZfnyuFyDIYJfGWS2mAfjxKCUSfgP6ocw/3bk5le5izsp4223iXZnE4grlusUmzXQL4KHUihpkIa4FRxK4rsywvjpGrtIXvcwlTqIfhWBjuSSKYumfXogybHMphZItU08AEZ6ahGHYgLn6pzxnUhwhDZJYTR1tfeVfdtjecj/osn4Wsppt6OzLN+qBRRBwfnZU+16g1g0LNZ01wzdbD2DjJmsVeUGo84syt1HfCXTCpDzC/xmIqVkziGGVoqJoXHQv3NrqnA8ud4Fpk5exDk5GSvBfPxu23BzewMGRm/lIRcy/+ytunLDm+e8jOW7xfcSayxDmzpAAAAACeTUjwGeOKmNaN8QhVjkQuAyPqrOdqWbR2vIsdN/sy4EedVb8jHAbu50xW7OaBUH/bGy3qP0jlECsc2iVrwTjwan1RcYe9FmNdrUBFX9wsDBJMaPIVZ1pdu6y18IAAAASNIEZ4DY6P0pwzwN89l81A/PZUIvzSKvmhMEoq6GJccDBwAFAjrVAAAHAAkDQCsAAAAAAAAJFwACAwYMDg4JCwkIAAECAwQFBgwODgoNWLtk+swxxK8UAAk9AAAAAADYNAwAAAAAADIAAAAAAAEAAAB4ASwAAACVbp1pAAAAAAEAAAAAAAAAQEIPAAAAAAABAAAANg0DAAAAAADoAwAAAAAAABAnAAEBKb+VBypPvwTfcXWT5zi8zCEnKBXCRxqA2fn1VbDUhCUABAAoAhQ=";
    const MAKER: &str = "917Yp1mesMs14d32kDwH4uNocdhuB67QzzaYKezkjy4B";
    const LOOKUP_TABLE: &str = "3oy9ojnsDzqmMNi87Gs7Hn5v3MPVqnWjG9k8BmzKR7yW";

    fn decoded_fill_tx() -> DecodedMessage {
        let mut message = fill_decoder::decode_transaction_base64(FILL_TX_BASE64)
            .unwrap()
            .message;
        let mut table = vec![SolanaTokens::SPL_TOKEN.to_string(); 41];
        table[40] = SolanaTokens::USDC.to_string();
        let tables = LookupTableMap::from([(LOOKUP_TABLE.to_string(), table)]);
        fill_decoder::resolve_address_lookups(&mut message, &tables);
        message
    }

    // After every fixture expiry, so the real transactions are not "too far in the future".
    const NOW: u64 = 1_800_000_000;
    const FILL_LOTS_IN_ATOMS: u64 = 1_000_000_000; // 1000 lots of 1_000_000 atoms

    /// Same (volume, price) levels on both sides, best first
    fn book(levels: &[(u64, u64)]) -> Vec<LiveBook> {
        let levels: Vec<PriceLevel> = levels.iter().map(|&(v, p)| PriceLevel::new(v, p)).collect();
        vec![LiveBook {
            base_mint: SolanaTokens::SPL_TOKEN.to_string(),
            quote_mint: SolanaTokens::USDC.to_string(),
            base_decimals: SPL_TOKEN_DECIMALS,
            bids: levels.clone(),
            asks: levels,
        }]
    }

    fn check(msg: &DecodedMessage, books: &[LiveBook]) -> Result<(), String> {
        check_fill_policy(msg, MAKER, books, NOW)
    }

    fn fill_mut(msg: &mut DecodedMessage) -> &mut fill_decoder::FillExactInInstruction {
        &mut msg
            .instructions
            .iter_mut()
            .find_map(|ix| ix.fill.as_mut())
            .unwrap()
            .0
    }

    #[test]
    fn signs_fill_matching_live_levels() {
        let result = check(&decoded_fill_tx(), &book(&[(FILL_LOTS_IN_ATOMS, 199_990)]));
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn signs_taker_bid_fill_matching_live_asks() {
        let mut msg = decoded_fill_tx();
        fill_mut(&mut msg).taker_side = Side::Bid;
        let result = check(&msg, &book(&[(FILL_LOTS_IN_ATOMS, 199_990)]));
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn refuses_fill_when_live_prices_are_better_for_us() {
        let result = check(&decoded_fill_tx(), &book(&[(FILL_LOTS_IN_ATOMS, 150_000)]));
        assert!(result.unwrap_err().contains("price"));
    }

    #[test]
    fn refuses_fill_at_best_price_that_is_larger_than_the_first_tier() {
        // The first tier alone would pass; the rest of the fill reaches a deeper, worse tier.
        let live = book(&[(100_000_000, 199_990), (10_000_000_000, 100_000)]);
        let result = check(&decoded_fill_tx(), &live);
        assert!(result.unwrap_err().contains("price"));
    }

    #[test]
    fn refuses_fill_larger_than_live_volume() {
        let result = check(
            &decoded_fill_tx(),
            &book(&[(FILL_LOTS_IN_ATOMS - 1, 199_990)]),
        );
        assert!(result.unwrap_err().contains("volume"));
    }

    #[test]
    fn refuses_fill_without_levels() {
        let mut msg = decoded_fill_tx();
        fill_mut(&mut msg).params.levels.clear();
        let result = check(&msg, &book(&[(FILL_LOTS_IN_ATOMS, 199_990)]));
        assert!(result.unwrap_err().contains("levels"));
    }

    #[test]
    fn refuses_huge_tick_size_that_halves_our_price() {
        let mut msg = decoded_fill_tx();
        let fill = fill_mut(&mut msg);
        fill.taker_side = Side::Bid;
        fill.params.tick_size_qpb = 100_000;
        for level in &mut fill.params.levels {
            level.px_ticks = 1;
        }
        let result = check(&msg, &book(&[(FILL_LOTS_IN_ATOMS, 199_990)]));
        assert!(result.unwrap_err().contains("price"));
    }

    #[test]
    fn refuses_fill_that_expires_too_far_in_the_future() {
        let mut msg = decoded_fill_tx();
        fill_mut(&mut msg).params.expire_at = NOW + MAX_FILL_EXPIRY_SECS + 1;
        let live = book(&[(FILL_LOTS_IN_ATOMS, 199_990)]);
        assert!(check(&msg, &live).unwrap_err().contains("expire"));

        fill_mut(&mut msg).params.expire_at = NOW + MAX_FILL_EXPIRY_SECS;
        assert_eq!(check(&msg, &live), Ok(()));
    }

    #[test]
    fn refuses_durable_nonce_transaction() {
        let mut msg = decoded_fill_tx();
        let mut advance_nonce = msg.instructions[0].clone();
        advance_nonce.program_id = SYSTEM_PROGRAM_ID.to_string();
        advance_nonce.data = vec![4, 0, 0, 0];
        msg.instructions.insert(0, advance_nonce);
        let result = check(&msg, &book(&[(FILL_LOTS_IN_ATOMS, 199_990)]));
        assert!(result.unwrap_err().contains("nonce"));
    }

    #[test]
    fn refuses_fill_for_a_different_maker_key() {
        let other = Keypair::new().pubkey().to_string();
        let live = book(&[(FILL_LOTS_IN_ATOMS, 199_990)]);
        let result = check_fill_policy(&decoded_fill_tx(), &other, &live, NOW);
        assert!(result.unwrap_err().contains("exclusive"));
    }

    #[test]
    fn refuses_fill_with_unresolved_mints() {
        let message = fill_decoder::decode_transaction_base64(FILL_TX_BASE64)
            .unwrap()
            .message;
        let result = check(&message, &book(&[(FILL_LOTS_IN_ATOMS, 199_990)]));
        assert!(result.unwrap_err().contains("resolved"));
    }

    #[test]
    fn volume_tiers_never_cross_the_book() {
        let builder = MarketMakerQuote::builder()
            .maker_id("maker")
            .sol_usdc_pair()
            .sequence_number(1)
            .maker_address("addr".to_string())
            .lot_size_base(1000);
        let mid = 150 * PRICE_SCALE;

        let (builder, min_bid, max_ask) = build_volume_tiers(builder, mid);
        let quote = builder.build().unwrap();

        assert_eq!(quote.bid_levels.len(), VOLUME_TIERS.len());
        for (bid, ask) in quote.bid_levels.iter().zip(&quote.ask_levels) {
            assert!(bid.price < ask.price, "crossed: {bid:?} vs {ask:?}");
        }
        assert!(min_bid < max_ask);
    }
}
