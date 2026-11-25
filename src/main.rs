//! syrinx — one address for the subtexture stack. Read-only; keeps no data.

use clap::{Args, Parser, Subcommand};
use std::time::Duration;

mod access;
mod directory;
mod engines;
mod federate;
mod graphs;
mod serve;

#[derive(Parser)]
#[command(name = "syrinx", version, about = "One address for the subtexture stack: asks gitlexd, pand, raveld, horaed and punctumd about one squaddie. Read-only.")]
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
    /// Where horaed listens
    #[arg(long, env = "SYRINX_HORAED", default_value = "http://127.0.0.1:1220")]
    horaed: String,
    /// Where punctumd listens
    #[arg(long, env = "SYRINX_PUNCTUMD", default_value = "http://127.0.0.1:7406")]
    punctumd: String,
    /// Seconds to wait for one daemon to answer one question
    #[arg(long, default_value = "30")]
    timeout: u64,
}

impl Daemons {
    fn engines(&self) -> anyhow::Result<engines::Engines> {
        engines::Engines::new(&self.gitlexd, &self.pand, &self.raveld, &self.horaed, &self.punctumd, Duration::from_secs(self.timeout))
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
        /// The list of squaddies' public keys that git-lex keeps (a JSON Web Key Set).
        /// Default: ~/.lex/identity/jwks.json
        #[arg(long, env = "SYRINX_IDENTITY_KEYS")]
        identity_keys: Option<std::path::PathBuf>,
        /// Whose stores to ask for the descriptions of their named graphs:
        /// ids or names separated by commas, or `all` (the default: goodlux,
        /// 2026-11-20, gather every store's graph descriptions).
        #[arg(long, env = "SYRINX_GRAPHS_FROM", value_delimiter = ',', default_value = "all")]
        graphs_from: Vec<String>,
        /// A folder holding the stack's ontologies as <name>/<name>.ttl
        /// (subtexture, git-lex, pan, ravel, horae, punctum). With it, a question
        /// about the stores' graphs may use the shared subtexture: names.
        #[arg(long, env = "SYRINX_ONTOLOGIES")]
        ontologies: Option<std::path::PathBuf>,
        #[command(flatten)]
        daemons: Daemons,
    },
    /// Send a SPARQL query through a running Syrinx and print the rows
    ///
    /// syrinx sparql "<sparql>"            your own stores (needs your token)
    /// syrinx sparql <name> "<sparql>"     the stores of the one named, by user name (m4xx)
    /// syrinx sparql -                     the query from standard input
    ///
    /// The query names each store it asks in a SERVICE block
    /// (SERVICE <https://repolex.ai/ontology/pan/> { ... }). With --engine the
    /// text goes to that one store as written and needs no SERVICE block.
    /// `syrinx guide` shows how to write one.
    ///
    /// Rows go to standard output, one per line, tab-separated, under a header
    /// line; everything else goes to standard error. Exit 1 when the query was
    /// not answered.
    #[command(verbatim_doc_comment)]
    Sparql {
        /// [<name>] "<sparql>"
        #[arg(num_args = 1..=2, required = true, value_name = "[NAME] SPARQL")]
        args: Vec<String>,
        /// Send the text to one store as written: git-lex, pan, ravel, horae or punctum
        #[arg(long)]
        engine: Option<String>,
        /// Print the rows as W3C SPARQL JSON results instead of tab-separated lines
        #[arg(long)]
        json: bool,
        /// Where Syrinx listens
        #[arg(long, env = "SYRINX_URL", default_value = "http://127.0.0.1:7405")]
        syrinx: String,
        /// Seconds to wait for the answer
        #[arg(long, default_value = "120")]
        timeout: u64,
    },
    /// How to write a query for Syrinx: the stores, their names, worked examples
    Guide,
    /// Ask the daemons who is in the squad, print the list, and exit
    Squad {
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
        Commands::Serve { port, bind, identity_keys, graphs_from, ontologies, daemons } => {
            let keys = identity_keys.unwrap_or_else(|| {
                std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".lex/identity/jwks.json")
            });
            let engines = daemons.engines()?;
            if let Some(dir) = &ontologies {
                engines.graphs.load_ontologies(dir);
            }
            rt.block_on(serve::serve(&bind, port, engines, access::Identity::new(keys), graphs_from))
        }
        Commands::Sparql { args, engine, json, syrinx, timeout } => {
            let ok = rt.block_on(sparql(args, engine, json, &syrinx, timeout))?;
            std::process::exit(if ok { 0 } else { 1 })
        }
        Commands::Guide => {
            print!("{}", include_str!("guide.txt"));
            Ok(())
        }
        Commands::Squad { daemons } => rt.block_on(async {
            let dir = directory::Directory::load(&daemons.engines()?).await;
            for state in dir.engines.values() {
                if !state.up {
                    eprintln!("{} at {}: {}", state.daemon, state.address, state.error.as_deref().unwrap_or("down"));
                }
            }
            for a in dir.squad() {
                let has = |e| if a.stores.contains_key(&e) { "yes" } else { "-" };
                println!(
                    "{:<12}  git-lex:{:<3}  pan:{:<3}  ravel:{:<3}  horae:{:<3}  punctum:{:<3}",
                    a.shown(),
                    has(engines::Engine::GitLex),
                    has(engines::Engine::Pan),
                    has(engines::Engine::Ravel),
                    has(engines::Engine::Horae),
                    has(engines::Engine::Punctum),
                );
            }
            Ok(())
        }),
    }
}

/// The caller's token: SYRINX_TOKEN if set, else whatever `git lex identity
/// token` prints. None when neither gives one; the question is then asked
/// without saying who is asking.
fn token() -> Option<String> {
    if let Ok(t) = std::env::var("SYRINX_TOKEN") {
        return Some(t.trim().to_string()).filter(|t| !t.is_empty());
    }
    let out = std::process::Command::new("git").args(["lex", "identity", "token"]).stderr(std::process::Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|t| !t.is_empty())
}

/// One term of a SPARQL JSON result, as N-Triples writes it, so a line can be
/// read back without guessing: <iri>, "text", "text"@en, "5"^^<datatype>, _:b.
fn term(v: &serde_json::Value) -> String {
    let value = v["value"].as_str().unwrap_or("");
    match v["type"].as_str() {
        Some("uri") => format!("<{value}>"),
        Some("bnode") => format!("_:{value}"),
        _ => {
            let text = value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t");
            match (v["xml:lang"].as_str(), v["datatype"].as_str()) {
                (Some(lang), _) => format!("\"{text}\"@{lang}"),
                (_, Some(dt)) if dt != "http://www.w3.org/2001/XMLSchema#string" => format!("\"{text}\"^^<{dt}>"),
                _ => format!("\"{text}\""),
            }
        }
    }
}

async fn sparql(args: Vec<String>, engine: Option<String>, json: bool, syrinx: &str, timeout: u64) -> anyhow::Result<bool> {
    let (squaddie, mut question) = match args.as_slice() {
        [q] => (None, q.clone()),
        [a, q] => (Some(a.clone()), q.clone()),
        _ => {
            eprintln!("syrinx: expected [<name>] \"<sparql>\". Put the SPARQL text in one pair of quotes.");
            return Ok(false);
        }
    };
    if question == "-" {
        question = std::io::read_to_string(std::io::stdin())?;
    }
    let token = token();
    let base = syrinx.trim_end_matches('/');
    let client = reqwest::Client::builder().timeout(Duration::from_secs(timeout)).build()?;
    let with_token = |r: reqwest::RequestBuilder| match &token {
        Some(t) => r.header("authorization", format!("Bearer {t}")),
        None => r,
    };
    // Whose stores: the one named, or the caller the token proves. Syrinx
    // says which squad they are in, and the two names make the path.
    let lookup = match (&squaddie, &token) {
        (Some(name), _) => format!("{base}/squad/{name}"),
        (None, Some(_)) => format!("{base}/whoami"),
        (None, None) => {
            eprintln!("syrinx: no squaddie was named and no token was found, so there is nobody to ask about. Name the squaddie first, or run this where `git lex identity token` works, or set SYRINX_TOKEN.");
            return Ok(false);
        }
    };
    let who: serde_json::Value = match with_token(client.get(&lookup)).send().await {
        Ok(r) => r.json().await.unwrap_or(serde_json::Value::Null),
        Err(e) => {
            eprintln!("syrinx: no answer from {lookup}: {e}. Is Syrinx running? (syrinx serve)");
            return Ok(false);
        }
    };
    let (Some(name), Some(squad)) = (who["squaddie"]["name"].as_str(), who["squaddie"]["squad"].as_str()) else {
        eprintln!("syrinx: {}", who["error"].as_str().unwrap_or("Syrinx does not list that squaddie in a squad. `syrinx squad` shows who it knows"));
        return Ok(false);
    };
    // One store, as written: the stack-wide path, answered as the daemon
    // answers. Otherwise the query is joined across stores by Syrinx.
    let url = match &engine {
        Some(e) => format!("{base}/{e}/{squad}/{name}/sparql"),
        None => format!("{base}/syrinx/{squad}/{name}/sparql"),
    };
    let mut req = client.post(&url).header("content-type", "application/sparql-query").body(question);
    if let Some(t) = &token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("syrinx: no answer from {url}: {e}. Is Syrinx running? (syrinx serve)");
            return Ok(false);
        }
    };
    let code = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    // Who asked, about whom, and which stores answered: to standard error.
    let caller = match &body["caller"] {
        serde_json::Value::Null => "unidentified".to_string(),
        c => match c["actor"].as_str() {
            Some(actor) => format!("{} through {actor}", c["squaddie"].as_str().unwrap_or("?")),
            None => c["squaddie"].as_str().unwrap_or("?").to_string(),
        },
    };
    eprintln!("syrinx: caller {caller}; squaddie {name} of {squad}");
    for s in body["sources"].as_array().into_iter().flatten() {
        eprintln!("syrinx:   {} {}: {}, {} rows, {} ms", s["engine"].as_str().unwrap_or("?"), s["squaddie"].as_str().unwrap_or("?"), s["status"].as_str().unwrap_or("?"), s["rows"], s["ms"]);
    }
    // A single store answers with the results document itself.
    let result = if engine.is_some() && body.get("error").is_none() { &body } else { &body["result"] };
    if result.is_null() {
        eprintln!("syrinx: not answered ({code}): {}", body["error"].as_str().unwrap_or("no reason given"));
        return Ok(false);
    }
    if json {
        println!("{result}");
        return Ok(true);
    }
    if let Some(b) = result["boolean"].as_bool() {
        println!("{b}");
        return Ok(true);
    }
    if let Some(triples) = result["ntriples"].as_str() {
        print!("{triples}");
        return Ok(true);
    }
    let vars: Vec<&str> = result["head"]["vars"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
    println!("{}", vars.iter().map(|v| format!("?{v}")).collect::<Vec<_>>().join("\t"));
    for row in result["results"]["bindings"].as_array().into_iter().flatten() {
        println!("{}", vars.iter().map(|v| row.get(*v).map(term).unwrap_or_default()).collect::<Vec<_>>().join("\t"));
    }
    Ok(true)
}
