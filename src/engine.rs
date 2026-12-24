//! Command/event façade over [`OrderBook`].

use crate::book::OrderBook;
use crate::types::*;

/// An input command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Submit a new order.
    New(NewOrder),
    /// Cancel a resting order.
    Cancel {
        /// Order to cancel.
        id: OrderId,
    },
    /// Amend a resting order (see [`OrderBook::modify`] for priority rules).
    Modify {
        /// Order to amend.
        id: OrderId,
        /// New price.
        price: Price,
        /// New quantity.
        qty: Qty,
    },
}

/// Running counters, updated from the emitted events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Commands processed.
    pub commands: u64,
    /// Individual fills.
    pub trades: u64,
    /// Total traded quantity.
    pub traded_qty: u64,
    /// Rejected commands.
    pub rejects: u64,
}

/// Matching engine: applies [`Command`]s and returns the resulting [`Event`]s.
///
/// The returned slice borrows an internal buffer that is reused between calls,
/// so steady-state processing is allocation-free.
#[derive(Debug, Default)]
pub struct Engine {
    book: OrderBook,
    events: Vec<Event>,
    stats: Stats,
}

impl Engine {
    /// Create an engine with an empty book.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an engine with pre-sized internal buffers.
    pub fn with_capacity(orders: usize) -> Self {
        Self {
            book: OrderBook::with_capacity(orders),
            events: Vec::with_capacity(64),
            stats: Stats::default(),
        }
    }

    /// Apply one command at logical time `ts`.
    pub fn apply(&mut self, ts: Ts, cmd: Command) -> &[Event] {
        self.events.clear();
        match cmd {
            Command::New(o) => self.book.submit(o, ts, &mut self.events),
            Command::Cancel { id } => self.book.cancel(id, &mut self.events),
            Command::Modify { id, price, qty } => {
                self.book.modify(id, price, qty, ts, &mut self.events)
            }
        }
        self.stats.commands += 1;
        for e in &self.events {
            match e {
                Event::Trade(t) => {
                    self.stats.trades += 1;
                    self.stats.traded_qty += t.qty;
                }
                Event::Rejected { .. } => self.stats.rejects += 1,
                _ => {}
            }
        }
        &self.events
    }

    /// Read-only access to the book.
    pub fn book(&self) -> &OrderBook {
        &self.book
    }

    /// Counters since construction.
    pub fn stats(&self) -> Stats {
        self.stats
    }
}
