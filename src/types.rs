//! Core value types shared across the crate.

/// Caller-assigned order identifier. Must be unique among live orders.
pub type OrderId = u64;
/// Price in integer ticks. Must be strictly positive for limit orders.
pub type Price = i64;
/// Quantity in integer lots.
pub type Qty = u64;
/// Caller-supplied timestamp (e.g. nanoseconds since epoch).
pub type Ts = u64;

/// Order side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// Buy.
    Bid,
    /// Sell.
    Ask,
}

impl Side {
    /// The opposing side of the book.
    #[inline]
    pub fn opposite(self) -> Side {
        match self {
            Side::Bid => Side::Ask,
            Side::Ask => Side::Bid,
        }
    }
}

/// Price instruction of an order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderKind {
    /// Limit order at the given tick price.
    Limit(Price),
    /// Market order: sweeps the book, never rests.
    Market,
}

/// Time-in-force policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeInForce {
    /// Good-till-cancel: any unfilled limit remainder rests on the book.
    Gtc,
    /// Immediate-or-cancel: fill what is possible, cancel the remainder.
    Ioc,
    /// Fill-or-kill: fill completely or reject without any execution.
    Fok,
}

/// A new-order request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NewOrder {
    /// Unique id.
    pub id: OrderId,
    /// Side.
    pub side: Side,
    /// Limit or market.
    pub kind: OrderKind,
    /// Quantity (must be > 0).
    pub qty: Qty,
    /// Time in force. Market orders behave as IOC unless FOK.
    pub tif: TimeInForce,
    /// If set, the order is rejected rather than allowed to take liquidity.
    pub post_only: bool,
}

impl NewOrder {
    /// Convenience constructor for a plain GTC limit order.
    pub fn limit(id: OrderId, side: Side, price: Price, qty: Qty) -> Self {
        Self {
            id,
            side,
            kind: OrderKind::Limit(price),
            qty,
            tif: TimeInForce::Gtc,
            post_only: false,
        }
    }

    /// Convenience constructor for a market order.
    pub fn market(id: OrderId, side: Side, qty: Qty) -> Self {
        Self {
            id,
            side,
            kind: OrderKind::Market,
            qty,
            tif: TimeInForce::Ioc,
            post_only: false,
        }
    }
}

/// An execution between an incoming (taker) and a resting (maker) order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trade {
    /// Incoming order id.
    pub taker: OrderId,
    /// Resting order id.
    pub maker: OrderId,
    /// Side of the taker.
    pub taker_side: Side,
    /// Execution price (always the maker's price).
    pub price: Price,
    /// Executed quantity.
    pub qty: Qty,
    /// Timestamp of the triggering command.
    pub ts: Ts,
}

/// Why a command was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    /// Quantity was zero.
    ZeroQty,
    /// Limit price was not strictly positive.
    InvalidPrice,
    /// Option combination makes no sense (e.g. post-only market order).
    InvalidCombination,
    /// An order with this id is already live.
    DuplicateId,
    /// No live order with this id.
    UnknownOrder,
    /// Post-only order would have crossed the spread.
    WouldCross,
    /// Fill-or-kill order could not be completely filled.
    InsufficientLiquidity,
}

/// Why (part of) an order was cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelReason {
    /// Explicit cancel request.
    User,
    /// IOC / market remainder that could not be filled.
    Unfilled,
}

/// Output of the engine. Events are appended to a caller-provided buffer so the
/// hot path performs no allocation of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Order passed validation.
    Accepted {
        /// Order id.
        id: OrderId,
    },
    /// Command was rejected; the book is unchanged.
    Rejected {
        /// Order id the command referred to.
        id: OrderId,
        /// Reason.
        reason: RejectReason,
    },
    /// Execution.
    Trade(Trade),
    /// Remainder of an order was placed on the book.
    Rested {
        /// Order id.
        id: OrderId,
        /// Side.
        side: Side,
        /// Price.
        price: Price,
        /// Resting quantity.
        qty: Qty,
    },
    /// Order (remainder) removed from, or never placed on, the book.
    Cancelled {
        /// Order id.
        id: OrderId,
        /// Quantity cancelled.
        remaining: Qty,
        /// Reason.
        reason: CancelReason,
    },
    /// Resting order was amended.
    Modified {
        /// Order id.
        id: OrderId,
        /// New price.
        price: Price,
        /// New quantity.
        qty: Qty,
        /// `true` if queue position was lost (price change or size increase).
        lost_priority: bool,
    },
}
