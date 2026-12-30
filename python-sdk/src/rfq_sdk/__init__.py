"""Jupiter RFQv2 SDK for Python.

This SDK provides a Python interface for the RFQv2 Ingestion Service.

Key entry points:

* :class:`MarketMakerClient` — async gRPC client (unary RPCs + streaming).
* :class:`MarketMakerQuoteBuilder` — fluent builder for quotes.
* :mod:`rfq_sdk.streaming` — :class:`StreamHandle` (aliased as
  :class:`QuoteStreamHandle` / :class:`SwapStreamHandle`),
  :class:`update_helpers`, :class:`swap_update_helpers`.
* :mod:`rfq_sdk.error` — :class:`MarketMakerError` and subclasses.

Each submodule defines its own ``__all__``; the names below are the
convenience re-exports available directly on ``rfq_sdk``.
"""

import os

__version__ = "0.2.0"

# With Python 3.9, gRPC's fork handling often crashes the processes that a bot starts, such as
# decode-tx. gRPC reads this when it is imported.
os.environ.setdefault("GRPC_ENABLE_FORK_SUPPORT", "0")

# --- Submodules (re-exported as `rfq_sdk.<name>`) -------------------------

from . import builders, error, streaming, types

# --- Client ---------------------------------------------------------------

from .client import MarketMakerClient

# --- Errors ---------------------------------------------------------------

from .error import (
    ConfigurationError,
    ConnectionError,
    GrpcError,
    MarketMakerError,
    StreamingError,
    TimeoutError,
    ValidationError,
)

# --- Constants, configuration, helpers & protobuf types -------------------

from .types import (
    DEFAULT_ENDPOINT,
    DEFAULT_TIMEOUT_SECS,
    ClientConfig,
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
    TokenPairHelper,
    UpdateType,
)

# --- Builders -------------------------------------------------------------

from .builders import DEFAULT_QUOTE_EXPIRY_SECS, MarketMakerQuoteBuilder

# --- Streaming ------------------------------------------------------------

from .streaming import (
    ConnectionStats,
    QuoteStreamHandle,
    StreamConfig,
    StreamHandle,
    SwapStreamHandle,
    swap_update_helpers,
    update_helpers,
)

# Composed from each submodule's own ``__all__`` rather than hand-listed, so the
# export list has a single source of truth.
__all__ = [
    "__version__",
    "MarketMakerClient",
    "builders",
    "error",
    "streaming",
    "types",
    *error.__all__,
    *types.__all__,
    *builders.__all__,
    *streaming.__all__,
]
