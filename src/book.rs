//! The limit order book.
//!
//! ## Layout
//!
//! * Each side is a `BTreeMap<Price, Level>`; best bid is the last key of the
//!   bid map, best ask the first key of the ask map.
//! * A `Level` is the head/tail of an intrusive doubly linked FIFO of
//!   `Node`s that live in a single contiguous arena (`Vec<Node>`) with a free
//!   list. Orders therefore never allocate individually and queue order *is*
//!   time priority.
//! * `index: id -> arena slot` gives O(1) cancel / modify lookup; unlinking a
//!   node from its level is O(1) thanks to the doubly linked list.
//!
//! ## Complexity
//!
//! | operation             | cost                                   |
//! |-----------------------|----------------------------------------|
//! | rest new level        | O(log L)                               |
//! | rest at known level   | O(log L) lookup + O(1) enqueue         |
//! | cancel                | O(1) + O(log L) only if level empties  |
//! | match one fill        | O(log L) level lookup + O(1) dequeue   |
//! | best bid / ask        | O(log L) (BTreeMap edge access)        |
//!
//! where `L` is the number of non-empty price levels.

use std::collections::BTreeMap;

use crate::hash::IdMap;
use crate::types::*;

const NIL: u32 = u32::MAX;

#[derive(Clone, Debug)]
struct Node {
    id: OrderId,
    side: Side,
    price: Price,
    qty: Qty,
    prev: u32,
    next: u32,
}

#[derive(Clone, Copy, Debug)]
struct Level {
    head: u32,
    tail: u32,
    total: Qty,
    count: u32,
}

const EMPTY_LEVEL: Level = Level {
    head: NIL,
    tail: NIL,
    total: 0,
    count: 0,
};

/// Read-only view of a resting order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestingOrder {
    /// Order id.
    pub id: OrderId,
    /// Side.
    pub side: Side,
    /// Price in ticks.
    pub price: Price,
    /// Remaining quantity.
    pub qty: Qty,
}

/// A price-time priority limit order book.
#[derive(Debug, Default)]
pub struct OrderBook {
    bids: BTreeMap<Price, Level>,
    asks: BTreeMap<Price, Level>,
    nodes: Vec<Node>,
    free: Vec<u32>,
    index: IdMap<u32>,
}

impl OrderBook {
    /// Create an empty book.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an empty book with arena capacity for `orders` live orders.
    pub fn with_capacity(orders: usize) -> Self {
        let mut book = Self::default();
        book.nodes.reserve(orders);
        book.index.reserve(orders);
        book
    }

    // ---------------------------------------------------------------- queries

    /// Number of live resting orders.
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// `true` if no orders are resting.
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// `true` if an order with this id is resting.
    pub fn contains(&self, id: OrderId) -> bool {
        self.index.contains_key(&id)
    }

    /// Look up a resting order.
    pub fn order(&self, id: OrderId) -> Option<RestingOrder> {
        let &ix = self.index.get(&id)?;
        let n = &self.nodes[ix as usize];
        Some(RestingOrder {
            id: n.id,
            side: n.side,
            price: n.price,
            qty: n.qty,
        })
    }

    /// Best bid as `(price, total quantity at that price)`.
    pub fn best_bid(&self) -> Option<(Price, Qty)> {
        self.bids.last_key_value().map(|(p, l)| (*p, l.total))
    }

    /// Best ask as `(price, total quantity at that price)`.
    pub fn best_ask(&self) -> Option<(Price, Qty)> {
        self.asks.first_key_value().map(|(p, l)| (*p, l.total))
    }

    /// Spread in ticks, if both sides are populated.
    pub fn spread(&self) -> Option<Price> {
        Some(self.best_ask()?.0 - self.best_bid()?.0)
    }

    /// Aggregated depth, best price first, limited to `levels` price levels.
    pub fn depth(&self, side: Side, levels: usize) -> Vec<(Price, Qty)> {
        match side {
            Side::Bid => self
                .bids
                .iter()
                .rev()
                .take(levels)
                .map(|(p, l)| (*p, l.total))
                .collect(),
            Side::Ask => self
                .asks
                .iter()
                .take(levels)
                .map(|(p, l)| (*p, l.total))
                .collect(),
        }
    }

    /// Number of non-empty price levels on a side.
    pub fn level_count(&self, side: Side) -> usize {
        match side {
            Side::Bid => self.bids.len(),
            Side::Ask => self.asks.len(),
        }
    }

    // --------------------------------------------------------------- commands

    /// Submit a new order. All outcomes are reported through `sink`.
    pub fn submit(&mut self, o: NewOrder, ts: Ts, sink: &mut Vec<Event>) {
        let reject = |sink: &mut Vec<Event>, reason| {
            sink.push(Event::Rejected { id: o.id, reason });
        };

        if o.qty == 0 {
            return reject(sink, RejectReason::ZeroQty);
        }
        if let OrderKind::Limit(p) = o.kind {
            if p <= 0 {
                return reject(sink, RejectReason::InvalidPrice);
            }
        }
        if matches!(o.kind, OrderKind::Market) && (o.post_only || o.tif == TimeInForce::Gtc) {
            // Market orders cannot rest, so Gtc is meaningless; the
            // `NewOrder::market` constructor uses Ioc.
            return reject(sink, RejectReason::InvalidCombination);
        }
        if o.post_only && o.tif != TimeInForce::Gtc {
            return reject(sink, RejectReason::InvalidCombination);
        }
        if self.index.contains_key(&o.id) {
            return reject(sink, RejectReason::DuplicateId);
        }

        let limit = match o.kind {
            OrderKind::Limit(p) => Some(p),
            OrderKind::Market => None,
        };

        if o.post_only && self.would_cross(o.side, limit.expect("post-only implies limit")) {
            return reject(sink, RejectReason::WouldCross);
        }
        if o.tif == TimeInForce::Fok && !self.can_fill(o.side, limit, o.qty) {
            return reject(sink, RejectReason::InsufficientLiquidity);
        }

        sink.push(Event::Accepted { id: o.id });
        self.execute(o, ts, sink);
    }

    /// Cancel a resting order.
    pub fn cancel(&mut self, id: OrderId, sink: &mut Vec<Event>) {
        let Some(&ix) = self.index.get(&id) else {
            sink.push(Event::Rejected {
                id,
                reason: RejectReason::UnknownOrder,
            });
            return;
        };
        let remaining = self.nodes[ix as usize].qty;
        self.unlink(ix);
        sink.push(Event::Cancelled {
            id,
            remaining,
            reason: CancelReason::User,
        });
    }

    /// Amend a resting order's price and/or quantity.
    ///
    /// A pure size *reduction* at an unchanged price keeps queue priority. Any
    /// other change is cancel/replace: priority is lost and the order may cross
    /// and trade immediately.
    pub fn modify(&mut self, id: OrderId, price: Price, qty: Qty, ts: Ts, sink: &mut Vec<Event>) {
        let Some(&ix) = self.index.get(&id) else {
            sink.push(Event::Rejected {
                id,
                reason: RejectReason::UnknownOrder,
            });
            return;
        };
        if qty == 0 {
            sink.push(Event::Rejected {
                id,
                reason: RejectReason::ZeroQty,
            });
            return;
        }
        if price <= 0 {
            sink.push(Event::Rejected {
                id,
                reason: RejectReason::InvalidPrice,
            });
            return;
        }

        let (side, cur_price, cur_qty) = {
            let n = &self.nodes[ix as usize];
            (n.side, n.price, n.qty)
        };

        if price == cur_price && qty <= cur_qty {
            self.nodes[ix as usize].qty = qty;
            let lvl = self
                .side_mut(side)
                .get_mut(&price)
                .expect("level exists for resting order");
            lvl.total -= cur_qty - qty;
            sink.push(Event::Modified {
                id,
                price,
                qty,
                lost_priority: false,
            });
        } else {
            self.unlink(ix);
            sink.push(Event::Modified {
                id,
                price,
                qty,
                lost_priority: true,
            });
            self.execute(NewOrder::limit(id, side, price, qty), ts, sink);
        }
    }

    // ------------------------------------------------------------- internals

    #[inline]
    fn side_mut(&mut self, side: Side) -> &mut BTreeMap<Price, Level> {
        match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        }
    }

    fn would_cross(&self, side: Side, price: Price) -> bool {
        match side {
            Side::Bid => self
                .asks
                .first_key_value()
                .is_some_and(|(p, _)| *p <= price),
            Side::Ask => self.bids.last_key_value().is_some_and(|(p, _)| *p >= price),
        }
    }

    /// Is there at least `qty` of liquidity at prices acceptable to the taker?
    fn can_fill(&self, side: Side, limit: Option<Price>, qty: Qty) -> bool {
        let mut avail: Qty = 0;
        match side {
            Side::Bid => {
                for (p, l) in &self.asks {
                    if limit.is_some_and(|x| *p > x) {
                        break;
                    }
                    avail = avail.saturating_add(l.total);
                    if avail >= qty {
                        return true;
                    }
                }
            }
            Side::Ask => {
                for (p, l) in self.bids.iter().rev() {
                    if limit.is_some_and(|x| *p < x) {
                        break;
                    }
                    avail = avail.saturating_add(l.total);
                    if avail >= qty {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Match, then rest or cancel the remainder according to TIF.
    fn execute(&mut self, o: NewOrder, ts: Ts, sink: &mut Vec<Event>) {
        let limit = match o.kind {
            OrderKind::Limit(p) => Some(p),
            OrderKind::Market => None,
        };
        let remaining = self.match_incoming(o.id, o.side, limit, o.qty, ts, sink);
        if remaining == 0 {
            return;
        }
        match (o.kind, o.tif) {
            (OrderKind::Limit(p), TimeInForce::Gtc) => self.rest(o.id, o.side, p, remaining, sink),
            _ => sink.push(Event::Cancelled {
                id: o.id,
                remaining,
                reason: CancelReason::Unfilled,
            }),
        }
    }

    /// Sweep the opposite side while prices cross. Returns unfilled quantity.
    fn match_incoming(
        &mut self,
        taker: OrderId,
        side: Side,
        limit: Option<Price>,
        mut remaining: Qty,
        ts: Ts,
        sink: &mut Vec<Event>,
    ) -> Qty {
        let maker_side = side.opposite();
        while remaining > 0 {
            let best = match side {
                Side::Bid => self.asks.first_key_value().map(|(p, l)| (*p, l.head)),
                Side::Ask => self.bids.last_key_value().map(|(p, l)| (*p, l.head)),
            };
            let Some((price, mut head)) = best else { break };
            let crosses = match (side, limit) {
                (_, None) => true,
                (Side::Bid, Some(l)) => price <= l,
                (Side::Ask, Some(l)) => price >= l,
            };
            if !crosses {
                break;
            }

            // Drain this level in FIFO order.
            let mut filled_here: Qty = 0;
            let mut consumed: u32 = 0;
            while remaining > 0 && head != NIL {
                let (maker, maker_qty, next) = {
                    let n = &self.nodes[head as usize];
                    (n.id, n.qty, n.next)
                };
                let fill = remaining.min(maker_qty);
                remaining -= fill;
                filled_here += fill;
                sink.push(Event::Trade(Trade {
                    taker,
                    maker,
                    taker_side: side,
                    price,
                    qty: fill,
                    ts,
                }));
                if fill == maker_qty {
                    // Fully consumed: free the slot and advance.
                    self.index.remove(&maker);
                    self.free.push(head);
                    consumed += 1;
                    head = next;
                    if head != NIL {
                        self.nodes[head as usize].prev = NIL;
                    }
                } else {
                    self.nodes[head as usize].qty -= fill;
                }
            }

            let levels = self.side_mut(maker_side);
            if head == NIL {
                levels.remove(&price);
            } else {
                let lvl = levels.get_mut(&price).expect("level present");
                lvl.head = head;
                lvl.total -= filled_here;
                lvl.count -= consumed;
            }
        }
        remaining
    }

    fn alloc(&mut self, node: Node) -> u32 {
        if let Some(ix) = self.free.pop() {
            self.nodes[ix as usize] = node;
            ix
        } else {
            let ix = u32::try_from(self.nodes.len()).expect("arena exceeds u32::MAX orders");
            assert!(ix != NIL, "arena exhausted");
            self.nodes.push(node);
            ix
        }
    }

    fn rest(&mut self, id: OrderId, side: Side, price: Price, qty: Qty, sink: &mut Vec<Event>) {
        let ix = self.alloc(Node {
            id,
            side,
            price,
            qty,
            prev: NIL,
            next: NIL,
        });
        let level = self.side_mut(side).entry(price).or_insert(EMPTY_LEVEL);
        let old_tail = level.tail;
        if old_tail == NIL {
            level.head = ix;
        }
        level.tail = ix;
        level.total += qty;
        level.count += 1;
        if old_tail != NIL {
            self.nodes[old_tail as usize].next = ix;
            self.nodes[ix as usize].prev = old_tail;
        }
        self.index.insert(id, ix);
        sink.push(Event::Rested {
            id,
            side,
            price,
            qty,
        });
    }

    /// Remove an arbitrary node from its level in O(1).
    fn unlink(&mut self, ix: u32) {
        let (id, side, price, qty, prev, next) = {
            let n = &self.nodes[ix as usize];
            (n.id, n.side, n.price, n.qty, n.prev, n.next)
        };
        if prev != NIL {
            self.nodes[prev as usize].next = next;
        }
        if next != NIL {
            self.nodes[next as usize].prev = prev;
        }
        let levels = self.side_mut(side);
        let lvl = levels.get_mut(&price).expect("level exists for node");
        if prev == NIL {
            lvl.head = next;
        }
        if next == NIL {
            lvl.tail = prev;
        }
        lvl.total -= qty;
        lvl.count -= 1;
        if lvl.count == 0 {
            levels.remove(&price);
        }
        self.index.remove(&id);
        self.free.push(ix);
    }

    // ------------------------------------------------------------ validation

    /// Exhaustively verify every structural invariant. O(n); intended for
    /// tests and debugging, not the hot path.
    pub fn validate(&self) -> Result<(), String> {
        let mut seen = 0usize;
        for (side, levels) in [(Side::Bid, &self.bids), (Side::Ask, &self.asks)] {
            for (&price, lvl) in levels {
                if lvl.count == 0 || lvl.head == NIL || lvl.tail == NIL {
                    return Err(format!("empty level retained at {price}"));
                }
                let mut total = 0;
                let mut count = 0u32;
                let mut prev = NIL;
                let mut cur = lvl.head;
                while cur != NIL {
                    let n = &self.nodes[cur as usize];
                    if n.prev != prev {
                        return Err(format!("bad prev link on order {}", n.id));
                    }
                    if n.side != side || n.price != price {
                        return Err(format!("order {} on wrong level", n.id));
                    }
                    if n.qty == 0 {
                        return Err(format!("zero-qty order {} resting", n.id));
                    }
                    if self.index.get(&n.id) != Some(&cur) {
                        return Err(format!("index mismatch for order {}", n.id));
                    }
                    total += n.qty;
                    count += 1;
                    prev = cur;
                    cur = n.next;
                }
                if prev != lvl.tail {
                    return Err(format!("tail mismatch at {price}"));
                }
                if total != lvl.total {
                    return Err(format!(
                        "total mismatch at {price}: {total} != {}",
                        lvl.total
                    ));
                }
                if count != lvl.count {
                    return Err(format!("count mismatch at {price}"));
                }
                seen += count as usize;
            }
        }
        if seen != self.index.len() {
            return Err(format!(
                "index has {} orders, levels have {seen}",
                self.index.len()
            ));
        }
        if let (Some((b, _)), Some((a, _))) = (self.best_bid(), self.best_ask()) {
            if b >= a {
                return Err(format!("crossed book: bid {b} >= ask {a}"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(book: &mut OrderBook, f: impl FnOnce(&mut OrderBook, &mut Vec<Event>)) -> Vec<Event> {
        let mut ev = Vec::new();
        f(book, &mut ev);
        book.validate().unwrap();
        ev
    }

    fn trades(ev: &[Event]) -> Vec<(OrderId, OrderId, Price, Qty)> {
        ev.iter()
            .filter_map(|e| match e {
                Event::Trade(t) => Some((t.taker, t.maker, t.price, t.qty)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn rests_without_crossing() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Bid, 100, 10), 0, s)
        });
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(2, Side::Ask, 101, 5), 0, s)
        });
        assert_eq!(b.best_bid(), Some((100, 10)));
        assert_eq!(b.best_ask(), Some((101, 5)));
        assert_eq!(b.spread(), Some(1));
    }

    #[test]
    fn price_time_priority() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Ask, 101, 5), 0, s)
        });
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(2, Side::Ask, 100, 5), 0, s)
        });
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(3, Side::Ask, 100, 5), 0, s)
        });
        let ev = run(&mut b, |b, s| {
            b.submit(NewOrder::limit(9, Side::Bid, 101, 12), 1, s)
        });
        // Best price first (100), FIFO within the level (2 before 3), then 101.
        assert_eq!(
            trades(&ev),
            vec![(9, 2, 100, 5), (9, 3, 100, 5), (9, 1, 101, 2)]
        );
        assert_eq!(b.best_ask(), Some((101, 3)));
        assert_eq!(b.len(), 1);
    }

    #[test]
    fn trades_at_maker_price() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Ask, 100, 5), 0, s)
        });
        let ev = run(&mut b, |b, s| {
            b.submit(NewOrder::limit(2, Side::Bid, 105, 5), 1, s)
        });
        assert_eq!(trades(&ev), vec![(2, 1, 100, 5)]);
        assert!(b.is_empty());
    }

    #[test]
    fn partial_fill_rests_remainder() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Ask, 100, 4), 0, s)
        });
        let ev = run(&mut b, |b, s| {
            b.submit(NewOrder::limit(2, Side::Bid, 100, 10), 1, s)
        });
        assert_eq!(trades(&ev), vec![(2, 1, 100, 4)]);
        assert_eq!(b.best_bid(), Some((100, 6)));
        assert!(matches!(
            ev.last(),
            Some(Event::Rested { id: 2, qty: 6, .. })
        ));
    }

    #[test]
    fn partially_filled_maker_keeps_queue_position() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Ask, 100, 10), 0, s)
        });
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(2, Side::Ask, 100, 10), 0, s)
        });
        run(&mut b, |b, s| {
            b.submit(NewOrder::market(3, Side::Bid, 4), 1, s)
        });
        let ev = run(&mut b, |b, s| {
            b.submit(NewOrder::market(4, Side::Bid, 8), 2, s)
        });
        assert_eq!(trades(&ev), vec![(4, 1, 100, 6), (4, 2, 100, 2)]);
    }

    #[test]
    fn market_order_remainder_is_cancelled() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Ask, 100, 3), 0, s)
        });
        let ev = run(&mut b, |b, s| {
            b.submit(NewOrder::market(2, Side::Bid, 10), 1, s)
        });
        assert_eq!(trades(&ev), vec![(2, 1, 100, 3)]);
        assert!(matches!(
            ev.last(),
            Some(Event::Cancelled {
                id: 2,
                remaining: 7,
                reason: CancelReason::Unfilled
            })
        ));
        assert!(b.is_empty());
    }

    #[test]
    fn ioc_does_not_rest() {
        let mut b = OrderBook::new();
        let mut o = NewOrder::limit(1, Side::Bid, 100, 5);
        o.tif = TimeInForce::Ioc;
        run(&mut b, |b, s| b.submit(o, 0, s));
        assert!(b.is_empty());
    }

    #[test]
    fn fok_all_or_nothing() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Ask, 100, 5), 0, s)
        });
        let mut fok = NewOrder::limit(2, Side::Bid, 100, 8);
        fok.tif = TimeInForce::Fok;
        let ev = run(&mut b, |b, s| b.submit(fok, 1, s));
        assert_eq!(
            ev,
            vec![Event::Rejected {
                id: 2,
                reason: RejectReason::InsufficientLiquidity
            }]
        );
        assert_eq!(b.best_ask(), Some((100, 5)));

        fok.qty = 5;
        fok.id = 3;
        let ev = run(&mut b, |b, s| b.submit(fok, 2, s));
        assert_eq!(trades(&ev), vec![(3, 1, 100, 5)]);
    }

    #[test]
    fn post_only_rejects_when_crossing() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Ask, 100, 5), 0, s)
        });
        let mut po = NewOrder::limit(2, Side::Bid, 100, 5);
        po.post_only = true;
        let ev = run(&mut b, |b, s| b.submit(po, 1, s));
        assert_eq!(
            ev,
            vec![Event::Rejected {
                id: 2,
                reason: RejectReason::WouldCross
            }]
        );
        po.id = 3;
        po.kind = OrderKind::Limit(99);
        run(&mut b, |b, s| b.submit(po, 2, s));
        assert_eq!(b.best_bid(), Some((99, 5)));
    }

    #[test]
    fn cancel_middle_of_queue_preserves_links() {
        let mut b = OrderBook::new();
        for id in 1..=3 {
            run(&mut b, |b, s| {
                b.submit(NewOrder::limit(id, Side::Bid, 100, 5), 0, s)
            });
        }
        run(&mut b, |b, s| b.cancel(2, s));
        let ev = run(&mut b, |b, s| {
            b.submit(NewOrder::market(9, Side::Ask, 10), 1, s)
        });
        assert_eq!(trades(&ev), vec![(9, 1, 100, 5), (9, 3, 100, 5)]);
    }

    #[test]
    fn cancel_unknown_is_rejected() {
        let mut b = OrderBook::new();
        let ev = run(&mut b, |b, s| b.cancel(42, s));
        assert_eq!(
            ev,
            vec![Event::Rejected {
                id: 42,
                reason: RejectReason::UnknownOrder
            }]
        );
    }

    #[test]
    fn duplicate_id_rejected() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Bid, 100, 5), 0, s)
        });
        let ev = run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Bid, 99, 5), 1, s)
        });
        assert_eq!(
            ev,
            vec![Event::Rejected {
                id: 1,
                reason: RejectReason::DuplicateId
            }]
        );
    }

    #[test]
    fn modify_down_keeps_priority_up_loses_it() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Bid, 100, 10), 0, s)
        });
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(2, Side::Bid, 100, 10), 0, s)
        });

        let ev = run(&mut b, |b, s| b.modify(1, 100, 4, 1, s));
        assert_eq!(
            ev,
            vec![Event::Modified {
                id: 1,
                price: 100,
                qty: 4,
                lost_priority: false
            }]
        );
        let ev = run(&mut b, |b, s| {
            b.submit(NewOrder::market(7, Side::Ask, 1), 2, s)
        });
        assert_eq!(trades(&ev), vec![(7, 1, 100, 1)]); // order 1 still first

        run(&mut b, |b, s| b.modify(1, 100, 20, 3, s)); // size up -> to back
        let ev = run(&mut b, |b, s| {
            b.submit(NewOrder::market(8, Side::Ask, 1), 4, s)
        });
        assert_eq!(trades(&ev), vec![(8, 2, 100, 1)]);
    }

    #[test]
    fn modify_price_can_cross() {
        let mut b = OrderBook::new();
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(1, Side::Bid, 99, 5), 0, s)
        });
        run(&mut b, |b, s| {
            b.submit(NewOrder::limit(2, Side::Ask, 101, 5), 0, s)
        });
        let ev = run(&mut b, |b, s| b.modify(1, 101, 5, 1, s));
        assert_eq!(trades(&ev), vec![(1, 2, 101, 5)]);
        assert!(b.is_empty());
    }

    #[test]
    fn arena_slots_are_reused() {
        let mut b = OrderBook::new();
        for round in 0..100u64 {
            run(&mut b, |b, s| {
                b.submit(NewOrder::limit(round, Side::Bid, 100, 1), 0, s)
            });
            run(&mut b, |b, s| b.cancel(round, s));
        }
        assert_eq!(b.nodes.len(), 1);
    }
}
