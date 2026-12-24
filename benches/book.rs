use criterion::{black_box, criterion_group, criterion_main, BatchSize, Criterion, Throughput};
use orderbook::sim::FlowGenerator;
use orderbook::{Command, Engine, NewOrder, Side, Ts};

fn warm_engine(n: usize) -> Engine {
    let mut e = Engine::with_capacity(100_000);
    for (ts, cmd) in FlowGenerator::new(1, 10_000).take(n) {
        e.apply(ts, cmd);
    }
    e
}

fn bench_mixed_flow(c: &mut Criterion) {
    let cmds: Vec<(Ts, Command)> = FlowGenerator::new(42, 10_000).take(100_000).collect();
    let mut g = c.benchmark_group("flow");
    g.throughput(Throughput::Elements(cmds.len() as u64));
    g.bench_function("mixed_100k", |b| {
        b.iter_batched(
            || Engine::with_capacity(50_000),
            |mut e| {
                for (ts, cmd) in &cmds {
                    black_box(e.apply(*ts, *cmd));
                }
                e
            },
            BatchSize::LargeInput,
        )
    });
    g.finish();
}

fn bench_single_ops(c: &mut Criterion) {
    let mut g = c.benchmark_group("single");

    g.bench_function("rest_limit_on_warm_book", |b| {
        let mut e = warm_engine(200_000);
        let mut id = 10_000_000u64;
        b.iter(|| {
            id += 1;
            // Deep passive bid: rests, never crosses.
            black_box(e.apply(0, Command::New(NewOrder::limit(id, Side::Bid, 9_000, 1))));
            black_box(e.apply(0, Command::Cancel { id }));
        })
    });

    g.bench_function("market_sweep_warm_book", |b| {
        let mut e = warm_engine(200_000);
        let mut id = 20_000_000u64;
        b.iter(|| {
            id += 1;
            // Replenish then take, keeping the book shape roughly stable.
            e.apply(0, Command::New(NewOrder::limit(id, Side::Ask, 10_050, 5)));
            id += 1;
            black_box(e.apply(0, Command::New(NewOrder::market(id, Side::Bid, 5))));
        })
    });
    g.finish();
}

criterion_group!(benches, bench_mixed_flow, bench_single_ops);
criterion_main!(benches);
