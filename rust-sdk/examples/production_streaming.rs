//! Production-ready streaming example with DatAPI price feeds and volume-based pricing
//! Also demonstrates swap streaming with transaction signing
//! Uses integer arithmetic for precise financial calculations
mod helpers;
use crate::helpers::datapi::{DatapiClient, DatapiResponse};
use base64::prelude::*;
use fill_decoder::{DecodedMessage, LookupTableMap, Side};
use market_maker_client_sdk::{
    ClientConfig, MarketMakerClient, MarketMakerQuote, MarketMakerSwap, SwapMessageType, UpdateType,
};
use market_maker_client_sdk::{MarketMakerError, PriceLevel, Token, TokenPair};
use solana_sdk::{
    signature::{Keypair, Signer},
    transaction::VersionedTransaction,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::task::JoinSet;
use tokio::time::{sleep, Duration, Instant};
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
/// Spreads must exceed twice the sum of price improvement and price tolerance (here 16 BPS),
/// otherwise a customer can buy from us and sell back to us at a profit
const VOLUME_TIERS: &[(u64, u64)] = &[
    (SOL_SCALE, 20),        // 1 SOL - 20 BPS spread
    (10 * SOL_SCALE, 25),   // 10 SOL - 25 BPS spread
    (100 * SOL_SCALE, 30),  // 100 SOL - 30 BPS spread
    (1000 * SOL_SCALE, 40), // 1000 SOL - 40 BPS spread
    (5000 * SOL_SCALE, 60), // 5000 SOL - 60 BPS spread
];

/// USDC prices by mint, scaled by PRICE_SCALE (i.e. 1.23 USDC => 1_230_000)
type Prices = HashMap<String, u64>;

/// A price that moved further than this since the last good one is not quoted
const MAX_PRICE_JUMP_PERCENT: u128 = 10;

/// Fetch the prices of all our tokens via DatAPI, see `usdc_prices`
async fn fetch_token_prices(
    datapi_client: &DatapiClient,
    last_block: u64,
) -> Result<(u64, Prices), Box<dyn std::error::Error + Send + Sync>> {
    let token_ids = vec![
        SolanaTokens::SOL.to_string(),
        SolanaTokens::SPL_TOKEN.to_string(),
        SolanaTokens::USDC.to_string(),
    ];
    let response = datapi_client.fetch_prices(&token_ids).await?;
    Ok(usdc_prices(&response, last_block)?)
}

/// The block of a DatAPI response and its prices, without the tokens that have none.
/// An error if it is not newer than `last_block`.
fn usdc_prices(response: &DatapiResponse, last_block: u64) -> Result<(u64, Prices), String> {
    let data = |mint: &str| response.get(mint)?.as_ref();
    let usd = |mint: &str| data(mint)?.usd_price.filter(|usd| *usd > 0.0);

    // SOL trades all the time, so its block tells whether the feed still moves.
    // shortcut: no other block is checked, do so before you quote a token that trades rarely
    let block = data(SolanaTokens::SOL)
        .and_then(|sol| sol.block_id)
        .ok_or("SOL price not found in DatAPI response")?;
    if block <= last_block {
        return Err(format!("the feed has not moved since block {last_block}"));
    }

    // DatAPI gives dollars and we quote in USDC, which is not always worth a dollar
    let usdc = usd(SolanaTokens::USDC).ok_or("USDC price not found in DatAPI response")?;
    let prices = response
        .keys()
        .filter_map(|mint| {
            let price = (usd(mint)? / usdc * PRICE_SCALE as f64).round() as u64;
            (price > 0).then(|| (mint.clone(), price))
        })
        .collect();
    Ok((block, prices))
}

/// The price to quote, or why the pair must not be quoted now
fn quotable_price(price: Option<&u64>, last: Option<&u64>) -> Result<u64, String> {
    let price = *price.ok_or("no price")?;
    let last = *last.unwrap_or(&price);
    if u128::from(price.abs_diff(last)) * 100 > u128::from(last) * MAX_PRICE_JUMP_PERCENT {
        return Err(format!(
            "price jumped from ${} to ${}, restart to accept it",
            price_to_display(last),
            price_to_display(price)
        ));
    }
    Ok(price)
}

/// Convert integer price to display format
fn price_to_display(price: u64) -> String {
    let whole = price / PRICE_SCALE;
    let fractional = price % PRICE_SCALE;
    format!("{}.{:06}", whole, fractional)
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
    sent_at: u64,
    /// Base atoms signed since the quote was sent: [taker buys, taker sells]
    signed: [u128; 2],
    /// The quote before: a customer may still be signing a swap that was built on it
    previous: Option<Box<LiveBook>>,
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
            sent_at: now_secs(),
            signed: [0; 2],
            previous: None,
        }
    }
}

/// How long our quotes are valid, and so the oldest quote we sign a swap on
const QUOTE_EXPIRY_SECS: u64 = 30;
/// Our quote expiry plus 5 s of clock slack
const MAX_FILL_EXPIRY_SECS: u64 = QUOTE_EXPIRY_SECS + 5;
/// Absorbs the server rounding our price to ticks; never taken from the transaction
const PRICE_TOLERANCE_BP: u128 = 1;
const SYSTEM_PROGRAM_ID: &str = "11111111111111111111111111111111";

/// Shared between the quote loop, which replaces the books, and the swap loop, which counts what
/// it signs
type LiveBooks = Arc<Mutex<Vec<LiveBook>>>;

fn lock_books(books: &LiveBooks) -> std::sync::MutexGuard<'_, Vec<LiveBook>> {
    books.lock().unwrap_or_else(PoisonError::into_inner)
}

/// True if the ask stays above the bid even when we sign both at the edge of the tolerance
fn is_apart(bid: &PriceLevel, ask: &PriceLevel) -> bool {
    let bp_scale = u128::from(BASIS_POINTS_SCALE);
    u128::from(bid.price) * (bp_scale + PRICE_TOLERANCE_BP)
        < u128::from(ask.price) * (bp_scale - PRICE_TOLERANCE_BP)
}

/// Replace the live levels for a pair with the ones just sent, and remember the ones before
fn set_live_book(books: &LiveBooks, book: LiveBook) {
    let mut books = lock_books(books);
    let previous = books
        .iter()
        .position(|b| (&b.base_mint, &b.quote_mint) == (&book.base_mint, &book.quote_mint))
        .map(|i| {
            let mut last = LiveBook {
                previous: None,
                ..books.swap_remove(i)
            };
            // Who buys on one quote and sells on the other would win at our cost
            last.asks
                .retain(|old| book.bids.iter().all(|new| is_apart(new, old)));
            last.bids
                .retain(|old| book.asks.iter().all(|new| is_apart(old, new)));
            Box::new(last)
        });
    books.push(LiveBook { previous, ..book });
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Decide whether `maker` may sign this transaction, and count its volume against our quote.
/// Returns the refusal reason otherwise.
fn check_fill_policy(
    msg: &DecodedMessage,
    maker: &str,
    books: &mut [LiveBook],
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
    let (Some((ix, (fill, analysis))), None) = (fills.next(), fills.next()) else {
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
        .iter_mut()
        .find(|b| b.base_mint == mints.base_mint && b.quote_mint == mints.quote_mint)
        .ok_or_else(|| format!("not quoting {}/{}", mints.base_mint, mints.quote_mint))?;

    // A quote from the future is expired too: our clock was set back, so its age is unknown
    let expired =
        |quote: &LiveBook| !(quote.sent_at..=quote.sent_at + QUOTE_EXPIRY_SECS).contains(&now);
    if expired(book) {
        return Err("our last quote has expired".to_string());
    }

    // The first signer pays the transaction fee, and that must not be us
    let required = usize::from(msg.header.num_required_signatures);
    let mut signers = msg.account_keys.iter().take(required);
    if signers.next().is_some_and(|payer| payer == maker) {
        return Err("maker key is the fee payer".to_string());
    }
    if !signers.any(|k| k == maker) {
        return Err("maker key is not a required signer".to_string());
    }

    let take_from = |quote: &mut LiveBook| {
        check_fill_levels(fill, quote)?;
        count_fill_volume(fill, analysis, quote)
    };
    // The quote before comes first: its volume is of use only while customers still sign on it
    let before = book.previous.as_deref_mut().filter(|quote| !expired(quote));
    if before.is_some_and(|quote| take_from(quote).is_ok()) {
        return Ok(());
    }
    take_from(book)
}

/// Count the fill against the volume of our quote, so that no quote is sold more than once
fn count_fill_volume(
    fill: &fill_decoder::FillExactInInstruction,
    analysis: &fill_decoder::FillAnalysis,
    book: &mut LiveBook,
) -> Result<(), String> {
    let ours = match fill.taker_side {
        Side::Bid => &book.asks,
        Side::Ask => &book.bids,
    };
    let quoted: u128 = ours.iter().map(|l| u128::from(l.volume)).sum();
    let mut lots = u128::from(analysis.total_lots_filled);
    if lots == 0 {
        // shortcut: the transaction does not tell the size of the trade, so count every level it
        // lists, often our whole side. If you get many such swaps, give them their own counter
        let listed = &fill.params.levels;
        lots = listed.iter().map(|l| u128::from(l.qty_lots)).sum();
    }
    let signed = &mut book.signed[fill.taker_side as usize];
    let total = *signed + lots * u128::from(fill.params.lot_size_base);
    if total > quoted {
        return Err("our quoted volume is used up".to_string());
    }
    *signed = total;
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
            .ok_or(OVERFLOW)?; // still times lot_size: dividing would round in the taker's favour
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
                    .checked_mul((bp_scale - PRICE_TOLERANCE_BP) * lot_size)
                    .is_some_and(|floor| fill_scaled >= floor),
                Side::Ask => our_price
                    .checked_mul((bp_scale + PRICE_TOLERANCE_BP) * lot_size)
                    .is_some_and(|cap| fill_scaled <= cap),
            };
            if !acceptable {
                return Err(format!(
                    "fill price {} is worse for us than our live price {our_price}",
                    price / lot_size
                ));
            }

            let take = need.min(*left);
            *left -= take;
            need -= take;
        }
    }
    Ok(())
}

/// How long a failed RPC request is repeated; Jupiter wants a swap back within 10 s
const RPC_RETRY_TIME: Duration = Duration::from_secs(4);
/// A request without an answer must leave time for another one
const RPC_REQUEST_TIME: Duration = Duration::from_secs(2);

/// Ask the RPC for these accounts; the answer has one entry for each address
async fn get_accounts(
    http: &reqwest::Client,
    rpc_url: &str,
    addresses: &[String],
) -> Result<Vec<serde_json::Value>, Box<dyn std::error::Error + Send + Sync>> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "getMultipleAccounts",
        "params": [addresses, { "encoding": "base64" }],
    });
    // without_url: the RPC URL may carry an API key
    let resp: serde_json::Value = async {
        http.post(rpc_url)
            .timeout(RPC_REQUEST_TIME)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }
    .await
    .map_err(|e: reqwest::Error| format!("{:?}", e.without_url()))?;

    if let Some(err) = resp.get("error") {
        return Err(format!("RPC error: {err}").into());
    }
    resp["result"]["value"]
        .as_array()
        .filter(|accounts| accounts.len() == addresses.len())
        .cloned()
        .ok_or_else(|| "unexpected getMultipleAccounts response".into())
}

/// Fetch and parse address lookup tables; every table must be found
async fn fetch_lookup_tables(
    http: &reqwest::Client,
    rpc_url: &str,
    addresses: &[String],
) -> Result<LookupTableMap, Box<dyn std::error::Error + Send + Sync>> {
    let started = Instant::now();
    let mut accounts = get_accounts(http, rpc_url, addresses).await;
    // Every swap of a burst sends a request, and the RPC provider may refuse or ignore some of them
    while accounts.is_err() && started.elapsed() < RPC_RETRY_TIME {
        sleep(Duration::from_secs(1)).await;
        accounts = get_accounts(http, rpc_url, addresses).await;
    }

    let mut tables = LookupTableMap::new();
    for (address, account) in addresses.iter().zip(accounts?) {
        let data = account["data"][0]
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
    let mut transaction: VersionedTransaction =
        wincode::deserialize(&BASE64_STANDARD.decode(unsigned_tx_base64)?)?;
    let required = usize::from(transaction.message.header().num_required_signatures);
    let slot = transaction
        .message
        .static_account_keys()
        .get(..required)
        .and_then(|signers| signers.iter().position(|key| *key == maker))
        .ok_or("maker key is not a required signer")?;
    let signature = transaction
        .signatures
        .get_mut(slot)
        .ok_or("transaction has no signature slot for the maker")?;

    // Last, because it counts the swap against our quote
    check_fill_policy(
        &decoded.message,
        &maker.to_string(),
        &mut lock_books(live_books),
        now_secs(),
    )?;
    *signature = keypair.sign_message(&transaction.message.serialize());

    let signed_tx_base64 = BASE64_STANDARD.encode(wincode::serialize(&transaction)?);
    info!("Transaction verified, signed and encoded successfully");

    Ok(signed_tx_base64)
}

/// Check and sign one swap; `None` if it is refused
async fn answer_swap(
    swap_uuid: String,
    unsigned_tx: String,
    keypair: Arc<Keypair>,
    live_books: LiveBooks,
    http: reqwest::Client,
    rpc_url: String,
) -> Option<MarketMakerSwap> {
    match process_and_sign_transaction(
        &swap_uuid,
        &unsigned_tx,
        &keypair,
        &live_books,
        &http,
        &rpc_url,
    )
    .await
    {
        Ok(signed_transaction) => Some(MarketMakerSwap {
            message_type: SwapMessageType::SwapSubmit as i32,
            swap_uuid,
            signed_transaction,
        }),
        Err(e) => {
            error!("Refusing to sign swap {}: {}", swap_uuid, e);
            None
        }
    }
}

/// How long a stream may stay silent before the bot stops
const INACTIVITY_TIMEOUT: Duration = Duration::from_secs(120);
/// Further swaps wait on the stream until one of these is done
const MAX_PARALLEL_SWAPS: usize = 64;

/// A ping or a pong
fn keep_alive(message_type: SwapMessageType) -> MarketMakerSwap {
    MarketMakerSwap {
        message_type: message_type as i32,
        ..Default::default()
    }
}

/// Run the swap streaming loop; only ever returns an error, since the loop must not end
async fn run_swap_stream(
    mut swap_stream: market_maker_client_sdk::streaming::SwapStreamHandle,
    keypair: Arc<Keypair>,
    live_books: LiveBooks,
    http: reqwest::Client,
    rpc_url: String,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut swap_count = 0;
    // One task per swap, so that a slow RPC request holds up no other swap
    let mut answers = JoinSet::new();
    let mut last_ping_time = Instant::now();
    let ping_interval = Duration::from_secs(10);

    info!("Swap stream started with keep-alive monitoring");

    let end_reason = loop {
        // Send periodic pings to keep connection alive
        if last_ping_time.elapsed() >= ping_interval {
            // The server answers every ping, so a long silence means that nobody is there
            if !swap_stream.is_healthy(INACTIVITY_TIMEOUT).await {
                break "the server has gone silent on the swap stream".to_string();
            }

            match swap_stream.send(keep_alive(SwapMessageType::Ping)).await {
                Ok(_) => {
                    info!("Sent ping to server");
                    last_ping_time = Instant::now();
                }
                Err(e) => {
                    error!("Failed to send ping: {}", e);
                    break format!("failed to send ping: {e}");
                }
            }
        }

        // Receive updates with timeout, and send back every swap as soon as it is signed
        let next = tokio::time::timeout(Duration::from_millis(100), swap_stream.receive_update());
        let received = tokio::select! {
            Some(answer) = answers.join_next() => {
                // Nothing to send for a refused swap, or for a task that panicked
                if let Ok(Some(submit)) = answer {
                    if let Err(e) = swap_stream.send(submit).await {
                        error!("Failed to send signed tx: {}", e); // the next read tells why
                    }
                }
                continue;
            }
            received = next, if answers.len() < MAX_PARALLEL_SWAPS => received,
        };
        match received {
            Ok(Ok(Some(update))) => {
                match SwapMessageType::try_from(update.message_type) {
                    Ok(SwapMessageType::Ping) => {
                        swap_stream.send(keep_alive(SwapMessageType::Pong)).await?
                    }
                    Ok(SwapMessageType::Pong) => info!("Received pong from server"),
                    Ok(SwapMessageType::ConnectionReady) => info!(
                        "Swap stream connection established: {}",
                        update.status_message.as_deref().unwrap_or("Ready")
                    ),
                    Ok(SwapMessageType::Error) => error!(
                        "Swap stream error: {}",
                        update.status_message.as_deref().unwrap_or("Unknown error")
                    ),
                    Ok(SwapMessageType::TransactionConfirmed) => info!(
                        "Transaction confirmed - UUID: {:?}, Signature: {:?}",
                        update.swap_uuid, update.transaction_signature
                    ),
                    Ok(SwapMessageType::SwapAvailable) => {
                        let (Some(swap_uuid), Some(unsigned_tx)) =
                            (update.swap_uuid, update.unsigned_transaction)
                        else {
                            warn!("Received swap available message but missing swap details");
                            continue;
                        };

                        swap_count += 1;
                        info!("Swap #{}: {}", swap_count, swap_uuid);

                        answers.spawn(answer_swap(
                            swap_uuid,
                            unsigned_tx,
                            keypair.clone(),
                            live_books.clone(),
                            http.clone(),
                            rpc_url.clone(),
                        ));
                    }
                    // Client -> server only; the server should never send this.
                    Ok(SwapMessageType::SwapSubmit) => {
                        warn!("Unexpected inbound swap message type: SwapSubmit")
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
fn spl_token_usdc_pair() -> TokenPair {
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
            Ok(None) => return Err(MarketMakerError::streaming("quote stream closed by server")),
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

/// Pause before every round of quotes; tests do not wait
const QUOTE_INTERVAL: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 10 });

/// Run the quote streaming loop — sends orderbooks for every pair that has a good price
async fn run_quote_stream(
    mut stream: market_maker_client_sdk::streaming::QuoteStreamHandle,
    mut next_sequence: u64,
    maker_id: &str,
    maker_address: &str,
    datapi_client: &DatapiClient,
    live_books: &LiveBooks,
    (mut last_block, mut last_prices): (u64, Prices),
) -> Result<(), Box<dyn std::error::Error>> {
    let mut quote_counter = 0;
    let pairs = [TokenPair::sol_usdc(), spl_token_usdc_pair()];

    let end_reason = 'stream: loop {
        // Also before the first quote: DatAPI needs some seconds to move on from the first prices
        sleep(QUOTE_INTERVAL).await;

        // Handle any remaining incoming updates
        drain_quote_updates(&mut stream).await?;

        // The server answers every quote, but it may be silent while we have no price to quote
        let quoting = !lock_books(live_books).is_empty();
        if quoting && !stream.is_healthy(INACTIVITY_TIMEOUT).await {
            break "the server has gone silent on the quote stream".to_string();
        }

        // Every quote carries a new price from DatAPI
        let prices = match fetch_token_prices(datapi_client, last_block).await {
            Ok((block, prices)) => {
                last_block = block;
                prices
            }
            Err(e) => {
                warn!("No new prices from DatAPI: {}", e);
                Prices::new()
            }
        };

        for pair in &pairs {
            let (base, quote) = (&pair.base_token, &pair.quote_token);
            let name = format!("{}/{}", base.symbol, quote.symbol);
            let last_price = last_prices.get(&base.address);
            let price = match quotable_price(prices.get(&base.address), last_price) {
                Ok(price) => price,
                Err(reason) => {
                    // Our last quote may be wrong by now, so stop signing on it too
                    warn!("{}  not quoted: {}", name, reason);
                    lock_books(live_books).retain(|b| b.base_mint != base.address);
                    continue;
                }
            };
            last_prices.insert(base.address.clone(), price);

            let quote_builder = MarketMakerQuote::builder()
                .maker_id(maker_id)
                .token_pair(pair.clone())
                .sequence_number(next_sequence)
                .expiry_time_secs(QUOTE_EXPIRY_SECS)
                .maker_address(maker_address.to_string())
                .lot_size_base(10u64.pow(base.decimals.saturating_sub(quote.decimals)));
            let (quote_builder, min_bid, max_ask) = build_volume_tiers(quote_builder, price);
            if max_ask == 0 {
                // No level is left
                warn!("{}  not quoted: the price is too low for a spread", name);
                lock_books(live_books).retain(|b| b.base_mint != base.address);
                continue;
            }

            let quote = quote_builder.build()?;
            let book = LiveBook::from_quote(&quote);
            match stream.send(quote).await {
                Ok(_) => {
                    set_live_book(live_books, book);
                    info!(
                        "{}  Quote #{} sent (seq: {}) - {} levels, ${}-${}",
                        name,
                        quote_counter + 1,
                        next_sequence,
                        VOLUME_TIERS.len(),
                        price_to_display(min_bid),
                        price_to_display(max_ask)
                    );
                    next_sequence += 1;
                    quote_counter += 1;
                }
                Err(e) => {
                    error!("Failed to send {} quote: {}", name, e);
                    break 'stream format!("failed to send {name} quote: {e}");
                }
            }

            // Drain server responses before sending the next orderbook to prevent
            // back-pressure from causing the gRPC stream to be dropped.
            drain_quote_updates(&mut stream).await?;

            // Small delay between orderbook sends to avoid overwhelming the server
            sleep(Duration::from_millis(100)).await;
        }
    };

    // Drain remaining updates
    info!("Draining quote stream...");
    let drain_start = Instant::now();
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
            Err(e) => {
                error!("Quote stream error: {}", e);
                break;
            }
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
    // Initialize structured logging
    tracing_subscriber::fmt()
        .with_max_level(Level::INFO)
        .with_target(false)
        .init();

    info!("Production Streaming Example - RFQv2 SDK");

    // Everything below is required; fail before connecting if anything is missing
    let keypair = Arc::new(load_keypair()?);
    let auth_token = require_env("MM_AUTH_TOKEN")?;
    let maker_id = require_env("MM_MAKER_ID")?;
    let rpc_url = require_env("SOLANA_RPC_URL")?;
    let endpoint = require_env("RFQ_ENDPOINT")?;

    // Initialize DatAPI client for price fetching
    let datapi_url =
        std::env::var("DATAPI_URL").unwrap_or_else(|_| "https://datapi.jup.ag".to_string());
    let datapi_client = DatapiClient::new(&datapi_url)?;
    let rpc_http = reqwest::Client::new();
    // Otherwise a wrong address would show up only with the first swap
    let usdc = get_accounts(&rpc_http, &rpc_url, &[SolanaTokens::USDC.to_string()])
        .await
        .map_err(|e| format!("SOLANA_RPC_URL does not work: {e}"))?;
    if usdc[0].is_null() {
        return Err("SOLANA_RPC_URL does not know the USDC mint, wrong cluster?".into());
    }

    // Fetch initial prices from DatAPI; no fallback prices
    let first_prices = fetch_token_prices(&datapi_client, 0)
        .await
        .map_err(|e| format!("failed to fetch initial prices from DatAPI: {e}"))?;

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
            first_prices,
        ) => r,
        r = run_swap_stream(swap_stream, keypair, live_books.clone(), rpc_http, rpc_url) => {
            r.map_err(|e| e as Box<dyn std::error::Error>)
        }
    };
    result?;

    Err("a stream loop ended unexpectedly".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use market_maker_client_sdk::market_maker::market_maker_ingestion_service_server::*;
    use market_maker_client_sdk::market_maker::*;
    use solana_sdk::{
        hash::Hash,
        instruction::{AccountMeta, Instruction},
        message::{v0, v1, AddressLookupTableAccount, VersionedMessage},
        pubkey::Pubkey,
        signature::Signature,
    };
    use std::io::{Read, Write};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc;
    use tokio_stream::wrappers::{TcpListenerStream, UnboundedReceiverStream};
    use tonic::{Request, Response, Status, Streaming};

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
            sent_at: NOW,
            signed: [0; 2],
            previous: None,
        }]
    }

    /// Two prices on each side, the second one is better for us
    fn send_quote(books: &LiveBooks, bid: u64, ask: u64) {
        let mut quote = book(&[(FILL_LOTS_IN_ATOMS, bid), (0, bid - 10)]).remove(0);
        let asks = [(FILL_LOTS_IN_ATOMS, ask), (0, ask + 10)];
        quote.asks = asks.map(|(v, p)| PriceLevel::new(v, p)).to_vec();
        set_live_book(books, quote);
    }

    fn check(msg: &DecodedMessage, books: &[LiveBook]) -> Result<(), String> {
        check_fill_policy(msg, MAKER, &mut books.to_vec(), NOW)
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
        let live = book(&[(FILL_LOTS_IN_ATOMS, 199_990), (1, 100_000)]);
        assert_eq!(check(&decoded_fill_tx(), &live), Ok(()));
    }

    #[test]
    fn signs_taker_bid_fill_matching_live_asks() {
        let mut msg = decoded_fill_tx();
        let fill = fill_mut(&mut msg);
        fill.taker_side = Side::Bid;
        fill.params.tick_size_qpb = 10;
        fill.params.levels[0].px_ticks = 19_999;
        let live = book(&[(FILL_LOTS_IN_ATOMS, 199_990), (1, 300_000)]);
        assert_eq!(check(&msg, &live), Ok(()));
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
    fn refuses_a_second_level_at_the_price_of_the_first_tier() {
        let mut msg = decoded_fill_tx();
        fill_mut(&mut msg).params.levels.extend_from_within(..);
        let live = book(&[(FILL_LOTS_IN_ATOMS, 199_990), (FILL_LOTS_IN_ATOMS, 100_000)]);
        assert!(check(&msg, &live).unwrap_err().contains("price"));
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
    fn counts_the_traded_size_and_not_the_listed_level() {
        // The real transaction lists 1000 MCT and trades 4 MCT.
        let msg = decoded_fill_tx();
        let mut live = book(&[(FILL_LOTS_IN_ATOMS, 199_990)]);
        for _ in 0..250 {
            assert_eq!(check_fill_policy(&msg, MAKER, &mut live, NOW), Ok(()));
        }
        let result = check_fill_policy(&msg, MAKER, &mut live, NOW);
        assert!(result.unwrap_err().contains("used up"));
    }

    #[test]
    fn counts_every_listed_level_when_the_size_is_unknown() {
        let mut msg = decoded_fill_tx();
        for ix in &mut msg.instructions {
            if let Some((fill, analysis)) = &mut ix.fill {
                analysis.total_lots_filled = 0;
                fill.params.levels.extend_from_within(..); // two levels
            }
        }
        let mut live = book(&[(3 * FILL_LOTS_IN_ATOMS, 199_990)]);
        assert_eq!(check_fill_policy(&msg, MAKER, &mut live, NOW), Ok(()));
        let result = check_fill_policy(&msg, MAKER, &mut live, NOW);
        assert!(result.unwrap_err().contains("used up"));
        // A refused swap does not count.
        assert_eq!(live[0].signed, [0, 2 * u128::from(FILL_LOTS_IN_ATOMS)]);

        // The other side of the book is counted on its own.
        fill_mut(&mut msg).taker_side = Side::Bid;
        assert_eq!(check_fill_policy(&msg, MAKER, &mut live, NOW), Ok(()));
    }

    #[test]
    fn refuses_a_swap_on_an_expired_quote() {
        let msg = decoded_fill_tx();
        let mut live = book(&[(FILL_LOTS_IN_ATOMS, 199_990)]);
        let mut at = |now| check_fill_policy(&msg, MAKER, &mut live, now);
        let expiry = NOW + QUOTE_EXPIRY_SECS;
        assert_eq!(at(expiry), Ok(()));
        assert!(at(expiry + 1).unwrap_err().contains("expired"));
        assert!(at(NOW - 1).unwrap_err().contains("expired")); // our clock was set back
    }

    #[test]
    fn signs_a_swap_on_the_quote_before_but_on_no_older_one() {
        let msg = decoded_fill_tx();
        let books = LiveBooks::default();
        let sign = || check_fill_policy(&msg, MAKER, &mut lock_books(&books), NOW);
        // Each swap trades 4 of the 1000 MCT that the first quote offers.
        send_quote(&books, 199_990, 200_190);
        for _ in 0..100 {
            assert_eq!(sign(), Ok(()));
        }
        send_quote(&books, 199_900, 200_100);
        for _ in 0..150 {
            assert_eq!(sign(), Ok(()));
        }
        assert!(sign().unwrap_err().contains("price")); // the first quote is used up

        send_quote(&books, 199_900, 200_100);
        assert!(sign().unwrap_err().contains("price"));
        let books = lock_books(&books);
        assert!(books[0].previous.as_ref().unwrap().previous.is_none());
    }

    #[test]
    fn a_swap_that_fits_both_quotes_counts_on_the_one_before_first() {
        let msg = decoded_fill_tx();
        let books = LiveBooks::default();
        let sign = || check_fill_policy(&msg, MAKER, &mut lock_books(&books), NOW);
        send_quote(&books, 199_990, 200_190);
        send_quote(&books, 199_990, 200_190);
        // Each quote has the volume for 250 swaps
        for _ in 0..250 {
            assert_eq!(sign(), Ok(()));
        }
        assert_eq!(lock_books(&books)[0].signed, [0; 2]);
        for _ in 0..250 {
            assert_eq!(sign(), Ok(()));
        }
        assert!(sign().unwrap_err().contains("used up"));
    }

    #[test]
    fn the_quote_before_never_crosses_the_last_one() {
        let books = LiveBooks::default();
        let kept_after = |bid, ask| {
            send_quote(&books, bid, ask);
            let before = lock_books(&books)[0].previous.clone();
            before.map(|quote| (quote.bids.len(), quote.asks.len()))
        };
        assert_eq!(kept_after(10_000, 10_020), None);
        assert_eq!(kept_after(10_010, 10_030), Some((2, 2)));
        // 2 basis points apart is too close: we sign both prices with 1 basis point of tolerance
        assert_eq!(kept_after(10_028, 10_048), Some((2, 1))); // our best old ask is 10_030
        assert_eq!(kept_after(10_010, 10_030), Some((1, 2))); // our best old bid is 10_028
    }

    #[test]
    fn refuses_a_swap_on_the_quote_before_once_it_has_expired() {
        let msg = decoded_fill_tx();
        let result = |sent_at, last_sent_at| {
            let mut books = book(&[(FILL_LOTS_IN_ATOMS, 150_000)]);
            let mut before = book(&[(FILL_LOTS_IN_ATOMS, 199_990)]).remove(0);
            before.sent_at = sent_at;
            books[0].sent_at = last_sent_at;
            books[0].previous = Some(Box::new(before));
            check(&msg, &books)
        };
        let expired = NOW - QUOTE_EXPIRY_SECS - 1;
        assert_eq!(result(expired + 1, NOW), Ok(()));
        assert!(result(expired, NOW).unwrap_err().contains("price"));
        // Our clock was set back between the two quotes
        assert!(result(NOW + 1, NOW).unwrap_err().contains("price"));
        assert!(result(NOW, expired).unwrap_err().contains("expired"));
    }

    #[test]
    fn refuses_when_our_signature_is_not_required() {
        let mut msg = decoded_fill_tx();
        msg.header.num_required_signatures = 1;
        let result = check(&msg, &book(&[(FILL_LOTS_IN_ATOMS, 199_990)]));
        assert!(result.unwrap_err().contains("required signer"));
    }

    #[test]
    fn price_is_not_rounded_in_the_takers_favour() {
        let mut msg = decoded_fill_tx();
        let params = &mut fill_mut(&mut msg).params;
        params.lot_size_base = 10_000_000;
        params.levels[0].px_ticks = 209; // price 20.9, our bid is 20
        params.levels[0].qty_lots = 1;
        let result = check(&msg, &book(&[(FILL_LOTS_IN_ATOMS, 20)]));
        assert!(result.unwrap_err().contains("price"));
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

        // The server copies the lifetime of our quote, and its clock may be ahead of ours
        fill_mut(&mut msg).params.expire_at = NOW + QUOTE_EXPIRY_SECS + 5;
        assert_eq!(check(&msg, &live), Ok(()));
    }

    #[test]
    fn refuses_durable_nonce_transaction() {
        let mut msg = decoded_fill_tx();
        let mut advance_nonce = msg.instructions[0].clone();
        advance_nonce.program_id = SYSTEM_PROGRAM_ID.to_string();
        advance_nonce.data = vec![4, 0, 0, 0, 1];
        msg.instructions.insert(0, advance_nonce);
        let live = book(&[(FILL_LOTS_IN_ATOMS, 199_990)]);
        assert!(check(&msg, &live).unwrap_err().contains("nonce"));

        msg.instructions[0].data[0] = 2; // a transfer, for example to wrap SOL
        assert_eq!(check(&msg, &live), Ok(()));
    }

    #[test]
    fn refuses_fill_for_a_different_maker_key() {
        let other = Keypair::new().pubkey().to_string();
        let mut live = book(&[(FILL_LOTS_IN_ATOMS, 199_990)]);
        let result = check_fill_policy(&decoded_fill_tx(), &other, &mut live, NOW);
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
    fn prices_are_in_usdc_and_leave_out_tokens_without_a_price() {
        // USDC fell to $0.88 in March 2023
        let response = |usdc: serde_json::Value| -> DatapiResponse {
            serde_json::from_value(serde_json::json!({
                SolanaTokens::SOL: { "usdPrice": 88.0, "blockId": 7, "decimals": 9 },
                SolanaTokens::USDC: { "usdPrice": usdc, "blockId": 6, "decimals": null },
                SolanaTokens::SPL_TOKEN: null,
                "empty": { "usdPrice": null, "blockId": null },
                "worthless": { "usdPrice": 1e-9, "blockId": 7 },
            }))
            .unwrap()
        };
        let sol_only = Prices::from([(SolanaTokens::SOL.to_string(), 100_000_000)]);
        let (block, mut prices) = usdc_prices(&response(0.88.into()), 6).unwrap();
        assert_eq!(prices.remove(SolanaTokens::USDC), Some(PRICE_SCALE));
        assert_eq!((block, prices), (7, sol_only));

        let same_block = usdc_prices(&response(0.88.into()), 7);
        assert!(same_block.unwrap_err().contains("not moved"));
        for no_price in [0.into(), serde_json::Value::Null] {
            let result = usdc_prices(&response(no_price), 6);
            assert!(result.unwrap_err().contains("USDC price"));
        }
    }

    #[test]
    fn a_missing_price_or_a_jump_is_not_quoted() {
        let quotable = |price| quotable_price(Some(&price), Some(&1000));
        assert_eq!(quotable(1100), Ok(1100));
        assert_eq!(quotable(900), Ok(900));
        for jump in [0, 899, 1101, u64::MAX] {
            assert!(quotable(jump).unwrap_err().contains("jumped"), "{jump}");
        }
        assert_eq!(quotable_price(Some(&5), None), Ok(5));
        assert!(quotable_price(None, Some(&1000)).is_err());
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
            assert!(is_apart(bid, ask), "crossed: {bid:?} vs {ask:?}");
        }
        assert!(min_bid < max_ask);

        // Half the spread minus the improvement: 10 - 7 basis points
        let best = (quote.bid_levels[0].price, quote.ask_levels[0].price);
        assert_eq!(best, (149_955_000, 150_045_000));
    }

    /// An unsigned swap with `fills` direct RFQ fills on SOL
    #[derive(Clone, Copy)]
    struct Swap {
        taker: Pubkey,
        maker: Pubkey,
        payer: Pubkey,
        quote_mint: &'static str,
        side: Side,
        px_ticks: u64,
        lots: u64,
        lot_size: u64,
        fills: usize,
        v1: bool,
    }

    impl Swap {
        /// Buys the 2 SOL of `sol_quote`: lot 1e6 and tick 1, so the price is px_ticks * 1000
        fn buy(maker: Pubkey) -> Self {
            let taker = Pubkey::new_unique();
            Self {
                taker,
                maker,
                payer: taker,
                quote_mint: SolanaTokens::USDC,
                side: Side::Bid,
                px_ticks: 100_020, // 1 bp below our ask
                lots: 2000,
                lot_size: 1_000_000,
                fills: 1,
                v1: false,
            }
        }

        fn to_base64(self, tables: &[AddressLookupTableAccount]) -> String {
            let key = |s: &str| s.parse::<Pubkey>().unwrap();
            let token_program = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
            let mut accounts = vec![
                AccountMeta::new(self.taker, true),
                AccountMeta::new_readonly(self.maker, true),
            ];
            accounts.extend((0..4).map(|_| AccountMeta::new(Pubkey::new_unique(), false)));
            for readonly in [
                SolanaTokens::SOL,
                self.quote_mint,
                token_program,
                token_program,
                "Sysvar1nstructions1111111111111111111111111",
            ] {
                accounts.push(AccountMeta::new_readonly(key(readonly), false));
            }
            // discriminator | side | amount in | expiry | tick | lot | levels
            let mut data = vec![222, 208, 6, 209, 154, 163, 54, 94, self.side as u8];
            for value in [1, now_secs() + 10, 1, self.lot_size] {
                data.extend_from_slice(&u64::to_le_bytes(value));
            }
            data.extend_from_slice(&1u32.to_le_bytes());
            data.extend_from_slice(&self.px_ticks.to_le_bytes());
            data.extend_from_slice(&self.lots.to_le_bytes());

            let fill = Instruction {
                program_id: key(fill_decoder::RFQ_V2_PROGRAM_ID),
                accounts,
                data,
            };
            let instructions = vec![fill; self.fills];
            let (payer, hash) = (&self.payer, Hash::default());
            let message = if self.v1 {
                let limits = v1::TransactionConfig::default();
                let message =
                    v1::Message::try_compile_with_config(payer, &instructions, hash, limits);
                VersionedMessage::V1(message.unwrap())
            } else {
                let message = v0::Message::try_compile(payer, &instructions, tables, hash);
                VersionedMessage::V0(message.unwrap())
            };
            let transaction = VersionedTransaction {
                signatures: vec![Signature::default(); 2],
                message,
            };
            BASE64_STANDARD.encode(wincode::serialize(&transaction).unwrap())
        }
    }

    /// We buy 1 SOL and sell 2 SOL
    fn sol_quote() -> MarketMakerQuote {
        MarketMakerQuote::builder()
            .maker_id("maker")
            .sol_usdc_pair()
            .sequence_number(1)
            .maker_address("address".to_string())
            .lot_size_base(1000)
            .bid_level(SOL_SCALE, 99_970_000)
            .ask_level(2 * SOL_SCALE, 100_030_000)
            .build()
            .unwrap()
    }

    /// Runs the real signing function; every refusal below would otherwise move our money.
    #[tokio::test]
    async fn signs_only_our_slot_and_only_a_fill_of_our_live_quote() {
        for v1 in [false, true] {
            signs_only_good_swaps(v1).await;
        }
    }

    async fn signs_only_good_swaps(v1: bool) {
        let (quote, keypair) = (sol_quote(), Keypair::new());
        let us = keypair.pubkey();
        let (books, http) = (LiveBooks::default(), reqwest::Client::new());
        let sign = |swap: Swap| {
            let (keypair, books, http) = (&keypair, &books, &http);
            let tx = swap.to_base64(&[]);
            async move { process_and_sign_transaction("id", &tx, keypair, books, http, "").await }
        };

        let buy = Swap {
            v1,
            ..Swap::buy(us)
        };
        let sell = Swap {
            side: Side::Ask,
            px_ticks: 99_979, // 1 bp above our bid
            lots: 1000,
            ..buy
        };
        // Another pair in the same quote mint, sent first
        set_live_book(&books, book(&[(FILL_LOTS_IN_ATOMS, 199_990)]).remove(0));
        set_live_book(&books, LiveBook::from_quote(&quote));
        for good in [buy, sell] {
            let signed = BASE64_STANDARD.decode(sign(good).await.unwrap()).unwrap();
            let signed: VersionedTransaction = wincode::deserialize(&signed).unwrap();
            assert_eq!(matches!(signed.message, VersionedMessage::V1(_)), v1);
            assert_eq!(signed.signatures[0], Signature::default());
            assert!(signed.signatures[1].verify(us.as_ref(), &signed.message.serialize()));

            let again = sign(good).await.unwrap_err().to_string();
            assert!(again.contains("used up"), "{again}");
        }

        type Change<'a> = &'a dyn Fn(&mut Swap);
        // The decoder does not even report a fill with a zero lot size.
        let refused: [(&str, Swap, Change); 9] = [
            ("price", buy, &|s| s.px_ticks = 100_019),
            ("price", sell, &|s| s.px_ticks = 99_980),
            ("live volume", buy, &|s| s.lots = 2001),
            ("exactly one fill", buy, &|s| s.lot_size = 0),
            ("exactly one fill", buy, &|s| s.fills = 2),
            ("not quoting", buy, &|s| {
                s.quote_mint = SolanaTokens::SPL_TOKEN
            }),
            ("fill_authority", buy, &|s| {
                (s.taker, s.maker) = (us, s.taker)
            }),
            ("fee payer", buy, &|s| s.payer = us),
            ("required signer", buy, &|s| s.maker = Pubkey::new_unique()),
        ];
        set_live_book(&books, LiveBook::from_quote(&quote));
        for (reason, mut swap, change) in refused {
            change(&mut swap);
            let refusal = sign(swap).await.unwrap_err().to_string();
            assert!(refusal.contains(reason), "{reason}: {refusal}");
        }
        // They did not count, so all our volume is still there
        sign(buy).await.unwrap();
        sign(sell).await.unwrap();
    }

    /// An RFQ server that sends these swap messages and passes on what the bot sends
    struct RfqServer {
        updates: Vec<SwapUpdate>,
        answers: mpsc::UnboundedSender<MarketMakerSwap>,
        quotes: mpsc::UnboundedSender<MarketMakerQuote>,
    }

    #[tonic::async_trait]
    impl MarketMakerIngestionService for RfqServer {
        type StreamQuotesStream = UnboundedReceiverStream<Result<QuoteUpdate, Status>>;
        type StreamSwapStream = UnboundedReceiverStream<Result<SwapUpdate, Status>>;

        async fn stream_swap(
            &self,
            request: Request<Streaming<MarketMakerSwap>>,
        ) -> Result<Response<Self::StreamSwapStream>, Status> {
            let (updates, receiver) = mpsc::unbounded_channel();
            for update in self.updates.clone() {
                updates.send(Ok(update)).unwrap();
            }
            let (mut inbound, answers) = (request.into_inner(), self.answers.clone());
            tokio::spawn(async move {
                let pass_on = async {
                    while let Ok(Some(answer)) = inbound.message().await {
                        let _ = answers.send(answer);
                    }
                };
                tokio::select! { () = pass_on => {}, () = answers.closed() => {} }
                drop(updates); // the stream stays open until here
            });
            Ok(Response::new(UnboundedReceiverStream::new(receiver)))
        }

        async fn stream_quotes(
            &self,
            request: Request<Streaming<MarketMakerQuote>>,
        ) -> Result<Response<Self::StreamQuotesStream>, Status> {
            let (updates, receiver) = mpsc::unbounded_channel();
            let (mut inbound, quotes) = (request.into_inner(), self.quotes.clone());
            tokio::spawn(async move {
                while let Ok(Some(quote)) = inbound.message().await {
                    let _ = quotes.send(quote);
                }
                drop(updates); // the stream stays open until here
            });
            Ok(Response::new(UnboundedReceiverStream::new(receiver)))
        }

        async fn get_last_sequence_number(
            &self,
            _: Request<SequenceNumberRequest>,
        ) -> Result<Response<SequenceNumberResponse>, Status> {
            unimplemented!()
        }

        async fn get_all_orderbooks(
            &self,
            _: Request<GetAllOrderbooksRequest>,
        ) -> Result<Response<GetAllOrderbooksResponse>, Status> {
            unimplemented!()
        }

        async fn get_quotes(
            &self,
            _: Request<GetQuotesRequest>,
        ) -> Result<Response<GetQuotesResponse>, Status> {
            unimplemented!()
        }
    }

    fn swap_update(uuid: &str, transaction: String) -> SwapUpdate {
        SwapUpdate {
            message_type: SwapMessageType::SwapAvailable as i32,
            swap_uuid: Some(uuid.to_string()),
            unsigned_transaction: Some(transaction),
            ..Default::default()
        }
    }

    /// Runs the bot with an RPC that never answers; returns what it sends to the server
    async fn answers_to(
        keypair: Arc<Keypair>,
        updates: Vec<SwapUpdate>,
    ) -> mpsc::UnboundedReceiver<MarketMakerSwap> {
        let books = LiveBooks::default();
        set_live_book(&books, LiveBook::from_quote(&sol_quote()));
        // Accepts requests and never answers them
        let rpc = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let rpc_url = format!("http://{}", rpc.local_addr().unwrap());

        let (mut client, answers, _) = connect(updates).await;
        let stream = client.start_swap_streaming().await.unwrap();
        let http = reqwest::Client::new();
        tokio::spawn(async move {
            let _rpc = rpc;
            run_swap_stream(stream, keypair, books, http, rpc_url).await
        });
        answers
    }

    /// Starts the server; returns a client and what the server receives
    async fn connect(
        updates: Vec<SwapUpdate>,
    ) -> (
        MarketMakerClient,
        mpsc::UnboundedReceiver<MarketMakerSwap>,
        mpsc::UnboundedReceiver<MarketMakerQuote>,
    ) {
        let (answers, all_answers) = mpsc::unbounded_channel();
        let (quotes, all_quotes) = mpsc::unbounded_channel();
        let service = RfqServer {
            updates,
            answers,
            quotes,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(MarketMakerIngestionServiceServer::new(service))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );

        let config = ClientConfig::new(endpoint);
        let client = MarketMakerClient::connect_with_config(config)
            .await
            .unwrap();
        (client, all_answers, all_quotes)
    }

    /// A pair without a new and good price gets no quote and no signature
    #[tokio::test]
    async fn each_round_quotes_and_keeps_only_the_pairs_with_a_good_price() {
        let (sol, mct) = (SolanaTokens::SOL, SolanaTokens::SPL_TOKEN);
        // Block, SOL price and MCT price of each answer, and the pairs to quote then
        let rounds = [
            (2, 0.00035, 0.2, vec![sol, mct]),
            (3, 0.00033, 0.2, vec![mct]), // SOL is too cheap for a spread
            (3, 0.00033, 0.2, vec![]),    // the same answer again
            (4, 0.00036, 0.0, vec![sol]),
            (5, 0.00050, 0.2, vec![mct]),
        ];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let datapi = format!("http://{}", listener.local_addr().unwrap());
        let datapi = DatapiClient::new(&datapi).unwrap();
        let (mut client, _, mut quotes) = connect(vec![]).await;
        let stream = client.start_streaming().await.unwrap();
        let books = LiveBooks::default();
        let first = [(sol, 350), (mct, 200_000)].map(|(mint, price)| (mint.into(), price));
        let bot = run_quote_stream(stream, 1, "", "", &datapi, &books, (1, first.into()));

        let service = async {
            let (mut request, _) = listener.accept().await.unwrap();
            let mut sequence_numbers = Vec::new();
            for (block, sol_price, mct_price, quoted) in rounds {
                let body = serde_json::json!({
                    sol: {"usdPrice": sol_price, "blockId": block},
                    mct: {"usdPrice": mct_price, "blockId": block},
                    SolanaTokens::USDC: {"usdPrice": 1.0, "blockId": block},
                })
                .to_string();
                let head = format!("connection: close\r\ncontent-length: {}", body.len());
                let _ = request.read(&mut [0; 4096]).await.unwrap();
                let answer = format!("HTTP/1.1 200 OK\r\n{head}\r\n\r\n{body}");
                request.write_all(answer.as_bytes()).await.unwrap();
                (request, _) = listener.accept().await.unwrap(); // the next round has begun

                let mut sent = Vec::new();
                while let Ok(quote) = quotes.try_recv() {
                    assert_eq!(quote.quote_expiry_time, QUOTE_EXPIRY_SECS);
                    sequence_numbers.push(quote.sequence_number);
                    sent.push(quote.token_pair.base_token.address);
                }
                assert_eq!(sent, quoted);
                let live: Vec<_> = lock_books(&books)
                    .iter()
                    .map(|b| b.base_mint.clone())
                    .collect();
                assert_eq!(live, quoted);
                assert!(lock_books(&books).iter().all(|b| b.sent_at <= now_secs()));
            }
            assert_eq!(sequence_numbers, [1, 2, 3, 4, 5]);
        };
        tokio::select! {
            end = bot => panic!("{end:?}"),
            () = service => {}
        }
    }

    fn ping() -> SwapUpdate {
        SwapUpdate {
            message_type: SwapMessageType::Ping as i32,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_swap_that_waits_for_the_rpc_holds_up_nothing_else() {
        let keypair = Arc::new(Keypair::new());
        let good = Swap::buy(keypair.pubkey()).to_base64(&[]);
        let updates = vec![
            swap_update("needs a lookup table", FILL_TX_BASE64.to_string()),
            swap_update("good", good),
            ping(),
        ];
        let mut answers = answers_to(keypair, updates).await;

        let mut answered = Vec::new();
        for _ in 0..2 {
            let answer = tokio::time::timeout(Duration::from_secs(5), answers.recv());
            let answer = answer.await.expect("no answer").unwrap();
            answered.push((answer.message_type(), answer.swap_uuid));
        }
        answered.sort_by_key(|(message_type, _)| *message_type as i32);
        assert_eq!(answered[0], (SwapMessageType::Pong, String::new()));
        assert_eq!(
            answered[1],
            (SwapMessageType::SwapSubmit, "good".to_string())
        );
    }

    #[tokio::test]
    async fn stops_when_the_server_ends_the_swap_stream() {
        let (mut client, answers, _) = connect(vec![]).await;
        let stream = client.start_swap_streaming().await.unwrap();
        drop(answers); // the server ends the stream
        let (keypair, books) = (Arc::new(Keypair::new()), LiveBooks::default());
        let bot = run_swap_stream(
            stream,
            keypair,
            books,
            reqwest::Client::new(),
            String::new(),
        );
        let end = tokio::time::timeout(Duration::from_secs(5), bot).await;
        let reason = end.expect("went on").unwrap_err().to_string();
        assert!(reason.contains("closed by server"), "{reason}");
    }

    #[tokio::test]
    async fn reads_nothing_while_the_limit_of_swaps_is_reached() {
        let slow = swap_update("needs a lookup table", FILL_TX_BASE64.to_string());
        let mut updates = vec![slow; MAX_PARALLEL_SWAPS];
        updates.push(ping());
        let mut answers = answers_to(Arc::new(Keypair::new()), updates).await;
        let pong = tokio::time::timeout(Duration::from_millis(500), answers.recv());
        assert!(pong.await.is_err(), "went on reading");
    }

    #[tokio::test]
    async fn gives_up_a_request_without_an_answer_in_time_for_another_one() {
        let rpc = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); // never answers
        let rpc_url = format!("http://{}", rpc.local_addr().unwrap());
        let http = reqwest::Client::new();
        let accounts = tokio::time::timeout(RPC_RETRY_TIME, get_accounts(&http, &rpc_url, &[]));
        assert!(accounts.await.expect("still waiting").is_err());
    }

    #[tokio::test]
    async fn reads_a_lookup_table_and_repeats_a_request_that_the_rpc_refuses() {
        // The quote mint of the swap is only in the lookup table
        let table = AddressLookupTableAccount {
            key: Pubkey::new_unique(),
            addresses: vec![SolanaTokens::USDC.parse().unwrap()],
        };
        let rpc = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let rpc_url = format!("http://{}", rpc.local_addr().unwrap());
        let usdc = table.addresses[0];
        std::thread::spawn(move || {
            let data = BASE64_STANDARD.encode([&[0; 56], &usdc.to_bytes()[..]].concat());
            let found = serde_json::json!({"result": {"value": [{"data": [data]}]}}).to_string();
            let answers = [
                ("429 Too Many Requests", ""),
                ("200 OK", r#"{"error":{"code":-32005}}"#),
                ("200 OK", &found),
            ];
            for (status, body) in answers {
                let (mut socket, _) = rpc.accept().unwrap();
                let _ = socket.read(&mut [0; 4096]).unwrap();
                let head = format!("connection: close\r\ncontent-length: {}", body.len());
                write!(socket, "HTTP/1.1 {status}\r\n{head}\r\n\r\n{body}").unwrap();
            }
        });
        let (keypair, books) = (Keypair::new(), LiveBooks::default());
        set_live_book(&books, LiveBook::from_quote(&sol_quote()));
        let tx = Swap::buy(keypair.pubkey()).to_base64(&[table]);
        assert!(!fill_decoder::decode_transaction_base64(&tx)
            .unwrap()
            .message
            .address_table_lookups
            .is_empty());
        let http = reqwest::Client::new();
        let signed = process_and_sign_transaction("id", &tx, &keypair, &books, &http, &rpc_url);
        signed.await.unwrap();
    }
}
