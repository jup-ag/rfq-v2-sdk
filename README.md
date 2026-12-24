# Jupiter RFQ v2 Market Maker SDK

SDKs for Jupiter's RFQ v2 Market Maker service via gRPC streaming. Available in **Rust** and **Python**.

## Features

- Bidirectional streaming for quotes and swaps
- Real-time quote submission with custom pricing
- Solana transaction signing
- Type-safe APIs with builder patterns
- Production ready with TLS and health monitoring

## API schema: use server reflection

The RFQ server supports [gRPC server reflection](https://grpc.io/docs/guides/reflection/).
Reflection is the only source of truth for the API: its services, messages and fields.

[`protos/market_maker.proto`](protos/market_maker.proto) is only the snapshot the SDKs in this
repo are built from, and it can lag behind the server. Do not use it as the API reference or to
generate your own client. Ask the server instead, for example with
[grpcurl](https://github.com/fullstorydev/grpcurl):

```bash
HOST=<rfq-endpoint-host>:443
grpcurl -H "x-api-key: $MM_AUTH_TOKEN" $HOST list
grpcurl -H "x-api-key: $MM_AUTH_TOKEN" $HOST describe market_maker.MarketMakerIngestionService
grpcurl -H "x-api-key: $MM_AUTH_TOKEN" $HOST describe market_maker.MarketMakerQuote
```

To generate a client in another language, export the server's descriptors with
`grpcurl -protoset-out market_maker.protoset ... describe market_maker.MarketMakerIngestionService`
and pass that file to `protoc --descriptor_set_in=market_maker.protoset`.

## Swap signing

Both examples check every swap before they sign it. The transaction must hold exactly one RFQ fill,
your key must appear only in that fill as its fill authority, and the pair, prices and size must
match the quotes you last sent. They then sign only your own signature slot. The checks use
[`fill-decoder`](fill-decoder) (the Python example calls its `decode-tx` CLI).

## SDKs

### Rust SDK

High-performance async SDK built on Tokio. See [`rust-sdk/README.md`](rust-sdk/README.md)

```bash
cd rust-sdk
cargo run --example production_streaming
```

**Requirements:** Rust 1.70+, Tokio runtime

---

### Python SDK

Python SDK with asyncio support. See [`python-sdk/README.md`](python-sdk/README.md)

```bash
cargo install --path fill-decoder --features cli   # the example checks swaps with decode-tx
cd python-sdk
pip install -e ".[dev]"
python examples/production_streaming.py
```

**Requirements:** Python 3.8+ (the example needs 3.9+), grpcio, protobuf. The example also needs
the `dev` extra (solders, base58, requests) and the `decode-tx` binary.

## Environment Variables

The examples exit with an error when a required variable is missing or invalid. They never fall
back to a generated key, placeholder credentials or made-up prices.

- `MM_MAKER_ID` - Your maker identifier (required)
- `MM_AUTH_TOKEN` - JWT authentication token (required)
- `SOLANA_PRIVATE_KEY` - Base58 encoded private key, used to sign swaps (required)
- `SOLANA_RPC_URL` - Solana RPC, used to resolve address lookup tables when checking a swap (required)
- `RFQ_ENDPOINT` - RFQ gRPC endpoint, such as `https://<rfq-endpoint-host>` (required)
- `DATAPI_URL` - Price feed (optional, default `https://datapi.jup.ag`)
- `FILL_DECODER_BIN` - Python example only: path to `decode-tx` (optional, default `decode-tx` on `PATH`)

## License

MIT


