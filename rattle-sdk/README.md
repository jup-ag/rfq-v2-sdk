# Jupiter RFQ v2 Rattle SDK (experimental)

A market maker client in [Rattle](https://github.com/anthropics/rattle), a language that looks like Rust and
checks proofs about the code.

> **Do not use it for real trades.** Rattle is a research preview that is neither maintained nor audited, and
> its authors ask not to use it in production. The gRPC, HTTP/2 and TLS libraries below are as new. This SDK
> has only been tested against a mock server. Use the [Rust](../rust-sdk/README.md) or
> [Python](../python-sdk/README.md) SDK for real trades.

## Usage

This is shortened: each `?` stands for your own error handling. The [example](examples/streaming/src/main.rt)
is a whole program.

```rattle
let client = Client::connect(&handle, Config { endpoint, auth_token, timeout }).await?;
let last = client.get_last_sequence_number(&maker_id).await?;
let quotes = client.stream_quotes().await?;

let draft = Draft {
    maker_id,
    maker_address,
    sequence_number: last.checked_add(1)?,
    cluster: Cluster::CLUSTER_MAINNET,
    pair: Pair::sol_usdc(),
    lot_size_base: 1000,
    expiry_secs: 30,
    bids: vec![Level { volume: 1_000_000_000, price: 150_000_000 }], // 1 SOL at 150 USDC
    asks: vec![Level { volume: 1_000_000_000, price: 151_000_000 }],
};
let quote = draft.build(now_micros())?; // an error if a level is zero, or if there is none
quotes.send(quote).await?;
let update = quotes.next().await?;
```

The other calls are `get_all_orderbooks`, `get_quotes` and `stream_swap`. Messages from the server are the
types generated from [`protos/market_maker.proto`](../protos/market_maker.proto). There every field is an
`Option`, also the required ones, so a message that lacks one does not fail by itself.

## What is proved

`bazel run //:rfq_sdk.dev` checks these. If a change breaks one, it fails and says where:

- Only `Draft::build` makes a quote. It has at least one level, no price or volume of zero, and every field
  that the server requires.
- The quote says what the draft says: no price ends up as a volume, no bid as an ask, no devnet as mainnet.
- A last sequence number counts only if the server reports success with it.
- Only an endpoint that starts with `http://` counts as unencrypted.
- The code of this SDK has no undefined behaviour, no integer overflow and no index out of bounds.

These are left to the tests: that every other endpoint gets TLS, and the numbers of the swap message types.
Nothing shows that a message arrives, or that nothing panics. rustls and AWS-LC, which do the encryption, are
trusted.

That check takes seconds, and believes what the libraries promise. `bazel build //:rfq_sdk` proves them too, down
to Rattle's standard library. It takes several minutes, and fits in 11 GB of memory and 7 GB of disk.

**Building the example checks no proof.** It has `proved = False`, since a proof could only assume what rustls
does. Rattle then has no checks at run time either, so a wrong index can corrupt memory instead of stopping the
program. Check your own code too, as `bazel run //examples/streaming:check.dev` does for the example.

## What is missing

- Nothing here checks or signs a swap. The examples of the other SDKs do, and
  [Swap signing](../README.md#swap-signing) says what to look at before you sign one.
- There is no HTTP/2 keepalive. Send `SwapMessage::Ping` on a quiet connection, as the example does.
- There are no stream statistics.
- The server must support TLS 1.3.

## Build

You need x86-64 Linux with AVX2, gcc, [Bazelisk](https://bazel.build/install/bazelisk) installed as `bazel`, and
a checkout of Rattle **beside this repository**:

```bash
git clone https://github.com/anthropics/rattle && git -C rattle checkout 3237c1496bb7566637d2bacf51c67d8c984d4e56
```

Then build its compiler
[from source](https://github.com/anthropics/rattle/blob/3237c1496bb7566637d2bacf51c67d8c984d4e56/rattle/README.md#building-from-source),
which takes four to six hours and 32 GiB of memory.

The libraries are pinned in [`MODULE.bazel`](MODULE.bazel) and made for that commit of Rattle: `rattle-grpc`,
`rattle-h2`, `rattle-tls`, `rattle-async`, `rattle-service` and `rattle-transport`, all by
[by77er](https://github.com/by77er). `rattle-h2` gets [a patch](patches/rattle-h2-idle.patch): without it, a stream
that waits for the server keeps a CPU core busy. With it, that only happens while two tasks wait for the same
thing on one stream, so let one task send and one receive.

## Example

[`examples/streaming`](examples/streaming/src/main.rt) quotes SOL/USDC at two fixed prices and prints what the
server says. It has no key and signs nothing, so **every swap on its quotes fails**: only run it with a maker
that is meant for tests. It stops with status 1 when a stream ends, or when the server answers no quote or no
ping for 30 seconds.

```bash
export RFQ_ENDPOINT=https://<rfq-endpoint-host>
export MM_MAKER_ID=<your maker id>
export MM_MAKER_ADDRESS=<Solana address of the maker>
export MM_AUTH_TOKEN=<JWT issued for your maker>
bazel run //examples/streaming -- 150000000 151000000 1000000000   # bid, ask, volume
```

The prices are in millionths of a USDC for one SOL, and the volume is in lamports. With `http://` in place of
`https://`, anyone on the way can read the token, so use that only for a server on your own machine.

## Tests

```bash
bazel run //:rfq_sdk.dev              # the proofs of this SDK: takes seconds after the first time
bazel run //examples/streaming:check.dev
bazel test //:unit
pip install -e "../python-sdk[dev]"   # the mock server uses its protobuf stubs
bazel build //examples/streaming //tests:senders && pytest tests
```

## License

MIT. The patch for `rattle-h2` has the license of that library, Apache 2.0.
