//! A small `redis-cli` work-alike built on this crate.
//!
//! Runs a single command, an interactive REPL, a pipelining benchmark, or a
//! RESP inspector that needs no server at all.

use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use redis_client::{decode, Client, Command as RespCommand, ConnectionInfo, Pool};

#[derive(Parser)]
#[command(
    name = "redis-cli-rs",
    author,
    version,
    about = "A Redis client speaking RESP2/RESP3, written from the protocol up",
    long_about = None
)]
struct Cli {
    /// Server URL.
    #[arg(long, short, default_value = "redis://127.0.0.1:6379", global = true)]
    url: String,

    /// Negotiate RESP3 with HELLO 3 after connecting.
    #[arg(long, global = true)]
    resp3: bool,

    #[command(subcommand)]
    command: Option<Sub>,
}

#[derive(Subcommand)]
enum Sub {
    /// Run one command and print the reply, for example: run SET key value
    Run {
        /// The command and its arguments.
        #[arg(required = true, trailing_var_arg = true)]
        args: Vec<String>,
    },

    /// Start an interactive prompt.
    Repl,

    /// Compare one-at-a-time commands against a pipelined batch.
    Bench {
        /// How many commands to send.
        #[arg(long, short, default_value_t = 1000)]
        count: usize,
    },

    /// Exercise the connection pool from many concurrent tasks.
    PoolDemo {
        #[arg(long, default_value_t = 8)]
        connections: usize,
        #[arg(long, default_value_t = 200)]
        requests: usize,
    },

    /// Decode a RESP frame written as text. Needs no server.
    ///
    /// Escapes: \r \n \t \\ and \xNN
    Inspect {
        /// The raw frame, for example: '+OK\r\n'
        frame: String,
    },

    /// Show how a command is encoded on the wire. Needs no server.
    Encode {
        #[arg(required = true, trailing_var_arg = true)]
        args: Vec<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        // These two are pure protocol work and never open a socket.
        Some(Sub::Inspect { frame }) => return inspect(&frame),
        Some(Sub::Encode { args }) => return encode(&args),
        _ => {}
    }

    let mut info = ConnectionInfo::from_url(&cli.url)?;
    info.use_resp3 = cli.resp3;

    match cli.command {
        Some(Sub::Run { args }) => {
            let mut client = connect(&info).await?;
            let reply = client.command(build_command(&args)?).await?;
            println!("{reply}");
        }

        Some(Sub::Bench { count }) => bench(&info, count).await?,

        Some(Sub::PoolDemo {
            connections,
            requests,
        }) => pool_demo(&info, connections, requests).await?,

        // Default to the REPL.
        Some(Sub::Repl) | None => repl(&info).await?,

        Some(Sub::Inspect { .. }) | Some(Sub::Encode { .. }) => unreachable!("handled above"),
    }

    Ok(())
}

async fn connect(info: &ConnectionInfo) -> Result<Client> {
    Client::connect(info)
        .await
        .with_context(|| format!("could not connect to {}", info.address()))
}

fn build_command(args: &[String]) -> Result<RespCommand> {
    let Some((name, rest)) = args.split_first() else {
        bail!("no command given");
    };
    Ok(RespCommand::new(name).args(rest.iter().map(String::as_str)))
}

async fn repl(info: &ConnectionInfo) -> Result<()> {
    let mut client = connect(info).await?;
    let address = info.address();

    let latency = client.ping().await?;
    println!(
        "Connected to {address} ({:.2}ms)",
        latency.as_secs_f64() * 1000.0
    );
    println!("Type a command, or \"quit\" to exit.\n");

    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();

    loop {
        print!("{address}> ");
        std::io::stdout().flush()?;

        let Some(line) = lines.next() else {
            break; // EOF
        };
        let line = line?;
        let trimmed = line.trim();

        if trimmed.is_empty() {
            continue;
        }
        if matches!(trimmed.to_ascii_lowercase().as_str(), "quit" | "exit") {
            break;
        }

        let args = split_args(trimmed);
        match build_command(&args) {
            Ok(command) => match client.command(command).await {
                Ok(reply) => println!("{reply}"),
                // A server error is a normal reply in a REPL, not a reason to exit.
                Err(e) => println!("(error) {e}"),
            },
            Err(e) => println!("(error) {e}"),
        }
    }

    println!("Bye.");
    Ok(())
}

/// Splits an input line, honouring double quotes so values may contain spaces.
fn split_args(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;

    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch.is_whitespace() && !in_quotes {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }

    if !current.is_empty() {
        args.push(current);
    }
    args
}

async fn bench(info: &ConnectionInfo, count: usize) -> Result<()> {
    let mut client = connect(info).await?;
    println!(
        "Benchmarking {count} SET commands against {}\n",
        info.address()
    );

    let sequential = {
        let start = Instant::now();
        for i in 0..count {
            client
                .command(RespCommand::new("SET").arg(format!("bench:seq:{i}")).arg(i))
                .await?;
        }
        start.elapsed()
    };
    report("one at a time", sequential, count);

    let pipelined = {
        let commands: Vec<_> = (0..count)
            .map(|i| {
                RespCommand::new("SET")
                    .arg(format!("bench:pipe:{i}"))
                    .arg(i)
            })
            .collect();
        let start = Instant::now();
        // Batch in chunks so a huge run does not buffer without bound.
        for chunk in commands.chunks(1000) {
            client.pipeline(chunk).await?;
        }
        start.elapsed()
    };
    report("pipelined", pipelined, count);

    if pipelined.as_secs_f64() > 0.0 {
        println!(
            "\nPipelining was {:.1}x faster.",
            sequential.as_secs_f64() / pipelined.as_secs_f64()
        );
    }

    // Leave the keyspace as we found it.
    client
        .command(
            RespCommand::new("DEL").args(
                (0..count).flat_map(|i| [format!("bench:seq:{i}"), format!("bench:pipe:{i}")]),
            ),
        )
        .await?;

    Ok(())
}

fn report(label: &str, elapsed: Duration, count: usize) {
    let per_second = count as f64 / elapsed.as_secs_f64();
    println!(
        "{label:<16} {:>8.0}ms  {per_second:>10.0} ops/sec",
        elapsed.as_millis()
    );
}

async fn pool_demo(info: &ConnectionInfo, connections: usize, requests: usize) -> Result<()> {
    let pool = Pool::new(info.clone(), connections);
    pool.warm_up(connections).await?;

    println!("Pool of {connections} connections serving {requests} concurrent requests\n");

    let start = Instant::now();
    let mut tasks = Vec::with_capacity(requests);

    for i in 0..requests {
        let pool = pool.clone();
        tasks.push(tokio::spawn(async move {
            let mut guard = pool.checkout().await?;
            guard
                .execute(&RespCommand::new("SET").arg(format!("pool:{i}")).arg(i))
                .await
        }));
    }

    let mut ok = 0;
    let mut failed = 0;
    for task in tasks {
        match task.await {
            Ok(Ok(_)) => ok += 1,
            _ => failed += 1,
        }
    }

    let elapsed = start.elapsed();
    println!(
        "{ok} succeeded, {failed} failed in {}ms",
        elapsed.as_millis()
    );
    println!("{:.0} ops/sec", ok as f64 / elapsed.as_secs_f64());
    println!("{} connections idle afterwards", pool.idle_count().await);

    Ok(())
}

fn inspect(frame: &str) -> Result<()> {
    let bytes = unescape(frame);
    println!("input   {} bytes", bytes.len());
    println!("raw     {}\n", escape(&bytes));

    match decode(&bytes) {
        Ok(Some((value, used))) => {
            println!("decoded {}", value.type_name());
            println!("used    {used} of {} bytes", bytes.len());
            if used < bytes.len() {
                println!("trailing {}", escape(&bytes[used..]));
            }
            println!("\nvalue\n{value}");
            println!("\ndebug\n{value:#?}");
        }
        Ok(None) => println!("incomplete: this is a partial frame, more bytes are needed"),
        Err(e) => println!("invalid: {e}"),
    }
    Ok(())
}

fn encode(args: &[String]) -> Result<()> {
    let command = build_command(args)?;
    let bytes = command.encode();
    println!(
        "command {} with {} argument(s)",
        command.name(),
        command.len() - 1
    );
    println!("{} bytes on the wire\n", bytes.len());
    println!("{}", escape(&bytes));
    println!("\nreadable:");
    for line in String::from_utf8_lossy(&bytes).split("\r\n") {
        if !line.is_empty() {
            println!("  {line}");
        }
    }
    Ok(())
}

/// Turns `\r`, `\n`, `\t`, `\\` and `\xNN` into the bytes they name.
fn unescape(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch != '\\' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('r') => out.push(b'\r'),
            Some('n') => out.push(b'\n'),
            Some('t') => out.push(b'\t'),
            Some('0') => out.push(0),
            Some('\\') => out.push(b'\\'),
            Some('x') => {
                let hex: String = chars.by_ref().take(2).collect();
                match u8::from_str_radix(&hex, 16) {
                    Ok(byte) => out.push(byte),
                    Err(_) => {
                        out.extend_from_slice(b"\\x");
                        out.extend_from_slice(hex.as_bytes());
                    }
                }
            }
            Some(other) => {
                out.push(b'\\');
                let mut buf = [0u8; 4];
                out.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
            }
            None => out.push(b'\\'),
        }
    }
    out
}

/// The inverse of [`unescape`], for printing wire bytes readably.
fn escape(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + 8);
    for &byte in bytes {
        match byte {
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(byte as char),
            other => out.push_str(&format!("\\x{other:02x}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use redis_client::Value;

    #[test]
    fn splits_plain_arguments() {
        assert_eq!(split_args("SET key value"), ["SET", "key", "value"]);
    }

    #[test]
    fn keeps_quoted_values_together() {
        assert_eq!(
            split_args(r#"SET greeting "hello world""#),
            ["SET", "greeting", "hello world"]
        );
    }

    #[test]
    fn handles_escaped_quotes() {
        assert_eq!(split_args(r#"SET k "a\"b""#), ["SET", "k", "a\"b"]);
    }

    #[test]
    fn collapses_repeated_whitespace() {
        assert_eq!(split_args("  GET    key  "), ["GET", "key"]);
    }

    #[test]
    fn unescape_round_trips_through_escape() {
        let original = b"+OK\r\n";
        assert_eq!(unescape(&escape(original)), original);

        let binary = vec![0u8, b'a', 0xff, b'\r', b'\n'];
        assert_eq!(unescape(&escape(&binary)), binary);
    }

    #[test]
    fn unescape_understands_hex_bytes() {
        assert_eq!(unescape("\\x00\\xff"), vec![0x00, 0xff]);
    }

    #[test]
    fn builds_a_command_from_arguments() {
        let args = vec!["SET".to_string(), "k".to_string(), "v".to_string()];
        let command = build_command(&args).unwrap();
        assert_eq!(command.name(), "SET");
        assert_eq!(
            command.encode(),
            b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$1\r\nv\r\n"
        );
    }

    #[test]
    fn an_empty_command_is_rejected() {
        assert!(build_command(&[]).is_err());
    }

    #[test]
    fn inspecting_a_frame_matches_the_decoder() {
        let bytes = unescape("+OK\\r\\n");
        let (value, used) = decode(&bytes).unwrap().unwrap();
        assert_eq!(value, Value::SimpleString("OK".into()));
        assert_eq!(used, 5);
    }
}
