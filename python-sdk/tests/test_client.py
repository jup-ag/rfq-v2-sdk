"""Tests for :class:`MarketMakerClient`.

Mirrors the inline ``#[cfg(test)] mod tests`` block in
``rust-sdk/src/client.rs``, with a server that knows no maker and answers only
``GetQuotes``: we assert that the client wires the request/response through
correctly.
"""

import socket
from unittest.mock import Mock

import grpc
import pytest

from rfq_sdk.protos.market_maker_pb2 import (
    Cluster,
    GetAllOrderbooksResponse,
    GetQuotesResponse,
    MarketMakerQuote,
    PriceLevel,
    SequenceNumberResponse,
)
from rfq_sdk.protos.market_maker_pb2_grpc import (
    MarketMakerIngestionServiceServicer,
    add_MarketMakerIngestionServiceServicer_to_server,
)
from rfq_sdk import ConfigurationError, MarketMakerClient, MarketMakerError, TokenPairHelper


class MockMarketMakerService(MarketMakerIngestionServiceServicer):
    """Knows no maker and only answers ``GetQuotes``."""

    async def GetLastSequenceNumber(self, request, context):  # noqa: N802 - gRPC method name
        return SequenceNumberResponse(
            success=False, last_sequence_number=0, message="unknown maker"
        )

    async def GetQuotes(self, request, context):  # noqa: N802 - gRPC method name
        # Echo back a single fake quote for the requested pair
        return GetQuotesResponse(
            quotes=[
                MarketMakerQuote(
                    timestamp=1_000_000,
                    sequence_number=1,
                    quote_expiry_time=30,
                    maker_id="test-maker",
                    maker_address="11111111111111111111111111111111",
                    lot_size_base=1000,
                    cluster=Cluster.CLUSTER_MAINNET,
                    token_pair=request.token_pair,
                    bid_levels=[PriceLevel(volume=1_000_000_000, price=150_000_000)],
                    ask_levels=[PriceLevel(volume=1_000_000_000, price=151_000_000)],
                )
            ]
        )


def _free_port() -> int:
    """Pick a free TCP port on localhost."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@pytest.fixture
async def mock_server():
    """Spin up an in-process gRPC server hosting :class:`MockMarketMakerService`."""
    server = grpc.aio.server()
    add_MarketMakerIngestionServiceServicer_to_server(
        MockMarketMakerService(), server
    )
    port = _free_port()
    server.add_insecure_port(f"127.0.0.1:{port}")
    await server.start()
    try:
        yield f"http://127.0.0.1:{port}"
    finally:
        await server.stop(0)


@pytest.mark.asyncio
async def test_get_quotes_returns_quotes(mock_server):
    """Mirrors Rust ``test_get_quotes_returns_quotes``."""
    client = await MarketMakerClient.connect(mock_server)
    try:
        pair = TokenPairHelper.sol_usdc()
        resp = await client.get_quotes(pair, "test-token")

        assert len(resp.quotes) == 1
        quote = resp.quotes[0]
        assert quote.maker_id == "test-maker"
        assert len(quote.bid_levels) == 1
        assert len(quote.ask_levels) == 1
        assert quote.bid_levels[0].price == 150_000_000
        assert quote.ask_levels[0].price == 151_000_000
    finally:
        await client.close()


@pytest.mark.asyncio
async def test_get_quotes_preserves_token_pair(mock_server):
    """Mirrors Rust ``test_get_quotes_preserves_token_pair``."""
    client = await MarketMakerClient.connect(mock_server)
    try:
        pair = TokenPairHelper.sol_usdc()
        pair.base_token.symbol = "ETH"
        resp = await client.get_quotes(pair, "test-token")

        # The mock echoes back the requested token pair
        returned_pair = resp.quotes[0].token_pair
        assert returned_pair.base_token.symbol == "ETH"
        assert returned_pair.quote_token.symbol == "USDC"
    finally:
        await client.close()


@pytest.mark.asyncio
async def test_client_context_manager(mock_server):
    """The client supports ``async with`` for automatic cleanup."""
    async with await MarketMakerClient.connect(mock_server) as client:
        resp = await client.get_quotes(TokenPairHelper.sol_usdc(), "test-token")
        assert len(resp.quotes) == 1


@pytest.mark.asyncio
async def test_endpoint_with_trailing_slash_connects(mock_server):
    """A URL copied with its trailing slash must not end up in the host name."""
    async with await MarketMakerClient.connect(mock_server + "/") as client:
        resp = await client.get_quotes(TokenPairHelper.sol_usdc(), "test-token")
        assert len(resp.quotes) == 1


@pytest.mark.asyncio
async def test_a_failed_sequence_lookup_is_an_error(mock_server):
    """Quotes that start at 1 again would all be rejected."""
    async with await MarketMakerClient.connect(mock_server) as client:
        with pytest.raises(MarketMakerError, match="unknown maker"):
            await client.start_streaming_with_sync("maker")


@pytest.mark.asyncio
@pytest.mark.parametrize("endpoint", ["", "rfq.example.com:443", "HTTPS://rfq.example.com"])
async def test_endpoint_without_a_known_scheme_is_refused(endpoint):
    """It would send the auth token over an unencrypted connection."""
    with pytest.raises(ConfigurationError, match="https://"):
        await MarketMakerClient.connect(endpoint, "test-token")


@pytest.mark.asyncio
async def test_https_endpoint_uses_tls(monkeypatch):
    secure_channel = Mock()
    monkeypatch.setattr(grpc.aio, "secure_channel", secure_channel)
    await MarketMakerClient.connect("https://rfq.example.com/")
    assert secure_channel.call_args.args[0] == "rfq.example.com"


class _DeadlineRecorder(MarketMakerIngestionServiceServicer):
    """Records the deadline each unary call arrived with."""

    def __init__(self):
        self.remaining = {}

    async def GetLastSequenceNumber(self, request, context):  # noqa: N802
        self.remaining["seq"] = context.time_remaining()
        return SequenceNumberResponse(success=True, last_sequence_number=7, message="")

    async def GetQuotes(self, request, context):  # noqa: N802
        self.remaining["quotes"] = context.time_remaining()
        return GetQuotesResponse()

    async def GetAllOrderbooks(self, request, context):  # noqa: N802
        self.remaining["orderbooks"] = context.time_remaining()
        return GetAllOrderbooksResponse(timestamp=0)


@pytest.mark.asyncio
async def test_unary_calls_carry_a_deadline():
    service = _DeadlineRecorder()
    server = grpc.aio.server()
    add_MarketMakerIngestionServiceServicer_to_server(service, server)
    port = server.add_insecure_port("127.0.0.1:0")
    await server.start()
    client = await MarketMakerClient.connect(f"http://127.0.0.1:{port}")
    try:
        _, next_sequence = await client.start_streaming_with_sync("m")
        assert next_sequence == 8
        await client.get_quotes(TokenPairHelper.sol_usdc())
        await client.get_all_orderbooks()
        assert set(service.remaining) == {"seq", "quotes", "orderbooks"}
        for remaining in service.remaining.values():
            assert remaining is not None and 0 < remaining <= 31  # 30 s deadline, plus rounding
    finally:
        await client.close()
        await server.stop(0)
