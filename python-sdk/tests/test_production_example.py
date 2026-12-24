"""Tests for the signing policy in ``examples/production_streaming.py``."""

import copy
import os
import sys

import pytest
from solders.hash import Hash
from solders.instruction import AccountMeta, Instruction
from solders.keypair import Keypair
from solders.message import MessageV0
from solders.pubkey import Pubkey
from solders.signature import Signature
from solders.transaction import VersionedTransaction

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "examples"))

import production_streaming as example  # noqa: E402

MAKER = "MakerPubkey1111111111111111111111111111111111"
SOL, USDC = example.SolanaTokens.SOL, example.SolanaTokens.USDC
ONE_SOL = 10**9
NOW = 1_700_000_000


def _live_books():
    return {
        (SOL, USDC): example.LiveBook(
            base_decimals=9,
            bids=[(99_970_000, ONE_SOL), (99_900_000, 10 * ONE_SOL)],
            asks=[(100_030_000, ONE_SOL), (100_100_000, 10 * ONE_SOL)],
        )
    }


def _decoded(
    taker_side="Bid", px_ticks=100_040, qty_lots=1000, tick=1, lot=1_000_000, expire_at=NOW + 10
):
    # lot 1e6 lamports and tick 1: level_price = px_ticks * 1000, one_tick = 1000.
    return {
        "fills": [
            {
                "accounts": [
                    {"pubkey": "Taker", "label": "taker"},
                    {"pubkey": MAKER, "label": "fill_authority"},
                ],
                "fill": {
                    "taker_side": taker_side,
                    "expire_at": expire_at,
                    "tick_size_qpb": tick,
                    "lot_size_base": lot,
                    "levels": [{"px_ticks": px_ticks, "qty_lots": qty_lots}],
                    "analysis": {"total_lots_filled": 0},  # not trusted: some legs report 0
                },
                "mints": {"base_mint": SOL, "quote_mint": USDC},
            }
        ],
        "exclusivity": [{"pubkey": MAKER, "is_exclusive": True}],
    }


def _reason(decoded):
    return example.refusal_reason(decoded, MAKER, _live_books(), NOW)


def test_accepts_taker_buy_priced_at_or_above_our_ask():
    assert _reason(_decoded("Bid", px_ticks=100_040)) is None


def test_accepts_taker_sell_priced_at_or_below_our_bid():
    assert _reason(_decoded("Ask", px_ticks=99_900)) is None


def test_refuses_two_fills():
    decoded = _decoded()
    decoded["fills"].append(copy.deepcopy(decoded["fills"][0]))
    assert "exactly 1 fill" in _reason(decoded)


def test_refuses_when_maker_is_not_exclusive():
    decoded = _decoded()
    decoded["exclusivity"][0]["is_exclusive"] = False
    assert "exclusive" in _reason(decoded)


def test_refuses_when_fill_authority_is_not_the_maker():
    decoded = _decoded()
    decoded["fills"][0]["accounts"][1]["pubkey"] = "SomeoneElse"
    assert "fill_authority" in _reason(decoded)


def test_refuses_unresolved_mints():
    decoded = _decoded()
    decoded["fills"][0]["mints"]["base_mint"] = "LookupReadonly[3]"
    assert "unresolved" in _reason(decoded)


def test_refuses_a_pair_we_do_not_quote():
    decoded = _decoded()
    decoded["fills"][0]["mints"]["quote_mint"] = "OtherMint"
    assert "not quoted" in _reason(decoded)


def test_refuses_taker_buy_priced_below_our_ask():
    assert "below our ask" in _reason(_decoded("Bid", px_ticks=90_000))


def test_refuses_taker_sell_priced_above_our_bid():
    assert "above our bid" in _reason(_decoded("Ask", px_ticks=100_100))


def test_refuses_fill_larger_than_our_live_volume():
    assert "exceeds our live volume" in _reason(
        _decoded(qty_lots=20_000, px_ticks=100_100)
    )  # 20 SOL > 11


def test_refuses_fill_at_best_price_that_reaches_a_deeper_tier():
    # 2 SOL at the first tier's price, but only 1 SOL is quoted there.
    assert "below our ask" in _reason(_decoded(qty_lots=2000, px_ticks=100_040))


def test_accepts_fill_spanning_tiers_when_priced_for_each():
    assert _reason(_decoded(qty_lots=2000, px_ticks=100_100)) is None


@pytest.mark.parametrize("side", ["Bid", "Ask"])
def test_refuses_huge_tick_size_with_one_tick(side):
    # price_f is $60 (Bid, too low) or $1e12 (Ask, too high); tick size must not widen the check.
    tick = 60_000_000 if side == "Bid" else 10**9
    assert _reason(_decoded(side, px_ticks=1, qty_lots=1, tick=tick, lot=10**9)) is not None


def test_refuses_zero_lot_size():
    assert "lot size" in _reason(_decoded(lot=0))


def test_refuses_expiry_too_far_in_the_future():
    assert _reason(_decoded(expire_at=NOW + example.MAX_FILL_EXPIRY_SECS)) is None
    assert "expires too far" in _reason(_decoded(expire_at=NOW + example.MAX_FILL_EXPIRY_SECS + 1))


def _nonce_tx(with_nonce):
    taker = Keypair()
    ix = Instruction(
        Pubkey.default(),
        b"\x04\x00\x00\x00" if with_nonce else b"\x02\x00\x00\x00",
        [AccountMeta(taker.pubkey(), True, True)],
    )
    msg = MessageV0.try_compile(taker.pubkey(), [ix], [], Hash.default())
    return VersionedTransaction.populate(msg, [Signature.default()])


def test_detects_durable_nonce_transactions():
    assert example.uses_durable_nonce(_nonce_tx(True))
    assert not example.uses_durable_nonce(_nonce_tx(False))
