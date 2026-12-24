//! Differential testing: the optimised book must emit exactly the same event
//! stream as an obviously-correct, O(n) reference implementation, for
//! arbitrary command sequences, and must satisfy its structural invariants
//! after every command.

use orderbook::*;
use proptest::prelude::*;

#[derive(Clone, Copy)]
struct RefOrder {
    id: OrderId,
    side: Side,
    price: Price,
    qty: Qty,
    seq: u64,
}

/// Naive reference: a flat Vec, linear scans, no cleverness.
#[derive(Default)]
struct Reference {
    orders: Vec<RefOrder>,
    seq: u64,
}

impl Reference {
    fn crosses(side: Side, maker_price: Price, limit: Option<Price>) -> bool {
        match (side, limit) {
            (_, None) => true,
            (Side::Bid, Some(l)) => maker_price <= l,
            (Side::Ask, Some(l)) => maker_price >= l,
        }
    }

    /// Index of the best-priority maker against a taker on `side`.
    fn best_maker(&self, side: Side, limit: Option<Price>) -> Option<usize> {
        self.orders
            .iter()
            .enumerate()
            .filter(|(_, o)| o.side == side.opposite() && Self::crosses(side, o.price, limit))
            .min_by_key(|(_, o)| {
                let px = if side == Side::Bid { o.price } else { -o.price };
                (px, o.seq)
            })
            .map(|(i, _)| i)
    }

    fn available(&self, side: Side, limit: Option<Price>) -> u64 {
        self.orders
            .iter()
            .filter(|o| o.side == side.opposite() && Self::crosses(side, o.price, limit))
            .map(|o| o.qty)
            .sum()
    }

    fn would_cross(&self, side: Side, price: Price) -> bool {
        self.available(side, Some(price)) > 0
    }

    fn execute(&mut self, o: NewOrder, ts: Ts, out: &mut Vec<Event>) {
        let limit = match o.kind {
            OrderKind::Limit(p) => Some(p),
            OrderKind::Market => None,
        };
        let mut rem = o.qty;
        while rem > 0 {
            let Some(i) = self.best_maker(o.side, limit) else {
                break;
            };
            let fill = rem.min(self.orders[i].qty);
            rem -= fill;
            out.push(Event::Trade(Trade {
                taker: o.id,
                maker: self.orders[i].id,
                taker_side: o.side,
                price: self.orders[i].price,
                qty: fill,
                ts,
            }));
            self.orders[i].qty -= fill;
            if self.orders[i].qty == 0 {
                self.orders.remove(i);
            }
        }
        if rem == 0 {
            return;
        }
        match (o.kind, o.tif) {
            (OrderKind::Limit(p), TimeInForce::Gtc) => {
                self.seq += 1;
                self.orders.push(RefOrder {
                    id: o.id,
                    side: o.side,
                    price: p,
                    qty: rem,
                    seq: self.seq,
                });
                out.push(Event::Rested {
                    id: o.id,
                    side: o.side,
                    price: p,
                    qty: rem,
                });
            }
            _ => out.push(Event::Cancelled {
                id: o.id,
                remaining: rem,
                reason: CancelReason::Unfilled,
            }),
        }
    }

    fn apply(&mut self, ts: Ts, cmd: Command) -> Vec<Event> {
        let mut out = Vec::new();
        let rej = |out: &mut Vec<Event>, id, reason| out.push(Event::Rejected { id, reason });
        match cmd {
            Command::New(o) => {
                let limit = match o.kind {
                    OrderKind::Limit(p) => Some(p),
                    OrderKind::Market => None,
                };
                if o.qty == 0 {
                    rej(&mut out, o.id, RejectReason::ZeroQty);
                } else if matches!(limit, Some(p) if p <= 0) {
                    rej(&mut out, o.id, RejectReason::InvalidPrice);
                } else if (limit.is_none() && (o.post_only || o.tif == TimeInForce::Gtc))
                    || (o.post_only && o.tif != TimeInForce::Gtc)
                {
                    rej(&mut out, o.id, RejectReason::InvalidCombination);
                } else if self.orders.iter().any(|x| x.id == o.id) {
                    rej(&mut out, o.id, RejectReason::DuplicateId);
                } else if o.post_only && self.would_cross(o.side, limit.unwrap()) {
                    rej(&mut out, o.id, RejectReason::WouldCross);
                } else if o.tif == TimeInForce::Fok && self.available(o.side, limit) < o.qty {
                    rej(&mut out, o.id, RejectReason::InsufficientLiquidity);
                } else {
                    out.push(Event::Accepted { id: o.id });
                    self.execute(o, ts, &mut out);
                }
            }
            Command::Cancel { id } => match self.orders.iter().position(|x| x.id == id) {
                Some(i) => {
                    let o = self.orders.remove(i);
                    out.push(Event::Cancelled {
                        id,
                        remaining: o.qty,
                        reason: CancelReason::User,
                    });
                }
                None => rej(&mut out, id, RejectReason::UnknownOrder),
            },
            Command::Modify { id, price, qty } => match self.orders.iter().position(|x| x.id == id)
            {
                None => rej(&mut out, id, RejectReason::UnknownOrder),
                Some(_) if qty == 0 => rej(&mut out, id, RejectReason::ZeroQty),
                Some(_) if price <= 0 => rej(&mut out, id, RejectReason::InvalidPrice),
                Some(i) => {
                    let cur = self.orders[i];
                    if price == cur.price && qty <= cur.qty {
                        self.orders[i].qty = qty;
                        out.push(Event::Modified {
                            id,
                            price,
                            qty,
                            lost_priority: false,
                        });
                    } else {
                        self.orders.remove(i);
                        out.push(Event::Modified {
                            id,
                            price,
                            qty,
                            lost_priority: true,
                        });
                        self.execute(NewOrder::limit(id, cur.side, price, qty), ts, &mut out);
                    }
                }
            },
        }
        out
    }
}

fn arb_side() -> impl Strategy<Value = Side> {
    prop_oneof![Just(Side::Bid), Just(Side::Ask)]
}

fn arb_new() -> impl Strategy<Value = NewOrder> {
    let tif = prop_oneof![
        6 => Just(TimeInForce::Gtc),
        2 => Just(TimeInForce::Ioc),
        1 => Just(TimeInForce::Fok),
    ];
    let kind = prop_oneof![
        8 => (-1i64..=12).prop_map(|p| OrderKind::Limit(95 + p)),
        2 => Just(OrderKind::Market),
    ];
    (1u64..40, arb_side(), kind, 0u64..25, tif, any::<bool>()).prop_map(
        |(id, side, kind, qty, tif, post_only)| NewOrder {
            id,
            side,
            kind,
            qty,
            tif,
            post_only,
        },
    )
}

fn arb_command() -> impl Strategy<Value = Command> {
    prop_oneof![
        6 => arb_new().prop_map(Command::New),
        2 => (1u64..40).prop_map(|id| Command::Cancel { id }),
        2 => (1u64..40, -1i64..=12, 0u64..25)
            .prop_map(|(id, p, qty)| Command::Modify { id, price: 95 + p, qty }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn matches_reference_and_keeps_invariants(cmds in prop::collection::vec(arb_command(), 1..200)) {
        let mut engine = Engine::new();
        let mut reference = Reference::default();
        for (i, cmd) in cmds.into_iter().enumerate() {
            let ts = i as u64;
            let expected = reference.apply(ts, cmd);
            let got = engine.apply(ts, cmd).to_vec();
            prop_assert_eq!(&got, &expected, "divergence on command #{}: {:?}", i, cmd);
            prop_assert!(engine.book().validate().is_ok(), "{:?}", engine.book().validate());
            prop_assert_eq!(engine.book().len(), reference.orders.len());
        }
    }

    #[test]
    fn quantity_is_conserved(cmds in prop::collection::vec(arb_command(), 1..200)) {
        // For every accepted new order: traded + rested/cancelled == submitted.
        let mut engine = Engine::new();
        for (i, cmd) in cmds.into_iter().enumerate() {
            let events = engine.apply(i as u64, cmd).to_vec();
            if let Command::New(o) = cmd {
                if events.iter().any(|e| matches!(e, Event::Accepted { .. })) {
                    let mut accounted = 0u64;
                    for e in &events {
                        match e {
                            Event::Trade(t) if t.taker == o.id => accounted += t.qty,
                            Event::Rested { id, qty, .. } if *id == o.id => accounted += qty,
                            Event::Cancelled { id, remaining, .. } if *id == o.id => accounted += remaining,
                            _ => {}
                        }
                    }
                    prop_assert_eq!(accounted, o.qty);
                }
            }
        }
    }
}

#[test]
fn replay_is_deterministic() {
    let cmds: Vec<_> = sim::FlowGenerator::new(99, 10_000).take(20_000).collect();
    let run = || {
        let mut e = Engine::new();
        let mut log = Vec::new();
        for (ts, c) in &cmds {
            log.extend_from_slice(e.apply(*ts, *c));
        }
        (log, e.stats())
    };
    assert_eq!(run(), run());
}

#[test]
fn long_synthetic_run_never_violates_invariants() {
    let mut e = Engine::new();
    for (i, (ts, c)) in sim::FlowGenerator::new(5, 10_000).take(50_000).enumerate() {
        e.apply(ts, c);
        if i % 500 == 0 {
            e.book().validate().unwrap();
        }
    }
    e.book().validate().unwrap();
}
