//! Command line interface for the blockchain.
//!
//! The chain is persisted to disk, so it can be added to, mined, inspected and
//! verified across separate invocations rather than living for one run.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use blockchain_rust::{current_timestamp, Blockchain, Transaction, DEFAULT_DIFFICULTY};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "blockchain",
    author,
    version,
    about = "A proof-of-work blockchain you can drive from the terminal",
    long_about = None
)]
struct Cli {
    /// Where the chain is stored between runs.
    #[arg(long, short = 'f', default_value = "chain.json", global = true)]
    file: PathBuf,

    /// Print machine-readable JSON instead of formatted text.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a new chain, replacing any existing one.
    Init {
        /// Leading zero hex characters each block hash must have.
        #[arg(long, short, default_value_t = DEFAULT_DIFFICULTY)]
        difficulty: usize,
    },

    /// Queue a transaction in the mempool.
    Send {
        /// Account the funds leave.
        from: String,
        /// Account the funds arrive at.
        to: String,
        /// Amount to transfer; must be positive.
        amount: f64,
    },

    /// Seal every pending transaction into a newly mined block.
    Mine,

    /// Show the chain.
    Show,

    /// Re-derive every hash and link, and report the first problem found.
    Validate,

    /// Show the net balance of one account, or of every account.
    Balance {
        /// Account to look up. Omit to list all of them.
        account: Option<String>,
    },

    /// Build a small demo chain end to end without touching stored state.
    Demo {
        #[arg(long, short, default_value_t = 3)]
        difficulty: usize,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match &cli.command {
        Command::Init { difficulty } => {
            if *difficulty > 8 {
                bail!(
                    "difficulty {difficulty} would need roughly 16^{difficulty} hashes per block; \
                     use 6 or less"
                );
            }
            let chain = Blockchain::with_difficulty(*difficulty, current_timestamp());
            save(&cli.file, &chain)?;
            println!(
                "Initialised a chain at difficulty {difficulty} in {}",
                cli.file.display()
            );
        }

        Command::Send { from, to, amount } => {
            let mut chain = load(&cli.file)?;
            let tx = Transaction::new(from.clone(), to.clone(), *amount)
                .context("that transaction is not valid")?;
            let target = chain.add_transaction(tx);
            save(&cli.file, &chain)?;
            println!(
                "Queued {from} -> {to} for {amount:.2}; it will be sealed into block {target}. \
                 {} transaction(s) pending.",
                chain.pending_transactions.len()
            );
        }

        Command::Mine => {
            let mut chain = load(&cli.file)?;
            let pending = chain.pending_transactions.len();
            if pending == 0 {
                println!("Nothing to mine: the mempool is empty.");
                return Ok(());
            }

            println!(
                "Mining {pending} transaction(s) at difficulty {}...",
                chain.difficulty
            );
            let block = chain
                .mine_pending_transactions(current_timestamp())
                .expect("the mempool was checked above")
                .clone();

            save(&cli.file, &chain)?;
            println!("Sealed block {} with nonce {}", block.index, block.nonce);
            println!("  hash {}", block.hash);
        }

        Command::Show => {
            let chain = load(&cli.file)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&chain)?);
            } else {
                print_chain(&chain);
            }
        }

        Command::Validate => {
            let chain = load(&cli.file)?;
            match chain.validate() {
                Ok(()) => println!(
                    "Chain is valid: {} block(s), {} transaction(s), difficulty {}.",
                    chain.chain.len(),
                    chain.transaction_count(),
                    chain.difficulty
                ),
                Err(e) => bail!("chain is invalid: {e}"),
            }
        }

        Command::Balance { account } => {
            let chain = load(&cli.file)?;
            match account {
                Some(name) => println!("{name}: {:.2}", chain.balance_of(name)),
                None => {
                    let balances = chain.balances();
                    if balances.is_empty() {
                        println!("No settled transactions yet.");
                    }
                    for (name, amount) in balances {
                        println!("{name:<16} {amount:>12.2}");
                    }
                }
            }
        }

        Command::Demo { difficulty } => {
            let now = current_timestamp();
            println!("Building a demo chain at difficulty {difficulty}\n");

            let mut chain = Blockchain::with_difficulty(*difficulty, now);
            chain.add_transaction(Transaction::new("Alice", "Bob", 50.0)?);
            chain.add_transaction(Transaction::new("Bob", "Charlie", 25.0)?);
            chain.mine_pending_transactions(now + 10);

            chain.add_transaction(Transaction::new("Charlie", "Alice", 30.0)?);
            chain.mine_pending_transactions(now + 20);

            print_chain(&chain);

            match chain.validate() {
                Ok(()) => println!("\nChain is valid."),
                Err(e) => println!("\nChain is INVALID: {e}"),
            }

            println!("\nTampering with block 1 to show detection...");
            chain.chain[1].transactions[0].amount = 9_999.0;
            match chain.validate() {
                Ok(()) => println!("Chain still reports valid, which would be a bug."),
                Err(e) => println!("Detected: {e}"),
            }
        }
    }

    Ok(())
}

fn print_chain(chain: &Blockchain) {
    for block in &chain.chain {
        println!("Block {} | nonce {}", block.index, block.nonce);
        println!("  hash          {}", block.hash);
        println!("  previous_hash {}", block.previous_hash);
        println!("  timestamp     {}", block.timestamp);
        if block.transactions.is_empty() {
            println!("  transactions  (none)");
        } else {
            println!("  transactions");
            for tx in &block.transactions {
                println!("    {tx}");
            }
        }
        println!();
    }

    println!(
        "{} block(s), {} transaction(s), difficulty {}, {} pending.",
        chain.chain.len(),
        chain.transaction_count(),
        chain.difficulty,
        chain.pending_transactions.len()
    );
}

fn load(path: &Path) -> Result<Blockchain> {
    let raw = std::fs::read_to_string(path).with_context(|| {
        format!(
            "could not read {}. Run `blockchain init` first.",
            path.display()
        )
    })?;
    serde_json::from_str(&raw).with_context(|| format!("{} is not a valid chain", path.display()))
}

fn save(path: &Path, chain: &Blockchain) -> Result<()> {
    let json = serde_json::to_string_pretty(chain)?;
    std::fs::write(path, json).with_context(|| format!("could not write {}", path.display()))
}
