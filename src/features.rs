//! Order-book microstructure features for research and ML pipelines.
//!
//! All features are computed from a consistent snapshot of the book and are
//! plain `f64`s so they can be dumped straight into a feature matrix.

use crate::book::OrderBook;
use crate::types::{Price, Qty, Side};

/// A snapshot of common LOB features.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Features {
    /// Mid price in ticks.
    pub mid: f64,
    /// Spread in ticks.
    pub spread: f64,
    /// Size-weighted mid (a.k.a. microprice): pulled toward the thinner side.
    pub microprice: f64,
    /// Top-of-book imbalance in `[-1, 1]`; positive means more bid size.
    pub imbalance_l1: f64,
    /// Imbalance over the top `n` levels per side.
    pub imbalance_n: f64,
    /// Total bid quantity over the top `n` levels.
    pub bid_depth: Qty,
    /// Total ask quantity over the top `n` levels.
    pub ask_depth: Qty,
}

impl Features {
    /// CSV header matching [`Features::csv_row`].
    pub const CSV_HEADER: &'static str =
        "ts,mid,spread,microprice,imbalance_l1,imbalance_n,bid_depth,ask_depth";

    /// Format as a CSV row prefixed with the timestamp.
    pub fn csv_row(&self, ts: u64) -> String {
        format!(
            "{ts},{:.4},{:.4},{:.4},{:.6},{:.6},{},{}",
            self.mid,
            self.spread,
            self.microprice,
            self.imbalance_l1,
            self.imbalance_n,
            self.bid_depth,
            self.ask_depth
        )
    }
}

fn imbalance(bid: Qty, ask: Qty) -> f64 {
    let total = bid + ask;
    if total == 0 {
        0.0
    } else {
        (bid as f64 - ask as f64) / total as f64
    }
}

/// Compute features over the top `levels` price levels per side.
///
/// Returns `None` unless both sides of the book are populated.
pub fn compute(book: &OrderBook, levels: usize) -> Option<Features> {
    let (bid_px, bid_qty): (Price, Qty) = book.best_bid()?;
    let (ask_px, ask_qty): (Price, Qty) = book.best_ask()?;
    let bid_depth: Qty = book.depth(Side::Bid, levels).iter().map(|(_, q)| *q).sum();
    let ask_depth: Qty = book.depth(Side::Ask, levels).iter().map(|(_, q)| *q).sum();

    let (bp, ap) = (bid_px as f64, ask_px as f64);
    let (bq, aq) = (bid_qty as f64, ask_qty as f64);
    Some(Features {
        mid: (bp + ap) / 2.0,
        spread: ap - bp,
        // Weight each quote by the *opposite* side's size.
        microprice: (bp * aq + ap * bq) / (bq + aq),
        imbalance_l1: imbalance(bid_qty, ask_qty),
        imbalance_n: imbalance(bid_depth, ask_depth),
        bid_depth,
        ask_depth,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Event, NewOrder};

    fn book() -> OrderBook {
        let mut b = OrderBook::new();
        let mut s: Vec<Event> = Vec::new();
        b.submit(NewOrder::limit(1, Side::Bid, 100, 30), 0, &mut s);
        b.submit(NewOrder::limit(2, Side::Bid, 99, 10), 0, &mut s);
        b.submit(NewOrder::limit(3, Side::Ask, 102, 10), 0, &mut s);
        b.submit(NewOrder::limit(4, Side::Ask, 103, 50), 0, &mut s);
        b
    }

    #[test]
    fn basic_features() {
        let f = compute(&book(), 2).unwrap();
        assert_eq!(f.mid, 101.0);
        assert_eq!(f.spread, 2.0);
        assert!((f.imbalance_l1 - 0.5).abs() < 1e-12); // (30-10)/(30+10)
        assert_eq!((f.bid_depth, f.ask_depth), (40, 60));
        assert!((f.imbalance_n - (-0.2)).abs() < 1e-12);
        // Heavy bid => microprice leans toward the ask.
        assert!((f.microprice - 101.5).abs() < 1e-12);
    }

    #[test]
    fn none_when_one_sided() {
        let mut b = OrderBook::new();
        b.submit(NewOrder::limit(1, Side::Bid, 100, 1), 0, &mut Vec::new());
        assert!(compute(&b, 5).is_none());
    }
}
