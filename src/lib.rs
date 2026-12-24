//! # orderbook
//!
//! A deterministic limit order book and matching engine with strict
//! price-time priority.
//!
//! * [`book::OrderBook`] — the core data structure (arena-backed intrusive
//!   FIFO queues per price level, `BTreeMap` price ladder, O(1) cancel by id).
//! * [`engine::Engine`] — command/event wrapper with running statistics.
//! * [`codec`] — compact little-endian binary wire format for command streams.
//! * [`features`] — microstructure features (imbalance, microprice, depth)
//!   for downstream research / ML pipelines.
//! * [`sim`] — seeded synthetic order-flow generator for benchmarks and tests.
//!
//! The engine never reads a clock: timestamps are supplied by the caller, so a
//! recorded command stream always replays to a bit-identical event stream.
//!
//! ```
//! use orderbook::{Command, Engine, Event, NewOrder, Side};
//!
//! let mut engine = Engine::new();
//! engine.apply(1, Command::New(NewOrder::limit(1, Side::Ask, 101, 10)));
//! let events = engine.apply(2, Command::New(NewOrder::market(2, Side::Bid, 4)));
//! assert!(matches!(events[0], Event::Accepted { id: 2 }));
//! assert!(matches!(events[1], Event::Trade(t) if t.price == 101 && t.qty == 4));
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod book;
pub mod codec;
pub mod engine;
pub mod features;
mod hash;
pub mod sim;
pub mod types;

pub use book::OrderBook;
pub use engine::{Command, Engine};
pub use types::*;
