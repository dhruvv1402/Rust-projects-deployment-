//! Error types.
//!
//! Protocol faults are kept separate from I/O and command faults so that a
//! caller can tell "the server said no" apart from "the wire is corrupt" apart
//! from "the socket died".

use thiserror::Error;

/// A malformed or hostile RESP frame.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ProtocolError {
    #[error("unknown RESP type marker {:?} (0x{marker:02x})", *marker as char)]
    UnknownMarker { marker: u8 },

    #[error("malformed RESP frame: {reason}")]
    Malformed { reason: String },

    #[error("declared length {len} exceeds the maximum of {max}")]
    LengthExceeded { len: i64, max: i64 },

    #[error("nesting deeper than {max} levels was refused")]
    DepthExceeded { max: usize },
}

/// Anything that can go wrong talking to a Redis server.
#[derive(Debug, Error)]
pub enum Error {
    #[error("connection error: {0}")]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Protocol(#[from] ProtocolError),

    /// The server replied with an error, for example `WRONGTYPE`.
    #[error("server returned an error: {0}")]
    Server(String),

    /// The reply was well formed but not the shape the command expected.
    #[error("expected {expected} in reply to {command}, got {actual}")]
    UnexpectedType {
        command: String,
        expected: &'static str,
        actual: &'static str,
    },

    /// The server closed the connection before a complete reply arrived.
    #[error("the server closed the connection while a reply was still pending")]
    ConnectionClosed,

    #[error("the operation timed out after {}ms", .0.as_millis())]
    Timeout(std::time::Duration),

    #[error("authentication failed: {0}")]
    Auth(String),

    #[error("invalid connection URL: {0}")]
    InvalidUrl(String),

    #[error("the connection pool is closed")]
    PoolClosed,
}

/// Convenient result alias.
pub type Result<T> = std::result::Result<T, Error>;
