"""DatAPI client used by the production streaming example.

Mirrors ``rust-sdk/examples/helpers/datapi.rs``: a tiny HTTP wrapper over
``GET /v1/prices?ids=...`` that returns USD prices for the given tokens.
"""

from dataclasses import dataclass
from typing import Dict, Iterable

import requests

REQUEST_TIMEOUT_SECS = 5


@dataclass
class TokenPriceData:
    """Single token's price snapshot returned by DatAPI.

    Mirrors the Rust ``TokenPriceData`` struct.
    """

    usd_price: float
    block_id: int
    decimals: int
    price_change24h: float


# Mirrors Rust's ``DatapiResponse = HashMap<String, TokenPriceData>``.
DatapiResponse = Dict[str, TokenPriceData]


class DatapiClient:
    """Tiny synchronous HTTP client for the Jupiter DatAPI."""

    def __init__(self, host: str):
        self._host = host.rstrip("/")
        self._session = requests.Session()
        # The service answers 403 to the default name of requests.
        self._session.headers["User-Agent"] = "jupiter-rfq-sdk"

    def fetch_prices(self, token_ids: Iterable[str]) -> DatapiResponse:
        """Fetch prices for a list of token mints."""
        ids = ",".join(token_ids)
        url = f"{self._host}/v1/prices?ids={ids}"

        response = self._session.get(
            url, headers={"accept": "application/json"}, timeout=REQUEST_TIMEOUT_SECS
        )
        if response.status_code != 200:
            raise RuntimeError(f"HTTP error {response.status_code}")

        body = response.json()
        return {
            token: TokenPriceData(
                usd_price=float(data.get("usdPrice", 0.0)),
                block_id=int(data.get("blockId", 0)),
                decimals=int(data.get("decimals", 0)),
                price_change24h=float(data.get("priceChange24h", 0.0)),
            )
            for token, data in body.items()
        }


__all__ = ["DatapiClient", "DatapiResponse", "TokenPriceData"]
