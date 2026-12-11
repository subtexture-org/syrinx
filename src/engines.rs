//! The four engines, seen from outside.
//!
//! This is the only file that knows how each daemon spells its routes, its
//! request body and its ids. Everything above it speaks one shape: "list your
//! stores" and "run this SPARQL on that store". When a daemon changes its
//! surface, the change lands here and nowhere else.
//!
//! Every call is a read. Syrinx never calls a daemon route that changes
//! anything (sync, delete, shutdown, media delivery).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;
use serde_json::value::RawValue;

/// One store's answer, kept as the text it came in. A large answer is
/// never built into a tree of JSON values here: the results reader reads
/// the text itself, and a reply passed through goes out as it came.
#[derive(Debug, Clone)]
pub enum Reply {
    /// W3C SPARQL results JSON, for SELECT and ASK.
    Results(Box<RawValue>),
    /// N-Triples, for CONSTRUCT and DESCRIBE.
    Triples(String),
}

impl serde::Serialize for Reply {
    /// Results as they came; a graph as `{"ntriples": "..."}`.
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            Reply::Results(r) => r.serialize(s),
            Reply::Triples(t) => {
                let mut m = s.serialize_map(Some(1))?;
                m.serialize_entry("ntriples", t)?;
                m.end()
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Engine {
    #[serde(rename = "git-lex")]
    GitLex,
    #[serde(rename = "pan")]
    Pan,
    #[serde(rename = "ravel")]
    Ravel,
    /// Horae, the timeline.
    #[serde(rename = "horae")]
    Horae,
    /// Punctum, the scores given to images.
    #[serde(rename = "punctum")]
    Punctum,
}

impl Engine {
    pub const ALL: [Engine; 5] = [Engine::GitLex, Engine::Pan, Engine::Ravel, Engine::Horae, Engine::Punctum];

    pub fn name(self) -> &'static str {
        match self {
            Engine::GitLex => "git-lex",
            Engine::Pan => "pan",
            Engine::Ravel => "ravel",
            Engine::Horae => "horae",
            Engine::Punctum => "punctum",
        }
    }

    pub fn daemon(self) -> &'static str {
        match self {
            Engine::GitLex => "gitlexd",
            Engine::Pan => "pand",
            Engine::Ravel => "raveld",
            Engine::Horae => "horaed",
            Engine::Punctum => "punctumd",
        }
    }

    /// How a person starts this daemon, and where it writes its log, in
    /// words that can be read out as they stand. Taken from each
    /// daemon's own help text.
    pub fn how_to_start(self) -> &'static str {
        match self {
            Engine::GitLex => "Start it with: gitlexd start",
            Engine::Pan => "Start it with: pand",
            Engine::Ravel => "Start it with any ravel command, such as: ravel status. Its log is ~/.config/ravel/raveld.log",
            Engine::Horae => "Start it with: target/release/horaed, run from the horae2 repository folder",
            Engine::Punctum => "Start it with: punctum start",
        }
    }

    pub fn parse(s: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| e.name() == s)
    }
}

/// One store as its own daemon lists it.
#[derive(Clone, Debug)]
pub struct StoreEntry {
    /// The id exactly as that daemon spells it (40 characters from gitlexd
    /// and horaed, 6 from raveld, the soul's user name from raveld, "squad/name" from pand). This is what goes back in the URL.
    pub id: String,
    pub name: Option<String>,
    /// What the daemon says about how current this store is, passed on
    /// as the daemon gave it. gitlexd: the commit its graph is synced to.
    /// raveld: when it last mirrored the transcripts. pand reports nothing;
    /// its store is the original, not a copy of something else.
    pub as_of: Option<Value>,
    /// The store's name as an address part (`juniper7`), when the daemon gives one.
    pub username: Option<String>,
    /// The squad the store's owner belongs to, when the daemon gives one. A
    /// store with a squad is a squaddie's; one without is something else (a
    /// project, a shared repository, a test).
    pub squad: Option<String>,
    /// Where every address in the store starts
    /// (`https://subtexture.org/0rchard/juniper7/`), when the daemon gives it.
    pub root: Option<String>,
    /// The folder on this machine the store belongs to (the soul's
    /// repository), when the daemon gives one.
    pub folder: Option<String>,
    /// The store's named graphs with their owner, visibility and readers,
    /// when the daemon lists them (`graphs` on its stores list). No data,
    /// only who may read what.
    pub graphs: Option<Vec<tessera::GraphDescriptor>>,
}

#[derive(Debug)]
pub enum EngineError {
    /// The daemon did not answer at all.
    Down(String),
    /// The daemon answered that it has no such store.
    NoStore(String),
    /// The daemon rejected the question (HTTP 400).
    BadQuery(String),
    /// Anything else the daemon reported.
    Failed(String),
}

#[derive(Clone)]
pub struct Engines {
    http: reqwest::Client,
    gitlexd: String,
    pand: String,
    raveld: String,
    horaed: String,
    punctumd: String,
    /// What the stores say about their named graphs. See src/graphs.rs.
    pub graphs: std::sync::Arc<crate::graphs::Graphs>,
    /// What the access check said about each read. See src/access.rs.
    pub watch: std::sync::Arc<crate::access::Watch>,
    /// The daemons' lists of stores as last read. See src/directory.rs.
    pub directory: std::sync::Arc<crate::directory::Kept>,
    /// What Syrinx answered in the last two hours. See src/recent.rs.
    pub recent: std::sync::Arc<crate::recent::Recent>,
    /// The last time each daemon was asked anything, and how that went.
    heard: std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<Engine, Value>>>,
    /// How long a daemon is given to answer.
    timeout: Duration,
}

impl Engines {
    pub fn new(gitlexd: &str, pand: &str, raveld: &str, horaed: &str, punctumd: &str, timeout: Duration) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(2))
            .no_proxy()
            .build()?;
        let trim = |s: &str| s.trim_end_matches('/').to_string();
        Ok(Self { http, gitlexd: trim(gitlexd), pand: trim(pand), raveld: trim(raveld), horaed: trim(horaed), punctumd: trim(punctumd), graphs: Default::default(), watch: Default::default(), directory: Default::default(), recent: Default::default(), heard: Default::default(), timeout })
    }

    pub fn base(&self, e: Engine) -> &str {
        match e {
            Engine::GitLex => &self.gitlexd,
            Engine::Pan => &self.pand,
            Engine::Ravel => &self.raveld,
            Engine::Horae => &self.horaed,
            Engine::Punctum => &self.punctumd,
        }
    }

    /// A daemon gave no answer. Say which one, on which address, whether
    /// it is stopped or only slow, and what to do about it.
    fn down(&self, e: Engine, err: &reqwest::Error) -> EngineError {
        EngineError::Down(down_message(e, self.base(e), kind_of(err), self.timeout))
    }

    /// Write down how the latest question to a daemon went. A daemon that
    /// answered, even to refuse the question, counts as answering.
    fn hear<T>(&self, e: Engine, answer: &Result<T, EngineError>) {
        let (ok, detail) = match answer {
            Err(EngineError::Down(m) | EngineError::Failed(m)) => (false, Some(m.as_str())),
            _ => (true, None),
        };
        let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        self.heard.lock().unwrap().insert(e, json!({ "at": at, "ok": ok, "detail": detail }));
    }

    /// For /syrinx/health: each daemon's latest answer, by daemon name.
    pub fn last_answers(&self) -> Value {
        let heard = self.heard.lock().unwrap();
        Value::Object(heard.iter().map(|(e, v)| (e.daemon().to_string(), v.clone())).collect())
    }

    /// Ask one daemon which stores it serves.
    pub async fn list(&self, e: Engine) -> Result<Vec<StoreEntry>, EngineError> {
        let answer = self.list_raw(e).await;
        self.hear(e, &answer);
        answer
    }

    async fn list_raw(&self, e: Engine) -> Result<Vec<StoreEntry>, EngineError> {
        let path = match e {
            Engine::GitLex => "/souls",
            // The stack-wide shape, /{app}/{squad}/{store}/..., pand first.
            Engine::Pan => "/pan/stores",
            Engine::Ravel => "/ravel/stores",
            Engine::Horae => "/horae/stores",
            Engine::Punctum => "/punctum/stores",
        };
        // gitlexd is moving to the stack-wide shape (/git-lex/stores) in one
        // step, with no period on both. Syrinx asks the new route first and
        // the old one if that is not there, so the switch needs no timing.
        let mut path = path;
        let mut new_lex = false;
        if e == Engine::GitLex {
            let probe = self.http.get(format!("{}/git-lex/stores", self.base(e))).send().await.map_err(|err| self.down(e, &err))?;
            if probe.status().is_success() {
                path = "/git-lex/stores";
                new_lex = true;
            }
        }
        let url = format!("{}{}", self.base(e), path);
        let resp = self.http.get(&url).send().await.map_err(|err| self.down(e, &err))?;
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|err| EngineError::Failed(format!("{} {path} did not return JSON: {err}", e.daemon())))?;
        if !status.is_success() {
            return Err(EngineError::Failed(format!("{} {path} returned {status}: {}", e.daemon(), error_text(&body))));
        }
        // The old gitlexd list is wrapped in {"souls": [...]} and the new one in
        // {"stores": [...]}; the new one is moving to a bare list like the
        // others, so both shapes are read and the switch needs no timing.
        let rows = match e {
            Engine::GitLex if new_lex => body.as_array().or_else(|| body.get("stores").and_then(Value::as_array)),
            Engine::GitLex => body.get("souls").and_then(Value::as_array),
            Engine::Pan | Engine::Ravel | Engine::Horae | Engine::Punctum => body.as_array(),
        }
        .ok_or_else(|| EngineError::Failed(format!("{} {path} returned an unexpected shape", e.daemon())))?;
        let id_key = match e {
            Engine::GitLex => "genesis",
            Engine::Pan | Engine::Ravel | Engine::Horae | Engine::Punctum => "id",
        };
        let mut out = Vec::new();
        for row in rows {
            // pand and raveld give no id: a store is its squad ("org") and
            // its name ("store"), and "org/store" is what goes back in its
            // URL. A row with neither is a store nobody can ask; skipped.
            let pan_id = match e {
                Engine::Pan | Engine::Ravel | Engine::Horae | Engine::Punctum => match (row.get("org").and_then(Value::as_str), row.get("store").and_then(Value::as_str)) {
                    (Some(org), Some(store)) => Some(format!("{org}/{store}")),
                    _ => continue,
                },
                // gitlexd's new list says "squad" and "username", and gives
                // no first-commit id.
                // The standard words are "org" and "store"; the first build of the new list said "squad"
                // and "username", so either is read until it is installed.
                Engine::GitLex if new_lex => match (
                    row.get("org").or_else(|| row.get("squad")).and_then(Value::as_str),
                    row.get("store").or_else(|| row.get("username")).and_then(Value::as_str),
                ) {
                    (Some(squad), Some(username)) => Some(format!("{squad}/{username}")),
                    _ => continue,
                },
                _ => None,
            };
            let Some(id) = pan_id.as_deref().or_else(|| row.get(id_key).and_then(Value::as_str)) else { continue };
            // Only a name the daemon gives. pand and raveld give none, and
            // Syrinx does not make one up from a folder path.
            let name = row.get("name").and_then(Value::as_str).map(str::to_string);
            let pick = |keys: &[&str]| {
                let m: serde_json::Map<String, Value> =
                    keys.iter().filter_map(|k| row.get(*k).map(|v| (k.to_string(), v.clone()))).collect();
                (!m.is_empty()).then_some(Value::Object(m))
            };
            let as_of = match e {
                Engine::GitLex => pick(&["synced_to", "syncing", "last_error"]),
                // raveld gives the standard "as_of"; an older raveld gives the
                // two fields beside it.
                Engine::Ravel => row.get("as_of").cloned().filter(|v| !v.is_null()).or_else(|| pick(&["last_sync", "last_error"])),
                Engine::Horae | Engine::Punctum => row.get("as_of").cloned().filter(|v| !v.is_null()),
                Engine::Pan => None,
            };
            // gitlexd and horaed give these. The daemons do not agree on the
            // field: gitlexd calls the address "root"; horaed calls it "base",
            // and its "root" is the store's folder on disk, as pand's is. So
            // the field is read per daemon and never by name alone.
            let text = |key: &str| row.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
            let (username, root, squad) = match e {
                // raveld gives the same three as gitlexd since 0.10.0.
                Engine::GitLex if new_lex => (text("store").or_else(|| text("username")), text("base"), text("org").or_else(|| text("squad"))),
                Engine::GitLex => (text("username"), text("root"), text("squad")),
                // The standard "base"; an older raveld calls it "root".
                Engine::Ravel => (text("store"), text("base").or_else(|| text("root")), text("org")),
                Engine::Horae | Engine::Punctum => (text("store"), text("base"), text("org")),
                Engine::Pan => (text("store"), None, text("org")),
            };
            // The folder has had several names: "folder" is the standard one,
            // and "path" is what gitlexd's older list and an older raveld say.
            // pand's "root" is its own hidden folder (<folder>/.pan), not the
            // repository's, so it is not read as the folder.
            let folder = match e {
                Engine::GitLex if new_lex => text("folder"),
                Engine::GitLex => text("path"),
                // The standard "folder"; an older raveld calls it "path".
                Engine::Ravel => text("folder").or_else(|| text("path")),
                Engine::Horae | Engine::Punctum => text("folder"),
                Engine::Pan => None,
            };
            // A list that does not read as graph descriptions is left out,
            // and the store's graphs are asked for the old way.
            let graphs = row.get("graphs").and_then(|g| match serde_json::from_value::<Vec<tessera::GraphDescriptor>>(g.clone()) {
                Ok(list) => Some(list),
                Err(err) => {
                    tracing::warn!(daemon = e.daemon(), "a store's graphs list could not be read: {err}");
                    None
                }
            });
            out.push(StoreEntry { id: id.to_ascii_lowercase(), name, as_of, username, root, squad, folder, graphs });
        }
        Ok(out)
    }

    /// Hand a reading request to a daemon as it came. The path is the
    /// daemon's own; only the headers a read needs go with it.
    /// A body goes too when there is one (a stored query's parameters).
    pub async fn forward(&self, e: Engine, method: reqwest::Method, path_and_query: &str, headers: &axum::http::HeaderMap, body: Option<String>) -> Result<reqwest::Response, EngineError> {
        let answer = self.forward_raw(e, method, path_and_query, headers, body).await;
        self.hear(e, &answer);
        answer
    }

    async fn forward_raw(&self, e: Engine, method: reqwest::Method, path_and_query: &str, headers: &axum::http::HeaderMap, body: Option<String>) -> Result<reqwest::Response, EngineError> {
        let mut req = self.http.request(method, format!("{}{}", self.base(e), path_and_query));
        for name in ["authorization", "accept", "range", "if-none-match", "if-modified-since"] {
            if let Some(v) = headers.get(name) {
                req = req.header(name, v.as_bytes());
            }
        }
        if let Some(body) = body {
            if let Some(v) = headers.get("content-type") {
                req = req.header("content-type", v.as_bytes());
            }
            req = req.body(body);
        }
        req.send().await.map_err(|err| self.down(e, &err))
    }

    /// Run one SPARQL question on one store. `store_id` is the id that
    /// daemon listed. Returns W3C SPARQL results JSON for SELECT and ASK;
    /// a CONSTRUCT comes back as `{"ntriples": "..."}`.
    pub async fn sparql(&self, e: Engine, store_id: &str, query: &str, authorization: Option<&str>) -> Result<Reply, EngineError> {
        let answer = self.sparql_raw(e, store_id, query, authorization).await;
        self.hear(e, &answer);
        answer
    }

    async fn sparql_raw(&self, e: Engine, store_id: &str, query: &str, authorization: Option<&str>) -> Result<Reply, EngineError> {
        let base = self.base(e);
        let req = match e {
            // "squad/name" from gitlexd's new list; a first-commit id from its old one.
            Engine::GitLex if store_id.contains('/') => self
                .http
                .post(format!("{base}/git-lex/{store_id}/sparql"))
                .header("content-type", "application/sparql-query")
                .body(query.to_string()),
            Engine::GitLex => self
                .http
                .post(format!("{base}/soul/{store_id}/sparql"))
                .header("content-type", "application/sparql-query")
                .body(query.to_string()),
            // Never pand's `POST /query`: with no store named it answers
            // from Pan's default store. Syrinx always names the store.
            Engine::Pan => self
                .http
                .post(format!("{base}/pan/{store_id}/sparql"))
                .header("content-type", "application/sparql-query")
                .body(query.to_string()),
            // The standard route, the same as pand's (raveld 0.9.12
            // and later). Before that raveld took only a JSON body on a
            // route of its own, and Syrinx carried a special case for it.
            Engine::Ravel => self
                .http
                .post(format!("{base}/ravel/{store_id}/sparql"))
                .header("content-type", "application/sparql-query")
                .body(query.to_string()),
            Engine::Horae | Engine::Punctum => self
                .http
                .post(format!("{base}/{}/{store_id}/sparql", e.name()))
                .header("content-type", "application/sparql-query")
                .body(query.to_string()),
        };
        // The caller's own proof of identity goes on unchanged, so the
        // daemon can check who is asking for itself.
        let req = match authorization {
            Some(a) => req.header("authorization", a),
            None => req,
        };
        let resp = req.send().await.map_err(|err| self.down(e, &err))?;
        let status = resp.status();
        let ctype = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let text = resp
            .text()
            .await
            .map_err(|err| EngineError::Failed(format!("{} dropped the answer: {err}", e.daemon())))?;
        if status.is_success() {
            if ctype.starts_with("application/n-triples") {
                return Ok(Reply::Triples(text));
            }
            return RawValue::from_string(text)
                .map(Reply::Results)
                .map_err(|err| EngineError::Failed(format!("{} answered 200 with a body that is not JSON: {err}", e.daemon())));
        }
        let msg = serde_json::from_str::<Value>(&text)
            .map(|v| error_text(&v))
            .unwrap_or_else(|_| text.chars().take(500).collect());
        Err(match status.as_u16() {
            404 => EngineError::NoStore(msg),
            400 => EngineError::BadQuery(msg),
            // The daemon is up and said, in its own words, that it cannot
            // take this now (raveld: too many queries on one store, or one
            // query past its time). Its words go through as they are, and
            // so does the 503.
            503 => EngineError::Down(format!("{} is running and answered that it is busy: {msg}", e.daemon())),
            code => EngineError::Failed(format!("{} returned {code}: {msg}", e.daemon())),
        })
    }
}

/// Why a daemon gave no answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NoAnswer {
    /// Nothing is listening on its address: it is not running.
    Stopped,
    /// It took the connection and did not answer in time.
    Slow,
    /// The connection broke part way.
    Broke,
}

fn kind_of(err: &reqwest::Error) -> NoAnswer {
    // A refused connection is a connect error. A connect that hangs is
    // both a connect error and a timeout; nothing answered, so it counts
    // as stopped.
    if err.is_connect() {
        NoAnswer::Stopped
    } else if err.is_timeout() {
        NoAnswer::Slow
    } else {
        NoAnswer::Broke
    }
}

pub fn down_message(e: Engine, address: &str, kind: NoAnswer, timeout: Duration) -> String {
    let (d, app) = (e.daemon(), e.name());
    match kind {
        NoAnswer::Stopped => format!(
            "{d} (the {app} daemon, at {address}) is not running: nothing is listening there. {}.",
            e.how_to_start()
        ),
        NoAnswer::Slow => format!(
            "{d} (the {app} daemon, at {address}) is running but slow: it took the request and did not answer within {} seconds. It does not need starting. Ask again, or ask a smaller question.",
            timeout.as_secs()
        ),
        NoAnswer::Broke => format!(
            "{d} (the {app} daemon, at {address}) dropped the connection before answering. If it has stopped: {}.",
            e.how_to_start()
        ),
    }
}

fn error_text(v: &Value) -> String {
    v.get("error")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| v.to_string().chars().take(500).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_silent_daemon_is_named_with_its_state_and_how_to_start_it() {
        use super::{down_message, Engine, NoAnswer};
        let t = std::time::Duration::from_secs(60);
        for e in Engine::ALL {
            let stopped = down_message(e, "http://127.0.0.1:1", NoAnswer::Stopped, t);
            assert!(stopped.contains(e.daemon()) && stopped.contains("http://127.0.0.1:1"));
            assert!(stopped.contains("is not running") && stopped.contains("Start it with"));
            let slow = down_message(e, "http://127.0.0.1:1", NoAnswer::Slow, t);
            assert!(slow.contains("running but slow") && slow.contains("60 seconds"));
            assert!(!slow.contains("Start it with"));
        }
    }

    use super::*;

    #[test]
    fn engine_names_round_trip() {
        for e in Engine::ALL {
            assert_eq!(Engine::parse(e.name()), Some(e));
        }
        assert_eq!(Engine::parse("gitlex"), None);
    }
}
