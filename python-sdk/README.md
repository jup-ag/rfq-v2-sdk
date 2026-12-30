# Jupiter RFQ v2 Python SDK

Python SDK for interacting with Jupiter's RFQ (Request for Quote) v2.

Mirrors the Rust [`market-maker-client-sdk`](../rust-sdk) crate so the two SDKs
share the same shape, naming, and feature set.

## Installation

The Python protobuf stubs are not committed — they are generated locally from
[`../protos/market_maker.proto`](../protos/market_maker.proto). After cloning,
generate them once (they land in `src/rfq_sdk/protos/`) and install:

```bash
cd python-sdk
python -m venv ./venv && source venv/bin/activate
pip install grpcio-tools
python scripts/generate_protos.py
pip install .
```

Re-run `python scripts/generate_protos.py` whenever the `.proto` file changes.

That `.proto` file is only the SDK's build input and can lag behind the server. For the current
API, use the server's gRPC reflection (see "API schema" in the [root README](../README.md)).

## Examples

Self-contained scripts under [`examples/`](examples) — see the file headers
for what each one does:

- [`production_streaming.py`](examples/production_streaming.py)

The example needs `pip install ".[dev]"` (solders, base58, requests), Python 3.9+, and the
`decode-tx` binary, which it uses to check every swap before signing it. With Python 3.9 it refuses
swaps that are version 1 transactions, because solders reads them only with Python 3.10+:

```bash
cargo install --locked --path fill-decoder --features cli   # from the repo root, needs Rust 1.88+
export SOLANA_PRIVATE_KEY=...   # base58 maker keypair
export MM_AUTH_TOKEN=...        # RFQ auth token
export MM_MAKER_ID=...          # maker id
export SOLANA_RPC_URL=...       # RPC used by decode-tx to resolve lookup tables
export RFQ_ENDPOINT=...         # RFQ gRPC endpoint, such as https://<rfq-endpoint-host>
# optional: FILL_DECODER_BIN (default `decode-tx`), DATAPI_URL
python examples/production_streaming.py
```

All of the above are required; the example exits with an error if one is missing. It refuses to
sign any swap that is not a single fill against its own live quotes. Run `pip install ".[dev]"` and the
`cargo install` line again after every update of this repo: the example does not start with a
`decode-tx` before 0.4.0, and refuses version 1 swaps with a `solders` before 0.29.

The example does not reconnect by itself: read "Running all day" in the [root README](../README.md)
before you use it for real trades.

## Tests

```bash
pytest -m "not integration"
```

Integration tests require live services and credentials —
see [`tests/README.md`](tests/README.md).

## Requirements

Python 3.8+. Dependencies (installed by `pip install .`): grpcio, protobuf. It upgrades them when they
are too old for the stubs that it generates.
The `dev` extra adds solders and base58 (used by the example and tests), requests, and the test tooling.

## License

MIT
