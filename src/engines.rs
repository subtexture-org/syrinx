//! The three engines, seen from outside.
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
}

impl Engine {
    pub const ALL: [Engine; 3] = [Engine::GitLex, Engine::Pan, Engine::Ravel];

    pub fn name(self) -> &'static str {
        match self {
            Engine::GitLex => "git-lex",
            Engine::Pan => "pan",
            Engine::Ravel => "ravel",
        }
    }

    pub fn daemon(self) -> &'static str {
        match self {
            Engine::GitLex => "gitlexd",
            Engine::Pan => "pand",
            Engine::Ravel => "raveld",
        }
    }

    pub fn parse(s: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| e.name() == s)
    }
}

/// One store as its own daemon lists it.
#[derive(Clone, Debug)]
pub struct StoreEntry {
    /// The id exactly as that daemon spells it (40 characters from gitlexd,
    /// 6 from pand and raveld). This is what goes back in the URL.
    pub id: String,
    pub name: Option<String>,
    /// What the daemon says about how current this store is, passed on
    /// as the daemon gave it. gitlexd: the commit its graph is synced to.
    /// raveld: when it last mirrored the transcripts. pand reports nothing;
    /// its store is the original, not a copy of something else.
    pub as_of: Option<Value>,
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
}

impl Engines {
    pub fn new(gitlexd: &str, pand: &str, raveld: &str, timeout: Duration) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(2))
            .no_proxy()
            .build()?;
        let trim = |s: &str| s.trim_end_matches('/').to_string();
        Ok(Self { http, gitlexd: trim(gitlexd), pand: trim(pand), raveld: trim(raveld) })
    }

    pub fn base(&self, e: Engine) -> &str {
        match e {
            Engine::GitLex => &self.gitlexd,
            Engine::Pan => &self.pand,
            Engine::Ravel => &self.raveld,
        }
    }

    /// Ask one daemon which stores it serves.
    pub async fn list(&self, e: Engine) -> Result<Vec<StoreEntry>, EngineError> {
        let path = match e {
            Engine::GitLex => "/souls",
            Engine::Pan => "/stores",
            Engine::Ravel => "/souls",
        };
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
        // gitlexd wraps its list in {"souls": [...]}; the other two return a bare list.
        let rows = match e {
            Engine::GitLex => body.get("souls").and_then(Value::as_array),
            Engine::Pan | Engine::Ravel => body.as_array(),
        }
        .ok_or_else(|| EngineError::Failed(format!("{} {path} returned an unexpected shape", e.daemon())))?;
        let (id_key, path_key) = match e {
            Engine::GitLex => ("genesis", "path"),
            Engine::Pan => ("id", "root"),
            Engine::Ravel => ("id", "path"),
        };
        let mut out = Vec::new();
        for row in rows {
            let Some(id) = row.get(id_key).and_then(Value::as_str) else { continue };
            let name = row
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| row.get(path_key).and_then(Value::as_str).and_then(folder_name));
            let pick = |keys: &[&str]| {
                let m: serde_json::Map<String, Value> =
                    keys.iter().filter_map(|k| row.get(*k).map(|v| (k.to_string(), v.clone()))).collect();
                (!m.is_empty()).then_some(Value::Object(m))
            };
            let as_of = match e {
                Engine::GitLex => pick(&["synced_to", "syncing", "last_error"]),
                Engine::Ravel => pick(&["last_sync", "last_error"]),
                Engine::Pan => None,
            };
            out.push(StoreEntry { id: id.to_ascii_lowercase(), name, as_of });
        }
        Ok(out)
    }

    /// Run one SPARQL question on one store. `store_id` is the id that
    /// daemon listed. Returns W3C SPARQL results JSON for SELECT and ASK;
    /// a CONSTRUCT comes back as `{"ntriples": "..."}`.
    pub async fn sparql(&self, e: Engine, store_id: &str, query: &str) -> Result<Value, EngineError> {
        let base = self.base(e);
        let req = match e {
            Engine::GitLex => self
                .http
                .post(format!("{base}/soul/{store_id}/sparql"))
                .header("content-type", "application/sparql-query")
                .body(query.to_string()),
            // Never pand's `POST /query`: with no store named it answers
            // from Pan's default store. Syrinx always names the store.
            Engine::Pan => self
                .http
                .post(format!("{base}/stores/{store_id}/sparql"))
                .header("content-type", "application/sparql-query")
                .body(query.to_string()),
            // raveld accepts only a JSON body.
            Engine::Ravel => self
                .http
                .post(format!("{base}/souls/{store_id}/query"))
                .json(&json!({ "query": query })),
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

/// A display name from the folder a daemon reports, for daemons that give a
/// path and no name. This reads the string the daemon returned; it does not
/// touch the folder. Pan stores live in `<folder>/.pan`, so step over that.
fn folder_name(path: &str) -> Option<String> {
    path.trim_end_matches('/')
        .rsplit('/')
        .find(|part| !part.is_empty() && *part != ".pan")
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names() {
        assert_eq!(folder_name("/x/7R1PL3F0RC3/lUX/.pan").as_deref(), Some("lUX"));
        assert_eq!(folder_name("/x/7R1PL3F0RC3/spaceGOAT").as_deref(), Some("spaceGOAT"));
    }

    #[test]
    fn engine_names_round_trip() {
        for e in Engine::ALL {
            assert_eq!(Engine::parse(e.name()), Some(e));
        }
        assert_eq!(Engine::parse("gitlex"), None);
    }
}
