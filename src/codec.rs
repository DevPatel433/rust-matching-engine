//! Compact little-endian binary wire format for [`Command`] streams.
//!
//! Every message starts with `type: u8` and `ts: u64`.
//!
//! | type | meaning | body                                                         | total |
//! |------|---------|--------------------------------------------------------------|-------|
//! | 1    | New     | `id u64, side u8, kind u8, tif u8, flags u8, price i64, qty u64` | 37 B  |
//! | 2    | Cancel  | `id u64`                                                     | 17 B  |
//! | 3    | Modify  | `id u64, price i64, qty u64`                                 | 33 B  |
//!
//! `side`: 0 = bid, 1 = ask. `kind`: 0 = limit, 1 = market (price ignored).
//! `tif`: 0 = GTC, 1 = IOC, 2 = FOK. `flags` bit 0 = post-only.

use crate::engine::Command;
use crate::types::*;

/// Largest encoded message in bytes.
pub const MAX_MESSAGE_LEN: usize = 37;

const T_NEW: u8 = 1;
const T_CANCEL: u8 = 2;
const T_MODIFY: u8 = 3;

/// Decoding failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Buffer ended mid-message.
    Truncated,
    /// Unknown message type byte.
    UnknownType(u8),
    /// A field held an out-of-range value.
    InvalidField(&'static str),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::Truncated => write!(f, "truncated message"),
            DecodeError::UnknownType(t) => write!(f, "unknown message type {t}"),
            DecodeError::InvalidField(n) => write!(f, "invalid value for field `{n}`"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Append the encoding of `(ts, cmd)` to `out`.
pub fn encode(ts: Ts, cmd: &Command, out: &mut Vec<u8>) {
    match cmd {
        Command::New(o) => {
            out.push(T_NEW);
            out.extend_from_slice(&ts.to_le_bytes());
            out.extend_from_slice(&o.id.to_le_bytes());
            out.push(match o.side {
                Side::Bid => 0,
                Side::Ask => 1,
            });
            let (kind, price) = match o.kind {
                OrderKind::Limit(p) => (0u8, p),
                OrderKind::Market => (1u8, 0),
            };
            out.push(kind);
            out.push(match o.tif {
                TimeInForce::Gtc => 0,
                TimeInForce::Ioc => 1,
                TimeInForce::Fok => 2,
            });
            out.push(u8::from(o.post_only));
            out.extend_from_slice(&price.to_le_bytes());
            out.extend_from_slice(&o.qty.to_le_bytes());
        }
        Command::Cancel { id } => {
            out.push(T_CANCEL);
            out.extend_from_slice(&ts.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
        }
        Command::Modify { id, price, qty } => {
            out.push(T_MODIFY);
            out.extend_from_slice(&ts.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(&price.to_le_bytes());
            out.extend_from_slice(&qty.to_le_bytes());
        }
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let end = self.pos + N;
        let slice = self.buf.get(self.pos..end).ok_or(DecodeError::Truncated)?;
        self.pos = end;
        Ok(slice.try_into().expect("slice length equals N"))
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take::<1>()?[0])
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.take()?))
    }
    fn i64(&mut self) -> Result<i64, DecodeError> {
        Ok(i64::from_le_bytes(self.take()?))
    }
}

/// Decode one message from the front of `buf`.
///
/// Returns `(timestamp, command, bytes_consumed)`.
pub fn decode(buf: &[u8]) -> Result<(Ts, Command, usize), DecodeError> {
    let mut r = Reader { buf, pos: 0 };
    let ty = r.u8()?;
    let ts = r.u64()?;
    let cmd = match ty {
        T_NEW => {
            let id = r.u64()?;
            let side = match r.u8()? {
                0 => Side::Bid,
                1 => Side::Ask,
                _ => return Err(DecodeError::InvalidField("side")),
            };
            let kind = r.u8()?;
            let tif = match r.u8()? {
                0 => TimeInForce::Gtc,
                1 => TimeInForce::Ioc,
                2 => TimeInForce::Fok,
                _ => return Err(DecodeError::InvalidField("tif")),
            };
            let flags = r.u8()?;
            let price = r.i64()?;
            let qty = r.u64()?;
            let kind = match kind {
                0 => OrderKind::Limit(price),
                1 => OrderKind::Market,
                _ => return Err(DecodeError::InvalidField("kind")),
            };
            Command::New(NewOrder {
                id,
                side,
                kind,
                qty,
                tif,
                post_only: flags & 1 == 1,
            })
        }
        T_CANCEL => Command::Cancel { id: r.u64()? },
        T_MODIFY => Command::Modify {
            id: r.u64()?,
            price: r.i64()?,
            qty: r.u64()?,
        },
        other => return Err(DecodeError::UnknownType(other)),
    };
    Ok((ts, cmd, r.pos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_variants() {
        let mut ioc = NewOrder::limit(7, Side::Ask, 12_345, 9);
        ioc.tif = TimeInForce::Ioc;
        let mut po = NewOrder::limit(8, Side::Bid, 5, 1);
        po.post_only = true;
        let cmds = [
            Command::New(NewOrder::limit(1, Side::Bid, 100, 10)),
            Command::New(NewOrder::market(2, Side::Ask, 3)),
            Command::New(ioc),
            Command::New(po),
            Command::Cancel { id: 9 },
            Command::Modify {
                id: 4,
                price: 77,
                qty: 6,
            },
        ];
        let mut buf = Vec::new();
        for (i, c) in cmds.iter().enumerate() {
            encode(i as u64 * 10, c, &mut buf);
        }
        let mut pos = 0;
        for (i, c) in cmds.iter().enumerate() {
            let (ts, got, n) = decode(&buf[pos..]).unwrap();
            assert_eq!(ts, i as u64 * 10);
            assert_eq!(&got, c);
            pos += n;
        }
        assert_eq!(pos, buf.len());
    }

    #[test]
    fn truncated_and_unknown() {
        assert_eq!(decode(&[]), Err(DecodeError::Truncated));
        let mut buf = Vec::new();
        encode(0, &Command::Cancel { id: 1 }, &mut buf);
        assert_eq!(decode(&buf[..buf.len() - 1]), Err(DecodeError::Truncated));
        let mut bad = vec![99u8];
        bad.extend_from_slice(&0u64.to_le_bytes());
        assert_eq!(decode(&bad), Err(DecodeError::UnknownType(99)));
    }

    #[test]
    fn max_len_is_tight() {
        let mut buf = Vec::new();
        encode(
            0,
            &Command::New(NewOrder::limit(1, Side::Bid, 1, 1)),
            &mut buf,
        );
        assert_eq!(buf.len(), MAX_MESSAGE_LEN);
    }
}
