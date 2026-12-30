# fill-decoder

Decoder and analysis utilities for RFQ v2 `fill_exact_in` transactions on Solana. It reads legacy, version 0 and version 1 transactions.

Each decoded instruction exposes a `fill_mints` field with the resolved input, output, base, and quote mints, plus labels on all 11 `fill_exact_in` accounts — works for both direct fills and fills inside every Jupiter route instruction, including multi-step routes where the RFQ is one leg among many. Mints sitting in address-table lookups appear as `LookupReadonly[N]` placeholders unless an RPC URL is provided to fetch the lookup tables.

A route is only decoded when the decoder knows the type of every step in it. The types come from Jupiter's published interface, a copy of which is in [`idls/aggregator.json`](idls/aggregator.json). When Jupiter adds new ones, update that file with `anchor idl fetch JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4` and add them to `enum Swap` and `enum CandidateSwap` in [`src/aggregator.rs`](src/aggregator.rs) in the same order. The interface of the RFQ program itself is in [`idls/rfq_v2.json`](idls/rfq_v2.json).

## Building the CLI

The `decode-tx` binary requires the `cli` feature:

```bash
cargo build --release --features cli
```

The binary will be at `target/release/decode-tx`.

## Usage

### Decode a base-64 encoded transaction

```bash
decode-tx --base64 <BASE64_DATA>
```

### Fetch and decode by transaction signature

Requires an RPC URL, either via `--rpc-url` or the `RPC_URL` environment variable:

```bash
export RPC_URL=https://api.mainnet-beta.solana.com
decode-tx --tx <SIGNATURE>
```

### Check fill-exclusivity for maker accounts

Verify that specific public keys only appear in fill instructions (not in unrelated instructions):

```bash
decode-tx --tx <SIGNATURE> --check <PUBKEY1> --check <PUBKEY2>
```

The normal output is printed first, then `decode-tx` exits with status 1 if any checked key is not exclusive to a single fill instruction.

No key counts as exclusive while an account is still a `LookupReadonly[N]` or `LookupWritable[N]` placeholder, because it can hide a second fill. So a transaction with lookup tables needs an RPC URL here, and a bot that uses the library has to call `resolve_address_lookups` before `check_fill_exclusivity`.

### JSON output

Use `--json` for machine-readable output instead of the default human-readable table:

```bash
decode-tx --tx <SIGNATURE> --json
```

Flags can be combined:

```bash
decode-tx --tx <SIGNATURE> --rpc-url <URL> --check <PUBKEY> --json
```

## Options

| Flag | Description |
|------|-------------|
| `--base64 <DATA>` | Base-64 encoded Solana transaction to decode locally |
| `--tx <SIGNATURE>` | Transaction signature to fetch from Solana RPC |
| `--rpc-url <URL>` | Solana RPC URL (overrides `RPC_URL` env var) |
| `--check <PUBKEY>` | Public key to check for fill-exclusivity (repeatable); exit status 1 if any is not exclusive |
| `--json` | Emit JSON output |
| `--version` | Print the version |
