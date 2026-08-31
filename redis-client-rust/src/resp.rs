//! The RESP wire protocol: value model, encoder and incremental decoder.
//!
//! This module is pure: no sockets, no clock, no allocation beyond the values
//! themselves. That keeps it trivially testable and lets it compile to
//! `wasm32-unknown-unknown` for the browser demo on the project site.
//!
//! # The protocol
//!
//! Every RESP frame begins with one byte naming its type and ends with `\r\n`:
//!
//! | Byte | Type | Example |
//! | --- | --- | --- |
//! | `+` | Simple string | `+OK\r\n` |
//! | `-` | Error | `-ERR unknown command\r\n` |
//! | `:` | Integer | `:1000\r\n` |
//! | `$` | Bulk string | `$6\r\nfoobar\r\n`, null is `$-1\r\n` |
//! | `*` | Array | `*2\r\n$3\r\nfoo\r\n$3\r\nbar\r\n`, null is `*-1\r\n` |
//!
//! RESP3 adds `_` null, `#` boolean, `,` double, `(` big number, `!` blob error,
//! `=` verbatim string, `%` map, `~` set and `>` push. All are supported.

use std::fmt;

use crate::error::ProtocolError;

/// How deeply aggregate types may nest before decoding is refused.
///
/// A hostile or corrupt stream could otherwise send `*1\r\n` millions of times
/// and drive the decoder into a stack overflow.
pub const MAX_DEPTH: usize = 32;

/// The largest bulk string the decoder will accept, matching the Redis limit of
/// 512 MiB. Without a bound, a bogus length header could ask us to reserve an
/// arbitrary amount of memory.
pub const MAX_BULK_LENGTH: i64 = 512 * 1024 * 1024;

/// The largest number of elements an aggregate may declare.
pub const MAX_AGGREGATE_LENGTH: i64 = 1024 * 1024;

/// A decoded RESP value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `+OK\r\n`
    SimpleString(String),
    /// `-ERR ...\r\n`
    Error(String),
    /// `:42\r\n`
    Integer(i64),
    /// `$6\r\nfoobar\r\n`. Held as bytes because Redis values are binary safe.
    BulkString(Vec<u8>),
    /// A null bulk string, null array, or the RESP3 `_\r\n`.
    Null,
    /// `*2\r\n...`
    Array(Vec<Value>),
    /// RESP3 `#t\r\n`
    Boolean(bool),
    /// RESP3 `,3.14\r\n`
    Double(f64),
    /// RESP3 `(1234...\r\n`, kept as text since it may exceed i64.
    BigNumber(String),
    /// RESP3 `!21\r\nSYNTAX invalid syntax\r\n`
    BlobError(Vec<u8>),
    /// RESP3 `=15\r\ntxt:Some string\r\n`
    VerbatimString { format: String, text: String },
    /// RESP3 `%1\r\n...` as ordered key/value pairs, since RESP maps preserve
    /// server order and keys are not necessarily hashable.
    Map(Vec<(Value, Value)>),
    /// RESP3 `~3\r\n...`
    Set(Vec<Value>),
    /// RESP3 `>4\r\n...`, out-of-band pub/sub delivery.
    Push(Vec<Value>),
}

impl Value {
    /// Builds a bulk string from anything byte-like.
    pub fn bulk(data: impl Into<Vec<u8>>) -> Self {
        Value::BulkString(data.into())
    }

    /// Whether this value is a server-side error.
    pub fn is_error(&self) -> bool {
        matches!(self, Value::Error(_) | Value::BlobError(_))
    }

    /// Interprets the value as UTF-8 text where that is meaningful.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::SimpleString(s) | Value::Error(s) | Value::BigNumber(s) => Some(s),
            Value::VerbatimString { text, .. } => Some(text),
            Value::BulkString(b) | Value::BlobError(b) => std::str::from_utf8(b).ok(),
            _ => None,
        }
    }

    /// Interprets the value as an integer, including numeric strings.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Integer(i) => Some(*i),
            Value::Double(d) if d.fract() == 0.0 => Some(*d as i64),
            Value::BulkString(b) => std::str::from_utf8(b).ok()?.parse().ok(),
            Value::SimpleString(s) => s.parse().ok(),
            _ => None,
        }
    }

    /// Interprets the value as a float.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Double(d) => Some(*d),
            Value::Integer(i) => Some(*i as f64),
            Value::BulkString(b) => std::str::from_utf8(b).ok()?.parse().ok(),
            Value::SimpleString(s) => s.parse().ok(),
            _ => None,
        }
    }

    /// Interprets the value as a boolean, accepting the RESP2 integer form.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Boolean(b) => Some(*b),
            Value::Integer(i) => Some(*i != 0),
            Value::Null => Some(false),
            _ => None,
        }
    }

    /// Borrows the elements of any sequence-shaped value.
    pub fn as_sequence(&self) -> Option<&[Value]> {
        match self {
            Value::Array(v) | Value::Set(v) | Value::Push(v) => Some(v),
            _ => None,
        }
    }

    /// A short name for the value type, used in error messages.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::SimpleString(_) => "simple string",
            Value::Error(_) => "error",
            Value::Integer(_) => "integer",
            Value::BulkString(_) => "bulk string",
            Value::Null => "null",
            Value::Array(_) => "array",
            Value::Boolean(_) => "boolean",
            Value::Double(_) => "double",
            Value::BigNumber(_) => "big number",
            Value::BlobError(_) => "blob error",
            Value::VerbatimString { .. } => "verbatim string",
            Value::Map(_) => "map",
            Value::Set(_) => "set",
            Value::Push(_) => "push",
        }
    }

    /// Serializes this value back to RESP wire bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    /// Appends the RESP encoding of this value to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Value::SimpleString(s) => {
                out.push(b'+');
                out.extend_from_slice(s.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            Value::Error(s) => {
                out.push(b'-');
                out.extend_from_slice(s.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            Value::Integer(i) => {
                out.push(b':');
                push_i64(out, *i);
                out.extend_from_slice(b"\r\n");
            }
            Value::BulkString(data) => {
                out.push(b'$');
                push_i64(out, data.len() as i64);
                out.extend_from_slice(b"\r\n");
                out.extend_from_slice(data);
                out.extend_from_slice(b"\r\n");
            }
            // Encoded in the RESP2 form so it is understood by every server.
            Value::Null => out.extend_from_slice(b"$-1\r\n"),
            Value::Array(items) => {
                out.push(b'*');
                push_i64(out, items.len() as i64);
                out.extend_from_slice(b"\r\n");
                for item in items {
                    item.encode_into(out);
                }
            }
            Value::Boolean(b) => {
                out.extend_from_slice(if *b { b"#t\r\n" } else { b"#f\r\n" });
            }
            Value::Double(d) => {
                out.push(b',');
                if d.is_infinite() {
                    out.extend_from_slice(if d.is_sign_positive() {
                        b"inf"
                    } else {
                        b"-inf"
                    });
                } else if d.is_nan() {
                    out.extend_from_slice(b"nan");
                } else {
                    out.extend_from_slice(d.to_string().as_bytes());
                }
                out.extend_from_slice(b"\r\n");
            }
            Value::BigNumber(s) => {
                out.push(b'(');
                out.extend_from_slice(s.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            Value::BlobError(data) => {
                out.push(b'!');
                push_i64(out, data.len() as i64);
                out.extend_from_slice(b"\r\n");
                out.extend_from_slice(data);
                out.extend_from_slice(b"\r\n");
            }
            Value::VerbatimString { format, text } => {
                out.push(b'=');
                // The payload is "fmt:" followed by the text.
                push_i64(out, (format.len() + 1 + text.len()) as i64);
                out.extend_from_slice(b"\r\n");
                out.extend_from_slice(format.as_bytes());
                out.push(b':');
                out.extend_from_slice(text.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            Value::Map(pairs) => {
                out.push(b'%');
                push_i64(out, pairs.len() as i64);
                out.extend_from_slice(b"\r\n");
                for (k, v) in pairs {
                    k.encode_into(out);
                    v.encode_into(out);
                }
            }
            Value::Set(items) => {
                out.push(b'~');
                push_i64(out, items.len() as i64);
                out.extend_from_slice(b"\r\n");
                for item in items {
                    item.encode_into(out);
                }
            }
            Value::Push(items) => {
                out.push(b'>');
                push_i64(out, items.len() as i64);
                out.extend_from_slice(b"\r\n");
                for item in items {
                    item.encode_into(out);
                }
            }
        }
    }
}

fn push_i64(out: &mut Vec<u8>, value: i64) {
    let mut buf = itoa::Buffer::new();
    out.extend_from_slice(buf.format(value).as_bytes());
}

impl fmt::Display for Value {
    /// Renders a value the way `redis-cli` would.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::SimpleString(s) => write!(f, "{s}"),
            Value::Error(s) => write!(f, "(error) {s}"),
            Value::Integer(i) => write!(f, "(integer) {i}"),
            Value::BulkString(b) => match std::str::from_utf8(b) {
                Ok(s) => write!(f, "\"{s}\""),
                Err(_) => write!(f, "({} bytes of binary data)", b.len()),
            },
            Value::Null => write!(f, "(nil)"),
            Value::Boolean(b) => write!(f, "(boolean) {b}"),
            Value::Double(d) => write!(f, "(double) {d}"),
            Value::BigNumber(s) => write!(f, "(big number) {s}"),
            Value::BlobError(b) => write!(f, "(error) {}", String::from_utf8_lossy(b)),
            Value::VerbatimString { text, .. } => write!(f, "{text}"),
            Value::Array(items) | Value::Set(items) | Value::Push(items) => {
                if items.is_empty() {
                    return write!(f, "(empty array)");
                }
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "{}) {}", i + 1, item)?;
                }
                Ok(())
            }
            Value::Map(pairs) => {
                if pairs.is_empty() {
                    return write!(f, "(empty map)");
                }
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "{}# {} => {}", i + 1, k, v)?;
                }
                Ok(())
            }
        }
    }
}

/// A command to send to the server, encoded as a RESP array of bulk strings.
///
/// This is the only shape a Redis server accepts for commands, so building one
/// by hand is never necessary.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Command {
    args: Vec<Vec<u8>>,
}

impl Command {
    /// Starts a command with its name, for example `Command::new("SET")`.
    pub fn new(name: impl AsRef<str>) -> Self {
        Self {
            args: vec![name.as_ref().as_bytes().to_vec()],
        }
    }

    /// Appends one argument.
    pub fn arg(mut self, arg: impl IntoArg) -> Self {
        arg.append_to(&mut self.args);
        self
    }

    /// Appends every item of an iterator as its own argument.
    pub fn args<I, T>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: IntoArg,
    {
        for arg in args {
            arg.append_to(&mut self.args);
        }
        self
    }

    /// The command name as sent, or an empty string if it is not valid UTF-8.
    pub fn name(&self) -> &str {
        self.args
            .first()
            .and_then(|a| std::str::from_utf8(a).ok())
            .unwrap_or("")
    }

    /// Number of arguments including the command name.
    pub fn len(&self) -> usize {
        self.args.len()
    }

    /// Whether the command has no arguments at all.
    pub fn is_empty(&self) -> bool {
        self.args.is_empty()
    }

    /// Encodes the command as a RESP array of bulk strings.
    pub fn encode(&self) -> Vec<u8> {
        let mut out =
            Vec::with_capacity(16 + self.args.iter().map(|a| a.len() + 16).sum::<usize>());
        self.encode_into(&mut out);
        out
    }

    /// Appends the encoded command to `out`, which is how pipelining batches
    /// many commands into a single write.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.push(b'*');
        push_i64(out, self.args.len() as i64);
        out.extend_from_slice(b"\r\n");
        for arg in &self.args {
            out.push(b'$');
            push_i64(out, arg.len() as i64);
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(arg);
            out.extend_from_slice(b"\r\n");
        }
    }
}

/// Anything that can become a command argument.
///
/// Numbers are rendered as text because RESP command arguments are always bulk
/// strings; the server parses them itself.
pub trait IntoArg {
    fn append_to(self, args: &mut Vec<Vec<u8>>);
}

impl IntoArg for &str {
    fn append_to(self, args: &mut Vec<Vec<u8>>) {
        args.push(self.as_bytes().to_vec());
    }
}

impl IntoArg for String {
    fn append_to(self, args: &mut Vec<Vec<u8>>) {
        args.push(self.into_bytes());
    }
}

impl IntoArg for &String {
    fn append_to(self, args: &mut Vec<Vec<u8>>) {
        args.push(self.as_bytes().to_vec());
    }
}

impl IntoArg for &[u8] {
    fn append_to(self, args: &mut Vec<Vec<u8>>) {
        args.push(self.to_vec());
    }
}

impl IntoArg for Vec<u8> {
    fn append_to(self, args: &mut Vec<Vec<u8>>) {
        args.push(self);
    }
}

macro_rules! int_arg {
    ($($t:ty),*) => {$(
        impl IntoArg for $t {
            fn append_to(self, args: &mut Vec<Vec<u8>>) {
                let mut buf = itoa::Buffer::new();
                args.push(buf.format(self).as_bytes().to_vec());
            }
        }
    )*};
}
int_arg!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

impl IntoArg for f64 {
    fn append_to(self, args: &mut Vec<Vec<u8>>) {
        args.push(self.to_string().into_bytes());
    }
}

impl IntoArg for bool {
    fn append_to(self, args: &mut Vec<Vec<u8>>) {
        args.push(if self { b"1".to_vec() } else { b"0".to_vec() });
    }
}

/// Attempts to decode one value from the front of `input`.
///
/// Returns `Ok(None)` when the buffer holds only part of a frame, which is the
/// normal case when reading from a socket: the caller reads more bytes and
/// tries again. Returns the value and the number of bytes it consumed on
/// success, so the caller can drain exactly that much.
///
/// # Example
///
/// ```
/// use redis_client::resp::{decode, Value};
///
/// // A complete frame decodes and reports its length.
/// let (value, used) = decode(b"+OK\r\n").unwrap().unwrap();
/// assert_eq!(value, Value::SimpleString("OK".into()));
/// assert_eq!(used, 5);
///
/// // A partial frame asks for more bytes rather than failing.
/// assert_eq!(decode(b"+O").unwrap(), None);
/// ```
pub fn decode(input: &[u8]) -> Result<Option<(Value, usize)>, ProtocolError> {
    decode_at(input, 0, 0)
}

fn decode_at(
    input: &[u8],
    start: usize,
    depth: usize,
) -> Result<Option<(Value, usize)>, ProtocolError> {
    if depth > MAX_DEPTH {
        return Err(ProtocolError::DepthExceeded { max: MAX_DEPTH });
    }
    let Some(&marker) = input.get(start) else {
        return Ok(None);
    };

    // Every frame type begins with a line terminated by CRLF.
    let Some((line, after_line)) = read_line(input, start + 1)? else {
        return Ok(None);
    };

    match marker {
        b'+' => Ok(Some((Value::SimpleString(to_text(line)?), after_line))),
        b'-' => Ok(Some((Value::Error(to_text(line)?), after_line))),
        b':' => Ok(Some((Value::Integer(parse_int(line)?), after_line))),

        b'(' => Ok(Some((Value::BigNumber(to_text(line)?), after_line))),

        b'_' => {
            if !line.is_empty() {
                return Err(ProtocolError::Malformed {
                    reason: "null frame must be exactly _\\r\\n".into(),
                });
            }
            Ok(Some((Value::Null, after_line)))
        }

        b'#' => match line {
            b"t" => Ok(Some((Value::Boolean(true), after_line))),
            b"f" => Ok(Some((Value::Boolean(false), after_line))),
            other => Err(ProtocolError::Malformed {
                reason: format!(
                    "boolean must be #t or #f, got {:?}",
                    String::from_utf8_lossy(other)
                ),
            }),
        },

        b',' => {
            let text = to_text(line)?;
            let value = match text.as_str() {
                "inf" | "+inf" => f64::INFINITY,
                "-inf" => f64::NEG_INFINITY,
                "nan" => f64::NAN,
                other => other.parse().map_err(|_| ProtocolError::Malformed {
                    reason: format!("invalid double {other:?}"),
                })?,
            };
            Ok(Some((Value::Double(value), after_line)))
        }

        // Length-prefixed payloads.
        b'$' | b'!' | b'=' => {
            let len = parse_int(line)?;
            // RESP2 encodes a null bulk string as a length of -1.
            if len < 0 {
                if marker == b'$' && len == -1 {
                    return Ok(Some((Value::Null, after_line)));
                }
                return Err(ProtocolError::Malformed {
                    reason: format!("negative length {len} for {} frame", marker as char),
                });
            }
            if len > MAX_BULK_LENGTH {
                return Err(ProtocolError::LengthExceeded {
                    len,
                    max: MAX_BULK_LENGTH,
                });
            }

            let len = len as usize;
            let end = after_line + len;
            // The payload is followed by its own CRLF.
            if input.len() < end + 2 {
                return Ok(None);
            }
            if &input[end..end + 2] != b"\r\n" {
                return Err(ProtocolError::Malformed {
                    reason: "bulk payload is not terminated by CRLF".into(),
                });
            }

            let payload = input[after_line..end].to_vec();
            let consumed = end + 2;

            let value = match marker {
                b'$' => Value::BulkString(payload),
                b'!' => Value::BlobError(payload),
                _ => {
                    // Verbatim strings carry a three-character format, a colon,
                    // then the text.
                    let text = to_text(&payload)?;
                    match text.split_once(':') {
                        Some((format, rest)) => Value::VerbatimString {
                            format: format.to_string(),
                            text: rest.to_string(),
                        },
                        None => {
                            return Err(ProtocolError::Malformed {
                                reason: "verbatim string is missing its format prefix".into(),
                            })
                        }
                    }
                }
            };
            Ok(Some((value, consumed)))
        }

        // Aggregates.
        b'*' | b'~' | b'>' | b'%' => {
            let declared = parse_int(line)?;
            if declared < 0 {
                if marker == b'*' && declared == -1 {
                    return Ok(Some((Value::Null, after_line)));
                }
                return Err(ProtocolError::Malformed {
                    reason: format!("negative length {declared} for {} frame", marker as char),
                });
            }
            if declared > MAX_AGGREGATE_LENGTH {
                return Err(ProtocolError::LengthExceeded {
                    len: declared,
                    max: MAX_AGGREGATE_LENGTH,
                });
            }

            // A map declares pairs, so it reads twice as many values.
            let to_read = if marker == b'%' {
                declared as usize * 2
            } else {
                declared as usize
            };

            let mut items = Vec::with_capacity(to_read.min(64));
            let mut cursor = after_line;
            for _ in 0..to_read {
                match decode_at(input, cursor, depth + 1)? {
                    Some((value, next)) => {
                        items.push(value);
                        cursor = next;
                    }
                    // An incomplete element makes the whole aggregate
                    // incomplete; the caller retries with more bytes.
                    None => return Ok(None),
                }
            }

            let value = match marker {
                b'*' => Value::Array(items),
                b'~' => Value::Set(items),
                b'>' => Value::Push(items),
                _ => {
                    let mut pairs = Vec::with_capacity(declared as usize);
                    let mut it = items.into_iter();
                    while let (Some(k), Some(v)) = (it.next(), it.next()) {
                        pairs.push((k, v));
                    }
                    Value::Map(pairs)
                }
            };
            Ok(Some((value, cursor)))
        }

        other => Err(ProtocolError::UnknownMarker { marker: other }),
    }
}

/// Reads up to the next CRLF, returning the line contents and the offset just
/// past the terminator.
fn read_line(input: &[u8], from: usize) -> Result<Option<(&[u8], usize)>, ProtocolError> {
    if from > input.len() {
        return Ok(None);
    }
    // A lone CR at the very end may be the first half of a split terminator.
    let mut i = from;
    while i + 1 < input.len() {
        if input[i] == b'\r' {
            if input[i + 1] == b'\n' {
                return Ok(Some((&input[from..i], i + 2)));
            }
            return Err(ProtocolError::Malformed {
                reason: "carriage return not followed by newline".into(),
            });
        }
        if input[i] == b'\n' {
            return Err(ProtocolError::Malformed {
                reason: "line feed without a preceding carriage return".into(),
            });
        }
        i += 1;
    }
    Ok(None)
}

fn to_text(bytes: &[u8]) -> Result<String, ProtocolError> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| ProtocolError::Malformed {
            reason: "frame is not valid UTF-8".into(),
        })
}

fn parse_int(bytes: &[u8]) -> Result<i64, ProtocolError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ProtocolError::Malformed {
        reason: "integer field is not valid UTF-8".into(),
    })?;
    text.parse().map_err(|_| ProtocolError::Malformed {
        reason: format!("invalid integer {text:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(input: &[u8]) -> Value {
        let (value, used) = decode(input)
            .expect("should decode")
            .expect("should be complete");
        assert_eq!(used, input.len(), "decoder must consume the whole frame");
        value
    }

    // --- simple types ---

    #[test]
    fn decodes_simple_string() {
        assert_eq!(decoded(b"+OK\r\n"), Value::SimpleString("OK".into()));
    }

    #[test]
    fn decodes_error() {
        assert_eq!(
            decoded(b"-ERR unknown command\r\n"),
            Value::Error("ERR unknown command".into())
        );
        assert!(decoded(b"-ERR nope\r\n").is_error());
    }

    #[test]
    fn decodes_integers_including_negatives() {
        assert_eq!(decoded(b":1000\r\n"), Value::Integer(1000));
        assert_eq!(decoded(b":-42\r\n"), Value::Integer(-42));
        assert_eq!(decoded(b":0\r\n"), Value::Integer(0));
    }

    #[test]
    fn decodes_bulk_string() {
        assert_eq!(decoded(b"$6\r\nfoobar\r\n"), Value::bulk("foobar"));
        assert_eq!(decoded(b"$0\r\n\r\n"), Value::bulk(""));
    }

    #[test]
    fn decodes_null_forms() {
        assert_eq!(decoded(b"$-1\r\n"), Value::Null);
        assert_eq!(decoded(b"*-1\r\n"), Value::Null);
        assert_eq!(decoded(b"_\r\n"), Value::Null);
    }

    #[test]
    fn bulk_strings_are_binary_safe() {
        // Payload contains a CRLF and a NUL byte; length prefix must win over
        // any scan for a terminator.
        let frame = b"$5\r\na\r\n\0b\r\n";
        assert_eq!(
            decoded(frame),
            Value::bulk(vec![b'a', b'\r', b'\n', 0, b'b'])
        );
    }

    // --- aggregates ---

    #[test]
    fn decodes_array() {
        assert_eq!(
            decoded(b"*2\r\n$3\r\nfoo\r\n$3\r\nbar\r\n"),
            Value::Array(vec![Value::bulk("foo"), Value::bulk("bar")])
        );
    }

    #[test]
    fn decodes_empty_array() {
        assert_eq!(decoded(b"*0\r\n"), Value::Array(vec![]));
    }

    #[test]
    fn decodes_mixed_and_nested_arrays() {
        assert_eq!(
            decoded(b"*3\r\n:1\r\n*2\r\n+a\r\n$1\r\nb\r\n$-1\r\n"),
            Value::Array(vec![
                Value::Integer(1),
                Value::Array(vec![Value::SimpleString("a".into()), Value::bulk("b")]),
                Value::Null,
            ])
        );
    }

    // --- RESP3 ---

    #[test]
    fn decodes_resp3_scalars() {
        assert_eq!(decoded(b"#t\r\n"), Value::Boolean(true));
        assert_eq!(decoded(b"#f\r\n"), Value::Boolean(false));
        assert_eq!(decoded(b",3.25\r\n"), Value::Double(3.25));
        assert_eq!(decoded(b",inf\r\n"), Value::Double(f64::INFINITY));
        assert_eq!(decoded(b",-inf\r\n"), Value::Double(f64::NEG_INFINITY));
        assert_eq!(
            decoded(b"(3492890328409238509324850943850943825024385\r\n"),
            Value::BigNumber("3492890328409238509324850943850943825024385".into())
        );
    }

    #[test]
    fn decodes_resp3_aggregates() {
        assert_eq!(
            decoded(b"%1\r\n+key\r\n+val\r\n"),
            Value::Map(vec![(
                Value::SimpleString("key".into()),
                Value::SimpleString("val".into())
            )])
        );
        assert_eq!(
            decoded(b"~2\r\n+a\r\n+b\r\n"),
            Value::Set(vec![
                Value::SimpleString("a".into()),
                Value::SimpleString("b".into())
            ])
        );
        assert_eq!(
            decoded(b">2\r\n+message\r\n+hi\r\n"),
            Value::Push(vec![
                Value::SimpleString("message".into()),
                Value::SimpleString("hi".into())
            ])
        );
    }

    #[test]
    fn decodes_blob_error_and_verbatim_string() {
        assert_eq!(
            decoded(b"!21\r\nSYNTAX invalid syntax\r\n"),
            Value::BlobError(b"SYNTAX invalid syntax".to_vec())
        );
        assert_eq!(
            decoded(b"=15\r\ntxt:Some string\r\n"),
            Value::VerbatimString {
                format: "txt".into(),
                text: "Some string".into()
            }
        );
    }

    // --- incremental decoding ---

    #[test]
    fn partial_frames_return_none_rather_than_failing() {
        for prefix_len in 1..b"*2\r\n$3\r\nfoo\r\n$3\r\nbar\r\n".len() {
            let partial = &b"*2\r\n$3\r\nfoo\r\n$3\r\nbar\r\n"[..prefix_len];
            assert_eq!(
                decode(partial).expect("partial input is not an error"),
                None,
                "prefix of length {prefix_len} should be incomplete"
            );
        }
    }

    #[test]
    fn a_frame_split_mid_crlf_is_incomplete_not_malformed() {
        assert_eq!(decode(b"+OK\r").unwrap(), None);
        assert_eq!(decode(b"$3\r\nfoo\r").unwrap(), None);
    }

    #[test]
    fn decoding_reports_only_the_bytes_it_used() {
        let stream = b"+OK\r\n:42\r\n";
        let (first, used) = decode(stream).unwrap().unwrap();
        assert_eq!(first, Value::SimpleString("OK".into()));
        assert_eq!(used, 5);

        let (second, used2) = decode(&stream[used..]).unwrap().unwrap();
        assert_eq!(second, Value::Integer(42));
        assert_eq!(used2, 5);
    }

    // --- malformed input ---

    #[test]
    fn rejects_unknown_marker() {
        assert!(matches!(
            decode(b"@nope\r\n"),
            Err(ProtocolError::UnknownMarker { marker: b'@' })
        ));
    }

    #[test]
    fn rejects_non_numeric_lengths() {
        assert!(decode(b"$abc\r\nfoo\r\n").is_err());
        assert!(decode(b":notanint\r\n").is_err());
    }

    #[test]
    fn rejects_absurd_lengths() {
        assert!(matches!(
            decode(b"$999999999999\r\n"),
            Err(ProtocolError::LengthExceeded { .. })
        ));
        assert!(matches!(
            decode(b"*99999999\r\n"),
            Err(ProtocolError::LengthExceeded { .. })
        ));
    }

    #[test]
    fn rejects_deeply_nested_input() {
        // Without a depth limit this would recurse until the stack gave out.
        let mut evil = Vec::new();
        for _ in 0..MAX_DEPTH + 5 {
            evil.extend_from_slice(b"*1\r\n");
        }
        evil.extend_from_slice(b":1\r\n");
        assert!(matches!(
            decode(&evil),
            Err(ProtocolError::DepthExceeded { .. })
        ));
    }

    #[test]
    fn rejects_bulk_payload_without_terminator() {
        assert!(decode(b"$3\r\nfooXX").is_err());
    }

    // --- encoding ---

    #[test]
    fn encodes_commands_as_bulk_string_arrays() {
        let cmd = Command::new("SET").arg("key").arg("value");
        assert_eq!(
            cmd.encode(),
            b"*3\r\n$3\r\nSET\r\n$3\r\nkey\r\n$5\r\nvalue\r\n"
        );
    }

    #[test]
    fn encodes_numeric_arguments_as_text() {
        let cmd = Command::new("EXPIRE").arg("key").arg(60u64);
        assert_eq!(
            cmd.encode(),
            b"*3\r\n$6\r\nEXPIRE\r\n$3\r\nkey\r\n$2\r\n60\r\n"
        );
    }

    #[test]
    fn encodes_binary_arguments() {
        let cmd = Command::new("SET").arg("k").arg(vec![0u8, 1, 2]);
        assert_eq!(
            cmd.encode(),
            b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$3\r\n\x00\x01\x02\r\n"
        );
    }

    #[test]
    fn pipelining_concatenates_commands() {
        let mut buf = Vec::new();
        Command::new("PING").encode_into(&mut buf);
        Command::new("GET").arg("k").encode_into(&mut buf);
        assert_eq!(buf, b"*1\r\n$4\r\nPING\r\n*2\r\n$3\r\nGET\r\n$1\r\nk\r\n");
    }

    #[test]
    fn every_value_survives_an_encode_decode_round_trip() {
        let values = vec![
            Value::SimpleString("OK".into()),
            Value::Error("ERR bad".into()),
            Value::Integer(-9_223_372_036_854_775_808),
            Value::bulk("hello"),
            Value::bulk(vec![0, 159, 146, 150]),
            Value::Null,
            Value::Array(vec![Value::Integer(1), Value::bulk("x")]),
            Value::Boolean(true),
            Value::Boolean(false),
            Value::Double(3.25),
            Value::BigNumber("123456789012345678901234567890".into()),
            Value::BlobError("SYNTAX bad".into()),
            Value::VerbatimString {
                format: "txt".into(),
                text: "hi".into(),
            },
            Value::Map(vec![(Value::bulk("k"), Value::Integer(1))]),
            Value::Set(vec![Value::bulk("a")]),
            Value::Push(vec![Value::bulk("message")]),
        ];

        for value in values {
            let encoded = value.encode();
            let (decoded_value, used) = decode(&encoded)
                .unwrap_or_else(|e| panic!("{value:?} failed to decode: {e}"))
                .unwrap_or_else(|| panic!("{value:?} decoded as incomplete"));
            assert_eq!(used, encoded.len(), "{value:?}");
            assert_eq!(decoded_value, value, "{value:?}");
        }
    }

    #[test]
    fn nested_empty_aggregates_round_trip() {
        let value = Value::Array(vec![
            Value::Array(vec![]),
            Value::Map(vec![]),
            Value::Set(vec![]),
        ]);
        let encoded = value.encode();
        assert_eq!(decode(&encoded).unwrap().unwrap().0, value);
    }

    // --- accessors ---

    #[test]
    fn accessors_convert_across_representations() {
        assert_eq!(Value::bulk("42").as_i64(), Some(42));
        assert_eq!(Value::Integer(42).as_f64(), Some(42.0));
        assert_eq!(Value::bulk("hi").as_str(), Some("hi"));
        assert_eq!(Value::Integer(1).as_bool(), Some(true));
        assert_eq!(Value::Integer(0).as_bool(), Some(false));
        assert_eq!(Value::Null.as_bool(), Some(false));
        assert_eq!(Value::bulk("notanumber").as_i64(), None);
        assert_eq!(Value::Array(vec![]).as_sequence(), Some(&[][..]));
    }

    #[test]
    fn display_matches_redis_cli_conventions() {
        assert_eq!(Value::Null.to_string(), "(nil)");
        assert_eq!(Value::Integer(5).to_string(), "(integer) 5");
        assert_eq!(Value::bulk("hi").to_string(), "\"hi\"");
        assert_eq!(Value::Error("ERR x".into()).to_string(), "(error) ERR x");
        assert_eq!(Value::Array(vec![]).to_string(), "(empty array)");
    }
}
