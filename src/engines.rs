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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Engine {
    #[serde(rename = "git-lex")]
    GitLex,
    #[serde(rename = "pan")]
    Pan,
    #[serde(rename = "ravel")]
    Ravel,
    /// Horae, the timeline (added 2026-11-20 at goodlux's request).
    #[serde(rename = "horae")]
    Horae,
}

impl Engine {
    pub const ALL: [Engine; 4] = [Engine::GitLex, Engine::Pan, Engine::Ravel, Engine::Horae];

    pub fn name(self) -> &'static str {
        match self {
            Engine::GitLex => "git-lex",
            Engine::Pan => "pan",
            Engine::Ravel => "ravel",
            Engine::Horae => "horae",
        }
    }

    pub fn daemon(self) -> &'static str {
        match self {
            Engine::GitLex => "gitlexd",
            Engine::Pan => "pand",
            Engine::Ravel => "raveld",
            Engine::Horae => "horaed",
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
    /// The store's name as an address part (`m4xx`), when the daemon gives one.
    pub username: Option<String>,
    /// The squad the store's owner belongs to, when the daemon gives one. A
    /// store with a squad is a squaddie's; one without is something else (a
    /// project, a shared repository, a test).
    pub squad: Option<String>,
    /// Where every address in the store starts
    /// (`https://repolex.ai/7r1pl3f0rc3/m4xx/`), when the daemon gives it.
    pub root: Option<String>,
    /// The folder on this machine the store belongs to (the soul's
    /// repository), when the daemon gives one.
    pub folder: Option<String>,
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
    /// What the stores say about their named graphs. See src/graphs.rs.
    pub graphs: std::sync::Arc<crate::graphs::Graphs>,
    /// What the access check said about each read. See src/access.rs.
    pub watch: std::sync::Arc<crate::access::Watch>,
}

impl Engines {
    pub fn new(gitlexd: &str, pand: &str, raveld: &str, horaed: &str, timeout: Duration) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(2))
            .no_proxy()
            .build()?;
        let trim = |s: &str| s.trim_end_matches('/').to_string();
        Ok(Self { http, gitlexd: trim(gitlexd), pand: trim(pand), raveld: trim(raveld), horaed: trim(horaed), graphs: Default::default(), watch: Default::default() })
    }

    pub fn base(&self, e: Engine) -> &str {
        match e {
            Engine::GitLex => &self.gitlexd,
            Engine::Pan => &self.pand,
            Engine::Ravel => &self.raveld,
            Engine::Horae => &self.horaed,
        }
    }

    /// Ask one daemon which stores it serves.
    pub async fn list(&self, e: Engine) -> Result<Vec<StoreEntry>, EngineError> {
        let path = match e {
            Engine::GitLex => "/souls",
            // The stack-wide shape, /{app}/{squad}/{store}/..., pand first
            // (goodlux, 2026-11-20).
            Engine::Pan => "/pan/stores",
            Engine::Ravel => "/ravel/stores",
            Engine::Horae => "/horae/stores",
        };
        // gitlexd is moving to the stack-wide shape (/git-lex/stores) in one
        // step, with no period on both. Syrinx asks the new route first and
        // the old one if that is not there, so the switch needs no timing.
        let mut path = path;
        let mut new_lex = false;
        if e == Engine::GitLex {
            let probe = self.http.get(format!("{}/git-lex/stores", self.base(e))).send().await.map_err(|err| down(e, &err))?;
            if probe.status().is_success() {
                path = "/git-lex/stores";
                new_lex = true;
            }
        }
        let url = format!("{}{}", self.base(e), path);
        let resp = self.http.get(&url).send().await.map_err(|err| down(e, &err))?;
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|err| EngineError::Failed(format!("{} {path} did not return JSON: {err}", e.daemon())))?;
        if !status.is_success() {
            return Err(EngineError::Failed(format!("{} {path} returned {status}: {}", e.daemon(), error_text(&body))));
        }
        // gitlexd wraps its list in {"souls": [...]}; the others return a bare list.
        let rows = match e {
            Engine::GitLex if new_lex => body.get("stores").and_then(Value::as_array),
            Engine::GitLex => body.get("souls").and_then(Value::as_array),
            Engine::Pan | Engine::Ravel | Engine::Horae => body.as_array(),
        }
        .ok_or_else(|| EngineError::Failed(format!("{} {path} returned an unexpected shape", e.daemon())))?;
        let id_key = match e {
            Engine::GitLex => "genesis",
            Engine::Pan | Engine::Ravel | Engine::Horae => "id",
        };
        let mut out = Vec::new();
        for row in rows {
            // pand and raveld give no id: a store is its squad ("org") and
            // its name ("store"), and "org/store" is what goes back in its
            // URL. A row with neither is a store nobody can ask; skipped.
            let pan_id = match e {
                Engine::Pan | Engine::Ravel | Engine::Horae => match (row.get("org").and_then(Value::as_str), row.get("store").and_then(Value::as_str)) {
                    (Some(org), Some(store)) => Some(format!("{org}/{store}")),
                    _ => continue,
                },
                // gitlexd's new list says "squad" and "username", and gives
                // no first-commit id.
                // The standard words are "org" and "store" (goodlux,
                // 2026-11-20); the first build of the new list said "squad"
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
                Engine::Ravel => pick(&["last_sync", "last_error"]),
                Engine::Horae => row.get("as_of").cloned().filter(|v| !v.is_null()),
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
                Engine::Ravel => (text("store"), text("root"), text("org")),
                Engine::Horae => (text("store"), text("base"), text("org")),
                Engine::Pan => (text("store"), None, text("org")),
            };
            // The folder has two names too: "path" from gitlexd and raveld,
            // "root" from pand and horaed.
            // pand's "root" is its own hidden folder (<folder>/.pan), not the
            // repository's, so it is not read as the folder.
            let folder = match e {
                Engine::GitLex if new_lex => text("folder"),
                Engine::GitLex | Engine::Ravel => text("path"),
                Engine::Horae => text("folder"),
                Engine::Pan => None,
            };
            out.push(StoreEntry { id: id.to_ascii_lowercase(), name, as_of, username, root, squad, folder });
        }
        Ok(out)
    }

    /// Hand a reading request to a daemon as it came. The path is the
    /// daemon's own; only the headers a read needs go with it.
    pub async fn forward(&self, e: Engine, method: reqwest::Method, path_and_query: &str, headers: &axum::http::HeaderMap) -> Result<reqwest::Response, EngineError> {
        let mut req = self.http.request(method, format!("{}{}", self.base(e), path_and_query));
        for name in ["authorization", "accept", "range", "if-none-match", "if-modified-since"] {
            if let Some(v) = headers.get(name) {
                req = req.header(name, v.as_bytes());
            }
        }
        req.send().await.map_err(|err| down(e, &err))
    }

    /// Run one SPARQL question on one store. `store_id` is the id that
    /// daemon listed. Returns W3C SPARQL results JSON for SELECT and ASK;
    /// a CONSTRUCT comes back as `{"ntriples": "..."}`.
    pub async fn sparql(&self, e: Engine, store_id: &str, query: &str, authorization: Option<&str>) -> Result<Value, EngineError> {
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
            // The standard route, the same as pand's (raveld 0.9.12,
            // 2026-11-19). Before that raveld took only a JSON body on a
            // route of its own, and Syrinx carried a special case for it.
            Engine::Ravel => self
                .http
                .post(format!("{base}/ravel/{store_id}/sparql"))
                .header("content-type", "application/sparql-query")
                .body(query.to_string()),
            Engine::Horae => self
                .http
                .post(format!("{base}/horae/{store_id}/sparql"))
                .header("content-type", "application/sparql-query")
                .body(query.to_string()),
        };
        // The caller's own proof of identity goes on unchanged, so the
        // daemon can check who is asking for itself.
        let req = match authorization {
            Some(a) => req.header("authorization", a),
            None => req,
        };
        let resp = req.send().await.map_err(|err| down(e, &err))?;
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
                return Ok(json!({ "ntriples": text }));
            }
            return serde_json::from_str(&text)
                .map_err(|err| EngineError::Failed(format!("{} answered 200 with a body that is not JSON: {err}", e.daemon())));
        }
        let msg = serde_json::from_str::<Value>(&text)
            .map(|v| error_text(&v))
            .unwrap_or_else(|_| text.chars().take(500).collect());
        Err(match status.as_u16() {
            404 => EngineError::NoStore(msg),
            400 => EngineError::BadQuery(msg),
            code => EngineError::Failed(format!("{} returned {code}: {msg}", e.daemon())),
        })
    }
}

fn down(e: Engine, err: &reqwest::Error) -> EngineError {
    let why = if err.is_timeout() {
        "timed out"
    } else if err.is_connect() {
        "is not answering"
    } else {
        "failed"
    };
    EngineError::Down(format!("{} {why}", e.daemon()))
}

fn error_text(v: &Value) -> String {
    v.get("error")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| v.to_string().chars().take(500).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_names_round_trip() {
        for e in Engine::ALL {
            assert_eq!(Engine::parse(e.name()), Some(e));
        }
        assert_eq!(Engine::parse("gitlex"), None);
    }
}
