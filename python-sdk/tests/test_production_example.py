"""Unit tests for the example bot ``examples/production_streaming.py``."""

import asyncio
import base64
import copy
import os
import sys
from unittest.mock import AsyncMock, Mock

import pytest
from solders.hash import Hash
from solders.instruction import AccountMeta, Instruction
from solders.keypair import Keypair
from solders.message import MessageV0, to_bytes_versioned
from solders.pubkey import Pubkey
from solders.signature import Signature
from solders.transaction import VersionedTransaction

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "examples"))

import production_streaming as example  # noqa: E402
from helpers.datapi import DatapiClient, TokenPriceData  # noqa: E402

MAKER = "MakerPubkey1111111111111111111111111111111111"
SOL, USDC = example.SolanaTokens.SOL, example.SolanaTokens.USDC
MCT = example.SolanaTokens.SPL_TOKEN
ONE_SOL = 10**9
NOW = 1_700_000_000


def _live_books():
    return {
        (SOL, USDC): example.LiveBook(
            base_decimals=9,
            bids=[(99_970_000, ONE_SOL), (99_900_000, 9 * ONE_SOL)],
            asks=[(100_030_000, ONE_SOL), (100_100_000, 10 * ONE_SOL)],
            sent_at=NOW,
            signed={},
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
                    "analysis": {"total_lots_filled": 0},  # 0: the size is unknown
                },
                "mints": {"base_mint": SOL, "quote_mint": USDC},
            }
        ],
        "exclusivity": [{"pubkey": MAKER, "is_exclusive": True}],
    }


def _reason(decoded):
    books = _live_books()
    reason = example.refusal_reason(decoded, MAKER, books, NOW)
    assert reason is None or books == _live_books()  # a refused swap does not count
    return reason


def test_accepts_taker_buy_priced_at_or_above_our_ask():
    assert _reason(_decoded("Bid", px_ticks=100_020)) is None  # 1 bp below


def test_accepts_taker_sell_priced_at_or_below_our_bid():
    assert _reason(_decoded("Ask", px_ticks=99_979)) is None  # 1 bp above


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
    assert "below our ask" in _reason(_decoded("Bid", px_ticks=100_019))


def test_refuses_taker_sell_priced_above_our_bid():
    assert "above our bid" in _reason(_decoded("Ask", px_ticks=99_980))


def test_refuses_fill_larger_than_our_live_volume():
    assert "exceeds our live volume" in _reason(
        _decoded(qty_lots=20_000, px_ticks=100_100)
    )  # 20 SOL > 11


def test_refuses_fill_at_best_price_that_reaches_a_deeper_tier():
    # 2 SOL at the first tier's price, but only 1 SOL is quoted there.
    assert "below our ask" in _reason(_decoded(qty_lots=2000, px_ticks=100_040))


def test_refuses_a_second_level_at_the_price_of_the_first_tier():
    decoded = _decoded()
    decoded["fills"][0]["fill"]["levels"] *= 2
    assert "below our ask" in _reason(decoded)


def test_accepts_fill_spanning_tiers_when_priced_for_each():
    assert _reason(_decoded(qty_lots=2000, px_ticks=100_100)) is None


@pytest.mark.parametrize("side", ["Bid", "Ask"])
def test_refuses_huge_tick_size_with_one_tick(side):
    # price_f is $60 (Bid, too low) or $1e12 (Ask, too high); tick size must not widen the check.
    tick = 60_000_000 if side == "Bid" else 10**9
    assert _reason(_decoded(side, px_ticks=1, qty_lots=1, tick=tick, lot=10**9)) is not None


def test_refuses_a_fill_without_levels():
    decoded = _decoded()
    decoded["fills"][0]["fill"]["levels"] = []
    assert "no levels" in _reason(decoded)


def test_refuses_zero_lot_size():
    assert "lot size" in _reason(_decoded(lot=0))


def test_refuses_expiry_too_far_in_the_future():
    # The server copies the lifetime of our quote, and its clock may be ahead of ours
    assert _reason(_decoded(expire_at=NOW + example.QUOTE_EXPIRY_SECS + 5)) is None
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


def _listed(lots_traded):
    """A buy that lists our whole asks side (1 + 10 SOL) and trades ``lots_traded`` of it."""
    decoded = _decoded("Bid")
    fill = decoded["fills"][0]["fill"]
    levels = [(100_040, 1000), (100_110, 10_000)]
    fill["levels"] = [{"px_ticks": px, "qty_lots": qty} for px, qty in levels]
    fill["analysis"]["total_lots_filled"] = lots_traded
    return decoded


def test_counts_the_traded_size_and_not_the_listed_levels():
    books = _live_books()
    for lots in (10_000, 1000):  # 10 and 1 SOL, all that we quoted
        assert example.refusal_reason(_listed(lots), MAKER, books, NOW) is None
        # A refused swap does not count
        assert "used up" in example.refusal_reason(_listed(1001), MAKER, books, NOW)


def test_counts_every_listed_level_when_the_size_is_unknown():
    books = _live_books()
    assert example.refusal_reason(_listed(0), MAKER, books, NOW) is None
    assert "used up" in example.refusal_reason(_listed(0), MAKER, books, NOW)
    # The other side of the book is counted on its own.
    sell = _decoded("Ask", px_ticks=99_900, qty_lots=10_000)  # 10 SOL, all that we bid for
    assert example.refusal_reason(sell, MAKER, books, NOW) is None
    assert "used up" in example.refusal_reason(sell, MAKER, books, NOW)
    assert "used up" in example.refusal_reason(_listed(0), MAKER, books, NOW)


def test_refuses_a_swap_on_an_expired_quote():
    expiry = NOW + example.QUOTE_EXPIRY_SECS
    assert example.refusal_reason(_decoded(), MAKER, _live_books(), expiry) is None
    assert "expired" in example.refusal_reason(_decoded(), MAKER, _live_books(), expiry + 1)
    # Our clock was set back
    assert "expired" in example.refusal_reason(_decoded(), MAKER, _live_books(), NOW - 1)


def test_price_is_not_rounded_in_the_takers_favour():
    books = {(SOL, USDC): example.LiveBook(6, [(20, 10**9)], [], sent_at=NOW, signed={})}
    fill = _decoded("Ask", px_ticks=209, qty_lots=1, lot=10**7)  # price 20.9, our bid is 20
    assert "above our bid" in example.refusal_reason(fill, MAKER, books, NOW)
    fill = _decoded("Ask", px_ticks=200, qty_lots=1, lot=10**7)  # price 20
    assert example.refusal_reason(fill, MAKER, books, NOW) is None


def _swap_tx(taker, maker, payer, ix_data=b"\x02\x00\x00\x00"):
    signers = [AccountMeta(key, True, False) for key in (taker, maker)]
    ix = Instruction(Pubkey.default(), ix_data, signers)
    message = MessageV0.try_compile(payer, [ix], [], Hash.default())
    return bytes(VersionedTransaction.populate(message, [Signature.default()] * 2))


async def test_signs_only_our_slot_and_only_after_every_check(monkeypatch):
    """Runs the real signing function; every refusal below would otherwise move our money."""
    keypair, taker = Keypair(), Keypair().pubkey()
    us = keypair.pubkey()
    decoded = _decoded()
    decoded["fills"][0]["accounts"][1]["pubkey"] = str(us)
    monkeypatch.setattr(example, "decode_transaction", AsyncMock(return_value=decoded))
    monkeypatch.setattr(example.time, "time", lambda: NOW)

    async def sign(raw_tx):
        signed = await example.process_and_sign_transaction(
            "id", base64.b64encode(raw_tx).decode(), keypair, _live_books(), "decode-tx", "rpc"
        )
        return VersionedTransaction.from_bytes(base64.b64decode(signed))

    good = _swap_tx(taker, us, payer=taker)
    signed = await sign(good)
    assert signed.signatures[0] == Signature.default()
    assert signed.signatures[1].verify(us, to_bytes_versioned(signed.message))

    for reason, raw_tx in [
        ("version", b"\x81" + good),
        ("nonce", _swap_tx(taker, us, taker, example.ADVANCE_NONCE_DATA + b"\0")),
        ("fee payer", _swap_tx(taker, us, payer=us)),
        ("required signer", _swap_tx(taker, Keypair().pubkey(), payer=taker)),
    ]:
        with pytest.raises(RuntimeError, match=reason):
            await sign(raw_tx)

    decoded["fills"][0]["fill"]["levels"][0]["px_ticks"] = 90_000
    with pytest.raises(RuntimeError, match="below our ask"):
        await sign(good)
    del decoded["fills"][0]["fill"]["levels"]
    with pytest.raises(RuntimeError, match="unexpected decode-tx output"):
        await sign(good)


def test_refuses_a_decoder_that_is_missing_or_does_not_know_its_version(tmp_path):
    decoder = tmp_path / "decode-tx"
    with pytest.raises(SystemExit, match="missing or too old"):
        example.require_decoder(str(decoder))

    decoder.write_text("#!/bin/sh\nexit 2\n")
    decoder.chmod(0o755)
    with pytest.raises(SystemExit, match="missing or too old"):
        example.require_decoder(str(decoder))

    decoder.write_text("#!/bin/sh\necho decode-tx 0.2.0\n")
    example.require_decoder(str(decoder))


async def test_asks_the_decoder_and_refuses_when_it_fails(tmp_path, monkeypatch):
    decoder = tmp_path / "decode-tx"

    async def run(script):
        decoder.write_text(f"#!/bin/sh\n{script}\n")
        decoder.chmod(0o755)
        return await example.decode_transaction("dHg=", MAKER, str(decoder), "http://rpc")

    answer = await run('printf \'["%s", "%s"]\' "$*" "$RPC_URL"')
    assert answer == [f"--base64 dHg= --check {MAKER} --json", "http://rpc"]
    with pytest.raises(RuntimeError, match="exited 1"):
        await run("echo {}; exit 1")
    monkeypatch.setattr(example, "DECODE_TIMEOUT_SECS", 0.2)
    with pytest.raises(RuntimeError, match="timed out"):
        await asyncio.wait_for(run("exec sleep 60"), 5)
    with pytest.raises(ChildProcessError):  # it was killed
        os.waitpid(-1, os.WNOHANG)


async def test_main_checks_its_tools_hides_the_secrets_and_exits_with_an_error(monkeypatch):
    for name in ("MM_AUTH_TOKEN", "MM_MAKER_ID", "SOLANA_RPC_URL", "RFQ_ENDPOINT"):
        monkeypatch.setenv(name, "x")
    monkeypatch.setenv("SOLANA_PRIVATE_KEY", str(Keypair()))
    monkeypatch.setattr(example, "require_decoder", Mock())
    monkeypatch.setattr(example, "fetch_token_prices", Mock(return_value=(1, 1)))
    client = AsyncMock()
    client.start_streaming_with_sync.return_value = (AsyncMock(), 1)
    connect = AsyncMock(return_value=client)
    monkeypatch.setattr(example.MarketMakerClient, "connect_with_config", connect)
    # One loop ends, the other one would go on
    monkeypatch.setattr(example, "run_quote_stream", AsyncMock())
    monkeypatch.setattr(example, "run_swap_stream", lambda *_: asyncio.sleep(60))

    assert await asyncio.wait_for(example.main(), 5) == 1
    example.require_decoder.assert_called_once()
    assert not {"SOLANA_PRIVATE_KEY", "MM_AUTH_TOKEN"} & set(os.environ)


def _datapi(*answers):
    """A price service with one ``(block, {mint: dollars})`` per request."""
    return Mock(
        fetch_prices=Mock(
            side_effect=[
                *(
                    {mint: TokenPriceData(usd, block) for mint, usd in prices.items()}
                    for block, prices in answers
                ),
                pytest.fail.Exception("asked for more prices than expected"),
            ]
        )
    )


def test_prices_are_in_usdc_and_leave_out_tokens_without_a_price():
    # USDC fell to $0.88 in March 2023.
    good = (7, {SOL: 88.0, USDC: 0.88, MCT: 0.0})
    assert example.fetch_token_prices(_datapi(good), 6) == (7, {SOL: 100_000_000, USDC: 1_000_000})

    for reason, answer in [
        ("not moved", good),
        ("SOL price", (8, {USDC: 1.0})),
        ("USDC price", (8, {SOL: 88.0})),
        ("USDC price", (8, {SOL: 88.0, USDC: 0.0})),
    ]:
        with pytest.raises(RuntimeError, match=reason):
            example.fetch_token_prices(_datapi(answer), 7)


def test_quotes_half_the_spread_minus_the_improvement_away_from_the_price():
    _, bids, asks = example._build_volume_tiers(Mock(), 100 * example.PRICE_SCALE)
    assert (bids[0][0], asks[0][0]) == (99_970_000, 100_030_000)  # 10 - 7 basis points


def test_datapi_client_reads_tokens_without_a_price():
    client = DatapiClient("http://localhost")
    assert "requests" not in client._session.headers["User-Agent"]  # DatAPI answers it with 403
    client._session = Mock()
    client._session.get.return_value = Mock(
        status_code=200,
        json=lambda: {
            SOL: {"usdPrice": 60.5, "blockId": 7, "decimals": None},
            "empty": {"usdPrice": None, "blockId": None},
            MCT: None,
        },
    )
    assert client.fetch_prices([SOL, "empty", MCT]) == {
        SOL: TokenPriceData(60.5, 7),
        "empty": TokenPriceData(0.0, 0),
    }


def test_a_missing_price_or_a_jump_is_not_quoted():
    for price in (900, 1000, 1100):
        assert example.price_problem(price, 1000) is None
    for price in (1, 899, 1101, 10**30):
        assert "jumped" in example.price_problem(price, 1000)
    assert example.price_problem(5, None) is None
    assert example.price_problem(None, 1000) == "no price"


async def test_each_round_quotes_and_keeps_only_the_pairs_with_a_good_price(monkeypatch):
    rounds = [
        ((2, {SOL: 100.0, MCT: 0.2}), {"SOL", "MCT"}),
        ((3, {SOL: 100.0}), {"SOL"}),
        ((4, {SOL: 150.0, MCT: 0.2}), {"MCT"}),  # SOL jumped
        ((4, {SOL: 100.0, MCT: 0.2}), set()),  # the feed stands still
        ((5, {SOL: 101.0, MCT: 0.2}), {"SOL", "MCT"}),
    ]
    symbols = {SOL: "SOL", MCT: "MCT"}
    stream, live_books, seen, numbers = AsyncMock(), {}, [], []
    stream.receive_update_timeout.side_effect = example.StreamTimeoutError("nothing to drain")

    async def between_rounds(seconds):
        if seconds < 1:
            return
        quotes = [call.args[0] for call in stream.send.await_args_list]
        stream.send.reset_mock()
        sent = {quote.token_pair.base_token.symbol for quote in quotes}
        numbers.extend(quote.sequence_number for quote in quotes)
        for quote in quotes:
            assert quote.quote_expiry_time == example.QUOTE_EXPIRY_SECS
            base = quote.token_pair.base_token
            book = live_books[(base.address, USDC)]
            assert book.base_decimals == base.decimals
            assert book.bids == [(level.price, level.volume) for level in quote.bid_levels]
            assert book.asks == [(level.price, level.volume) for level in quote.ask_levels]
            assert abs(book.sent_at - example.time.time()) < 5
        seen.append((sent, {symbols[base] for base, _ in live_books}))
        if len(seen) > len(rounds):
            raise asyncio.CancelledError

    monkeypatch.setattr(example.asyncio, "sleep", between_rounds)
    answers = [(block, {USDC: 1.0, **prices}) for (block, prices), _ in rounds]
    with pytest.raises(asyncio.CancelledError):
        await example.run_quote_stream(
            stream, 1, "maker", MAKER, _datapi(*answers), (1, {}), live_books
        )
    assert seen == [(set(), set())] + [(quoted, quoted) for _, quoted in rounds]
    assert numbers == list(range(1, 7))
