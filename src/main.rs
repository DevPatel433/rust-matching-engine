//! `obsim` — replay a synthetic order flow through the engine and report
//! throughput and per-command latency percentiles. Optionally dumps LOB
//! features to CSV for downstream research pipelines.
//!
//! ```text
//! cargo run --release -- --orders 2000000 --seed 42 --features-csv lob.csv
//! ```

use std::fs::File;
use std::io::{BufWriter, Write};
use std::process::ExitCode;
use std::time::Instant;

use orderbook::codec::{decode, encode, MAX_MESSAGE_LEN};
use orderbook::features::{self, Features};
use orderbook::sim::FlowGenerator;
use orderbook::Engine;

struct Args {
    orders: usize,
    seed: u64,
    depth: usize,
    sample_every: usize,
    features_csv: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        orders: 1_000_000,
        seed: 42,
        depth: 5,
        sample_every: 1_000,
        features_csv: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut val = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--orders" => a.orders = val("--orders")?.parse().map_err(|e| format!("{e}"))?,
            "--seed" => a.seed = val("--seed")?.parse().map_err(|e| format!("{e}"))?,
            "--depth" => a.depth = val("--depth")?.parse().map_err(|e| format!("{e}"))?,
            "--sample-every" => {
                a.sample_every = val("--sample-every")?.parse().map_err(|e| format!("{e}"))?
            }
            "--features-csv" => a.features_csv = Some(val("--features-csv")?),
            "-h" | "--help" => {
                return Err("usage: obsim [--orders N] [--seed S] [--depth D] \
                            [--sample-every K] [--features-csv PATH]"
                    .into())
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if a.sample_every == 0 {
        return Err("--sample-every must be > 0".into());
    }
    Ok(a)
}

fn percentile(sorted: &[u32], p: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx]
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };

    // 1. Generate and serialise the command stream (not timed).
    let mut wire = Vec::with_capacity(args.orders * MAX_MESSAGE_LEN / 2);
    for (ts, cmd) in FlowGenerator::new(args.seed, 10_000).take(args.orders) {
        encode(ts, &cmd, &mut wire);
    }
    println!(
        "captured {} commands, {:.1} MiB on the wire",
        args.orders,
        wire.len() as f64 / (1024.0 * 1024.0)
    );

    let mut csv = match &args.features_csv {
        Some(path) => match File::create(path) {
            Ok(f) => {
                let mut w = BufWriter::new(f);
                let _ = writeln!(w, "{}", Features::CSV_HEADER);
                Some(w)
            }
            Err(e) => {
                eprintln!("cannot create {path}: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };

    // 2. Replay: decode -> apply, timing the apply step of every command.
    let mut engine = Engine::with_capacity(100_000);
    let mut lat: Vec<u32> = Vec::with_capacity(args.orders);
    let mut pos = 0;
    let mut n = 0usize;
    let wall = Instant::now();
    while pos < wire.len() {
        let (ts, cmd, used) = match decode(&wire[pos..]) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("decode error at byte {pos}: {e}");
                return ExitCode::FAILURE;
            }
        };
        pos += used;
        n += 1;

        let t0 = Instant::now();
        let _ = engine.apply(ts, cmd);
        lat.push(t0.elapsed().as_nanos().min(u128::from(u32::MAX)) as u32);

        if n % args.sample_every == 0 {
            if let (Some(w), Some(f)) = (csv.as_mut(), features::compute(engine.book(), args.depth))
            {
                let _ = writeln!(w, "{}", f.csv_row(ts));
            }
        }
    }
    let elapsed = wall.elapsed();
    if let Some(mut w) = csv {
        let _ = w.flush();
    }

    // 3. Report.
    lat.sort_unstable();
    let s = engine.stats();
    let secs = elapsed.as_secs_f64();
    println!(
        "replayed in {secs:.3}s  ->  {:.2} M commands/s",
        n as f64 / secs / 1e6
    );
    println!(
        "latency (apply only, includes ~20-30ns timer overhead): \
         p50={}ns p90={}ns p99={}ns p99.9={}ns max={}ns",
        percentile(&lat, 0.50),
        percentile(&lat, 0.90),
        percentile(&lat, 0.99),
        percentile(&lat, 0.999),
        lat.last().copied().unwrap_or(0)
    );
    println!(
        "trades={} traded_qty={} rejects={} resting_orders={} bid_levels={} ask_levels={}",
        s.trades,
        s.traded_qty,
        s.rejects,
        engine.book().len(),
        engine.book().level_count(orderbook::Side::Bid),
        engine.book().level_count(orderbook::Side::Ask),
    );
    if let Err(e) = engine.book().validate() {
        eprintln!("INVARIANT VIOLATION: {e}");
        return ExitCode::FAILURE;
    }
    println!("book invariants: OK");
    ExitCode::SUCCESS
}
