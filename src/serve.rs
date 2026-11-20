//! Syrinx's HTTP surface. Every route is a read.
//!
//!   GET  /health                           Syrinx, and whether each daemon answers
//!   GET  /openapi.json                     this surface, described in OpenAPI 3.1
//!   GET  /whoami                           who the caller is, as Syrinx sees it
//!   ...  /me/...                           the four question routes below, for the caller's own stores
//!   GET  /squad                           every squaddie, and which engines hold a store for it
//!   GET  /squad/{name}                      one squaddie
//!   POST /squad/{name}/{engine}/sparql      one SPARQL question to one of that squaddie's stores
//!   POST /squad/{name}/query                one SPARQL question per engine, answered together
//!   POST /squad/{name}/sparql               one SPARQL question with SERVICE blocks, joined here
//!   POST /{app}/{squad}/{name}/sparql       one store, on the stack-wide path, answered as the daemon answers
//!   GET  /squad/{name}/turns-near-images    a question that needs two engines: Pan's images,
//!                                          and ravel's turns within N minutes of each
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
use crate::engines::{Engine, EngineError, Engines};
use crate::federate;
use axum::extract::{Extension, Path, Query, Request, State};
use axum::middleware::{self, Next};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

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
    /// How current that store is, as its daemon reported it just before the
    /// question was sent: gitlexd's synced commit, raveld's last mirror time.
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<Value>,
    /// ok | no_store | engine_down | bad_query | error | denied
    pub(crate) status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    /// W3C SPARQL results JSON, as the engine returned it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) result: Option<Value>,
}

impl Answer {
    fn http_status(&self) -> StatusCode {
        match self.status {
            "ok" => StatusCode::OK,
            "no_store" => StatusCode::NOT_FOUND,
            "engine_down" => StatusCode::SERVICE_UNAVAILABLE,
            "bad_query" => StatusCode::BAD_REQUEST,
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

/// Load the directory and find the squaddie the path names, or refuse.
async fn find(engines: &Engines, id: &str) -> Result<(Directory, Squaddie), Response> {
    let dir = Directory::load(engines).await;
    let squaddie = match dir.resolve(id) {
        Ok(a) => a.clone(),
        Err(ResolveError::Malformed) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("{id:?} is not a name. A squaddie is named by its user name, such as m4xx. GET /squad lists them"),
            ))
        }
        Err(ResolveError::Unknown) => {
            return Err(err(StatusCode::NOT_FOUND, format!("nobody is named {id}. A squaddie is named by its user name, such as m4xx, never by a first-commit id. GET /squad lists them")))
        }
        Err(ResolveError::CannotTell(down)) => {
            return Err(err(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("squaddie {id} is not listed by the daemons that answered, and {} did not answer, so it cannot be ruled out", down.join(" and ")),
            ))
        }
        Err(ResolveError::Ambiguous) => {
            return Err(err(StatusCode::CONFLICT, format!("the name {id} matches more than one store; nothing was read")))
        }
    };
    Ok((dir, squaddie))
}

async fn health(State(engines): State<Shared>, Extension(identity): Extension<Arc<Identity>>) -> Json<Value> {
    let dir = Directory::load(&engines).await;
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "identity": identity.status(),
        "squaddies": dir.squad().len(),
        "other_stores": dir.listed().len() - dir.squad().len(),
        "engines": dir.engines,
        "graphs": engines.graphs.status(),
        "access": engines.watch.status(),
    }))
}

/// Who the caller is, as Syrinx sees it, and the stores listed for them.
async fn whoami(State(engines): State<Shared>, Extension(caller): Extension<Caller>) -> Json<Value> {
    let Some(id) = &caller.squaddie else {
        return Json(json!({
            "caller": null,
            "note": "no Authorization header was sent, so the caller is unidentified. A squaddie sends \"Authorization: Bearer <token>\", where the token is what `git lex identity token` prints",
        }));
    };
    let dir = Directory::load(&engines).await;
    let squaddie = dir.resolve(id).ok().cloned();
    // `scope` is what a service's grant says it may do, shown and not enforced.
    Json(json!({ "caller": caller.json(), "scope": caller.scope, "squaddie": squaddie }))
}

async fn squad(State(engines): State<Shared>) -> Json<Value> {
    let dir = Directory::load(&engines).await;
    Json(json!({ "squad": dir.squad(), "engines": dir.engines }))
}

async fn squaddie(State(engines): State<Shared>, Path(id): Path<String>) -> Response {
    match find(&engines, &id).await {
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

async fn sparql_one(
    State(engines): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path((id, engine)): Path<(String, String)>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let Some(engine) = Engine::parse(&engine) else {
        return err(StatusCode::NOT_FOUND, format!("unknown engine {engine:?}: the engines are git-lex, pan, ravel and horae"));
    };
    let query = match query_text(&headers, &body) {
        Ok(q) => q,
        Err(r) => return r,
    };
    let (dir, squaddie) = match find(&engines, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let answer = ask(&engines, &dir, &caller, &squaddie, engine, &query).await;
    // One shape on every route: at the top level `squaddie` is the full record.
    // Inside per-engine answers and sources it stays the short id, as a label.
    let mut body = json!(answer);
    body["squaddie"] = json!(squaddie);
    (answer.http_status(), Json(body)).into_response()
}

/// The stack-wide route (goodlux, 2026-11-20): /{app}/{squad}/{name}/sparql,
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
        return err(StatusCode::NOT_FOUND, format!("no app is called {app:?}. The apps are git-lex, pan, ravel and horae, and the route is /{{app}}/{{squad}}/{{name}}/sparql"));
    };
    // SPARQL 1.1 Protocol: the query is the body, or ?query= on a GET.
    let query = match params.get("query") {
        Some(q) if !q.trim().is_empty() => q.clone(),
        _ => match query_text(&headers, &body) {
            Ok(q) => q,
            Err(r) => return r,
        },
    };
    let (dir, squaddie) = match find(&engines, &name).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    if squaddie.squad.as_deref() != Some(squad.as_str()) {
        return err(StatusCode::NOT_FOUND, format!("{name} is not in a squad called {squad}. GET /squad lists each squaddie with its squad"));
    }
    let answer = ask(&engines, &dir, &caller, &squaddie, engine, &query).await;
    match (&answer.result, answer.status) {
        (Some(v), "ok") => match v.get("ntriples").and_then(Value::as_str) {
            Some(triples) => ([("content-type", "application/n-triples")], triples.to_string()).into_response(),
            None => ([("content-type", "application/sparql-results+json")], v.to_string()).into_response(),
        },
        _ => err(answer.http_status(), answer.error.clone().unwrap_or_else(|| answer.status.to_string())),
    }
}

/// One SPARQL question with SERVICE blocks. See federate.rs.
async fn sparql_federated(
    State(engines): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let query = match query_text(&headers, &body) {
        Ok(q) => q,
        Err(r) => return r,
    };
    let (dir, squaddie) = match find(&engines, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let (status, body) = run_federated(&engines, &caller, dir, &squaddie, query).await;
    // A standard SPARQL client asks for the standard results document and
    // gets exactly that, with nothing wrapped round it (SPARQL 1.1 Protocol).
    let standard = headers.get("accept").and_then(|v| v.to_str().ok()).is_some_and(|a| a.contains("application/sparql-results+json"));
    if standard && status == StatusCode::OK && body["result"].get("head").is_some() {
        return ([("content-type", "application/sparql-results+json")], body["result"].to_string()).into_response();
    }
    (status, Json(body)).into_response()
}

/// Run one SERVICE query for one squaddie and shape the answer.
async fn run_federated(engines: &Shared, caller: &Caller, dir: Directory, squaddie: &Squaddie, query: String) -> (StatusCode, Value) {
    let rt = tokio::runtime::Handle::current();
    let (e2, a2, c2) = (Arc::clone(engines), squaddie.clone(), caller.clone());
    let ran = tokio::task::spawn_blocking(move || federate::run(e2, Arc::new(dir), a2, c2, rt, &query)).await;
    match ran {
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": format!("the query stopped unexpectedly: {e}") })),
        Ok(federate::Outcome::BadQuery(why)) => (StatusCode::BAD_REQUEST, json!({ "error": format!("not a SPARQL query: {why}") })),
        Ok(federate::Outcome::Ran { result, error, sources }) => {
            let no_rows = result.as_ref().map(|r| bindings(&Some(r.clone())).is_empty()).unwrap_or(true);
            let note = (sources.is_empty() && error.is_none() && no_rows).then_some(
                "this query asked no store and found nothing. Outside a SERVICE block Syrinx holds only the stores' descriptions of their named graphs (GRAPH ?store { ... }). To read a store, put that part inside SERVICE <https://repolex.ai/ontology/git-lex/>, <https://repolex.ai/ontology/pan/> or <https://repolex.ai/ontology/ravel/>",
            );
            let status = if error.is_some() { StatusCode::BAD_GATEWAY } else { StatusCode::OK };
            (
                status,
                json!({
                    "caller": caller.json(),
                    "squaddie": squaddie,
                    "status": if error.is_some() { "error" } else { "ok" },
                    "error": error,
                    "note": note,
                    "sources": sources,
                    "result": result,
                }),
            )
        }
    }
}

async fn query_many(
    State(engines): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(queries) = body.get("queries").and_then(Value::as_object).filter(|m| !m.is_empty()) else {
        return err(
            StatusCode::BAD_REQUEST,
            "the body needs \"queries\": an object with one SPARQL text per engine, for example {\"queries\": {\"ravel\": \"SELECT ...\", \"pan\": \"SELECT ...\"}}",
        );
    };
    let mut wanted: BTreeMap<Engine, String> = BTreeMap::new();
    for (name, q) in queries {
        match (Engine::parse(name), q.as_str()) {
            (Some(e), Some(q)) if !q.trim().is_empty() => {
                wanted.insert(e, q.to_string());
            }
            (None, _) => return err(StatusCode::BAD_REQUEST, format!("unknown engine {name:?}: the engines are git-lex, pan and ravel")),
            _ => return err(StatusCode::BAD_REQUEST, format!("the query for {name} must be SPARQL text")),
        }
    }
    let (dir, squaddie) = match find(&engines, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    // One question per engine, so no daemon gets two at once: ask them all
    // together and wait for the slowest, not for the sum.
    let answers = futures_util::future::join_all(wanted.iter().map(|(engine, q)| ask(&engines, &dir, &caller, &squaddie, *engine, q))).await;
    Json(json!({ "caller": caller.json(), "squaddie": squaddie, "answers": answers })).into_response()
}

// ---------------------------------------------------------------------------
// turns-near-images: the first question that needs two engines.
//
// Pan knows when each image arrived. ravel knows when each conversation turn
// happened. Neither daemon can ask the other, so the join happens here: ask
// Pan for the newest images, then ask ravel, once per image, for the turns
// inside the window around that image's time.
//
// The image's time is pan:renderRequestDate, the moment the image was asked
// for (goodlux, 2026-11-13). It is a field a producer writes, not a guess
// made here. An image that does not carry it is not in the answer, and no
// other date stands in for it.
//
// Pan returns its dates as plain text with a UTC offset
// (2026-11-08T01:58:38-08:00). ravel stores xsd:dateTime values in UTC. The
// window is computed here from Pan's text and sent to ravel in UTC.
// ---------------------------------------------------------------------------

/// "The N images most recently asked for", written the plain way from
/// Pan's ontology. Nothing here is shaped around how fast Pan answers; a
/// slow answer is Pan's to fix.
fn pan_newest_images(limit: u32) -> String {
    format!(
        "PREFIX pan: <https://repolex.ai/ontology/pan/> \
SELECT ?image ?requested WHERE {{ ?image a pan:Image ; pan:renderRequestDate ?requested }} \
ORDER BY DESC(?requested) LIMIT {limit}"
    )
}

const MAX_TURNS_PER_IMAGE: usize = 200;

fn ravel_window(lo: DateTime<Utc>, hi: DateTime<Utc>, text_chars: u32) -> String {
    let f = |d: DateTime<Utc>| d.to_rfc3339_opts(SecondsFormat::Secs, true);
    format!(
        "PREFIX r: <https://repolex.ai/ontology/ravel/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> \
SELECT DISTINCT ?turn ?ts ?role (SUBSTR(?text, 1, {text_chars}) AS ?start) WHERE {{ \
GRAPH ?g {{ ?turn r:timestamp ?ts ; r:role ?role . OPTIONAL {{ ?turn r:text ?text }} }} \
FILTER(?ts >= \"{}\"^^xsd:dateTime && ?ts <= \"{}\"^^xsd:dateTime) }} ORDER BY ?ts LIMIT {}",
        f(lo),
        f(hi),
        MAX_TURNS_PER_IMAGE + 1
    )
}

fn bindings(result: &Option<Value>) -> Vec<Map<String, Value>> {
    result
        .as_ref()
        .and_then(|v| v.pointer("/results/bindings"))
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter_map(|r| r.as_object().cloned()).collect())
        .unwrap_or_default()
}

fn cell(row: &Map<String, Value>, var: &str) -> Option<String> {
    row.get(var).and_then(|c| c.get("value")).and_then(Value::as_str).map(str::to_string)
}

fn param<T: std::str::FromStr>(q: &HashMap<String, String>, name: &str, default: T, ok: impl Fn(&T) -> bool, rule: &str) -> Result<T, Response> {
    match q.get(name) {
        None => Ok(default),
        Some(raw) => raw
            .parse::<T>()
            .ok()
            .filter(|v| ok(v))
            .ok_or_else(|| err(StatusCode::BAD_REQUEST, format!("{name}={raw:?} is not valid: {rule}"))),
    }
}

async fn turns_near_images(
    State(engines): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let parsed = (|| {
        Ok::<_, Response>((
            param(&q, "minutes", 5i64, |v| (1..=1440).contains(v), "a whole number of minutes from 1 to 1440")?,
            param(&q, "images", 20u32, |v| (1..=200).contains(v), "how many of the newest images to look at, from 1 to 200")?,
            param(&q, "text_chars", 120u32, |v| *v <= 2000, "how many characters of each turn to return, from 0 to 2000")?,
        ))
    })();
    let (minutes, images, text_chars) = match parsed {
        Ok(p) => p,
        Err(r) => return r,
    };
    let (dir, squaddie) = match find(&engines, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let dir = Arc::new(dir);

    let pan = ask(&engines, &dir, &caller, &squaddie, Engine::Pan, &pan_newest_images(images)).await;
    let image_rows = bindings(&pan.result);

    // One ravel question per distinct image time (images often arrive in
    // batches that share one), at most eight in flight.
    let mut times: Vec<Option<String>> = Vec::new();
    for row in &image_rows {
        let created = cell(row, "requested");
        if !times.contains(&created) {
            times.push(created);
        }
    }
    let gate = Arc::new(Semaphore::new(8));
    let mut jobs: JoinSet<(usize, Option<Answer>, Option<String>)> = JoinSet::new();
    for (i, created) in times.iter().cloned().enumerate() {
        let (engines, dir, squaddie, caller, gate) = (engines.clone(), dir.clone(), squaddie.clone(), caller.clone(), gate.clone());
        jobs.spawn(async move {
            let when = match created.as_deref().map(DateTime::parse_from_rfc3339) {
                Some(Ok(d)) => d.with_timezone(&Utc),
                _ => return (i, None, Some(format!("Pan's renderRequestDate {created:?} is not a date with a UTC offset, so no window could be computed"))),
            };
            let span = Duration::minutes(minutes);
            let _permit = gate.acquire().await;
            let a = ask(&engines, &dir, &caller, &squaddie, Engine::Ravel, &ravel_window(when - span, when + span, text_chars)).await;
            (i, Some(a), None)
        });
    }
    let mut per_time: Vec<(Option<Answer>, Option<String>)> = times.iter().map(|_| (None, None)).collect();
    while let Some(done) = jobs.join_next().await {
        match done {
            Ok((i, a, problem)) => per_time[i] = (a, problem),
            Err(e) => tracing::error!("a ravel lookup task failed: {e}"),
        }
    }
    let per_image: Vec<(Option<Answer>, Option<String>)> = image_rows
        .iter()
        .map(|row| {
            let created = cell(row, "requested");
            times.iter().position(|t| *t == created).map(|i| per_time[i].clone()).unwrap_or((None, None))
        })
        .collect();

    // ravel's status for the whole request: the first failure, if any.
    let mut ravel_status = json!({
        "squaddie": squaddie.shown(), "engine": Engine::Ravel, "status": "ok", "error": null
    });
    if image_rows.is_empty() && !squaddie.stores.contains_key(&Engine::Ravel) {
        ravel_status = ask(&engines, &dir, &caller, &squaddie, Engine::Ravel, "ASK {}").await.summary();
    }

    let mut out_images = Vec::new();
    for (row, (answer, problem)) in image_rows.iter().zip(per_image) {
        let mut image = json!({
            "squaddie": squaddie.shown(),
            "engine": Engine::Pan,
            "image": cell(row, "image"),
            "render_requested": cell(row, "requested"),
        });
        match answer {
            Some(a) if a.status == "ok" => {
                let rows = bindings(&a.result);
                let more = rows.len() > MAX_TURNS_PER_IMAGE;
                let turns: Vec<Value> = rows
                    .iter()
                    .take(MAX_TURNS_PER_IMAGE)
                    .map(|t| {
                        json!({
                            "squaddie": a.squaddie, "engine": Engine::Ravel,
                            "turn": cell(t, "turn"), "timestamp": cell(t, "ts"),
                            "role": cell(t, "role"), "text": cell(t, "start"),
                        })
                    })
                    .collect();
                image["turn_count"] = json!(turns.len());
                image["more_turns_not_shown"] = json!(more);
                image["turns"] = json!(turns);
            }
            Some(a) => {
                image["turns"] = Value::Null;
                if ravel_status["status"] == "ok" {
                    ravel_status = a.summary();
                }
            }
            None => {
                image["turns"] = Value::Null;
                image["problem"] = json!(problem);
            }
        }
        out_images.push(image);
    }

    Json(json!({
        "question": "turns-near-images",
        "caller": caller.json(),
        "squaddie": squaddie,
        "minutes": minutes,
        "note": "render_requested is pan:renderRequestDate. Images that do not carry it are not listed",
        "sources": [pan.summary(), ravel_status],
        "images": out_images,
    }))
    .into_response()
}

/// The routes below, described in OpenAPI 3.1 so any standard client or
/// viewer can read them. Hand-written in `openapi.json`; a test holds it to
/// the router.
const OPENAPI: &str = include_str!("openapi.json");

async fn openapi() -> Response {
    ([(axum::http::header::CONTENT_TYPE, "application/json")], OPENAPI).into_response()
}

// ---------------------------------------------------------------------------
// /me: the caller's own stores. The squaddie is the one the token proved, so
// the request names no id at all. Each route is the /squad/{name} route of
// the same name, with the id taken from the caller.
// ---------------------------------------------------------------------------

/// The caller's own id, or the 401 that asks for a token (RFC 6750: a
/// request with no credentials gets the bare challenge).
fn me(caller: &Caller) -> Result<String, Response> {
    caller.squaddie.clone().ok_or_else(|| {
        let mut r = err(
            StatusCode::UNAUTHORIZED,
            "/me means the caller's own stores, and this request did not say who is calling. Send \"Authorization: Bearer <token>\" (the token `git lex identity token` prints), or name the squaddie: /squad/{name}/...",
        );
        r.headers_mut().insert("www-authenticate", axum::http::HeaderValue::from_static("Bearer"));
        r
    })
}

async fn me_sparql_one(s: State<Shared>, Extension(caller): Extension<Caller>, Path(engine): Path<String>, headers: HeaderMap, body: String) -> Response {
    match me(&caller) {
        Ok(id) => sparql_one(s, Extension(caller), Path((id, engine)), headers, body).await,
        Err(r) => r,
    }
}

async fn me_sparql_federated(s: State<Shared>, Extension(caller): Extension<Caller>, headers: HeaderMap, body: String) -> Response {
    match me(&caller) {
        Ok(id) => sparql_federated(s, Extension(caller), Path(id), headers, body).await,
        Err(r) => r,
    }
}

async fn me_query_many(s: State<Shared>, Extension(caller): Extension<Caller>, body: Json<Value>) -> Response {
    match me(&caller) {
        Ok(id) => query_many(s, Extension(caller), Path(id), body).await,
        Err(r) => r,
    }
}

async fn me_turns_near_images(s: State<Shared>, Extension(caller): Extension<Caller>, q: Query<HashMap<String, String>>) -> Response {
    match me(&caller) {
        Ok(id) => turns_near_images(s, Extension(caller), Path(id), q).await,
        Err(r) => r,
    }
}

async fn needs_squaddie() -> Response {
    err(
        StatusCode::BAD_REQUEST,
        "this request names no squaddie, and Syrinx has no default squaddie. Ask about your own stores with /me/query or /me/sparql and a token, or put a squaddie's name in the path: /squad/{name}/query. GET /squad lists them",
    )
}

async fn not_found() -> Response {
    err(StatusCode::NOT_FOUND, "no such route. GET /health, GET /openapi.json, GET /whoami, the same four question routes under /me, GET /squad, GET /squad/{name}, POST /squad/{name}/{engine}/sparql, POST /squad/{name}/query, POST /squad/{name}/sparql, GET /squad/{name}/turns-near-images, and POST /{app}/{squad}/{name}/sparql, the same path each daemon answers on its own port")
}

/// Every route that answers a question, with its method. The OpenAPI
/// description must list exactly these.
const ROUTES: [(&str, &str); 15] = [
    ("get", "/health"),
    ("get", "/openapi.json"),
    ("get", "/whoami"),
    ("get", "/squad"),
    ("get", "/squad/{name}"),
    ("post", "/squad/{name}/query"),
    ("post", "/squad/{name}/sparql"),
    ("get", "/squad/{name}/turns-near-images"),
    ("post", "/squad/{name}/{engine}/sparql"),
    ("post", "/me/query"),
    ("post", "/me/sparql"),
    ("get", "/me/turns-near-images"),
    ("post", "/me/{engine}/sparql"),
    ("post", "/{app}/{squad}/{name}/sparql"),
    ("get", "/{app}/{squad}/{name}/sparql"),
];

/// Decides who is asking, once, for every route. No header: unidentified,
/// and the request goes on. A header that fails the check: 401 (RFC 6750).
async fn gate(Extension(identity): Extension<Arc<Identity>>, mut req: Request, next: Next) -> Response {
    let header = req.headers().get("authorization").map(|v| v.to_str().unwrap_or("").to_string());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    match identity.caller(header.as_deref(), now) {
        Ok(caller) => {
            // A service's grant carries scope words. They are read and kept
            // on the caller, and NOT enforced: goodlux, 2026-11-18, leave
            // scope checking out until the words are reviewed. When it comes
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

pub fn router(engines: Engines, identity: Identity) -> Router {
    Router::new()
        .route(ROUTES[0].1, get(health))
        .route(ROUTES[1].1, get(openapi))
        .route(ROUTES[2].1, get(whoami))
        .route(ROUTES[3].1, get(squad))
        .route(ROUTES[4].1, get(squaddie))
        .route(ROUTES[5].1, post(query_many))
        .route(ROUTES[6].1, post(sparql_federated))
        .route(ROUTES[7].1, get(turns_near_images))
        .route(ROUTES[8].1, post(sparql_one))
        .route(ROUTES[9].1, post(me_query_many))
        .route(ROUTES[10].1, post(me_sparql_federated))
        .route(ROUTES[11].1, get(me_turns_near_images))
        .route(ROUTES[12].1, post(me_sparql_one))
        .route(ROUTES[13].1, post(pass_through).get(pass_through))
        .route("/query", post(needs_squaddie).get(needs_squaddie))
        .route("/sparql", post(needs_squaddie).get(needs_squaddie))
        .fallback(not_found)
        .with_state(Arc::new(engines))
        .layer(middleware::from_fn(gate))
        .layer(Extension(Arc::new(identity)))
}

pub async fn serve(bind: &str, port: u16, engines: Engines, identity: Identity, graphs_from: Vec<String>) -> anyhow::Result<()> {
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
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(
        "syrinx listening on http://{addr}; gitlexd {}, pand {}, raveld {}, horaed {}",
        engines.base(Engine::GitLex),
        engines.base(Engine::Pan),
        engines.base(Engine::Ravel),
        engines.base(Engine::Horae)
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
    fn the_window_is_sent_to_ravel_in_utc() {
        let d = DateTime::parse_from_rfc3339("2026-11-06T07:23:16-08:00").unwrap().with_timezone(&Utc);
        let q = ravel_window(d - Duration::minutes(5), d + Duration::minutes(5), 70);
        assert!(q.contains("\"2026-11-06T15:18:16Z\"^^xsd:dateTime"), "{q}");
        assert!(q.contains("\"2026-11-06T15:28:16Z\"^^xsd:dateTime"), "{q}");
    }
}
