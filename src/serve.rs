//! Syrinx's HTTP surface. Every route is a read.
//!
//!   GET  /syrinx/health                    Syrinx, the daemons' latest answers, the last two hours
//!   GET  /syrinx/whoami                    who the caller is, as Syrinx sees it
//!   GET  /syrinx/stores                    every store the daemons list, by squad and name
//!   GET  /health, /whoami                  the same two, on their older paths
//!   GET  /openapi.json                     this surface, described in OpenAPI 3.1
//!   GET  /squad                            the members of the squad, and which apps hold a store for each
//!   GET  /squad/{name}                     one of them
//!   POST /syrinx/{squad}/{name}/sparql     one SPARQL question with SERVICE blocks, joined here
//!   POST /{app}/{squad}/{name}/sparql      one store, answered as its daemon answers
//!   GET  /{app}/...                        anything else that reads, passed to that daemon as it came
//!
//! The paths under an app's name are the same ones the daemon answers on its
//! own port (the stack-wide shape).
//!
//! Rules this file holds to:
//!   - A request names its squaddie in the path. No route works without one,
//!     and there is no default squaddie.
//!   - Every answer says which squaddie, which engine and which store it came
//!     from. Two squaddies' data never share an answer.
//!   - An engine that is down, or has no store for the squaddie, is reported in
//!     the answer. It does not fail the engines that did answer.
//!   - Every read of a store goes through `ask`, and `ask` calls
//!     `access::allow` first.
//!   - Who is asking is decided once, in `gate`, from the Authorization
//!     header (see access.rs). Every answer names its caller, or says null.

use crate::access::{self, Caller, Identity};
use crate::directory::{Squaddie, Directory, ResolveError};
use crate::engines::{Engine, EngineError, Engines, Reply};
use crate::federate;
use axum::extract::{Extension, Path, Query, Request, State};
use axum::middleware::{self, Next};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

type Shared = Arc<Engines>;

fn err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

/// One engine's answer about one squaddie.
#[derive(Clone, Serialize)]
pub(crate) struct Answer {
    /// Who asked: `{"squaddie": "<name>"}` when a token proved it, else null.
    caller: Value,
    pub(crate) squaddie: String,
    pub(crate) engine: Engine,
    /// The store id as that engine spells it, for sending the question.
    /// Never shown: a daemon may spell it as a first-commit id.
    #[serde(skip)]
    store: Option<String>,
    /// How current that store is, as its daemon last reported it (at most a
    /// few seconds before the question was sent): gitlexd's synced commit,
    /// raveld's last mirror time.
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<Value>,
    /// ok | no_store | engine_down | bad_query | error | denied
    pub(crate) status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    /// The store's answer, as it returned it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) result: Option<Reply>,
}

impl Answer {
    fn http_status(&self) -> StatusCode {
        match self.status {
            "ok" => StatusCode::OK,
            "no_store" => StatusCode::NOT_FOUND,
            "engine_down" => StatusCode::SERVICE_UNAVAILABLE,
            "bad_query" => StatusCode::BAD_REQUEST,
            // No token sent: 401, so the caller knows to send one.
            "denied" if self.caller.is_null() => StatusCode::UNAUTHORIZED,
            "denied" => StatusCode::FORBIDDEN,
            _ => StatusCode::BAD_GATEWAY,
        }
    }

    /// The label and status without the rows.
    pub(crate) fn summary(&self) -> Value {
        json!({ "caller": self.caller, "squaddie": self.squaddie, "engine": self.engine, "as_of": self.as_of, "status": self.status, "error": self.error })
    }
}

/// The only way Syrinx reads a squaddie's store.
pub(crate) async fn ask(engines: &Engines, dir: &Directory, caller: &Caller, squaddie: &Squaddie, engine: Engine, query: &str) -> Answer {
    let mut a = Answer {
        caller: caller.json(),
        squaddie: squaddie.shown().to_string(),
        engine,
        store: squaddie.stores.get(&engine).cloned(),
        as_of: squaddie.as_of.get(&engine).cloned(),
        status: "ok",
        error: None,
        result: None,
    };
    if let Err(why) = access::allow(&engines.watch, caller, squaddie, engine, &engines.graphs.snapshot()) {
        a.status = "denied";
        a.error = Some(why);
        return a;
    }
    let Some(store) = a.store.clone() else {
        match dir.engines.get(&engine) {
            Some(s) if !s.up => {
                a.status = "engine_down";
                a.error = s.error.clone();
            }
            _ => {
                a.status = "no_store";
                a.error = Some(format!("{} has no store for {}", engine.daemon(), squaddie.shown()));
            }
        }
        return a;
    };
    match engines.sparql(engine, &store, query, caller.authorization.as_deref()).await {
        Ok(v) => a.result = Some(v),
        Err(EngineError::Down(m)) => (a.status, a.error) = ("engine_down", Some(m)),
        Err(EngineError::NoStore(m)) => (a.status, a.error) = ("no_store", Some(m)),
        Err(EngineError::BadQuery(m)) => (a.status, a.error) = ("bad_query", Some(m)),
        Err(EngineError::Failed(m)) => (a.status, a.error) = ("error", Some(m)),
    }
    a
}

/// Find the squaddie the path names, or refuse. A name the kept directory
/// does not hold is looked for once more in a fresh one, so a store that
/// appeared a moment ago is found.
/// With a squad, the store is the one of that name in that squad; without
/// one, the name must belong to one store only.
async fn find(engines: &Engines, squad: Option<&str>, id: &str) -> Result<(Arc<Directory>, Squaddie), Response> {
    let look = |dir: &Directory| match squad {
        Some(s) => dir.resolve_in(s, id).cloned(),
        None => dir.resolve(id).cloned(),
    };
    let (mut dir, kept) = Directory::current(engines).await;
    if kept && matches!(look(&dir), Err(ResolveError::Unknown | ResolveError::CannotTell(_))) {
        dir = Directory::reload(engines).await;
    }
    let in_squad = squad.map(|s| format!(" in a squad called {s}")).unwrap_or_default();
    let squaddie = match look(&dir) {
        Ok(a) => a,
        Err(ResolveError::Malformed) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("{id:?} is not a name. A squaddie is named by its user name, such as juniper7. GET /squad lists them"),
            ))
        }
        Err(ResolveError::Unknown) => {
            return Err(err(StatusCode::NOT_FOUND, format!("nobody is named {id}{in_squad}. A squaddie is named by its user name, such as juniper7, never by a first-commit id. GET /squad lists them with their squads")))
        }
        Err(ResolveError::CannotTell(down)) => {
            return Err(err(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("squaddie {id} is not listed by the daemons that answered, and {} did not answer, so it cannot be ruled out", down.join(" and ")),
            ))
        }
        Err(ResolveError::Ambiguous) => {
            return Err(err(StatusCode::CONFLICT, format!("the name {id} belongs to stores in more than one squad; nothing was read. Name the squad too: /{{app}}/{{squad}}/{id}/sparql")))
        }
    };
    Ok((dir, squaddie))
}

/// Which settings files were looked for and found, for /syrinx/health.
static SETTINGS: std::sync::OnceLock<Value> = std::sync::OnceLock::new();

/// When this process began serving, for /syrinx/health.
static STARTED: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// True while a background read of the daemons' lists is under way.
static REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Read the daemons' lists again without making anyone wait for it. One
/// read at a time: a second call while one runs does nothing.
fn refresh_in_background(engines: &Shared) {
    use std::sync::atomic::Ordering;
    if REFRESHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let engines = Arc::clone(engines);
    tokio::spawn(async move {
        Directory::reload(&engines).await;
        REFRESHING.store(false, Ordering::SeqCst);
    });
}

/// Every store the daemons list that has a name: its squad (`org`), its
/// name (`store`), the folder and address it reports, which apps hold it,
/// and how current each app says it is.
fn stores_of(dir: &Directory) -> Vec<Value> {
    dir.listed()
        .into_iter()
        .filter_map(|s| {
            let store = s.label()?;
            Some(json!({
                "org": s.squad,
                "store": store,
                "folder": s.folder,
                "base": s.root(),
                "apps": s.stores.keys().collect::<Vec<_>>(),
                "as_of": s.as_of,
            }))
        })
        .collect()
}

/// Answered from memory alone: this asks no daemon and waits for nothing.
/// What it says of the daemons is what they last answered; when that is
/// more than a few seconds old a fresh read is started behind it, for the
/// next call to show.
async fn health(State(engines): State<Shared>, Extension(identity): Extension<Arc<Identity>>) -> Json<Value> {
    let last = engines.directory.last();
    if last.as_ref().map_or(true, |(age, _)| *age >= Directory::FRESH) {
        refresh_in_background(&engines);
    }
    let (age, dir) = match &last {
        Some((age, dir)) => (Some(age.as_secs()), Some(dir)),
        None => (None, None),
    };
    Json(json!({
        "ok": true,
        "service": "syrinx",
        "version": env!("CARGO_PKG_VERSION"),
        "startedAt": STARTED.get(),
        "authMode": engines.watch.mode().as_str(),
        "config": SETTINGS.get(),
        "identity": identity.status(),
        "directoryAgeSecs": age,
        "squaddies": dir.map(|d| d.squad().len()),
        "other_stores": dir.map(|d| d.listed().len() - d.squad().len()),
        "engines": dir.map(|d| json!(d.engines)).unwrap_or_else(|| json!({})),
        "upstreamLastAnswer": engines.last_answers(),
        "stores": dir.map(|d| stores_of(d)).unwrap_or_default(),
        "last2h": engines.recent.status(),
        "graphs": engines.graphs.status(),
        "access": engines.watch.status(),
    }))
}

/// Every store the daemons list, as a bare list like each daemon's own.
async fn stores(State(engines): State<Shared>) -> Json<Value> {
    let (dir, _) = Directory::current(&engines).await;
    Json(Value::Array(stores_of(&dir)))
}

/// Who the caller is, as Syrinx sees it, and the stores listed for them.
async fn whoami(State(engines): State<Shared>, Extension(caller): Extension<Caller>) -> Json<Value> {
    let Some(id) = &caller.squaddie else {
        return Json(json!({
            "caller": null,
            "note": "no Authorization header was sent, so the caller is unidentified. A squaddie sends \"Authorization: Bearer <token>\", where the token is what `git lex identity token` prints",
        }));
    };
    let squaddie = find(&engines, None, id).await.ok().map(|(_, s)| s);
    // `scope` is what a service's grant says it may do, shown and not enforced.
    Json(json!({ "caller": caller.json(), "scope": caller.scope, "squaddie": squaddie }))
}

async fn squad(State(engines): State<Shared>) -> Json<Value> {
    let (dir, _) = Directory::current(&engines).await;
    Json(json!({ "squad": dir.squad(), "engines": dir.engines }))
}

async fn squaddie(State(engines): State<Shared>, Path(id): Path<String>) -> Response {
    match find(&engines, None, &id).await {
        Ok((dir, squaddie)) => Json(json!({ "squaddie": squaddie, "engines": dir.engines })).into_response(),
        Err(r) => r,
    }
}

/// The SPARQL text from a request body: raw, or JSON `{"query": "..."}`.
fn query_text(headers: &HeaderMap, body: &str) -> Result<String, Response> {
    let ct = headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    let q = if ct.starts_with("application/json") {
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| v.get("query").and_then(Value::as_str).map(str::to_string))
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, "a JSON body needs a \"query\" field holding the SPARQL text"))?
    } else {
        body.to_string()
    };
    if q.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "the request has no SPARQL text"));
    }
    Ok(q)
}


/// The stack-wide route: /{app}/{squad}/{name}/sparql,
/// the same path a daemon answers on its own port, and the same answer: the
/// standard results document with nothing wrapped round it. So one port
/// reaches every store, and a client that knows this shape can go to a daemon
/// directly without learning another.
async fn pass_through(
    State(engines): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path((app, squad, name)): Path<(String, String, String)>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let Some(engine) = Engine::parse(&app) else {
        return err(StatusCode::NOT_FOUND, format!("no app is called {app:?}. The apps are git-lex, pan, ravel, horae and punctum, and the route is /{{app}}/{{squad}}/{{name}}/sparql"));
    };
    // SPARQL 1.1 Protocol: the query is the body, or ?query= on a GET.
    let query = match params.get("query") {
        Some(q) if !q.trim().is_empty() => q.clone(),
        _ => match query_text(&headers, &body) {
            Ok(q) => q,
            Err(r) => return r,
        },
    };
    let (dir, squaddie) = match find(&engines, Some(&squad), &name).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    if squaddie.squad.as_deref() != Some(squad.as_str()) {
        return err(StatusCode::NOT_FOUND, format!("{name} is not in a squad called {squad}. GET /squad lists each squaddie with its squad"));
    }
    let answer = ask(&engines, &dir, &caller, &squaddie, engine, &query).await;
    if answer.status == "ok" {
        match answer.result {
            Some(Reply::Triples(t)) => return ([("content-type", "application/n-triples")], t).into_response(),
            Some(Reply::Results(r)) => return ([("content-type", "application/sparql-results+json")], String::from(Box::<str>::from(r))).into_response(),
            None => {}
        }
    }
    err(answer.http_status(), answer.error.clone().unwrap_or_else(|| answer.status.to_string()))
}

/// Everything else under an app's name that reads: GET /pan/..., /ravel/...,
/// /git-lex/..., /horae/... is handed to that daemon as it came and its
/// answer handed back as it is, bytes and all, because Syrinx is
/// the one address. The caller's Authorization header goes with it, so the
/// daemon judges the caller for itself. Only GET and HEAD (and the stored
/// query route, above its own handler): a request that changes something
/// goes to the daemon's own port.
async fn forward(State(engines): State<Shared>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let app = path.trim_start_matches('/').split('/').next().unwrap_or("");
    let Some(engine) = Engine::parse(app) else {
        return not_found().await;
    };
    let method = req.method().clone();
    if method != axum::http::Method::GET && method != axum::http::Method::HEAD {
        return err(
            StatusCode::METHOD_NOT_ALLOWED,
            format!("Syrinx passes on requests that read (GET), SPARQL queries (POST .../sparql) and stored queries (POST /git-lex/.../query). {method} {path} changes something, so send it to {} itself at {}", engine.daemon(), engines.base(engine)),
        );
    }
    let path_and_query = req.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or(path);
    relay(engine, engines.forward(engine, method, &path_and_query, req.headers(), None).await)
}

/// A daemon's answer handed back as it is, bytes and all.
fn relay(engine: Engine, answer: Result<reqwest::Response, EngineError>) -> Response {
    match answer {
        Ok(resp) => {
            let mut out = Response::builder().status(resp.status().as_u16());
            for name in ["content-type", "content-length", "content-range", "accept-ranges", "etag", "last-modified", "cache-control", "www-authenticate"] {
                if let Some(v) = resp.headers().get(name) {
                    out = out.header(name, v.as_bytes());
                }
            }
            out.body(axum::body::Body::from_stream(resp.bytes_stream())).unwrap_or_else(|e| err(StatusCode::BAD_GATEWAY, format!("{} answered in a way that could not be passed on: {e}", engine.daemon())))
        }
        Err(EngineError::Down(m)) => err(StatusCode::SERVICE_UNAVAILABLE, m),
        Err(EngineError::NoStore(m) | EngineError::BadQuery(m) | EngineError::Failed(m)) => err(StatusCode::BAD_GATEWAY, m),
    }
}

/// A stored query, fetched from the soul that holds it:
/// POST /git-lex/{org}/{store}/query with {"id": "<soul/Query/recent>",
/// "params": {...}} is handed
/// to gitlexd as it came, and gitlexd answers the SPARQL text with the
/// parameters already bound. It is a POST that reads, so Syrinx passes it on.
/// Finding the query and filling its parameters is gitlexd's work alone.
async fn stored_query(State(engines): State<Shared>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let (parts, body) = req.into_parts();
    let body = match axum::body::to_bytes(body, 1 << 20).await {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("the request body could not be read: {e}")),
    };
    relay(Engine::GitLex, engines.forward(Engine::GitLex, axum::http::Method::POST, &path, &parts.headers, Some(body)).await)
}

/// One SPARQL question with SERVICE blocks, joined by Syrinx. See
/// federate.rs. It sits on the stack-wide path with Syrinx as the app:
/// /syrinx/{squad}/{name}/sparql. The squaddie named is the one whose stores
/// a short SERVICE name (SERVICE <https://subtexture.org/ontology/pan/>) means.
async fn sparql_federated(
    State(engines): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path((squad, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = match query_text(&headers, &body) {
        Ok(q) => q,
        Err(r) => return r,
    };
    let (dir, squaddie) = match find(&engines, Some(&squad), &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    if squaddie.squad.as_deref() != Some(squad.as_str()) {
        return err(StatusCode::NOT_FOUND, format!("{id} is not in a squad called {squad}. GET /squad lists each squaddie with its squad"));
    }
    let (status, body) = run_federated(&engines, &caller, dir, &squaddie, query).await;
    // A standard SPARQL client asks for the standard results document and
    // gets exactly that, with nothing wrapped round it (SPARQL 1.1 Protocol).
    let standard = headers.get("accept").and_then(|v| v.to_str().ok()).is_some_and(|a| a.contains("application/sparql-results+json"));
    match body {
        Joined::Ran(Ran { result: Some(Reply::Results(r)), .. }) if standard && status == StatusCode::OK => {
            ([("content-type", "application/sparql-results+json")], String::from(Box::<str>::from(r))).into_response()
        }
        // Written once, straight to bytes: the result inside is copied as
        // it stands, never rebuilt as a tree of values.
        body => match serde_json::to_vec(&body) {
            Ok(bytes) => (status, [("content-type", "application/json")], bytes).into_response(),
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("the answer could not be written: {e}")),
        },
    }
}

/// What POST /syrinx/{squad}/{name}/sparql answers.
#[derive(Serialize)]
#[serde(untagged)]
enum Joined {
    Failed { error: String },
    Ran(Ran),
}

#[derive(Serialize)]
struct Ran {
    caller: Value,
    squaddie: Squaddie,
    status: &'static str,
    error: Option<String>,
    note: Option<&'static str>,
    sources: Vec<Value>,
    result: Option<Reply>,
}

/// Run one SERVICE query for one squaddie and shape the answer.
async fn run_federated(engines: &Shared, caller: &Caller, dir: Arc<Directory>, squaddie: &Squaddie, query: String) -> (StatusCode, Joined) {
    let rt = tokio::runtime::Handle::current();
    let (e2, a2, c2) = (Arc::clone(engines), squaddie.clone(), caller.clone());
    let ran = tokio::task::spawn_blocking(move || federate::run(e2, dir, a2, c2, rt, &query)).await;
    match ran {
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Joined::Failed { error: format!("the query stopped unexpectedly: {e}") }),
        Ok(federate::Outcome::BadQuery(why)) => (StatusCode::BAD_REQUEST, Joined::Failed { error: format!("not a SPARQL query: {why}") }),
        Ok(federate::Outcome::Ran { result, error, sources, denied }) => {
            // A count over nothing still returns one row (0), so this is
            // said whenever no store was asked, not only on an empty answer.
            let note = (sources.is_empty() && error.is_none()).then_some(
                "this query asked no store. Outside a SERVICE block Syrinx answers only from what it holds itself: each store's description of its named graphs (GRAPH ?store { ... }), never the stores' contents. To read a store, put that part of the query inside a SERVICE block: SERVICE <https://subtexture.org/ontology/git-lex/>, <https://subtexture.org/ontology/pan/>, <https://subtexture.org/ontology/ravel/>, <https://subtexture.org/ontology/horae/> or <https://subtexture.org/ontology/punctum/> for the squaddie in the path. Or send the query as it is to POST /{app}/{squad}/{name}/sparql",
            );
            // A refused store block is answered like the single-store route:
            // 401 with no caller, 403 for a caller who may not read it.
            let status = match (error.is_some(), denied) {
                (false, _) => StatusCode::OK,
                (true, true) if caller.json().is_null() => StatusCode::UNAUTHORIZED,
                (true, true) => StatusCode::FORBIDDEN,
                (true, false) => StatusCode::BAD_GATEWAY,
            };
            (
                status,
                Joined::Ran(Ran {
                    caller: caller.json(),
                    squaddie: squaddie.clone(),
                    status: if error.is_some() { "error" } else { "ok" },
                    error,
                    note,
                    sources,
                    result,
                }),
            )
        }
    }
}


/// The routes below, described in OpenAPI 3.1 so any standard client or
/// viewer can read them. Hand-written in `openapi.json`; a test holds it to
/// the router.
const OPENAPI: &str = include_str!("openapi.json");

async fn openapi() -> Response {
    ([(axum::http::header::CONTENT_TYPE, "application/json")], OPENAPI).into_response()
}








async fn not_found() -> Response {
    err(StatusCode::NOT_FOUND, "no such route. GET /syrinx/health, GET /syrinx/whoami, GET /syrinx/stores, GET /openapi.json, GET /squad, GET /squad/{name}; POST /syrinx/{squad}/{name}/sparql for a query joined across stores; POST /git-lex/{squad}/{name}/query for a stored query; and anything under /git-lex/, /pan/, /ravel/, /horae/ or /punctum/ that reads, on the same path that daemon answers on its own port, such as POST /pan/{squad}/{name}/sparql")
}

/// Every route that answers a question, with its method. The OpenAPI
/// description must list exactly these.
#[cfg(test)]
const ROUTES: [(&str, &str); 13] = [
    ("get", "/syrinx/health"),
    ("get", "/syrinx/whoami"),
    ("get", "/syrinx/stores"),
    ("get", "/health"),
    ("get", "/openapi.json"),
    ("get", "/whoami"),
    ("get", "/squad"),
    ("get", "/squad/{name}"),
    ("post", "/syrinx/{squad}/{name}/sparql"),
    ("post", "/{app}/{squad}/{name}/sparql"),
    ("get", "/{app}/{squad}/{name}/sparql"),
    ("post", "/git-lex/{squad}/{name}/query"),
    ("get", "/git-lex/{squad}/{name}/query"),
];

/// Decides who is asking, once, for every route. No header: unidentified,
/// and the request goes on. A header that fails the check: 401 (RFC 6750).
async fn gate(Extension(identity): Extension<Arc<Identity>>, mut req: Request, next: Next) -> Response {
    let header = req.headers().get("authorization").map(|v| v.to_str().unwrap_or("").to_string());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    match identity.caller(header.as_deref(), now) {
        Ok(caller) => {
            // A service's grant carries scope words. They are read and kept
            // on the caller, and NOT enforced: scope checking stays
            // out until the words are reviewed. When it comes
            // back, the answer is 403 with error="insufficient_scope".
            req.extensions_mut().insert(caller);
            next.run(req).await
        }
        Err(why) => {
            let mut r = err(StatusCode::UNAUTHORIZED, format!("the token sent with this request was refused: {why}. Send no Authorization header to ask without being identified"));
            if let Ok(v) = tessera::www_authenticate_invalid_token(&why).parse() {
                r.headers_mut().insert("www-authenticate", v);
            }
            r
        }
    }
}

/// Which line of the two-hour count a request belongs on. None: not
/// counted (health and the description of the routes).
fn kind(path: &str) -> Option<&'static str> {
    let mut parts = path.trim_start_matches('/').split('/');
    let (first, second) = (parts.next().unwrap_or(""), parts.next());
    match (first, second) {
        ("health" | "openapi.json", _) | ("syrinx", Some("health")) => None,
        ("whoami" | "squad", _) | ("syrinx", Some("whoami" | "stores")) => Some("directory"),
        ("syrinx", _) => Some("sparql"),
        (app, _) => Some(Engine::parse(app).map(Engine::name).unwrap_or("other")),
    }
}

/// Counts each request for the `last2h` block: its kind, whether Syrinx or
/// a daemon failed (a 5xx answer), and how long the answer took to start.
async fn count(State(engines): State<Shared>, req: Request, next: Next) -> Response {
    let kind = kind(req.uri().path());
    let started = std::time::Instant::now();
    let resp = next.run(req).await;
    if let Some(kind) = kind {
        engines.recent.note(kind, resp.status().is_server_error(), started.elapsed().as_secs_f64() * 1000.0);
    }
    resp
}

pub fn router(engines: Engines, identity: Identity) -> Router {
    let engines = Arc::new(engines);
    STARTED.get_or_init(|| chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    Router::new()
        .route("/syrinx/health", get(health))
        .route("/syrinx/whoami", get(whoami))
        .route("/syrinx/stores", get(stores))
        .route("/health", get(health))
        .route("/openapi.json", get(openapi))
        .route("/whoami", get(whoami))
        .route("/squad", get(squad))
        .route("/squad/{name}", get(squaddie))
        .route("/syrinx/{squad}/{name}/sparql", post(sparql_federated))
        .route("/{app}/{squad}/{name}/sparql", post(pass_through).get(pass_through))
        .route("/git-lex/{squad}/{name}/query", post(stored_query).get(forward))
        .fallback(forward)
        .layer(middleware::from_fn_with_state(Arc::clone(&engines), count))
        .with_state(engines)
        .layer(middleware::from_fn(gate))
        .layer(Extension(Arc::new(identity)))
}

pub async fn serve(bind: &str, port: u16, engines: Engines, identity: Identity, graphs_from: Vec<String>, settings: Value) -> anyhow::Result<()> {
    let _ = SETTINGS.set(settings);
    let addr = format!("{bind}:{port}");
    if graphs_from.is_empty() {
        tracing::info!("graph of graphs: not gathering (no --graphs-from)");
    } else {
        // Gathered now, and again every 15 minutes: a store's graphs change
        // rarely, and a restart is not needed to see a new one.
        let e = engines.clone();
        tokio::spawn(async move {
            loop {
                crate::graphs::gather(&e, &graphs_from).await;
                tokio::time::sleep(std::time::Duration::from_secs(900)).await;
            }
        });
    }
    // The first read of the daemons' lists, so /syrinx/health has something
    // to show from the start.
    let first = engines.clone();
    tokio::spawn(async move {
        Directory::reload(&first).await;
    });
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(
        "syrinx listening on http://{addr}; gitlexd {}, pand {}, raveld {}, horaed {}, punctumd {}",
        engines.base(Engine::GitLex),
        engines.base(Engine::Pan),
        engines.base(Engine::Ravel),
        engines.base(Engine::Horae),
        engines.base(Engine::Punctum)
    );
    axum::serve(listener, router(engines, identity))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("shutting down");
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_openapi_description_lists_exactly_the_routes() {
        let spec: Value = serde_json::from_str(OPENAPI).unwrap();
        assert_eq!(spec["info"]["version"], env!("CARGO_PKG_VERSION"));
        let mut described: Vec<(String, String)> = Vec::new();
        for (path, methods) in spec["paths"].as_object().unwrap() {
            for method in methods.as_object().unwrap().keys() {
                described.push((method.clone(), path.clone()));
            }
        }
        let mut routed: Vec<(String, String)> = ROUTES.iter().map(|(m, p)| (m.to_string(), p.to_string())).collect();
        described.sort();
        routed.sort();
        assert_eq!(described, routed);
    }

    #[test]
    fn health_is_not_counted_and_every_other_request_has_a_kind() {
        assert_eq!(kind("/syrinx/health"), None);
        assert_eq!(kind("/health"), None);
        assert_eq!(kind("/syrinx/stores"), Some("directory"));
        assert_eq!(kind("/syrinx/0rchard/juniper7/sparql"), Some("sparql"));
        assert_eq!(kind("/pan/0rchard/juniper7/sparql"), Some("pan"));
        assert_eq!(kind("/git-lex/stores"), Some("git-lex"));
        assert_eq!(kind("/nothing-here"), Some("other"));
    }

}
