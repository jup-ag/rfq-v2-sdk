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
your key must appear only in that fill as its fill authority, somebody else must pay the transaction
fee, and the pair, prices and size must match one of your last two quotes: a customer may still be
signing a swap on the previous one. Quotes older than 30 seconds do not count, and no quote is signed
for more than its volume. The examples then sign only your own signature slot. The checks use
[`fill-decoder`](fill-decoder) (the Python example calls its `decode-tx` CLI).

Swaps are version 0 transactions today, and they can become version 1 transactions (first byte `0x81`,
signatures at the end, no lookup tables). Both examples sign both. Check that your own bot does too: in
Rust, reading version 1 takes `solana-sdk` 4.1 with `wincode`, because `bincode` cannot do it, and in
Python it takes `solders` 0.29, which needs Python 3.10.

What to know before you run them with real money:

- The volume is counted per side of a quote, not per price level. Many small swaps can together take
  the whole side at your best price.
- Some transactions do not tell the size of the trade, for example when your trade is a later step of a
  route. Every level they list then counts as sold, usually the whole side. So such a swap is usually
  signed only on a quote that has sold nothing on that side yet, and it uses up that side of that quote.
- A swap counts when it is signed, even if it never reaches the chain. Your next quote starts from zero.
- The price of a swap can be up to 0.01 % worse for you than your quote, because the server rounds prices.
- A signed swap stays valid until it expires, up to 35 seconds. A customer can wait and send it only when
  the price has moved in their favour. With good timing they can do that with six of your quotes at once,
  so quote only what you can afford six times.
- When your price moves by nearly your spread or more, some prices of your previous quote no longer count:
  those at which a customer could buy from you and sell back to you at a profit.
- The examples believe what your Solana RPC says about address lookup tables. Use a provider you trust.
  It must answer within 2 seconds: a slower answer counts as none, and a swap that cannot be checked is
  refused.
- Keep the clock of your machine in sync. When it is more than 5 seconds behind, good swaps are refused.
  When it is ahead, the examples sign swaps that stay valid for longer.

## Prices

Both examples ask DatAPI for new prices before every quote and convert them from dollars to USDC.
They neither quote nor sign for a pair that has no good price at that moment: the request fails, the
feed stands still, the token has no price, or its price is more than 10 % away from the last good one.
After a real move of that size, restart the example to accept the new price. A token below about $0.00034
is not quoted either: prices are whole millionths of a USDC, which leaves no room for a spread.

The examples check that the block number of the SOL price grows from request to request, not how old a
price is. The price of another token comes from its last trade, which can be up to 7 days ago: check its
`blockId` too before you quote a token that trades rarely.

## Running all day

Both examples exit with code 1 when a stream ends, or when the server no longer answers their pings or
quotes for 2 minutes. They do not reconnect by themselves. Run them under a tool that starts them again
after a short pause, such as systemd with `Restart=always` and `RestartSec=5`. Every start opens both
streams again and asks the server for the last sequence number.

Every start also takes the first prices as they are. So a restart, also an automatic one, ends the pause
after a price jump. When you see such a pause in the log, check the price. If it is wrong, stop the service
(`systemctl stop <name>`) until it is right again. Do not only end the example: systemd starts it again,
and it then accepts the wrong price.

A service does not search `~/.cargo/bin`: for the Python example, set `FILL_DECODER_BIN` to the full path
of `decode-tx`.

## SDKs

### Rust SDK

High-performance async SDK built on Tokio. See [`rust-sdk/README.md`](rust-sdk/README.md)

```bash
cd rust-sdk
cargo run --example production_streaming
```

**Requirements:** Rust 1.88+ (the example needs 1.89+), Tokio runtime

---

### Python SDK

Python SDK with asyncio support. See [`python-sdk/README.md`](python-sdk/README.md)

```bash
cargo install --locked --path fill-decoder --features cli   # needs Rust 1.88+; the example checks swaps with decode-tx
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


