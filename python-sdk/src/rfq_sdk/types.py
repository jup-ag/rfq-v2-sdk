"""Type definitions and helpers for the RFQv2 SDK.

Re-exports the generated protobuf types under stable names, defines
:class:`ClientConfig` and a helper for :class:`TokenPair`.
"""

from dataclasses import dataclass
from typing import Optional

from .protos.market_maker_pb2 import (  # re-exported for convenience
    Cluster,
    GetAllOrderbooksRequest,
    GetAllOrderbooksResponse,
    GetQuotesRequest,
    GetQuotesResponse,
    MarketMakerQuote,
    MarketMakerSwap,
    Orderbook,
    PriceLevel,
    QuoteResponse,
    QuoteUpdate,
    SequenceNumberRequest,
    SequenceNumberResponse,
    SwapMessageType,
    SwapUpdate,
    Token,
    TokenPair,
    UpdateType,
)


# --- Default constants ------------------------------------------------------

DEFAULT_TIMEOUT_SECS: int = 30
"""Default deadline for unary RPCs, in seconds."""

DEFAULT_ENDPOINT: str = "http://localhost:2408"


# --- Client configuration --------------------------------------------------

@dataclass
class ClientConfig:
    """Configuration for connecting to the RFQv2 service."""

    endpoint: str = DEFAULT_ENDPOINT
    auth_token: Optional[str] = None

    def with_auth_token(self, auth_token: str) -> "ClientConfig":
        """Set the authentication token for API access (returns ``self``)."""
        self.auth_token = auth_token
        return self


# --- TokenPair helpers ------------------------------------------------------

class TokenPairHelper:
    """Common :class:`TokenPair` instances."""

    @staticmethod
    def sol_usdc() -> TokenPair:
        """SOL/USDC token pair on mainnet."""
        return TokenPair(
            base_token=Token(
                address="So11111111111111111111111111111111111111112",
                decimals=9,
                symbol="SOL",
                owner="TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
            ),
            quote_token=Token(
                address="EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
                decimals=6,
                symbol="USDC",
                owner="TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
            ),
        )


__all__ = [
    # Constants
    "DEFAULT_TIMEOUT_SECS",
    "DEFAULT_ENDPOINT",
    # Configuration
    "ClientConfig",
    # Helpers
    "TokenPairHelper",
    # Re-exported protobuf types
    "Cluster",
    "GetAllOrderbooksRequest",
    "GetAllOrderbooksResponse",
    "GetQuotesRequest",
    "GetQuotesResponse",
    "MarketMakerQuote",
    "MarketMakerSwap",
    "Orderbook",
    "PriceLevel",
    "QuoteResponse",
    "QuoteUpdate",
    "SequenceNumberRequest",
    "SequenceNumberResponse",
    "SwapMessageType",
    "SwapUpdate",
    "Token",
    "TokenPair",
    "UpdateType",
]
