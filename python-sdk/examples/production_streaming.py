"""Production-ready streaming example with DatAPI price feeds and volume-based pricing.

Mirrors ``rust-sdk/examples/production_streaming.rs``:

* Uses integer arithmetic for precise financial calculations.
* Streams orderbooks for SOL/USDC and a custom MCT/USDC SPL token pair.
* Demonstrates swap streaming with transaction signing via solders.
* Signs a swap only after the ``decode-tx`` CLI (``cargo install --locked --path
  fill-decoder --features cli``) confirms it is a single fill against our live
  quotes; needs ``SOLANA_RPC_URL`` (and optionally ``FILL_DECODER_BIN``).
"""

import asyncio
import base64
import logging
import json
import os
import subprocess
import sys
import time
from typing import Dict, List, NamedTuple, Optional, Set, Tuple

# Make ``rfq_sdk`` and ``rfq_sdk.protos`` importable when run directly from the repo
_HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(_HERE, "..", "src"))
sys.path.insert(0, _HERE)

import base58  # noqa: E402
import requests  # noqa: E402
from solders.keypair import Keypair  # noqa: E402
from solders.message import to_bytes_versioned  # noqa: E402
from solders.transaction import VersionedTransaction  # noqa: E402

from helpers.datapi import DatapiClient  # noqa: E402
from rfq_sdk import (  # noqa: E402
    ClientConfig,
    MarketMakerClient,
    MarketMakerQuoteBuilder,
    MarketMakerSwap,
    StreamConfig,
    SwapMessageType,
    Token,
    TokenPair,
    TokenPairHelper,
)
from rfq_sdk import TimeoutError as StreamTimeoutError  # noqa: E402
from rfq_sdk.streaming import (  # noqa: E402
    swap_update_helpers as swap_helpers,
    update_helpers,
)


# ---------------------------------------------------------------------------
# Logging
# ---------------------------------------------------------------------------

logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s - %(levelname)s - %(message)s",
)
logger = logging.getLogger("production_streaming")


# ---------------------------------------------------------------------------
# Constants — mirror the Rust example exactly
# ---------------------------------------------------------------------------

class SolanaTokens:
    """Mirrors the Rust ``SolanaTokens`` struct."""

    SOL = "So11111111111111111111111111111111111111112"
    USDC = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"
    SPL_TOKEN = "A3QAoKnf3jFcCfTGvEpE7KVBMZqXQJwvwt6Uc4UExkDp"


PRICE_DECIMALS = 6
SOL_DECIMALS = 9
SPL_TOKEN_DECIMALS = 6
PRICE_SCALE = 10 ** PRICE_DECIMALS
SOL_SCALE = 10 ** SOL_DECIMALS
BASIS_POINTS_SCALE = 10_000
PRICE_IMPROVEMENT_BP = 7

# (volume_in_lamports, spread_basis_points) — mirrors Rust ``VOLUME_TIERS``.
VOLUME_TIERS: List[Tuple[int, int]] = [
    (1 * SOL_SCALE, 20),
    (10 * SOL_SCALE, 25),
    (100 * SOL_SCALE, 30),
    (1000 * SOL_SCALE, 40),
    (5000 * SOL_SCALE, 60),
]

# A price that moved further than this since the last good one is not quoted.
MAX_PRICE_JUMP_PERCENT = 10
# Jupiter wants a swap back within 10 s.
DECODE_TIMEOUT_SECS = 5
# Older ones accept swaps with a second fill that is hidden in a lookup table.
MIN_DECODER_VERSION = (0, 3, 1)
PING_INTERVAL_SECS = 10
# Further swaps wait on the stream until one of these is done; each one runs a process.
MAX_PARALLEL_SWAPS = 64
# Absorbs the server rounding our price to ticks; never taken from the transaction.
PRICE_TOLERANCE_BP = 1
# How long our quotes are valid, and so the oldest quote we sign a swap on.
QUOTE_EXPIRY_SECS = 30
# Our quote expiry plus 5 s of clock slack.
MAX_FILL_EXPIRY_SECS = QUOTE_EXPIRY_SECS + 5
SYSTEM_PROGRAM = "11111111111111111111111111111111"
ADVANCE_NONCE_DATA = b"\x04\x00\x00\x00"


# ---------------------------------------------------------------------------
# Pricing helpers
# ---------------------------------------------------------------------------

Prices = Dict[str, int]  # USDC prices by mint, scaled by PRICE_SCALE


def fetch_token_prices(datapi: DatapiClient, last_block: int) -> Tuple[int, Prices]:
    """Fetch the block of the DatAPI prices and the prices, without the tokens that have none.

    Raises if they are not newer than ``last_block``.
    """
    response = datapi.fetch_prices([SolanaTokens.SOL, SolanaTokens.SPL_TOKEN, SolanaTokens.USDC])

    # SOL trades all the time, so its block tells whether the feed still moves.
    # shortcut: no other block is checked, do so before you quote a token that trades rarely
    sol = response.get(SolanaTokens.SOL)
    if sol is None:
        raise RuntimeError("SOL price not found in DatAPI response")
    if sol.block_id <= last_block:
        raise RuntimeError(f"the feed has not moved since block {last_block}")

    # DatAPI gives dollars and we quote in USDC, which is not always worth a dollar.
    usdc = response.get(SolanaTokens.USDC)
    if usdc is None or usdc.usd_price <= 0:
        raise RuntimeError("USDC price not found in DatAPI response")
    prices = {
        mint: round(data.usd_price / usdc.usd_price * PRICE_SCALE)
        for mint, data in response.items()
    }
    return sol.block_id, {mint: price for mint, price in prices.items() if price > 0}


def price_problem(price: Optional[int], last: Optional[int]) -> Optional[str]:
    """Why the pair must not be quoted at this price, or ``None`` if it can be."""
    if price is None:
        return "no price"
    if last is not None and abs(price - last) * 100 > last * MAX_PRICE_JUMP_PERCENT:
        return (
            f"price jumped from ${price_to_display(last)} to ${price_to_display(price)}, "
            "restart to accept it"
        )
    return None


def price_to_display(price: int) -> str:
    whole = price // PRICE_SCALE
    fractional = price % PRICE_SCALE
    return f"{whole}.{fractional:0{PRICE_DECIMALS}d}"


# ---------------------------------------------------------------------------
# Keypair management
# ---------------------------------------------------------------------------

def require_env(name: str) -> str:
    """Return a required environment variable or exit with a clear error."""
    value = os.environ.get(name)
    if not value:
        raise SystemExit(f"error: {name} must be set")
    return value


def load_keypair() -> Keypair:
    """Load the maker keypair from ``SOLANA_PRIVATE_KEY`` (base58)."""
    private_key_str = require_env("SOLANA_PRIVATE_KEY")
    try:
        keypair = Keypair.from_bytes(base58.b58decode(private_key_str.strip()))
    except Exception as exc:  # noqa: BLE001
        raise SystemExit("error: SOLANA_PRIVATE_KEY is not a valid base58 keypair") from exc
    logger.info("Loaded keypair with public key: %s", keypair.pubkey())
    return keypair


# ---------------------------------------------------------------------------
# Transaction signing
# ---------------------------------------------------------------------------

class LiveBook(NamedTuple):
    """The levels last sent for a pair, as ``(price, volume)`` tuples."""

    base_decimals: int
    bids: List[Tuple[int, int]]
    asks: List[Tuple[int, int]]
    sent_at: float
    signed: Dict[str, int]  # base atoms signed since the quote was sent, per taker side
    # The quote before: a customer may still be signing a swap that was built on it.
    previous: Optional["LiveBook"] = None


LiveBooks = Dict[Tuple[str, str], LiveBook]  # keyed by (base_mint, quote_mint)


def is_apart(bid: Tuple[int, int], ask: Tuple[int, int]) -> bool:
    """True if the ask stays above the bid even when we sign both at the edge of the tolerance."""
    return bid[0] * (10_000 + PRICE_TOLERANCE_BP) < ask[0] * (10_000 - PRICE_TOLERANCE_BP)


def set_live_book(live_books: LiveBooks, pair: Tuple[str, str], book: LiveBook) -> None:
    """Replace the live levels for a pair with the ones just sent, and remember the ones before."""
    last = live_books.get(pair)
    if last:
        # Who buys on one quote and sells on the other would win at our cost.
        last = last._replace(
            bids=[old for old in last.bids if all(is_apart(old, new) for new in book.asks)],
            asks=[old for old in last.asks if all(is_apart(new, old) for new in book.bids)],
            previous=None,
        )
    live_books[pair] = book._replace(previous=last)


def refusal_reason(
    decoded: dict, maker: str, live_books: LiveBooks, now: float
) -> Optional[str]:
    """Check ``decode-tx --json`` output against our live quotes and count its volume.

    Returns ``None`` when the transaction is safe to sign, else why not.
    """
    fills = decoded.get("fills", [])
    if len(fills) != 1:
        return f"expected exactly 1 fill, found {len(fills)}"
    exclusivity = decoded.get("exclusivity", [])
    if not exclusivity or not exclusivity[0]["is_exclusive"]:
        return "maker key is not exclusive in this transaction"

    entry = fills[0]
    authorities = [a["pubkey"] for a in entry["accounts"] if a.get("label") == "fill_authority"]
    if authorities != [maker]:
        return "fill_authority is not the maker key"

    mints = entry.get("mints")
    if not mints or any(m.startswith("Lookup") for m in mints.values()):
        return "mints are unresolved (address lookup table)"
    pair = (mints["base_mint"], mints["quote_mint"])
    book = live_books.get(pair)
    if book is None:
        return f"pair {mints['base_mint']}/{mints['quote_mint']} is not quoted by us"
    # A quote from the future is expired too: our clock was set back, so its age is unknown.
    quotes = [q for q in (book.previous, book) if q and 0 <= now - q.sent_at <= QUOTE_EXPIRY_SECS]
    if book not in quotes:
        return "our last quote has expired"

    fill = entry["fill"]
    if fill["expire_at"] > now + MAX_FILL_EXPIRY_SECS:
        return "fill expires too far in the future"

    side = fill["taker_side"]
    # The quote before comes first: its volume is of use only while customers still sign on it.
    for quote in quotes:
        reason = price_reason(fill, quote)
        signed = quote.signed.get(side, 0) + traded_volume(fill)
        quoted = sum(volume for _, volume in (quote.asks if side == "Bid" else quote.bids))
        if reason is None and signed > quoted:
            reason = "our quoted volume is used up"
        if reason is None:
            counted = quote._replace(signed={**quote.signed, side: signed})
            live_books[pair] = counted if quote is book else book._replace(previous=counted)
            break
    return reason


def price_reason(fill: dict, book: LiveBook) -> Optional[str]:
    """Walk the fill's levels against our book, best price first; None if every level is covered."""
    side = fill["taker_side"]
    if side == "Bid":  # taker buys base, consuming our asks from the lowest price
        ours = sorted(book.asks)
    elif side == "Ask":  # taker sells base, consuming our bids from the highest price
        ours = sorted(book.bids, reverse=True)
    else:
        return f"unknown taker side {side!r}"
    if not fill["levels"]:
        return "fill has no levels"

    lot_size = fill["lot_size_base"]
    index, left = 0, (ours[0][1] if ours else 0)
    for level in fill["levels"]:
        if lot_size == 0:
            return "fill has a zero lot size"
        # Still times lot_size: dividing would round in the taker's favour.
        price_f = level["px_ticks"] * fill["tick_size_qpb"] * 10 ** book.base_decimals
        need = level["qty_lots"] * lot_size
        while need > 0:
            if left == 0:
                index += 1
                if index >= len(ours):
                    return "fill exceeds our live volume"
                left = ours[index][1]
            ours_price = ours[index][0] * lot_size
            if side == "Bid" and price_f * 10_000 < ours_price * (10_000 - PRICE_TOLERANCE_BP):
                return "fill price is below our ask"
            if side == "Ask" and price_f * 10_000 > ours_price * (10_000 + PRICE_TOLERANCE_BP):
                return "fill price is above our bid"
            taken = min(need, left)
            need -= taken
            left -= taken
    return None


def traded_volume(fill: dict) -> int:
    """Base atoms this fill trades."""
    lots = fill["analysis"]["total_lots_filled"]
    if lots == 0:
        # shortcut: the transaction does not tell the size of the trade, so count every level it
        # lists, often our whole side. If you get many such swaps, give them their own counter
        lots = sum(level["qty_lots"] for level in fill["levels"])
    return lots * fill["lot_size_base"]


def uses_durable_nonce(transaction: VersionedTransaction) -> bool:
    """True if any instruction is the System Program's AdvanceNonceAccount."""
    keys = list(transaction.message.account_keys)
    return any(
        str(keys[ix.program_id_index]) == SYSTEM_PROGRAM
        and bytes(ix.data)[:4] == ADVANCE_NONCE_DATA
        for ix in transaction.message.instructions
    )


def require_decoder(decoder_bin: str) -> None:
    """Exit unless ``decode-tx`` runs and is ``MIN_DECODER_VERSION`` or later."""
    try:
        output = subprocess.run(
            [decoder_bin, "--version"],
            check=True, capture_output=True, text=True, timeout=DECODE_TIMEOUT_SECS,
        ).stdout  # "decode-tx 0.3.1"
        if tuple(int(part) for part in output.split()[-1].split(".")) < MIN_DECODER_VERSION:
            raise ValueError(f"found {output.strip()}")
    except (OSError, subprocess.SubprocessError, ValueError, IndexError) as exc:
        raise SystemExit(
            f"error: decode-tx is missing or too old ({exc}); run `cargo install --locked --path "
            "fill-decoder --features cli` again or set FILL_DECODER_BIN"
        ) from exc


def require_rpc(rpc_url: str) -> None:
    """Exit unless the RPC knows USDC; else a wrong address shows up only with the first swap."""
    accounts = [[SolanaTokens.USDC], {"encoding": "base64"}]
    body = {"jsonrpc": "2.0", "id": 1, "method": "getMultipleAccounts", "params": accounts}
    try:
        response = requests.post(rpc_url, json=body, timeout=DECODE_TIMEOUT_SECS)
        result = response.json().get("result") if response.ok else None
        if result and any(result.get("value") or []):
            return
        problem = f"HTTP {response.status_code}, no USDC mint in the answer"
    except requests.RequestException as exc:
        problem = type(exc).__name__  # not its text: that shows the URL, which may carry an API key
    raise SystemExit(f"error: SOLANA_RPC_URL does not work ({problem})")


async def decode_transaction(unsigned_tx_base64: str, maker: str, decoder_bin: str, rpc_url: str) -> dict:
    """Run ``decode-tx`` on the transaction; a non-zero exit (e.g. not exclusive) raises."""
    proc = await asyncio.create_subprocess_exec(
        decoder_bin, "--base64", unsigned_tx_base64, "--check", maker, "--json",
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
        env={**os.environ, "RPC_URL": rpc_url},  # not argv: `ps` would show an API key
    )
    try:
        stdout, stderr = await asyncio.wait_for(proc.communicate(), DECODE_TIMEOUT_SECS)
    except BaseException as exc:
        proc.kill()
        await proc.wait()
        if isinstance(exc, asyncio.TimeoutError):
            raise RuntimeError("decode-tx timed out") from None
        raise
    if proc.returncode != 0:
        raise RuntimeError(f"decode-tx exited {proc.returncode}: {stderr.decode(errors='replace').strip()}")
    if stderr:  # for example why it could not read a lookup table
        logger.warning("decode-tx: %s", stderr.decode(errors="replace").strip())
    return json.loads(stdout)


async def process_and_sign_transaction(
    swap_uuid: str,
    unsigned_tx_base64: str,
    keypair: Keypair,
    live_books: LiveBooks,
    decoder_bin: str,
    rpc_url: str,
) -> str:
    """Decode, check against our quotes, sign our slot and re-encode.

    Raises (refusing to sign) if any check fails.
    """
    logger.info("Processing transaction for swap UUID: %s", swap_uuid)
    maker = str(keypair.pubkey())
    raw_tx = base64.b64decode(unsigned_tx_base64)
    if raw_tx[:1] >= b"\x80":  # solders also reads v1 transactions, decode-tx does not
        raise RuntimeError("unsupported transaction version")
    transaction = VersionedTransaction.from_bytes(raw_tx)
    if uses_durable_nonce(transaction):
        raise RuntimeError("durable-nonce transactions are not signed")
    num_signers = transaction.message.header.num_required_signatures
    signer_keys = list(transaction.message.account_keys)[:num_signers]
    if keypair.pubkey() not in signer_keys:
        raise RuntimeError("maker key is not a required signer")
    if keypair.pubkey() == signer_keys[0]:
        raise RuntimeError("maker key is the fee payer")
    decoded = await decode_transaction(unsigned_tx_base64, maker, decoder_bin, rpc_url)
    try:
        reason = refusal_reason(decoded, maker, live_books, time.time())
    except (KeyError, TypeError, ValueError) as exc:
        reason = f"unexpected decode-tx output ({exc!r})"
    if reason is not None:
        raise RuntimeError(reason)

    # Sign only the maker's own slot; the taker's signature slot stays as is.
    sigs = list(transaction.signatures)
    sigs[signer_keys.index(keypair.pubkey())] = keypair.sign_message(
        to_bytes_versioned(transaction.message)
    )
    final_tx = VersionedTransaction.populate(transaction.message, sigs)
    logger.info("Transaction signed and encoded successfully")
    return base64.b64encode(bytes(final_tx)).decode("ascii")


# ---------------------------------------------------------------------------
# Swap stream handling
# ---------------------------------------------------------------------------

def keep_alive(message_type: int) -> MarketMakerSwap:
    """A ping or a pong."""
    return MarketMakerSwap(message_type=message_type, swap_uuid="", signed_transaction="")


async def answer_swap(
    swap_stream,
    swap_uuid: str,
    unsigned_tx: str,
    keypair: Keypair,
    live_books: LiveBooks,
    decoder_bin: str,
    rpc_url: str,
) -> None:
    """Check, sign and send back one swap."""
    try:
        signed_tx = await process_and_sign_transaction(
            swap_uuid, unsigned_tx, keypair, live_books, decoder_bin, rpc_url
        )
    except Exception as exc:  # noqa: BLE001
        logger.error("Refusing to sign swap %s: %s", swap_uuid, exc)
        return
    try:
        await swap_stream.send(MarketMakerSwap(
            message_type=SwapMessageType.SWAP_MESSAGE_TYPE_SWAP_SUBMIT,
            swap_uuid=swap_uuid,
            signed_transaction=signed_tx,
        ))
    except Exception as exc:  # noqa: BLE001
        logger.error("Failed to send signed tx: %s", exc)


async def run_swap_stream(
    swap_stream,
    keypair: Keypair,
    live_books: LiveBooks,
    decoder_bin: str,
    rpc_url: str,
) -> None:
    """Run the swap streaming loop. Mirrors Rust ``run_swap_stream``."""
    swap_count = 0
    # One task per swap, so that a slow decode holds up no other swap.
    answers: Set[asyncio.Task] = set()
    last_ping = asyncio.get_event_loop().time()

    logger.info("Swap stream started with keep-alive monitoring")

    while True:
        # Send periodic pings to keep the connection alive
        now = asyncio.get_event_loop().time()
        if now - last_ping >= PING_INTERVAL_SECS:
            # The server answers every ping, so a long silence means that nobody is there.
            if not await swap_stream.is_healthy():
                logger.error("The server has gone silent on the swap stream")
                break
            try:
                await swap_stream.send(keep_alive(SwapMessageType.SWAP_MESSAGE_TYPE_PING))
                logger.info("Sent ping to server")
                last_ping = now
            except Exception as exc:  # noqa: BLE001
                logger.error("Failed to send ping: %s", exc)
                break

        if len(answers) >= MAX_PARALLEL_SWAPS:
            await asyncio.wait(answers, return_when=asyncio.FIRST_COMPLETED)

        # Receive updates with a short timeout
        try:
            update = await swap_stream.receive_update_timeout(0.1)
        except StreamTimeoutError:
            continue

        if update is None:
            logger.warning("Swap stream closed by server")
            break

        if update.message_type == SwapMessageType.SWAP_MESSAGE_TYPE_PING:
            await swap_stream.send(keep_alive(SwapMessageType.SWAP_MESSAGE_TYPE_PONG))
            continue

        if swap_helpers.is_pong(update):
            logger.info("Received pong from server")
            continue

        if swap_helpers.is_connection_ready(update):
            status = swap_helpers.get_status_message(update) or "Ready"
            logger.info("Swap stream connection established: %s", status)
            continue

        if swap_helpers.is_error(update):
            err = swap_helpers.get_status_message(update) or "Unknown error"
            logger.error("Swap stream error: %s", err)
            continue

        if swap_helpers.is_transaction_confirmed(update):
            details = swap_helpers.extract_confirmation_details(update)
            if details is not None:
                uuid, signature = details
                logger.info("Transaction confirmed - UUID: %s, Signature: %s", uuid, signature)
            continue

        if swap_helpers.is_swap_available(update):
            details = swap_helpers.extract_swap_details(update)
            if details is None:
                logger.warning("Received swap available but missing details")
                continue
            swap_uuid, unsigned_tx = details
            swap_count += 1
            logger.info("Swap #%d: %s", swap_count, swap_uuid)
            answer = asyncio.create_task(answer_swap(
                swap_stream, swap_uuid, unsigned_tx, keypair, live_books, decoder_bin, rpc_url
            ))
            answers.add(answer)  # asyncio itself does not keep a running task alive
            answer.add_done_callback(answers.discard)
        else:
            logger.info(
                "Received other swap update type: %s",
                swap_helpers.update_type_description(update),
            )

    logger.info("Swap stream completed: %d swaps processed", swap_count)
    final_stats = await swap_stream.get_stats()
    logger.info(
        "Swap stats: %d sent, %d received, %d errors, uptime %s",
        final_stats.messages_sent,
        final_stats.updates_received,
        final_stats.errors_encountered,
        final_stats.elapsed(),
    )
    try:
        await swap_stream.close()
    except Exception as exc:  # noqa: BLE001
        logger.warning("Swap stream close error: %s", exc)


# ---------------------------------------------------------------------------
# Quote stream helpers
# ---------------------------------------------------------------------------

def _build_volume_tiers(builder: MarketMakerQuoteBuilder, base_price: int) -> Tuple[
    MarketMakerQuoteBuilder, List[Tuple[int, int]], List[Tuple[int, int]]
]:
    """Add volume-tier bid/ask levels; returns the builder and the ``(price, volume)`` levels."""
    bids: List[Tuple[int, int]] = []
    asks: List[Tuple[int, int]] = []
    for volume, spread_bp in VOLUME_TIERS:
        half_spread = base_price * spread_bp // (BASIS_POINTS_SCALE * 2)
        # Tighten each side by PRICE_IMPROVEMENT_BP (7 bp) to beat the quoted spread.
        improvement = base_price * PRICE_IMPROVEMENT_BP // BASIS_POINTS_SCALE
        final_bid = max(0, base_price - half_spread + improvement)
        final_ask = max(0, base_price + half_spread - improvement)
        if final_bid >= final_ask:
            continue
        bids.append((final_bid, volume))
        asks.append((final_ask, volume))
        builder = builder.bid_level(volume, final_bid).ask_level(volume, final_ask)
    return builder, bids, asks


def spl_token_usdc_pair() -> TokenPair:
    """Mirrors the Rust ``spl_token_usdc_pair`` helper."""
    base = Token(
        address=SolanaTokens.SPL_TOKEN,
        decimals=SPL_TOKEN_DECIMALS,
        symbol="MCT",
        owner="TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
    )
    quote = Token(
        address=SolanaTokens.USDC,
        decimals=PRICE_DECIMALS,
        symbol="USDC",
        owner="TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
    )
    return TokenPair(base_token=base, quote_token=quote)


def log_quote_update(update) -> None:
    """Log a QuoteUpdate. Mirrors Rust ``log_quote_update``."""
    if update_helpers.is_new_quote(update):
        logger.info("Server ACK: quote accepted (NEW)")
    elif update_helpers.is_updated_quote(update):
        logger.info("Server ACK: quote accepted (UPDATED)")
    elif update_helpers.is_expired_quote(update):
        logger.warning("Server: quote EXPIRED")
    elif update_helpers.is_rejected_quote(update):
        reason = update_helpers.get_status_message(update) or "no reason provided"
        logger.error("Server REJECTED quote — reason: %s", reason)
    elif update_helpers.is_heartbeat(update):
        logger.info("Server heartbeat received")
    else:
        logger.warning(
            "Unknown update_type=%s, status_message=%r",
            update.update_type,
            getattr(update, "status_message", ""),
        )


async def drain_quote_updates(stream) -> None:
    """Drain pending QuoteUpdate messages. Mirrors Rust ``drain_quote_updates``."""
    while True:
        try:
            update = await stream.receive_update_timeout(0.2)
        except StreamTimeoutError:
            return
        if update is None:
            raise RuntimeError("quote stream closed by server")
        log_quote_update(update)


async def run_quote_stream(
    stream,
    next_sequence: int,
    maker_id: str,
    maker_address: str,
    datapi: DatapiClient,
    first_prices: Tuple[int, Prices],
    live_books: LiveBooks,
) -> None:
    """Run the quote streaming loop. Mirrors Rust ``run_quote_stream``."""
    quote_counter = 0
    pairs = [TokenPairHelper.sol_usdc(), spl_token_usdc_pair()]
    last_block, last_prices = first_prices

    while True:
        # Also before the first quote: DatAPI needs some seconds to move on from the first prices.
        await asyncio.sleep(10.0)
        await drain_quote_updates(stream)

        # The server answers every quote, but it may be silent while we have no price to quote.
        if live_books and not await stream.is_healthy():
            logger.error("The server has gone silent on the quote stream")
            return

        # Every quote carries a new price from DatAPI.
        try:
            last_block, prices = await asyncio.to_thread(fetch_token_prices, datapi, last_block)
        except Exception as exc:  # noqa: BLE001
            logger.warning("No new prices from DatAPI: %s", exc)
            prices = {}

        for pair in pairs:
            base, quote_token = pair.base_token, pair.quote_token
            name = f"{base.symbol}/{quote_token.symbol}"
            key = (base.address, quote_token.address)
            price = prices.get(base.address)
            problem = price_problem(price, last_prices.get(base.address))
            if problem is not None:
                # Our last quote may be wrong by now, so stop signing on it too.
                logger.warning("%s  not quoted: %s", name, problem)
                live_books.pop(key, None)
                continue
            last_prices = {**last_prices, base.address: price}

            builder = (
                MarketMakerQuoteBuilder()
                .maker_id(maker_id)
                .token_pair(pair)
                .sequence_number(next_sequence)
                .expiry_time_secs(QUOTE_EXPIRY_SECS)
                .maker_address(maker_address)
                .lot_size_base(10 ** max(0, base.decimals - quote_token.decimals))
            )
            builder, bids, asks = _build_volume_tiers(builder, price)
            if not bids:
                logger.warning("%s  not quoted: the price is too low for a spread", name)
                live_books.pop(key, None)
                continue

            try:
                quote = builder.build()
                book = LiveBook(base.decimals, bids, asks, sent_at=time.time(), signed={})
                set_live_book(live_books, key, book)
                await stream.send(quote)
                logger.info(
                    "%s  Quote #%d sent (seq: %d) - %d levels, $%s-$%s",
                    name,
                    quote_counter + 1,
                    next_sequence,
                    len(bids),
                    price_to_display(min(p for p, _ in bids)),
                    price_to_display(max(p for p, _ in asks)),
                )
                next_sequence += 1
                quote_counter += 1
            except Exception as exc:  # noqa: BLE001
                logger.error("Failed to send %s quote: %s", name, exc)
                await drain_quote_updates(stream)  # raises with the reason, if the server gave one
                return

            await drain_quote_updates(stream)
            await asyncio.sleep(0.1)


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

async def main() -> int:
    """Production streaming entrypoint."""
    logger.info("Production Streaming Example - RFQv2 SDK")
    keypair = load_keypair()
    auth_token = require_env("MM_AUTH_TOKEN")
    maker_id = require_env("MM_MAKER_ID")
    rpc_url = require_env("SOLANA_RPC_URL")
    endpoint = require_env("RFQ_ENDPOINT")
    del os.environ["SOLANA_PRIVATE_KEY"], os.environ["MM_AUTH_TOKEN"]  # not for decode-tx
    decoder_bin = os.environ.get("FILL_DECODER_BIN", "decode-tx")
    require_decoder(decoder_bin)
    require_rpc(rpc_url)

    datapi = DatapiClient(os.environ.get("DATAPI_URL", "https://datapi.jup.ag"))

    try:
        first_prices = await asyncio.to_thread(fetch_token_prices, datapi, 0)
    except Exception as exc:  # noqa: BLE001
        logger.error("Failed to fetch prices from DatAPI: %s", exc)
        return 1

    config = ClientConfig(endpoint=endpoint).with_auth_token(auth_token)

    logger.info("Connecting to RFQv2 service...")
    try:
        client = await MarketMakerClient.connect_with_config(config)
    except Exception as exc:  # noqa: BLE001
        logger.error("Connection failed: %s", exc)
        return 1
    logger.info("Connected successfully")

    stream_config = StreamConfig().with_send_buffer_size(10000)

    logger.info("Starting quote streaming for maker: %s...", maker_id)
    try:
        stream, next_sequence = await client.start_streaming_with_sync(
            maker_id, auth_token, stream_config
        )
    except Exception as exc:  # noqa: BLE001
        logger.error("Failed to start streaming: %s", exc)
        await client.close()
        return 1
    logger.info("Quote streaming started (sequence: %d)", next_sequence)

    try:
        swap_stream = await client.start_swap_streaming(stream_config)
    except Exception as exc:  # noqa: BLE001
        logger.error("Swap streaming failed to start: %s", exc)
        await client.close()
        return 1

    live_books: LiveBooks = {}
    tasks = {
        asyncio.create_task(
            run_quote_stream(
                stream, next_sequence, maker_id, str(keypair.pubkey()),
                datapi, first_prices, live_books,
            )
        ),
        asyncio.create_task(
            run_swap_stream(swap_stream, keypair, live_books, decoder_bin, rpc_url)
        ),
    }
    try:
        done, _ = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
    finally:
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        await client.close()

    for task in done:
        logger.error("A stream loop ended: %r", task.exception() or "returned")
    logger.error("Shutting down: quoting and swap handling must both stay up")
    return 1


if __name__ == "__main__":
    try:
        sys.exit(asyncio.run(main()))
    except KeyboardInterrupt:
        logger.info("Interrupted by user")
        sys.exit(0)
