//! syrinx — one endpoint over many souls (a router, NOT a federator).

use clap::{Parser, Subcommand};

mod registry;
mod serve;

#[derive(Parser)]
#[command(name = "syrinx", about = "One endpoint over many souls: routes by storage_id to that soul's git-lex store")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Serve the router (foreground; ctrl-c to stop)
    Serve {
        /// Port to listen on
        #[arg(long, default_value = "7900")]
        port: u16,
        /// Bind address
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
    },
    /// List the routable souls from the machine registry and exit
    Souls,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "syrinx=info,tower_http=warn".into()),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Serve { port, bind } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(serve::serve(&bind, port))
        }
        Commands::Souls => {
            for (_, soul) in registry::scan() {
                println!("{}  {}", soul.storage_id, soul.root.display());
            }
            Ok(())
        }
    }
}
