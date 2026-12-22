//! syrinx — one address for the subtexture stack. Read-only; keeps no data.

use clap::{Args, Parser, Subcommand};
use std::time::Duration;

mod access;
mod config;
mod daemon;
mod directory;
mod engines;
mod federate;
mod graphs;
mod recent;
mod serve;

#[derive(Parser)]
#[command(
    name = "syrinx",
    version,
    about = "One address for the subtexture stack: asks gitlexd, pand, raveld, horaed and punctumd about one squaddie. Read-only.",
    long_about = "One address for the subtexture stack: asks gitlexd, pand, raveld, horaed and punctumd about one squaddie. Read-only.\n\n`query '<id>'` runs a stored query: a Query document saved in your soul or delivered by a kit.\n`sparql \"<text>\"` runs SPARQL you type.\n\nA Pan image's file: GET http://127.0.0.1:7400/pan/media/<id>, by its bare id, with -H \"Authorization: Bearer $(git lex identity token)\" (in enforced mode, 401 without it).\n`syrinx guide` shows how to query each store, and QUERYING PAN goes from an image id to its facts, its set and its file."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Args, Clone)]
struct Daemons {
    /// Where gitlexd listens [default: http://127.0.0.1:7401]
    #[arg(long, env = "SYRINX_GITLEXD")]
    gitlexd: Option<String>,
    /// Where pand listens [default: http://127.0.0.1:7403]
    #[arg(long, env = "SYRINX_PAND")]
    pand: Option<String>,
    /// Where raveld listens [default: http://127.0.0.1:7402]
    #[arg(long, env = "SYRINX_RAVELD")]
    raveld: Option<String>,
    /// Where horaed listens [default: http://127.0.0.1:7405]
    #[arg(long, env = "SYRINX_HORAED")]
    horaed: Option<String>,
    /// Where punctumd listens [default: http://127.0.0.1:7404]
    #[arg(long, env = "SYRINX_PUNCTUMD")]
    punctumd: Option<String>,
    /// Seconds to wait for one daemon to answer one question [default: 30]
    #[arg(long)]
    timeout: Option<u64>,
}

impl Daemons {
    /// Each address from the command line, else the settings files, else
    /// the built-in default. See src/config.rs.
    fn engines(&self, config: &config::Config) -> anyhow::Result<engines::Engines> {
        use engines::Engine::*;
        engines::Engines::new(
            &config.daemon(GitLex, self.gitlexd.as_deref()),
            &config.daemon(Pan, self.pand.as_deref()),
            &config.daemon(Ravel, self.raveld.as_deref()),
            &config.daemon(Horae, self.horaed.as_deref()),
            &config.daemon(Punctum, self.punctumd.as_deref()),
            Duration::from_secs(self.timeout.or(config.own.timeout).unwrap_or(30)),
        )
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Serve (foreground; ctrl-c to stop)
    Serve {
        /// Port to listen on [default: 7400]
        #[arg(long, env = "SYRINX_PORT")]
        port: Option<u16>,
        /// Address to listen on [default: 127.0.0.1]
        #[arg(long)]
        bind: Option<String>,
        /// The list of squaddies' public keys that git-lex keeps (a JSON Web Key Set).
        /// Default: ~/.config/subtexture/identity/jwks.json, or
        /// ~/.lex/identity/jwks.json where that is still the one in use
        #[arg(long, env = "SYRINX_IDENTITY_KEYS")]
        identity_keys: Option<std::path::PathBuf>,
        /// Whose stores to ask for the descriptions of their named graphs:
        /// ids or names separated by commas, or `all` (the default, which gathers every
        /// store's graph descriptions).
        #[arg(long, env = "SYRINX_GRAPHS_FROM", value_delimiter = ',')]
        graphs_from: Option<Vec<String>>,
        /// A folder holding the stack's ontologies as <name>/<name>.ttl
        /// (subtexture, git-lex, pan, ravel, horae, punctum), so a question
        /// about the stores' graphs may use the shared subtexture: names.
        /// Without one, the copies built into Syrinx are used.
        #[arg(long, env = "SYRINX_ONTOLOGIES")]
        ontologies: Option<std::path::PathBuf>,
        #[command(flatten)]
        daemons: Daemons,
    },
    /// Run a stored query by its id (to run SPARQL you type, use `sparql`)
    ///
    /// `query '<id>'` runs a stored query: a Query document saved in your soul
    /// or delivered by a kit. `sparql "<text>"` runs SPARQL you type.
    ///
    /// syrinx query                              list your stored queries: id, service, title
    /// syrinx query '<soul/Query/recent>'        run that stored query
    /// syrinx query '<soul/Query/changed-since>' since=2026-11-01T00:00:00-08:00
    ///
    /// The id is written exactly as stored, angle brackets included, and in
    /// single quotes, because a shell reads < as a file. Parameters follow
    /// as name=value.
    ///
    /// The query comes from your own soul (your token says whose), with the
    /// parameters filled in by gitlexd. Its `service` says where it runs:
    /// git-lex, pan, ravel, horae or punctum means that one store of yours;
    /// syrinx means the text names several stores in SERVICE blocks and Syrinx
    /// joins the answer. Syrinx runs a stored query for any service.
    ///
    /// Output is the same as `syrinx sparql` prints. Exit 1 when the query was
    /// not answered.
    #[command(verbatim_doc_comment)]
    Query {
        /// The stored query's id, as `syrinx query` lists it: '<soul/Query/recent>'
        #[arg(value_name = "ID")]
        name: Option<String>,
        /// Parameters, each as name=value
        #[arg(value_name = "NAME=VALUE")]
        params: Vec<String>,
        /// Print the rows as W3C SPARQL JSON results instead of tab-separated lines
        #[arg(long)]
        json: bool,
        /// Where Syrinx listens [default: http://127.0.0.1:7400]
        #[arg(long, env = "SYRINX_URL")]
        syrinx: Option<String>,
        /// Seconds to wait for the answer
        #[arg(long, default_value = "120")]
        timeout: u64,
    },
    /// Run SPARQL text you type (to run a stored query by its id, use `query`)
    ///
    /// `sparql "<text>"` runs SPARQL you type. `query '<id>'` runs a stored
    /// query: a Query document saved in your soul or delivered by a kit.
    ///
    /// syrinx sparql "<sparql>"            your own stores (needs your token)
    /// syrinx sparql <name> "<sparql>"     the stores of the one named, by user name (juniper7)
    /// syrinx sparql -                     the query from standard input
    ///
    /// The query names each store it asks in a SERVICE block
    /// (SERVICE <https://subtexture.org/ontology/pan/> { ... }). With --engine the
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
        /// Where Syrinx listens [default: http://127.0.0.1:7400]
        #[arg(long, env = "SYRINX_URL")]
        syrinx: Option<String>,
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
    /// Run, start, stop, restart, or check Syrinx as a background daemon
    Daemon {
        #[command(subcommand)]
        verb: daemon::Verb,
    },
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "syrinx=info".into()),
        )
        .init();

    let rt = tokio::runtime::Runtime::new()?;
    let command = Cli::parse().command;
    let config = config::Config::load()?;
    // Where a running Syrinx is, for the commands that ask it.
    let running = |given: Option<String>| given.unwrap_or_else(|| format!("http://127.0.0.1:{}", config.port(None)));
    match command {
        Commands::Serve { port, bind, identity_keys, graphs_from, ontologies, daemons } => {
            let keys = config.identity_keys(identity_keys);
            let engines = daemons.engines(&config)?;
            // Read once now, so a broken setting stops Syrinx at start; then
            // followed, every two seconds, while it serves.
            config.auth_mode()?;
            if let Some(paths) = config.paths() {
                engines.watch.follow(paths.clone());
            }
            // A folder, when one is given, wins; else the built-in copies.
            match ontologies.or_else(|| config.own.ontologies.clone()) {
                Some(dir) => engines.graphs.load_ontologies(&dir),
                None => engines.graphs.load_built_in(),
            }
            let bind = bind.or_else(|| config.own.bind.clone()).unwrap_or_else(|| "127.0.0.1".to_string());
            let graphs_from = graphs_from.or_else(|| config.own.graphs_from.clone()).unwrap_or_else(|| vec!["all".to_string()]);
            rt.block_on(serve::serve(&bind, config.port(port), engines, access::Identity::new(keys), graphs_from, config.status()))
        }
        Commands::Sparql { args, engine, json, syrinx, timeout } => {
            let ok = rt.block_on(sparql(args, engine, json, &running(syrinx), timeout))?;
            std::process::exit(if ok { 0 } else { 1 })
        }
        Commands::Query { name, params, json, syrinx, timeout } => {
            let ok = rt.block_on(stored(name, params, json, &running(syrinx), timeout))?;
            std::process::exit(if ok { 0 } else { 1 })
        }
        Commands::Guide => {
            print!("{}", include_str!("guide.txt"));
            Ok(())
        }
        Commands::Daemon { verb } => {
            let Some(paths) = config.paths() else {
                anyhow::bail!("the stack's folders could not be found (no home folder?), so there is nowhere to keep Syrinx's process id and log");
            };
            drop(rt);
            let ok = daemon::act(verb, &daemon::Files::new(paths), &running(None))?;
            std::process::exit(if ok { 0 } else { 1 })
        }
        Commands::Squad { daemons } => rt.block_on(async {
            let dir = directory::Directory::load(&daemons.engines(&config)?).await;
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

/// A running Syrinx, and the caller's token if there is one.
struct Link {
    base: String,
    token: Option<String>,
    client: reqwest::Client,
}

impl Link {
    fn new(syrinx: &str, timeout: u64) -> anyhow::Result<Link> {
        Ok(Link {
            base: syrinx.trim_end_matches('/').to_string(),
            token: token(),
            client: reqwest::Client::builder().timeout(Duration::from_secs(timeout)).build()?,
        })
    }

    fn with_token(&self, r: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.token {
            Some(t) => r.header("authorization", format!("Bearer {t}")),
            None => r,
        }
    }

    /// Whose stores: the one named, or the caller the token proves. Syrinx
    /// says which squad they are in, and the two names make the path.
    /// Returns (name, squad); None after saying why on standard error.
    async fn who(&self, squaddie: Option<&str>) -> Option<(String, String)> {
        let base = &self.base;
        let lookup = match (squaddie, &self.token) {
            (Some(name), _) => format!("{base}/squad/{name}"),
            (None, Some(_)) => format!("{base}/whoami"),
            (None, None) => {
                eprintln!("syrinx: no squaddie was named and no token was found, so there is nobody to ask about. Run this where `git lex identity token` works, or set SYRINX_TOKEN.");
                return None;
            }
        };
        let who: serde_json::Value = match self.with_token(self.client.get(&lookup)).send().await {
            Ok(r) => r.json().await.unwrap_or(serde_json::Value::Null),
            Err(e) => {
                eprintln!("syrinx: no answer from {lookup}: {e}. Is Syrinx running? (syrinx serve)");
                return None;
            }
        };
        match (who["squaddie"]["name"].as_str(), who["squaddie"]["squad"].as_str()) {
            (Some(name), Some(squad)) => Some((name.to_string(), squad.to_string())),
            _ => {
                eprintln!("syrinx: {}", who["error"].as_str().unwrap_or("Syrinx does not list that squaddie in a squad. `syrinx squad` shows who it knows"));
                None
            }
        }
    }

    /// Send SPARQL text and print what comes back. With an engine the text
    /// goes to that one store as written, on the stack-wide path, answered as
    /// the daemon answers. Without one, Syrinx joins it across stores.
    async fn run(&self, name: &str, squad: &str, engine: Option<&str>, question: String, json: bool) -> bool {
        let base = &self.base;
        let url = match engine {
            Some(e) => format!("{base}/{e}/{squad}/{name}/sparql"),
            None => format!("{base}/syrinx/{squad}/{name}/sparql"),
        };
        let req = self.with_token(self.client.post(&url).header("content-type", "application/sparql-query").body(question));
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("syrinx: no answer from {url}: {e}. Is Syrinx running? (syrinx serve)");
                return false;
            }
        };
        let code = resp.status();
        let body: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
        // Who asked, about whom, and which stores answered: to standard error.
        // A joined answer says who Syrinx took the caller to be. One store
        // answers with the bare results document, which says nothing about
        // the caller, so Syrinx is asked (the same token goes to both).
        let said = match (&body["caller"], engine, &self.token) {
            (serde_json::Value::Null, Some(_), Some(_)) => match self.with_token(self.client.get(format!("{base}/whoami"))).send().await {
                Ok(r) => r.json::<serde_json::Value>().await.map(|v| v["caller"].clone()).unwrap_or(serde_json::Value::Null),
                Err(_) => serde_json::Value::Null,
            },
            (c, _, _) => c.clone(),
        };
        let caller = caller_label(&said);
        eprintln!("syrinx: caller {caller}; squaddie {name} of {squad}");
        for s in body["sources"].as_array().into_iter().flatten() {
            eprintln!("syrinx:   {} {}: {}, {} rows, {} ms", s["engine"].as_str().unwrap_or("?"), s["squaddie"].as_str().unwrap_or("?"), s["status"].as_str().unwrap_or("?"), s["rows"], s["ms"]);
        }
        if let Some(note) = body["note"].as_str() {
            eprintln!("syrinx: note: {note}");
        }
        // A single store answers with the results document itself.
        let result = if engine.is_some() && body.get("error").is_none() { &body } else { &body["result"] };
        if result.is_null() {
            eprintln!("syrinx: not answered ({code}): {}", body["error"].as_str().unwrap_or("no reason given"));
            return false;
        }
        if json {
            println!("{result}");
            return true;
        }
        if let Some(b) = result["boolean"].as_bool() {
            println!("{b}");
            return true;
        }
        if let Some(triples) = result["ntriples"].as_str() {
            print!("{triples}");
            return true;
        }
        let vars: Vec<&str> = result["head"]["vars"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
        println!("{}", vars.iter().map(|v| format!("?{v}")).collect::<Vec<_>>().join("\t"));
        for row in result["results"]["bindings"].as_array().into_iter().flatten() {
            println!("{}", vars.iter().map(|v| row.get(*v).map(term).unwrap_or_default()).collect::<Vec<_>>().join("\t"));
        }
        true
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
    let link = Link::new(syrinx, timeout)?;
    let Some((name, squad)) = link.who(squaddie.as_deref()).await else {
        return Ok(false);
    };
    Ok(link.run(&name, &squad, engine.as_deref(), question, json).await)
}

/// How the caller is shown: the squaddie, and the service acting for it.
fn caller_label(c: &serde_json::Value) -> String {
    match c {
        serde_json::Value::Null => "unidentified".to_string(),
        c => match c["actor"].as_str() {
            Some(actor) => format!("{} through {actor}", c["squaddie"].as_str().unwrap_or("?")),
            None => c["squaddie"].as_str().unwrap_or("?").to_string(),
        },
    }
}

/// True when what was given as a stored query's id is SPARQL text: an id
/// holds no space and no brace, and SPARQL text always holds one of them.
fn looks_like_sparql(name: &str) -> bool {
    name.chars().any(|c| c.is_whitespace() || c == '{' || c == '}')
}

/// Where a stored query runs, from its `service`: Ok(None) is Syrinx itself
/// (joined across stores), Ok(Some(app)) is that one store.
fn where_it_runs(service: Option<&str>) -> Result<Option<&'static str>, String> {
    match service {
        Some("syrinx") => Ok(None),
        Some(s) => engines::Engine::parse(s).map(|e| Some(e.name())).ok_or_else(|| {
            format!("this query's service is {s:?}, and no service has that name. The services are git-lex, pan, ravel, horae, punctum and syrinx. Correct `soul.Query.service` in the query's frontmatter.")
        }),
        None => Err("this query has no service. Add `soul.Query.service: \"git-lex\"` (or the service it is for) to its frontmatter.".to_string()),
    }
}

/// `syrinx query`: run a stored query by its id, or list them. The query is
/// fetched from the caller's own soul through gitlexd, which finds it and
/// fills in the parameters; Syrinx only reads `service` and sends the text.
async fn stored(name: Option<String>, params: Vec<String>, json: bool, syrinx: &str, timeout: u64) -> anyhow::Result<bool> {
    if let Some(n) = &name {
        if looks_like_sparql(n) {
            eprintln!("syrinx: That is SPARQL text. `query` runs a stored query by its id; run text with `syrinx sparql`.");
            return Ok(false);
        }
    }
    let mut filled = serde_json::Map::new();
    for p in &params {
        let Some((k, v)) = p.split_once('=').filter(|(k, _)| !k.is_empty()) else {
            eprintln!("syrinx: {p:?} is not a parameter. Write each one as name=value, such as since=2026-11-01.");
            return Ok(false);
        };
        filled.insert(k.to_string(), serde_json::Value::String(v.to_string()));
    }
    let link = Link::new(syrinx, timeout)?;
    if link.token.is_none() {
        eprintln!("syrinx: no token was found, so there is no soul to take a stored query from. Run this where `git lex identity token` works, or set SYRINX_TOKEN.");
        return Ok(false);
    }
    let Some((me, squad)) = link.who(None).await else {
        return Ok(false);
    };
    let base = &link.base;
    let Some(name) = name else {
        // No name: the list of stored queries the caller has.
        let url = format!("{base}/git-lex/{squad}/{me}/query");
        let Some(body) = fetch(link.with_token(link.client.get(&url)), &url).await else {
            return Ok(false);
        };
        let Some(queries) = body["queries"].as_array() else {
            eprintln!("syrinx: gitlexd's answer from {url} holds no list of queries");
            return Ok(false);
        };
        if json {
            println!("{body}");
            return Ok(true);
        }
        println!("id\tservice\ttitle");
        for q in queries {
            println!("{}\t{}\t{}", q["id"].as_str().unwrap_or(""), q["service"].as_str().unwrap_or("(none)"), q["title"].as_str().unwrap_or(""));
        }
        return Ok(true);
    };
    // The id goes in the body, as written: `<` cannot go in an address.
    // gitlexd refuses anything that is not an id and says the form to use.
    let url = format!("{base}/git-lex/{squad}/{me}/query");
    let req = link.with_token(link.client.post(&url)).json(&serde_json::json!({ "id": name, "params": filled }));
    let Some(body) = fetch(req, &url).await else {
        return Ok(false);
    };
    let Some(text) = body["sparql"].as_str() else {
        eprintln!("syrinx: gitlexd's answer from {url} holds no SPARQL text");
        return Ok(false);
    };
    let engine = match where_it_runs(body["service"].as_str()) {
        Ok(e) => e,
        Err(why) => {
            eprintln!("syrinx: {why}");
            return Ok(false);
        }
    };
    eprintln!("syrinx: stored query {name}, service {}", engine.unwrap_or("syrinx"));
    Ok(link.run(&me, &squad, engine, text.to_string(), json).await)
}

/// One JSON answer from gitlexd, through Syrinx. None after saying why.
async fn fetch(req: reqwest::RequestBuilder, url: &str) -> Option<serde_json::Value> {
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("syrinx: no answer from {url}: {e}. Is Syrinx running? (syrinx serve)");
            return None;
        }
    };
    let code = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let body: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    if !code.is_success() {
        let why = body["error"].as_str().map(str::to_string).unwrap_or_else(|| if text.trim().is_empty() { "no reason given".to_string() } else { text.trim().to_string() });
        if body["error"].is_null() {
            eprintln!("syrinx: {url} answered {code} with no reason given ({why}). Syrinx and gitlexd may be of different versions: this needs Syrinx 0.22.0 and a gitlexd that serves /git-lex/{{org}}/{{store}}/query.");
        } else {
            eprintln!("syrinx: {why}");
        }
        return None;
    }
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparql_text_given_to_query_is_told_apart_from_a_name() {
        assert!(looks_like_sparql("SELECT ?x WHERE { ?x a ?y }"));
        assert!(looks_like_sparql("ASK{}"));
        assert!(!looks_like_sparql("<soul/Query/recent>"));
        assert!(!looks_like_sparql("recent"));
    }

    #[test]
    fn the_caller_is_named_or_said_to_be_unidentified() {
        assert_eq!(caller_label(&serde_json::Value::Null), "unidentified");
        assert_eq!(caller_label(&serde_json::json!({"squaddie": "juniper7", "actor": null})), "juniper7");
        assert_eq!(caller_label(&serde_json::json!({"squaddie": "juniper7", "actor": "copia"})), "juniper7 through copia");
    }

    #[test]
    fn a_stored_query_runs_where_its_service_says() {
        assert_eq!(where_it_runs(Some("syrinx")), Ok(None));
        assert_eq!(where_it_runs(Some("pan")), Ok(Some("pan")));
        assert_eq!(where_it_runs(Some("git-lex")), Ok(Some("git-lex")));
        assert!(where_it_runs(Some("pool")).unwrap_err().contains("no service has that name"));
        assert!(where_it_runs(None).unwrap_err().contains("has no service"));
    }
}
