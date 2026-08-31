//! The typed command surface.
//!
//! [`Connection`] speaks RESP; this layer turns replies into ordinary Rust
//! types and gives each command a signature that says what it means.

use std::collections::HashMap;
use std::time::Duration;

use crate::connection::Connection;
use crate::error::{Error, Result};
use crate::resp::{Command, Value};

/// Where and how to connect.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionInfo {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub database: u32,
    /// Negotiate RESP3 with `HELLO 3` after connecting.
    pub use_resp3: bool,
    pub connect_timeout: Option<Duration>,
}

impl Default for ConnectionInfo {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 6379,
            username: None,
            password: None,
            database: 0,
            use_resp3: false,
            connect_timeout: Some(Duration::from_secs(5)),
        }
    }
}

impl ConnectionInfo {
    /// Parses a `redis://` URL.
    ///
    /// Accepts `redis://[[user][:password]@]host[:port][/db]`.
    ///
    /// ```
    /// use redis_client::ConnectionInfo;
    ///
    /// let info = ConnectionInfo::from_url("redis://:secret@example.com:6380/2")?;
    /// assert_eq!(info.host, "example.com");
    /// assert_eq!(info.port, 6380);
    /// assert_eq!(info.password.as_deref(), Some("secret"));
    /// assert_eq!(info.database, 2);
    /// # Ok::<(), redis_client::Error>(())
    /// ```
    pub fn from_url(url: &str) -> Result<Self> {
        let rest = url
            .strip_prefix("redis://")
            .or_else(|| url.strip_prefix("rediss://"))
            .ok_or_else(|| Error::InvalidUrl(format!("{url:?} must begin with redis://")))?;

        let mut info = ConnectionInfo::default();

        // Split credentials from the host, being careful that a password may
        // itself contain a colon.
        let (credentials, host_part) = match rest.rsplit_once('@') {
            Some((creds, host)) => (Some(creds), host),
            None => (None, rest),
        };

        if let Some(creds) = credentials {
            match creds.split_once(':') {
                Some((user, password)) => {
                    if !user.is_empty() {
                        info.username = Some(user.to_string());
                    }
                    if !password.is_empty() {
                        info.password = Some(password.to_string());
                    }
                }
                None if !creds.is_empty() => info.username = Some(creds.to_string()),
                None => {}
            }
        }

        let (host_port, db) = match host_part.split_once('/') {
            Some((hp, db)) => (hp, Some(db)),
            None => (host_part, None),
        };

        if let Some(db) = db.filter(|d| !d.is_empty()) {
            info.database = db
                .parse()
                .map_err(|_| Error::InvalidUrl(format!("invalid database number {db:?}")))?;
        }

        if let Some((host, port)) = host_port.rsplit_once(':') {
            info.host = host.to_string();
            info.port = port
                .parse()
                .map_err(|_| Error::InvalidUrl(format!("invalid port {port:?}")))?;
        } else if !host_port.is_empty() {
            info.host = host_port.to_string();
        }

        if info.host.is_empty() {
            return Err(Error::InvalidUrl("no host given".into()));
        }

        Ok(info)
    }

    /// The `host:port` pair used to open a socket.
    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// A Redis client owning a single connection.
///
/// For concurrent use, hand out connections from a [`crate::Pool`] instead.
#[derive(Debug)]
pub struct Client {
    connection: Connection,
}

impl Client {
    /// Connects to `127.0.0.1:6379`.
    pub async fn connect_default() -> Result<Self> {
        Self::connect(&ConnectionInfo::default()).await
    }

    /// Connects from a `redis://` URL.
    pub async fn connect_url(url: &str) -> Result<Self> {
        Self::connect(&ConnectionInfo::from_url(url)?).await
    }

    /// Connects, then authenticates, selects the database and negotiates RESP3
    /// as configured.
    pub async fn connect(info: &ConnectionInfo) -> Result<Self> {
        let mut connection = match info.connect_timeout {
            Some(timeout) => Connection::connect_timeout(info.address(), timeout).await?,
            None => Connection::connect(info.address()).await?,
        };

        if let Some(password) = &info.password {
            connection.auth(info.username.as_deref(), password).await?;
        }
        if info.use_resp3 {
            connection.hello_resp3().await?;
        }
        if info.database != 0 {
            connection.select(info.database).await?;
        }

        Ok(Self { connection })
    }

    /// Borrows the underlying connection for commands not covered here.
    pub fn connection(&mut self) -> &mut Connection {
        &mut self.connection
    }

    /// Runs an arbitrary command.
    ///
    /// ```no_run
    /// # use redis_client::{Client, Command};
    /// # async fn run() -> redis_client::Result<()> {
    /// let mut client = Client::connect_default().await?;
    /// let reply = client.command(Command::new("CLIENT").arg("INFO")).await?;
    /// println!("{reply}");
    /// # Ok(()) }
    /// ```
    pub async fn command(&mut self, command: Command) -> Result<Value> {
        self.connection.execute(&command).await
    }

    /// Sends a batch of commands in one round trip.
    pub async fn pipeline(&mut self, commands: &[Command]) -> Result<Vec<Value>> {
        self.connection.pipeline(commands).await
    }

    // --- connection ---

    /// `PING`, returning the round-trip latency.
    pub async fn ping(&mut self) -> Result<Duration> {
        let start = std::time::Instant::now();
        self.connection.execute(&Command::new("PING")).await?;
        Ok(start.elapsed())
    }

    /// `ECHO`
    pub async fn echo(&mut self, message: &str) -> Result<String> {
        let reply = self
            .connection
            .execute(&Command::new("ECHO").arg(message))
            .await?;
        expect_text("ECHO", reply)
    }

    // --- strings ---

    /// `GET`, returning `None` when the key does not exist.
    pub async fn get(&mut self, key: &str) -> Result<Option<String>> {
        let reply = self
            .connection
            .execute(&Command::new("GET").arg(key))
            .await?;
        match reply {
            Value::Null => Ok(None),
            other => expect_text("GET", other).map(Some),
        }
    }

    /// `GET` for values that are not UTF-8 text.
    pub async fn get_bytes(&mut self, key: &str) -> Result<Option<Vec<u8>>> {
        let reply = self
            .connection
            .execute(&Command::new("GET").arg(key))
            .await?;
        match reply {
            Value::Null => Ok(None),
            Value::BulkString(bytes) => Ok(Some(bytes)),
            Value::SimpleString(s) => Ok(Some(s.into_bytes())),
            other => Err(unexpected("GET", "a string", &other)),
        }
    }

    /// `SET`
    pub async fn set(&mut self, key: &str, value: impl AsRef<[u8]>) -> Result<()> {
        self.connection
            .execute(&Command::new("SET").arg(key).arg(value.as_ref()))
            .await
            .map(|_| ())
    }

    /// `SET key value EX seconds`
    pub async fn set_ex(
        &mut self,
        key: &str,
        value: impl AsRef<[u8]>,
        ttl: Duration,
    ) -> Result<()> {
        self.connection
            .execute(
                &Command::new("SET")
                    .arg(key)
                    .arg(value.as_ref())
                    .arg("EX")
                    .arg(ttl.as_secs().max(1)),
            )
            .await
            .map(|_| ())
    }

    /// `SET key value NX`, returning whether the key was actually set.
    ///
    /// This is the primitive behind a simple distributed lock.
    pub async fn set_nx(&mut self, key: &str, value: impl AsRef<[u8]>) -> Result<bool> {
        let reply = self
            .connection
            .execute(&Command::new("SET").arg(key).arg(value.as_ref()).arg("NX"))
            .await?;
        // A refused NX write replies with a null, not an error.
        Ok(!matches!(reply, Value::Null))
    }

    /// `MGET`
    pub async fn mget(&mut self, keys: &[&str]) -> Result<Vec<Option<String>>> {
        let reply = self
            .connection
            .execute(&Command::new("MGET").args(keys.iter().copied()))
            .await?;
        let items = reply
            .as_sequence()
            .ok_or_else(|| unexpected("MGET", "an array", &reply))?;

        items
            .iter()
            .map(|item| match item {
                Value::Null => Ok(None),
                other => other
                    .as_str()
                    .map(|s| Some(s.to_string()))
                    .ok_or_else(|| unexpected("MGET", "a string", other)),
            })
            .collect()
    }

    /// `INCR`
    pub async fn incr(&mut self, key: &str) -> Result<i64> {
        let reply = self
            .connection
            .execute(&Command::new("INCR").arg(key))
            .await?;
        expect_int("INCR", reply)
    }

    /// `INCRBY`
    pub async fn incr_by(&mut self, key: &str, delta: i64) -> Result<i64> {
        let reply = self
            .connection
            .execute(&Command::new("INCRBY").arg(key).arg(delta))
            .await?;
        expect_int("INCRBY", reply)
    }

    /// `DECR`
    pub async fn decr(&mut self, key: &str) -> Result<i64> {
        let reply = self
            .connection
            .execute(&Command::new("DECR").arg(key))
            .await?;
        expect_int("DECR", reply)
    }

    /// `APPEND`, returning the new length.
    pub async fn append(&mut self, key: &str, value: &str) -> Result<i64> {
        let reply = self
            .connection
            .execute(&Command::new("APPEND").arg(key).arg(value))
            .await?;
        expect_int("APPEND", reply)
    }

    // --- keys ---

    /// `DEL`, returning how many keys were removed.
    pub async fn del(&mut self, keys: &[&str]) -> Result<i64> {
        let reply = self
            .connection
            .execute(&Command::new("DEL").args(keys.iter().copied()))
            .await?;
        expect_int("DEL", reply)
    }

    /// `EXISTS`
    pub async fn exists(&mut self, key: &str) -> Result<bool> {
        let reply = self
            .connection
            .execute(&Command::new("EXISTS").arg(key))
            .await?;
        Ok(expect_int("EXISTS", reply)? > 0)
    }

    /// `EXPIRE`, returning whether the timeout was applied.
    pub async fn expire(&mut self, key: &str, ttl: Duration) -> Result<bool> {
        let reply = self
            .connection
            .execute(&Command::new("EXPIRE").arg(key).arg(ttl.as_secs().max(1)))
            .await?;
        Ok(expect_int("EXPIRE", reply)? == 1)
    }

    /// `TTL`.
    ///
    /// `None` means the key is missing or has no expiry; Redis signals those
    /// with -2 and -1 respectively.
    pub async fn ttl(&mut self, key: &str) -> Result<Option<Duration>> {
        let reply = self
            .connection
            .execute(&Command::new("TTL").arg(key))
            .await?;
        let seconds = expect_int("TTL", reply)?;
        Ok(if seconds >= 0 {
            Some(Duration::from_secs(seconds as u64))
        } else {
            None
        })
    }

    /// `PERSIST`
    pub async fn persist(&mut self, key: &str) -> Result<bool> {
        let reply = self
            .connection
            .execute(&Command::new("PERSIST").arg(key))
            .await?;
        Ok(expect_int("PERSIST", reply)? == 1)
    }

    /// `KEYS`.
    ///
    /// Scans the whole keyspace and blocks the server while it does. Use
    /// [`Client::scan`] against anything you care about.
    pub async fn keys(&mut self, pattern: &str) -> Result<Vec<String>> {
        let reply = self
            .connection
            .execute(&Command::new("KEYS").arg(pattern))
            .await?;
        collect_strings("KEYS", &reply)
    }

    /// `SCAN`, returning the next cursor and this page of keys.
    ///
    /// A cursor of 0 means the iteration is complete.
    pub async fn scan(
        &mut self,
        cursor: u64,
        pattern: Option<&str>,
        count: usize,
    ) -> Result<(u64, Vec<String>)> {
        let mut command = Command::new("SCAN").arg(cursor);
        if let Some(pattern) = pattern {
            command = command.arg("MATCH").arg(pattern);
        }
        command = command.arg("COUNT").arg(count);

        let reply = self.connection.execute(&command).await?;
        let parts = reply
            .as_sequence()
            .ok_or_else(|| unexpected("SCAN", "an array", &reply))?;
        if parts.len() != 2 {
            return Err(unexpected("SCAN", "a two-element array", &reply));
        }

        let next = parts[0]
            .as_i64()
            .ok_or_else(|| unexpected("SCAN", "a cursor", &parts[0]))? as u64;
        Ok((next, collect_strings("SCAN", &parts[1])?))
    }

    /// Walks the entire keyspace with repeated `SCAN` calls.
    pub async fn scan_all(&mut self, pattern: Option<&str>) -> Result<Vec<String>> {
        let mut cursor = 0;
        let mut keys = Vec::new();
        loop {
            let (next, page) = self.scan(cursor, pattern, 100).await?;
            keys.extend(page);
            cursor = next;
            if cursor == 0 {
                return Ok(keys);
            }
        }
    }

    /// `TYPE`
    pub async fn key_type(&mut self, key: &str) -> Result<String> {
        let reply = self
            .connection
            .execute(&Command::new("TYPE").arg(key))
            .await?;
        expect_text("TYPE", reply)
    }

    // --- lists ---

    /// `LPUSH`, returning the new length.
    pub async fn lpush(&mut self, key: &str, values: &[&str]) -> Result<i64> {
        let reply = self
            .connection
            .execute(&Command::new("LPUSH").arg(key).args(values.iter().copied()))
            .await?;
        expect_int("LPUSH", reply)
    }

    /// `RPUSH`, returning the new length.
    pub async fn rpush(&mut self, key: &str, values: &[&str]) -> Result<i64> {
        let reply = self
            .connection
            .execute(&Command::new("RPUSH").arg(key).args(values.iter().copied()))
            .await?;
        expect_int("RPUSH", reply)
    }

    /// `LPOP`
    pub async fn lpop(&mut self, key: &str) -> Result<Option<String>> {
        let reply = self
            .connection
            .execute(&Command::new("LPOP").arg(key))
            .await?;
        match reply {
            Value::Null => Ok(None),
            other => expect_text("LPOP", other).map(Some),
        }
    }

    /// `LRANGE`
    pub async fn lrange(&mut self, key: &str, start: i64, stop: i64) -> Result<Vec<String>> {
        let reply = self
            .connection
            .execute(&Command::new("LRANGE").arg(key).arg(start).arg(stop))
            .await?;
        collect_strings("LRANGE", &reply)
    }

    /// `LLEN`
    pub async fn llen(&mut self, key: &str) -> Result<i64> {
        let reply = self
            .connection
            .execute(&Command::new("LLEN").arg(key))
            .await?;
        expect_int("LLEN", reply)
    }

    // --- hashes ---

    /// `HSET`
    pub async fn hset(&mut self, key: &str, field: &str, value: &str) -> Result<i64> {
        let reply = self
            .connection
            .execute(&Command::new("HSET").arg(key).arg(field).arg(value))
            .await?;
        expect_int("HSET", reply)
    }

    /// `HGET`
    pub async fn hget(&mut self, key: &str, field: &str) -> Result<Option<String>> {
        let reply = self
            .connection
            .execute(&Command::new("HGET").arg(key).arg(field))
            .await?;
        match reply {
            Value::Null => Ok(None),
            other => expect_text("HGET", other).map(Some),
        }
    }

    /// `HGETALL`.
    ///
    /// RESP2 returns a flat array of alternating fields and values; RESP3
    /// returns a map. Both are handled.
    pub async fn hgetall(&mut self, key: &str) -> Result<HashMap<String, String>> {
        let reply = self
            .connection
            .execute(&Command::new("HGETALL").arg(key))
            .await?;

        let mut out = HashMap::new();
        match &reply {
            Value::Map(pairs) => {
                for (k, v) in pairs {
                    out.insert(text_of("HGETALL", k)?, text_of("HGETALL", v)?);
                }
            }
            Value::Array(items) => {
                if items.len() % 2 != 0 {
                    return Err(unexpected("HGETALL", "an even-length array", &reply));
                }
                for pair in items.chunks_exact(2) {
                    out.insert(text_of("HGETALL", &pair[0])?, text_of("HGETALL", &pair[1])?);
                }
            }
            other => return Err(unexpected("HGETALL", "a map or array", other)),
        }
        Ok(out)
    }

    /// `HDEL`
    pub async fn hdel(&mut self, key: &str, fields: &[&str]) -> Result<i64> {
        let reply = self
            .connection
            .execute(&Command::new("HDEL").arg(key).args(fields.iter().copied()))
            .await?;
        expect_int("HDEL", reply)
    }

    // --- server ---

    /// `DBSIZE`
    pub async fn dbsize(&mut self) -> Result<i64> {
        let reply = self.connection.execute(&Command::new("DBSIZE")).await?;
        expect_int("DBSIZE", reply)
    }

    /// `FLUSHDB`. Removes every key in the current database.
    pub async fn flushdb(&mut self) -> Result<()> {
        self.connection
            .execute(&Command::new("FLUSHDB"))
            .await
            .map(|_| ())
    }

    /// `INFO`, parsed into sections and fields.
    pub async fn info(&mut self) -> Result<HashMap<String, String>> {
        let reply = self.connection.execute(&Command::new("INFO")).await?;
        let text = reply
            .as_str()
            .ok_or_else(|| unexpected("INFO", "text", &reply))?;

        Ok(text
            .lines()
            .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
            .filter_map(|line| line.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect())
    }
}

fn unexpected(command: &str, expected: &'static str, actual: &Value) -> Error {
    Error::UnexpectedType {
        command: command.to_string(),
        expected,
        actual: actual.type_name(),
    }
}

fn expect_int(command: &str, value: Value) -> Result<i64> {
    value
        .as_i64()
        .ok_or_else(|| unexpected(command, "an integer", &value))
}

fn expect_text(command: &str, value: Value) -> Result<String> {
    match value.as_str() {
        Some(s) => Ok(s.to_string()),
        None => Err(unexpected(command, "a string", &value)),
    }
}

fn text_of(command: &str, value: &Value) -> Result<String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| unexpected(command, "a string", value))
}

fn collect_strings(command: &str, value: &Value) -> Result<Vec<String>> {
    let items = value
        .as_sequence()
        .ok_or_else(|| unexpected(command, "an array", value))?;
    items.iter().map(|item| text_of(command, item)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_bare_host_url() {
        let info = ConnectionInfo::from_url("redis://localhost").unwrap();
        assert_eq!(info.host, "localhost");
        assert_eq!(info.port, 6379);
        assert_eq!(info.database, 0);
        assert!(info.password.is_none());
    }

    #[test]
    fn parses_host_and_port() {
        let info = ConnectionInfo::from_url("redis://10.0.0.5:6380").unwrap();
        assert_eq!(info.host, "10.0.0.5");
        assert_eq!(info.port, 6380);
    }

    #[test]
    fn parses_password_only_credentials() {
        let info = ConnectionInfo::from_url("redis://:hunter2@localhost:6379/3").unwrap();
        assert_eq!(info.password.as_deref(), Some("hunter2"));
        assert!(info.username.is_none());
        assert_eq!(info.database, 3);
    }

    #[test]
    fn parses_username_and_password() {
        let info = ConnectionInfo::from_url("redis://admin:s3cr3t@redis.internal:6379").unwrap();
        assert_eq!(info.username.as_deref(), Some("admin"));
        assert_eq!(info.password.as_deref(), Some("s3cr3t"));
        assert_eq!(info.host, "redis.internal");
    }

    #[test]
    fn a_password_may_contain_a_colon() {
        let info = ConnectionInfo::from_url("redis://user:pa:ss@host:6379").unwrap();
        assert_eq!(info.username.as_deref(), Some("user"));
        assert_eq!(info.password.as_deref(), Some("pa:ss"));
        assert_eq!(info.host, "host");
        assert_eq!(info.port, 6379);
    }

    #[test]
    fn accepts_the_tls_scheme() {
        assert!(ConnectionInfo::from_url("rediss://host:6379").is_ok());
    }

    #[test]
    fn rejects_bad_urls() {
        assert!(ConnectionInfo::from_url("http://localhost").is_err());
        assert!(ConnectionInfo::from_url("redis://host:notaport").is_err());
        assert!(ConnectionInfo::from_url("redis://host/notadb").is_err());
    }

    #[test]
    fn builds_an_address() {
        let info = ConnectionInfo::from_url("redis://example.com:7000").unwrap();
        assert_eq!(info.address(), "example.com:7000");
    }
}
