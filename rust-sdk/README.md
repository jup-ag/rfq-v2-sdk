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

Before signing, the example decodes each swap transaction with `fill-decoder` and refuses it unless
it holds exactly one fill, your key appears only in that fill, the pair and prices match the quotes
you last sent, and your key is a required signer. It signs only your own signature slot.
Prices come from DatAPI with no fallback: if the first fetch fails the example exits, and if a later
refresh fails it sends no quotes until a fetch succeeds.

`MarketMakerQuote::builder()` now requires `sequence_number(..)` (it no longer defaults to 1).

## Requirements

- Rust 1.70 or later
- Tokio runtime for async operations

## License

MIT
