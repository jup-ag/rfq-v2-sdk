"""Tests for :mod:`rfq_sdk.streaming` end-to-end via an in-process gRPC server.

Mirrors the streaming-related behaviour exercised by the Rust SDK examples:
the client sends a quote, the server echoes a NEW :class:`QuoteUpdate`, and
the client receives it with stats updated correctly.
"""

import asyncio
import socket
from datetime import timedelta

import grpc
import pytest

from rfq_sdk.protos.market_maker_pb2 import QuoteUpdate, SwapMessageType, SwapUpdate, UpdateType
from rfq_sdk.protos.market_maker_pb2_grpc import (
    MarketMakerIngestionServiceServicer,
    add_MarketMakerIngestionServiceServicer_to_server,
)
from rfq_sdk import MarketMakerClient, MarketMakerQuoteBuilder, MarketMakerSwap, StreamConfig
from rfq_sdk.streaming import swap_update_helpers, update_helpers


class _EchoService(MarketMakerIngestionServiceServicer):
    """Mock service that echoes a NEW update for each quote and pongs each ping."""

    async def StreamQuotes(self, request_iterator, context):  # noqa: N802
        async for quote in request_iterator:
            if quote.maker_id == "abort":
                await context.abort(grpc.StatusCode.UNAVAILABLE, "server restarting")
            yield QuoteUpdate(update_type=UpdateType.UPDATE_TYPE_NEW)

    async def StreamSwap(self, request_iterator, context):  # noqa: N802
        async for swap in request_iterator:
            if swap.message_type == SwapMessageType.SWAP_MESSAGE_TYPE_PING:
                yield SwapUpdate(message_type=SwapMessageType.SWAP_MESSAGE_TYPE_PONG)
            elif swap.message_type == SwapMessageType.SWAP_MESSAGE_TYPE_SWAP_SUBMIT:
                yield SwapUpdate(
                    message_type=SwapMessageType.SWAP_MESSAGE_TYPE_TRANSACTION_CONFIRMED,
                    swap_uuid=swap.swap_uuid,
                    transaction_signature="signature_xyz",
                )


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@pytest.fixture
async def echo_endpoint():
    server = grpc.aio.server()
    add_MarketMakerIngestionServiceServicer_to_server(_EchoService(), server)
    port = _free_port()
    server.add_insecure_port(f"127.0.0.1:{port}")
    await server.start()
    try:
        yield f"http://127.0.0.1:{port}"
    finally:
        await server.stop(0)


def _quote(seq: int = 1, maker: str = "m"):
    return (
        MarketMakerQuoteBuilder()
        .maker_id(maker)
        .sol_usdc_pair()
        .maker_address("a")
        .lot_size_base(1)
        .sequence_number(seq)
        .bid_level(1, 100)
        .build()
    )


@pytest.mark.asyncio
async def test_quote_stream_round_trip(echo_endpoint):
    client = await MarketMakerClient.connect(echo_endpoint)
    stream = await client.start_streaming()
    try:
        await stream.send(_quote())
        update = await stream.receive_update_timeout(2.0)
        assert update is not None
        assert update_helpers.is_new_quote(update)

        stats = await stream.get_stats()
        assert stats.messages_sent == 1
        assert stats.updates_received == 1
    finally:
        await stream.close()
        await client.close()


@pytest.mark.asyncio
async def test_quote_stream_async_iterator(echo_endpoint):
    """The ``updates()`` helper exposes an async iterator (matches Rust API)."""
    client = await MarketMakerClient.connect(echo_endpoint)
    stream = await client.start_streaming()
    try:
        await stream.send(_quote())
        await stream.send(_quote(seq=2))

        seen = 0
        async for update in stream.updates():
            assert update_helpers.is_new_quote(update)
            seen += 1
            if seen >= 2:
                break
        assert seen == 2
    finally:
        await stream.close()
        await client.close()


@pytest.mark.asyncio
async def test_swap_stream_ping_pong(echo_endpoint):
    client = await MarketMakerClient.connect(echo_endpoint)
    stream = await client.start_swap_streaming()
    try:
        await stream.send(
            MarketMakerSwap(
                message_type=SwapMessageType.SWAP_MESSAGE_TYPE_PING,
                swap_uuid="",
                signed_transaction="",
            )
        )
        update = await stream.receive_update_timeout(2.0)
        assert update is not None
        assert swap_update_helpers.is_pong(update)
    finally:
        await stream.close()
        await client.close()


@pytest.mark.asyncio
async def test_swap_stream_submit_returns_confirmation(echo_endpoint):
    client = await MarketMakerClient.connect(echo_endpoint)
    stream = await client.start_swap_streaming()
    try:
        await stream.send(
            MarketMakerSwap(
                message_type=SwapMessageType.SWAP_MESSAGE_TYPE_SWAP_SUBMIT,
                swap_uuid="abc-123",
                signed_transaction="signed_tx_data",
            )
        )
        update = await stream.receive_update_timeout(2.0)
        assert swap_update_helpers.is_transaction_confirmed(update)
        details = swap_update_helpers.extract_confirmation_details(update)
        assert details == ("abc-123", "signature_xyz")
    finally:
        await stream.close()
        await client.close()


@pytest.mark.asyncio
async def test_send_after_close_raises(echo_endpoint):
    """Mirrors Rust behaviour: sending on a closed stream is an error."""
    from rfq_sdk import StreamingError

    client = await MarketMakerClient.connect(echo_endpoint)
    stream = await client.start_streaming()
    await stream.close()
    try:
        with pytest.raises(StreamingError):
            await stream.send(_quote())
    finally:
        await client.close()


@pytest.mark.asyncio
async def test_stream_survives_receive_timeout(echo_endpoint):
    from rfq_sdk import TimeoutError as SdkTimeoutError

    client = await MarketMakerClient.connect(echo_endpoint)
    stream = await client.start_streaming()
    try:
        await stream.send(_quote(1))
        assert await stream.receive_update_timeout(2.0) is not None

        with pytest.raises(SdkTimeoutError):
            await stream.receive_update_timeout(0.2)

        await stream.send(_quote(2))
        assert await stream.receive_update_timeout(2.0) is not None
    finally:
        await stream.close()
        await client.close()


@pytest.mark.asyncio
async def test_send_after_server_abort_raises(echo_endpoint):
    from rfq_sdk import StreamingError

    client = await MarketMakerClient.connect(echo_endpoint)
    stream = await client.start_streaming()
    try:
        await stream.send(_quote(1, maker="abort"))
        await asyncio.sleep(0.5)
        with pytest.raises(StreamingError):
            await stream.send(_quote(2))
    finally:
        await stream.close()
        await client.close()


@pytest.mark.asyncio
async def test_only_messages_from_the_server_are_a_sign_of_life(echo_endpoint):
    client = await MarketMakerClient.connect(echo_endpoint)
    stream = await client.start_streaming()
    config = StreamConfig(inactivity_timeout=timedelta(seconds=0.2))
    try:
        await asyncio.sleep(0.3)
        await stream.send(_quote())
        assert not await stream.is_healthy(config)

        while stream._inbox.empty():
            await asyncio.sleep(0.01)
        assert await stream.is_healthy(config)  # the answer counts before somebody reads it

        assert await stream.receive_update_timeout(2.0) is not None
        # As if the wall clock had been set forward, like at the start of daylight saving time
        stream._stats.last_activity -= timedelta(hours=1)
        assert await stream.is_healthy(config)
    finally:
        await stream.close()
        await client.close()


class _FakeCall:
    """Stands in for a grpc.aio call; ``read`` runs ``behaviour`` then returns EOF."""

    def __init__(self, behaviour):
        self._behaviour = behaviour

    async def read(self):
        await self._behaviour()
        return grpc.aio.EOF

    def done(self):
        return False

    def cancel(self):
        return True


@pytest.mark.asyncio
async def test_unexpected_reader_error_surfaces_as_streaming_error():
    from rfq_sdk import StreamingError
    from rfq_sdk.streaming import StreamHandle

    async def boom():
        raise ValueError("decode failed")

    handle = StreamHandle(asyncio.Queue(), _FakeCall(boom))
    with pytest.raises(StreamingError) as info:
        await asyncio.wait_for(handle.receive_update(), 2.0)
    assert isinstance(info.value.__cause__, ValueError)
    await handle.close()


@pytest.mark.asyncio
async def test_concurrent_receivers_all_see_end_of_stream():
    from rfq_sdk.streaming import StreamHandle

    async def delay():
        await asyncio.sleep(0.1)

    handle = StreamHandle(asyncio.Queue(), _FakeCall(delay))
    results = await asyncio.wait_for(
        asyncio.gather(handle.receive_update(), handle.receive_update()), 2.0
    )
    assert results == [None, None]
    await handle.close()
