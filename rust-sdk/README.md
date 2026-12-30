# Jupiter RFQ v2 Rust SDK

A Rust SDK for interacting with Jupiter's RFQ (Request for Quote) v2.

## Examples

Check out the `examples/` directory for complete examples:

- [`production_streaming.rs`](examples/production_streaming.rs) - Production-ready streaming with price feeds and volume-based pricing

Run an example:

```bash
export SOLANA_PRIVATE_KEY=<base58 secret key of the maker wallet>
export MM_AUTH_TOKEN=<JWT issued for your maker>
export MM_MAKER_ID=<your maker id>
export SOLANA_RPC_URL=<Solana RPC endpoint>
export RFQ_ENDPOINT=https://<rfq-endpoint-host>
cargo run --example production_streaming
```

Required environment variables (the example exits with an error if any is missing or invalid):

| Variable | Purpose |
|---|---|
| `SOLANA_PRIVATE_KEY` | Base58 secret key used to sign swaps |
| `MM_AUTH_TOKEN` | Auth token for the RFQ service |
| `MM_MAKER_ID` | Your maker id |
| `SOLANA_RPC_URL` | RPC used to fetch address lookup tables so each swap can be verified before signing |
| `RFQ_ENDPOINT` | RFQ gRPC endpoint, such as `https://<rfq-endpoint-host>` |

`DATAPI_URL` is optional (default `https://datapi.jup.ag`).

The example checks every price before it quotes it and every swap before it signs it, see "Prices" and
"Swap signing" in the [root README](../README.md). It has no fallback prices: if the first fetch fails,
it exits. It does not reconnect by itself: read "Running all day" there before you use it for real trades.

`MarketMakerQuote::builder()` now requires `sequence_number(..)` (it no longer defaults to 1).

## Requirements

- Rust 1.88 or later, for the example 1.89 or later
- Tokio runtime for async operations

## License

MIT
