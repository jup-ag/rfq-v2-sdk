"""Tests for :mod:`rfq_sdk.builders`.

Mirrors the validation behaviour of the Rust ``MarketMakerQuoteBuilder``.
"""

import pytest

from rfq_sdk import (
    Cluster,
    MarketMakerQuoteBuilder,
    ValidationError,
)


def _builder():
    return (
        MarketMakerQuoteBuilder()
        .maker_id("test-maker")
        .sol_usdc_pair()
        .maker_address("11111111111111111111111111111111")
        .lot_size_base(1000)
        .sequence_number(1)
    )


def test_build_succeeds_with_required_fields():
    quote = (
        _builder()
        .bid_level(1_000_000_000, 150_000_000)
        .ask_level(1_000_000_000, 151_000_000)
        .build()
    )
    assert quote.maker_id == "test-maker"
    assert quote.cluster == Cluster.CLUSTER_MAINNET
    assert len(quote.bid_levels) == 1
    assert len(quote.ask_levels) == 1
    assert quote.bid_levels[0].price == 150_000_000
    assert quote.ask_levels[0].price == 151_000_000
    assert quote.token_pair.base_token.symbol == "SOL"


def test_build_sets_the_timestamp():
    quote = _builder().bid_level(1, 1).build()
    assert quote.timestamp > 0


def test_missing_maker_id_raises():
    with pytest.raises(ValidationError, match="maker_id is required"):
        (
            MarketMakerQuoteBuilder()
            .sol_usdc_pair()
            .maker_address("a")
            .lot_size_base(1)
            .bid_level(1, 1)
            .build()
        )


def test_missing_token_pair_raises():
    with pytest.raises(ValidationError, match="token_pair is required"):
        (
            MarketMakerQuoteBuilder()
            .maker_id("m")
            .maker_address("a")
            .lot_size_base(1)
            .bid_level(1, 1)
            .build()
        )


def test_missing_levels_raises():
    with pytest.raises(ValidationError, match="at least one bid or ask level"):
        _builder().build()


def test_zero_price_raises():
    with pytest.raises(ValidationError, match="price cannot be zero"):
        _builder().bid_level(1000, 0).build()


def test_zero_volume_raises():
    with pytest.raises(ValidationError, match="volume cannot be zero"):
        _builder().bid_level(0, 1000).build()


def test_missing_maker_address_raises():
    with pytest.raises(ValidationError, match="maker_address is required"):
        (
            MarketMakerQuoteBuilder()
            .maker_id("m")
            .sol_usdc_pair()
            .lot_size_base(1)
            .bid_level(1, 1)
            .build()
        )


def test_missing_lot_size_base_raises():
    with pytest.raises(ValidationError, match="lot_size_base is required"):
        (
            MarketMakerQuoteBuilder()
            .maker_id("m")
            .sol_usdc_pair()
            .maker_address("a")
            .bid_level(1, 1)
            .build()
        )


def test_missing_sequence_number_raises():
    with pytest.raises(ValidationError, match="sequence_number is required"):
        (
            MarketMakerQuoteBuilder()
            .maker_id("m")
            .sol_usdc_pair()
            .maker_address("a")
            .lot_size_base(1)
            .bid_level(1, 1)
            .build()
        )
