//! syrinx — one address for the subtexture stack. Read-only; keeps no data.

use clap::{Args, Parser, Subcommand};
use std::time::Duration;

mod access;
mod directory;
mod engines;
mod federate;
mod serve;

#[derive(Parser)]
#[command(name = "syrinx", version, about = "One address for the subtexture stack: asks gitlexd, pand and raveld about one agent. Read-only.")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Args, Clone)]
struct Daemons {
    /// Where gitlexd listens
    #[arg(long, env = "SYRINX_GITLEXD", default_value = "http://127.0.0.1:7880")]
    gitlexd: String,
    /// Where pand listens
    #[arg(long, env = "SYRINX_PAND", default_value = "http://127.0.0.1:7401")]
    pand: String,
    /// Where raveld listens
    #[arg(long, env = "SYRINX_RAVELD", default_value = "http://127.0.0.1:7881")]
    raveld: String,
    /// Seconds to wait for one daemon to answer one question
    #[arg(long, default_value = "30")]
    timeout: u64,
}

impl Daemons {
    fn engines(&self) -> anyhow::Result<engines::Engines> {
        engines::Engines::new(&self.gitlexd, &self.pand, &self.raveld, Duration::from_secs(self.timeout))
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Serve (foreground; ctrl-c to stop)
    Serve {
        /// Port to listen on
        #[arg(long, env = "SYRINX_PORT", default_value = "7405")]
        port: u16,
        /// Address to listen on
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        /// The list of agents' public keys that git-lex keeps (a JSON Web Key Set).
        /// Default: ~/.lex/identity/jwks.json
        #[arg(long, env = "SYRINX_IDENTITY_KEYS")]
        identity_keys: Option<std::path::PathBuf>,
        #[command(flatten)]
        daemons: Daemons,
    },
    /// Ask the daemons which agents they hold, print the list, and exit
    Agents {
        #[command(flatten)]
        daemons: Daemons,
    },
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "syrinx=info".into()),
        )
        .init();

    let rt = tokio::runtime::Runtime::new()?;
    match Cli::parse().command {
        Commands::Serve { port, bind, identity_keys, daemons } => {
            let keys = identity_keys.unwrap_or_else(|| {
                std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".lex/identity/jwks.json")
            });
            rt.block_on(serve::serve(&bind, port, daemons.engines()?, access::Identity::new(keys)))
        }
        Commands::Agents { daemons } => rt.block_on(async {
            let dir = directory::Directory::load(&daemons.engines()?).await;
            for state in dir.engines.values() {
                if !state.up {
                    eprintln!("{} at {}: {}", state.daemon, state.address, state.error.as_deref().unwrap_or("down"));
                }
            }
            for a in dir.listed() {
                let has = |e| if a.stores.contains_key(&e) { "yes" } else { "-" };
                println!(
                    "{}  {:<12}  git-lex:{:<3}  pan:{:<3}  ravel:{:<3}",
                    a.id,
                    a.name.as_deref().unwrap_or("?"),
                    has(engines::Engine::GitLex),
                    has(engines::Engine::Pan),
                    has(engines::Engine::Ravel),
                );
            }
            Ok(())
        }),
    }
}
