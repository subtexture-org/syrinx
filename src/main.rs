//! syrinx — one address for the subtexture stack. Read-only; keeps no data.

use clap::{Args, Parser, Subcommand};
use std::time::Duration;

mod access;
mod directory;
mod engines;
mod federate;
mod saved;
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
    /// Ask a running Syrinx one question and print the rows
    ///
    /// syrinx query "<sparql>"                  your own stores (needs your token)
    /// syrinx query <agent> "<sparql>"          that agent's stores
    /// syrinx query <name> [k=v ...]            one of your saved queries
    /// syrinx query <agent> <name> [k=v ...]    one of that agent's saved queries
    ///
    /// A saved query is named <name> or <kit>/<name> (copia/being-description),
    /// the same as `git lex query`, and takes its parameters as name=value.
    /// `syrinx queries` lists them.
    ///
    /// SPARQL text with no --engine names its stores itself, in SERVICE blocks
    /// (SERVICE <https://repolex.ai/ontology/pan/> { ... }). With --engine it
    /// goes to that one store as written. "-" reads the SPARQL from standard
    /// input. Rows go to standard output, one per line, tab-separated, under a
    /// header line; everything else goes to standard error. Exit 1 when the
    /// question was not answered.
    #[command(verbatim_doc_comment)]
    Query {
        /// [<agent>] "<sparql>" | [<agent>] <name> [k=v ...]
        #[arg(num_args = 1.., required = true, value_name = "[AGENT] SPARQL|NAME [K=V]")]
        args: Vec<String>,
        /// Send SPARQL text to one store as written: git-lex, pan or ravel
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
    /// List the saved queries you have, or an agent has, and what each takes
    ///
    /// syrinx queries            your own (needs your token)
    /// syrinx queries <agent>    that agent's
    #[command(verbatim_doc_comment)]
    Queries {
        agent: Option<String>,
        /// Print the list as JSON
        #[arg(long)]
        json: bool,
        /// Where Syrinx listens
        #[arg(long, env = "SYRINX_URL", default_value = "http://127.0.0.1:7405")]
        syrinx: String,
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
        Commands::Query { args, engine, json, syrinx, timeout } => {
            let ok = rt.block_on(query(args, engine, json, &syrinx, timeout))?;
            std::process::exit(if ok { 0 } else { 1 })
        }
        Commands::Queries { agent, json, syrinx } => {
            let ok = rt.block_on(queries(agent, json, &syrinx))?;
            std::process::exit(if ok { 0 } else { 1 })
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

/// A word a caller gives as name=value: the name comes first with nothing
/// before the "=" but letters, digits and underscores. SPARQL text never
/// starts that way.
fn is_given(word: &str) -> bool {
    word.split_once('=').is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !n.starts_with(|c: char| c.is_ascii_digit()))
}

/// A saved query's name: <name> or <kit>/<name>, no spaces. SPARQL text
/// always has a space or a brace in it.
fn is_saved_name(word: &str) -> bool {
    let mut parts = word.split('/');
    let ok = |p: Option<&str>| p.is_some_and(saved::is_name);
    match (parts.next(), parts.next(), parts.next()) {
        (a, None, None) => ok(a),
        (a, b, None) => ok(a) && ok(b),
        _ => false,
    }
}

/// Where a request goes and who it is about. `Err` has been printed.
fn whose(agent: &Option<String>, token: &Option<String>) -> Option<String> {
    match (agent, token) {
        (Some(a), _) => Some(format!("agents/{a}")),
        (None, Some(_)) => Some("me".to_string()),
        (None, None) => {
            eprintln!("syrinx: no agent was named and no token was found, so there is nobody to ask about. Name the agent first, or run this where `git lex identity token` works, or set SYRINX_TOKEN.");
            None
        }
    }
}

async fn query(args: Vec<String>, engine: Option<String>, json: bool, syrinx: &str, timeout: u64) -> anyhow::Result<bool> {
    // The words after the question that are name=value are its parameters.
    // What is left is the question, with the agent first when there are two.
    let first_given = args.iter().skip(1).position(|w| is_given(w)).map(|i| i + 1).unwrap_or(args.len());
    let (head, given) = args.split_at(first_given);
    let (agent, mut question) = match head {
        [q] => (None, q.clone()),
        [a, q] => (Some(a.clone()), q.clone()),
        _ => {
            eprintln!("syrinx: expected [<agent>] \"<sparql>\", or [<agent>] <name> [name=value ...]. Put SPARQL text in one pair of quotes.");
            return Ok(false);
        }
    };
    if let Some(stray) = given.iter().find(|w| !is_given(w)) {
        eprintln!("syrinx: '{stray}' comes after the parameters and is not written name=value.");
        return Ok(false);
    }
    let named = question != "-" && is_saved_name(&question);
    if !named && !given.is_empty() {
        eprintln!("syrinx: parameters (name=value) go with a saved query's name, not with SPARQL text.");
        return Ok(false);
    }
    if named && engine.is_some() {
        eprintln!("syrinx: --engine goes with SPARQL text. A saved query says for itself which stores it asks.");
        return Ok(false);
    }
    if question == "-" {
        question = std::io::read_to_string(std::io::stdin())?;
    }
    let token = token();
    let Some(whose) = whose(&agent, &token) else { return Ok(false) };
    let base = syrinx.trim_end_matches('/');
    let url = match (&engine, named) {
        (_, true) => format!("{base}/{whose}/queries/{question}"),
        (Some(e), _) => format!("{base}/{whose}/{e}/sparql"),
        (None, _) => format!("{base}/{whose}/sparql"),
    };
    let client = reqwest::Client::builder().timeout(Duration::from_secs(timeout)).build()?;
    let mut req = if named {
        let parameters: serde_json::Map<String, serde_json::Value> =
            given.iter().filter_map(|w| w.split_once('=')).map(|(n, v)| (n.to_string(), serde_json::Value::String(v.to_string()))).collect();
        client.post(&url).json(&serde_json::json!({ "parameters": parameters }))
    } else {
        client.post(&url).header("content-type", "application/sparql-query").body(question)
    };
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
            Some(actor) => format!("{} through {actor}", c["agent"].as_str().unwrap_or("?")),
            None => c["agent"].as_str().unwrap_or("?").to_string(),
        },
    };
    let about = body["agent"]["name"].as_str().or(body["agent"]["id"].as_str()).unwrap_or("?");
    eprintln!("syrinx: caller {caller}; agent {about}");
    if let Some(name) = body["query"]["name"].as_str() {
        eprintln!("syrinx: saved query {name}");
    }
    for s in body["sources"].as_array().into_iter().flatten() {
        eprintln!("syrinx:   {} {}: {}, {} rows, {} ms", s["engine"].as_str().unwrap_or("?"), s["store"].as_str().unwrap_or("?"), s["status"].as_str().unwrap_or("?"), s["rows"], s["ms"]);
    }
    if let Some(e) = body["engine"].as_str() {
        eprintln!("syrinx:   {e} {}: {}", body["store"].as_str().unwrap_or("?"), body["status"].as_str().unwrap_or("?"));
    }
    let result = &body["result"];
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

async fn queries(agent: Option<String>, json: bool, syrinx: &str) -> anyhow::Result<bool> {
    let token = token();
    let Some(whose) = whose(&agent, &token) else { return Ok(false) };
    let url = format!("{}/{whose}/queries", syrinx.trim_end_matches('/'));
    let mut req = reqwest::Client::builder().timeout(Duration::from_secs(60)).build()?.get(&url);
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
    let Some(list) = body["queries"].as_array() else {
        eprintln!("syrinx: not answered ({code}): {}", body["error"].as_str().unwrap_or("no reason given"));
        return Ok(false);
    };
    if json {
        println!("{}", serde_json::Value::Array(list.clone()));
        return Ok(true);
    }
    // One per line: name, what it takes, title. Tab-separated.
    for q in list {
        let takes: Vec<String> = q["parameters"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                let name = p["name"].as_str().unwrap_or("?");
                let kind = p["kind"].as_str().filter(|k| *k != "string").map(|k| format!(":{k}")).unwrap_or_default();
                match p["default"].as_str() {
                    Some(d) => format!("{name}{kind}={d}"),
                    None => format!("{name}{kind}"),
                }
            })
            .collect();
        println!("{}\t{}\t{}", q["name"].as_str().unwrap_or("?"), takes.join(" "), q["title"].as_str().unwrap_or(""));
    }
    Ok(true)
}
