# rust-matching-engine

[![CI](https://github.com/DevPatel433/rust-matching-engine/actions/workflows/ci.yml/badge.svg)](https://github.com/DevPatel433/rust-matching-engine/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/rust-1.75%2B-orange)
![License](https://img.shields.io/badge/license-MIT-blue)
![unsafe](https://img.shields.io/badge/unsafe-forbidden-success)

A deterministic, allocation-light **limit order book and matching engine** in safe Rust
(`#![forbid(unsafe_code)]`), built for market-microstructure research and
low-latency experimentation.

* Strict **price-time priority** matching, maker-price execution
* Order types: limit, market; TIF: GTC / IOC / FOK; **post-only**
* Cancel in **O(1)**; amend with correct queue-priority semantics
  (size-down keeps priority, price change or size-up loses it)
* **Deterministic replay**: no clocks, no randomness inside the engine; the same
  command stream always yields a bit-identical event stream
* Compact **binary wire format** for recording / replaying command streams
* **Microstructure features** (spread, mid, microprice, L1 / L-n imbalance, depth)
  with CSV export for ML pipelines
* **Differential-tested** against a naive reference implementation with `proptest`

## Quick start

```bash
cargo test                                   # unit + property + differential tests
cargo run --release -- --orders 2000000      # replay synthetic flow, print throughput & latency
cargo run --release -- --features-csv lob.csv --sample-every 500 --depth 10
cargo bench                                  # criterion micro-benchmarks
```

```rust
use orderbook::{Command, Engine, NewOrder, Side, Event};

let mut engine = Engine::new();
engine.apply(1, Command::New(NewOrder::limit(1, Side::Ask, 101, 10)));
let events = engine.apply(2, Command::New(NewOrder::market(2, Side::Bid, 4)));
assert!(matches!(events[0], Event::Accepted { id: 2 }));
assert!(matches!(events[1], Event::Trade(t) if t.price == 101 && t.qty == 4));
```

## Project layout

```
rust-matching-engine/
├── src/
│   ├── lib.rs        crate root and docs
│   ├── types.rs      Side, NewOrder, Trade, Event, reject/cancel reasons
│   ├── book.rs       OrderBook: matching, cancel, modify, invariant checker
│   ├── engine.rs     Command -> Event façade with running statistics
│   ├── codec.rs      binary wire format (encode / decode)
│   ├── features.rs   spread, mid, microprice, imbalance, depth
│   ├── sim.rs        seeded synthetic order-flow generator
│   ├── hash.rs       fast u64 id hasher
│   └── main.rs       `obsim` replay / benchmark CLI
├── tests/differential.rs   property tests vs. a naive reference engine
├── benches/book.rs         criterion benchmarks
└── .github/workflows/ci.yml
```

### Sample `obsim` output

```text
$ cargo run --release -- --orders 2000000 --seed 42
captured 2000000 commands, 60.7 MiB on the wire
replayed in 0.240s  ->  8.35 M commands/s
latency (apply only, includes ~20-30ns timer overhead): p50=63ns p90=140ns p99=284ns p99.9=515ns max=266917ns
trades=1219648 traded_qty=33580640 rejects=539901 resting_orders=15298 bid_levels=148 ask_levels=138
book invariants: OK
```

## Design

```
            ┌────────────── Engine ──────────────┐
 Command ──▶│  OrderBook::{submit,cancel,modify} │──▶ &[Event]  (reused buffer)
            └─────────────────┬──────────────────┘
                              │
        bids: BTreeMap<Price, Level>   asks: BTreeMap<Price, Level>
                              │
        Level { head, tail, total, count }  ── intrusive FIFO ──▶ Node arena (Vec<Node>)
                                                                  + free list
        index: id ─▶ arena slot   (fast multiplicative hasher)
```

| Decision | Why |
|---|---|
| Arena + intrusive doubly linked list per level | No per-order heap allocation; O(1) unlink on cancel; FIFO order *is* time priority |
| `u32` arena indices | Half the pointer size of `usize`, better cache density |
| Events pushed into a caller-owned `Vec` | Zero allocation on the hot path in steady state |
| Integer ticks and lots | No floating-point on the matching path; exact, reproducible arithmetic |
| Caller-supplied timestamps | Determinism; replay and backtests are exact |
| Custom `u64` hasher | Order ids are trusted internal keys; SipHash is unnecessary cost |
| `BTreeMap` price ladder | Simple, correct, good locality for sparse ladders. A dense tick-indexed array is the obvious next optimisation (see roadmap) |

### Complexity

| Operation | Cost |
|---|---|
| Rest at existing level | O(log L) |
| Cancel | O(1), plus O(log L) if the level empties |
| Each fill while matching | O(log L) level lookup + O(1) dequeue |
| Best bid / ask | O(log L) |

`L` = number of non-empty price levels.

### Semantics worth knowing

* Trades always execute at the **resting (maker) price**.
* A partially filled maker **keeps** its queue position.
* `modify` with the same price and a smaller quantity keeps priority; anything
  else is cancel/replace, loses priority, and may cross and trade immediately.
* Market orders never rest; unfilled remainder is reported as `Cancelled { reason: Unfilled }`.
* FOK is checked up-front against available crossing liquidity, so a rejected FOK
  never touches the book. Post-only orders that would cross are rejected, not slid.
* Not modelled (deliberately): self-trade prevention, stop orders, iceberg/hidden
  liquidity, auctions, fees. See roadmap.

## Wire format

Little-endian, 17–37 bytes per message. See [`src/codec.rs`](src/codec.rs).

## Testing strategy

1. **Unit tests** for every order type and priority rule.
2. **Differential property test**: random command sequences (small id/price
   ranges to force collisions, crosses, duplicates) are run through both the
   optimised book and a ~100-line O(n) reference; event streams must be identical.
3. **Structural invariants** (`OrderBook::validate`) checked after every command:
   link integrity, level totals/counts, index consistency, never-crossed book.
4. **Conservation**: for every accepted order, `traded + rested + cancelled == submitted`.
5. **Determinism**: replaying a stream twice yields identical events and stats.

## Benchmarks

`cargo bench` runs criterion suites for mixed order flow and for single-operation
paths on a warmed book. `obsim` reports end-to-end throughput and per-command
latency percentiles (apply step only; includes ~20–30 ns of timer overhead).

### Reference results

Measured in a shared Linux cloud container (x86-64, Rust 1.75, `--release`, LTO,
no CPU pinning), so treat them as indicative rather than peak numbers.

**`obsim` — 2M synthetic commands, decode + apply, per-command timing**

| Seed | Throughput | p50 | p90 | p99 | p99.9 | Invariants |
|---|---|---|---|---|---|---|
| 1  | 6.9 M cmds/s | 81 ns | 151 ns | 288 ns | 523 ns | OK |
| 7  | 8.3 M cmds/s | 69 ns | 127 ns | 255 ns | 467 ns | OK |
| 42 | 8.2 M cmds/s | 69 ns | 137 ns | 271 ns | 483 ns | OK |

Each run produced ~1.2 M trades with 15–26 k resting orders across 120–190 price
levels per side. About 27% of generated commands are rejected, mostly cancels of
orders that already filled. Latencies include ~20–30 ns of timer overhead, and
the worst-case outliers (0.2–0.7 ms) are most likely scheduler noise on a shared
machine.

**`cargo bench` (criterion, engine only, no decode or per-op timing)**

| Benchmark | Time |
|---|---|
| `flow/mixed_100k` | ~5.4 ms per 100 k commands (~18 M cmds/s) |
| `single/rest_limit_on_warm_book` (rest + cancel) | ~74 ns |
| `single/market_sweep_warm_book` (replenish + sweep) | ~77 ns |

The criterion figure is about 2x the `obsim` figure because it excludes decoding
and per-command timing; both are valid, they measure different things.

Tips for stable numbers: `cargo run --release`, pin the CPU
(`taskset -c 2 ./target/release/obsim`), disable frequency scaling, and run several seeds.

## Roadmap

- [ ] Dense tick-indexed ladder with a bitmap for best-price lookup (replace `BTreeMap`)
- [ ] Self-trade prevention modes
- [ ] Single-writer pipeline: SPSC ring buffer between a decoder thread and the matching thread
- [ ] Replay of real exchange feeds (e.g. ITCH-style) into the command format
- [ ] Snapshot / restore of book state
- [ ] `no_std` + `alloc` build

## Author

Dev Patel — [github.com/DevPatel433](https://github.com/DevPatel433)

## License

MIT. See [LICENSE](LICENSE).
