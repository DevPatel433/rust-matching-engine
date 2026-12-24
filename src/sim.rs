//! Seeded synthetic order-flow generator.
//!
//! Produces a realistic-ish mix of passive limit orders, marketable orders,
//! cancels and amendments around a random-walking mid price. It is *not* a
//! market model — it exists to exercise the engine deterministically.

use crate::engine::Command;
use crate::types::*;

/// xorshift64* PRNG. Tiny, fast and fully deterministic across platforms.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    /// Seed the generator (zero is remapped to a non-zero state).
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    /// Next raw 64-bit value.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform-ish value in `0..n` (`n > 0`).
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }
}

/// Infinite iterator of `(timestamp, command)` pairs.
#[derive(Clone, Debug)]
pub struct FlowGenerator {
    rng: Rng,
    mid: Price,
    next_id: OrderId,
    ts: Ts,
    live: Vec<OrderId>,
}

const MAX_TRACKED: usize = 50_000;

impl FlowGenerator {
    /// New generator starting at mid price `start_mid` ticks.
    pub fn new(seed: u64, start_mid: Price) -> Self {
        Self {
            rng: Rng::new(seed),
            mid: start_mid.max(100),
            next_id: 1,
            ts: 0,
            live: Vec::new(),
        }
    }

    fn side(&mut self) -> Side {
        if self.rng.below(2) == 0 {
            Side::Bid
        } else {
            Side::Ask
        }
    }

    fn passive_price(&mut self, side: Side) -> Price {
        // Offset in [-2, 12]: occasionally marketable, mostly passive.
        let off = (self.rng.below(8) + self.rng.below(8)) as i64 - 2;
        let p = match side {
            Side::Bid => self.mid - off,
            Side::Ask => self.mid + off,
        };
        p.max(1)
    }

    fn new_limit(&mut self) -> Command {
        let side = self.side();
        let price = self.passive_price(side);
        let id = self.next_id;
        self.next_id += 1;
        let tif = match self.rng.below(100) {
            0..=91 => TimeInForce::Gtc,
            92..=98 => TimeInForce::Ioc,
            _ => TimeInForce::Fok,
        };
        let post_only = tif == TimeInForce::Gtc && self.rng.below(20) == 0;
        if tif == TimeInForce::Gtc {
            if self.live.len() >= MAX_TRACKED {
                let k = self.rng.below(self.live.len() as u64) as usize;
                self.live.swap_remove(k);
            }
            self.live.push(id);
        }
        Command::New(NewOrder {
            id,
            side,
            kind: OrderKind::Limit(price),
            qty: 1 + self.rng.below(100),
            tif,
            post_only,
        })
    }
}

impl Iterator for FlowGenerator {
    type Item = (Ts, Command);

    fn next(&mut self) -> Option<Self::Item> {
        self.ts += 1 + self.rng.below(1_000);
        if self.rng.below(8) == 0 {
            self.mid = (self.mid + if self.rng.below(2) == 0 { 1 } else { -1 }).max(100);
        }
        let r = self.rng.below(100);
        let cmd = match r {
            0..=59 => self.new_limit(),
            60..=69 => {
                let side = self.side();
                let id = self.next_id;
                self.next_id += 1;
                Command::New(NewOrder::market(id, side, 1 + self.rng.below(150)))
            }
            70..=94 if !self.live.is_empty() => {
                let k = self.rng.below(self.live.len() as u64) as usize;
                Command::Cancel {
                    id: self.live.swap_remove(k),
                }
            }
            95..=99 if !self.live.is_empty() => {
                let k = self.rng.below(self.live.len() as u64) as usize;
                let side = self.side();
                Command::Modify {
                    id: self.live[k],
                    price: self.passive_price(side),
                    qty: 1 + self.rng.below(100),
                }
            }
            _ => self.new_limit(),
        };
        Some((self.ts, cmd))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_for_a_seed() {
        let a: Vec<_> = FlowGenerator::new(7, 10_000).take(1_000).collect();
        let b: Vec<_> = FlowGenerator::new(7, 10_000).take(1_000).collect();
        let c: Vec<_> = FlowGenerator::new(8, 10_000).take(1_000).collect();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }
}
