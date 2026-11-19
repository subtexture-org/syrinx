//! Syrinx's HTTP surface. Every route is a read.
//!
//!   GET  /health                           Syrinx, and whether each daemon answers
//!   GET  /openapi.json                     this surface, described in OpenAPI 3.1
//!   GET  /whoami                           who the caller is, as Syrinx sees it
//!   ...  /me/...                           the four question routes below, for the caller's own stores
//!   GET  /agents                           every agent, and which engines hold a store for it
//!   GET  /agents/{id}                      one agent
//!   POST /agents/{id}/{engine}/sparql      one SPARQL question to one of that agent's stores
//!   POST /agents/{id}/query                one SPARQL question per engine, answered together
//!   POST /agents/{id}/sparql               one SPARQL question with SERVICE blocks, joined here
//!   GET  /agents/{id}/turns-near-images    a question that needs two engines: Pan's images,
//!                                          and ravel's turns within N minutes of each
//!
//! Rules this file holds to:
//!   - A request names its agent in the path. No route works without one,
//!     and there is no default agent.
//!   - Every answer says which agent, which engine and which store it came
//!     from. Two agents' data never share an answer.
//!   - An engine that is down, or has no store for the agent, is reported in
//!     the answer. It does not fail the engines that did answer.
//!   - Every read of a store goes through `ask`, and `ask` calls
//!     `access::allow` first.
//!   - Who is asking is decided once, in `gate`, from the Authorization
//!     header (see access.rs). Every answer names its caller, or says null.

use crate::access::{self, Caller, Identity};
use crate::directory::{Agent, Directory, ResolveError};
use crate::engines::{Engine, EngineError, Engines};
use crate::federate;
use crate::saved;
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

/// One engine's answer about one agent.
#[derive(Clone, Serialize)]
pub(crate) struct Answer {
    /// Who asked: `{"agent": "<full id>"}` when a token proved it, else null.
    caller: Value,
    pub(crate) agent: String,
    pub(crate) engine: Engine,
    /// The store id as that engine spells it; null when the engine has none for this agent.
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
        json!({ "caller": self.caller, "agent": self.agent, "engine": self.engine, "store": self.store, "as_of": self.as_of, "status": self.status, "error": self.error })
    }
}

/// The only way Syrinx reads an agent's store.
pub(crate) async fn ask(engines: &Engines, dir: &Directory, caller: &Caller, agent: &Agent, engine: Engine, query: &str) -> Answer {
    let mut a = Answer {
        caller: caller.json(),
        agent: agent.id.clone(),
        engine,
        store: agent.stores.get(&engine).cloned(),
        as_of: agent.as_of.get(&engine).cloned(),
        status: "ok",
        error: None,
        result: None,
    };
    if let Err(why) = access::allow(caller, agent, engine) {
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
                a.error = Some(format!("{} has no store for agent {}", engine.daemon(), agent.id));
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

/// Load the directory and find the agent the path names, or refuse.
async fn find(engines: &Engines, id: &str) -> Result<(Directory, Agent), Response> {
    let dir = Directory::load(engines).await;
    let agent = match dir.resolve(id) {
        Ok(a) => a.clone(),
        Err(ResolveError::Malformed) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("malformed agent id {id:?}: expected 6 to 40 hex characters, the start of the agent's first-commit id"),
            ))
        }
        Err(ResolveError::Unknown) => {
            return Err(err(StatusCode::NOT_FOUND, format!("unknown agent {id}: no daemon lists it. GET /agents shows the ones that are known")))
        }
        Err(ResolveError::CannotTell(down)) => {
            return Err(err(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("agent {id} is not listed by the daemons that answered, and {} did not answer, so it cannot be ruled out", down.join(" and ")),
            ))
        }
        Err(ResolveError::Ambiguous) => {
            return Err(err(StatusCode::CONFLICT, format!("agent id {id} matches more than one agent; nothing was read")))
        }
    };
    Ok((dir, agent))
}

async fn health(State(engines): State<Shared>, Extension(identity): Extension<Arc<Identity>>) -> Json<Value> {
    let dir = Directory::load(&engines).await;
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "identity": identity.status(),
        "agents": dir.listed().len(),
        "engines": dir.engines,
    }))
}

/// Who the caller is, as Syrinx sees it, and the stores listed for them.
async fn whoami(State(engines): State<Shared>, Extension(caller): Extension<Caller>) -> Json<Value> {
    let Some(id) = &caller.agent else {
        return Json(json!({
            "caller": null,
            "note": "no Authorization header was sent, so the caller is unidentified. An agent sends \"Authorization: Bearer <token>\", where the token is what `git lex identity token` prints",
        }));
    };
    let dir = Directory::load(&engines).await;
    let agent = dir.resolve(id).ok().cloned();
    // `scope` is what a service's grant says it may do, shown and not enforced.
    Json(json!({ "caller": caller.json(), "scope": caller.scope, "agent": agent }))
}

async fn agents(State(engines): State<Shared>) -> Json<Value> {
    let dir = Directory::load(&engines).await;
    Json(json!({ "agents": dir.listed(), "engines": dir.engines }))
}

async fn agent(State(engines): State<Shared>, Path(id): Path<String>) -> Response {
    match find(&engines, &id).await {
        Ok((dir, agent)) => Json(json!({ "agent": agent, "engines": dir.engines })).into_response(),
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
        return err(StatusCode::NOT_FOUND, format!("unknown engine {engine:?}: the engines are git-lex, pan and ravel"));
    };
    let query = match query_text(&headers, &body) {
        Ok(q) => q,
        Err(r) => return r,
    };
    let (dir, agent) = match find(&engines, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let answer = ask(&engines, &dir, &caller, &agent, engine, &query).await;
    // One shape on every route: at the top level `agent` is the full record.
    // Inside per-engine answers and sources it stays the short id, as a label.
    let mut body = json!(answer);
    body["agent"] = json!(agent);
    (answer.http_status(), Json(body)).into_response()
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
    let (dir, agent) = match find(&engines, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let (status, body) = run_federated(&engines, &caller, dir, &agent, query).await;
    (status, Json(body)).into_response()
}

/// Run one SERVICE query for one agent and shape the answer.
async fn run_federated(engines: &Shared, caller: &Caller, dir: Directory, agent: &Agent, query: String) -> (StatusCode, Value) {
    let rt = tokio::runtime::Handle::current();
    let (e2, a2, c2) = (Arc::clone(engines), agent.clone(), caller.clone());
    let ran = tokio::task::spawn_blocking(move || federate::run(e2, Arc::new(dir), a2, c2, rt, &query)).await;
    match ran {
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": format!("the query stopped unexpectedly: {e}") })),
        Ok(federate::Outcome::BadQuery(why)) => (StatusCode::BAD_REQUEST, json!({ "error": format!("not a SPARQL query: {why}") })),
        Ok(federate::Outcome::Ran { result, error, sources }) => {
            let note = (sources.is_empty() && error.is_none()).then_some(
                "this query has no SERVICE block, so it read nothing. Syrinx holds no data: put each part inside SERVICE <https://repolex.ai/ontology/git-lex/>, <https://repolex.ai/ontology/pan/> or <https://repolex.ai/ontology/ravel/>",
            );
            let status = if error.is_some() { StatusCode::BAD_GATEWAY } else { StatusCode::OK };
            (
                status,
                json!({
                    "caller": caller.json(),
                    "agent": agent,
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

// ---------------------------------------------------------------------------
// Saved queries: documents in the agent's git-lex repo, run by name. See
// saved.rs.
// ---------------------------------------------------------------------------

/// Read an agent's saved queries from its git-lex store. `Err` is the
/// response to send when the store could not be asked.
async fn saved_queries(engines: &Shared, dir: &Directory, caller: &Caller, agent: &Agent, kit: Option<&str>, name: Option<&str>) -> Result<Vec<saved::Saved>, Response> {
    let answer = ask(engines, dir, caller, agent, Engine::GitLex, &saved::lookup(kit, name)).await;
    match (&answer.result, answer.status) {
        (Some(result), "ok") => Ok(saved::gather(result)),
        _ => {
            let mut body = json!(answer);
            body["agent"] = json!(agent);
            body["note"] = json!("saved queries are read from the agent's git-lex store, which did not answer this");
            Err((answer.http_status(), Json(body)).into_response())
        }
    }
}

/// The saved queries an agent has, with what each one takes.
async fn queries_list(State(engines): State<Shared>, Extension(caller): Extension<Caller>, Path(id): Path<String>) -> Response {
    let (dir, agent) = match find(&engines, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    match saved_queries(&engines, &dir, &caller, &agent, None, None).await {
        Ok(list) => Json(json!({ "caller": caller.json(), "agent": agent, "queries": list.iter().map(saved::Saved::json).collect::<Vec<_>>() })).into_response(),
        Err(r) => r,
    }
}

/// The parameters a request gives: JSON `{"parameters": {"name": "value"}}`.
/// An empty body gives none. A number or true/false is read as its text.
fn given_parameters(body: &str) -> Result<Vec<(String, String)>, Response> {
    if body.trim().is_empty() {
        return Ok(Vec::new());
    }
    let wrong = || err(StatusCode::BAD_REQUEST, "the body, when there is one, is JSON: {\"parameters\": {\"name\": \"value\"}}");
    let v: Value = serde_json::from_str(body).map_err(|_| wrong())?;
    let Some(map) = v.get("parameters").map(|p| p.as_object().ok_or_else(wrong)).transpose()? else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for (name, value) in map {
        let text = match value {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => return Err(err(StatusCode::BAD_REQUEST, format!("the parameter '{name}' must be text, a number, or true or false"))),
        };
        out.push((name.clone(), text));
    }
    Ok(out)
}

async fn query_run(engines: Shared, caller: Caller, id: String, kit: Option<String>, name: String, body: String) -> Response {
    if !saved::is_name(&name) || kit.as_deref().is_some_and(|k| !saved::is_name(k)) {
        return err(StatusCode::BAD_REQUEST, "a saved query is named <name> or <kit>/<name>, in letters, digits, dashes and underscores");
    }
    let given = match given_parameters(&body) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let (dir, agent) = match find(&engines, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let found = match saved_queries(&engines, &dir, &caller, &agent, kit.as_deref(), Some(&name)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let asked = match &kit {
        Some(k) => format!("{k}/{name}"),
        None => name.clone(),
    };
    let query = match found.as_slice() {
        [one] => one,
        [] => return err(StatusCode::NOT_FOUND, format!("{} has no saved query named {asked:?}. GET /agents/{}/queries lists the ones it has", agent.name.as_deref().unwrap_or(&agent.id), agent.id)),
        many => {
            let names: Vec<&str> = many.iter().map(|s| s.name.as_str()).collect();
            return err(StatusCode::CONFLICT, format!("more than one saved query is named {asked:?}: {}. Ask for it with its kit, as <kit>/<name>", names.join(", ")));
        }
    };
    let describe = |sent: Option<&str>| {
        let mut q = query.json();
        q["given"] = json!(given.iter().cloned().collect::<BTreeMap<String, String>>());
        q["sent"] = json!(sent);
        q
    };
    // A short address given as a value is read against the root of the store
    // being asked. A store whose daemon gives no root is on the plain one.
    let base = agent.root().unwrap_or(saved::ADDRESS_ROOT).to_string();
    let bound = saved::declarations(&query.parameters, &base).and_then(|declared| saved::bind(&query.sparql, &declared, &given, &base));
    let bound = match bound {
        Ok(b) => b,
        Err(why) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": why, "caller": caller.json(), "agent": agent, "query": describe(None) }))).into_response(),
    };
    let across = match saved::has_service(&bound) {
        Ok(a) => a,
        Err(why) => return err(StatusCode::BAD_REQUEST, why),
    };
    if across {
        // It names its stores itself: run it across them.
        let (status, mut body) = run_federated(&engines, &caller, dir, &agent, bound.clone()).await;
        body["query"] = describe(Some(&bound));
        return (status, Json(body)).into_response();
    }
    // It names no store: it is a question for the git-lex store it was saved in.
    let answer = ask(&engines, &dir, &caller, &agent, Engine::GitLex, &bound).await;
    let mut body = json!(answer);
    body["agent"] = json!(agent);
    body["query"] = describe(Some(&bound));
    (answer.http_status(), Json(body)).into_response()
}

async fn query_run_named(State(engines): State<Shared>, Extension(caller): Extension<Caller>, Path((id, name)): Path<(String, String)>, body: String) -> Response {
    query_run(engines, caller, id, None, name, body).await
}

async fn query_run_in_kit(State(engines): State<Shared>, Extension(caller): Extension<Caller>, Path((id, kit, name)): Path<(String, String, String)>, body: String) -> Response {
    query_run(engines, caller, id, Some(kit), name, body).await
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
    let (dir, agent) = match find(&engines, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    // One question per engine, so no daemon gets two at once: ask them all
    // together and wait for the slowest, not for the sum.
    let answers = futures_util::future::join_all(wanted.iter().map(|(engine, q)| ask(&engines, &dir, &caller, &agent, *engine, q))).await;
    Json(json!({ "caller": caller.json(), "agent": agent, "answers": answers })).into_response()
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
    let (dir, agent) = match find(&engines, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let dir = Arc::new(dir);

    let pan = ask(&engines, &dir, &caller, &agent, Engine::Pan, &pan_newest_images(images)).await;
    let pan_store = pan.store.clone();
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
        let (engines, dir, agent, caller, gate) = (engines.clone(), dir.clone(), agent.clone(), caller.clone(), gate.clone());
        jobs.spawn(async move {
            let when = match created.as_deref().map(DateTime::parse_from_rfc3339) {
                Some(Ok(d)) => d.with_timezone(&Utc),
                _ => return (i, None, Some(format!("Pan's renderRequestDate {created:?} is not a date with a UTC offset, so no window could be computed"))),
            };
            let span = Duration::minutes(minutes);
            let _permit = gate.acquire().await;
            let a = ask(&engines, &dir, &caller, &agent, Engine::Ravel, &ravel_window(when - span, when + span, text_chars)).await;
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
        "agent": agent.id, "engine": Engine::Ravel, "store": agent.stores.get(&Engine::Ravel), "status": "ok", "error": null
    });
    if image_rows.is_empty() && !agent.stores.contains_key(&Engine::Ravel) {
        ravel_status = ask(&engines, &dir, &caller, &agent, Engine::Ravel, "ASK {}").await.summary();
    }

    let mut out_images = Vec::new();
    for (row, (answer, problem)) in image_rows.iter().zip(per_image) {
        let mut image = json!({
            "agent": agent.id,
            "engine": Engine::Pan,
            "store": pan_store,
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
                            "agent": a.agent, "engine": Engine::Ravel, "store": a.store,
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
        "agent": agent,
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
// /me: the caller's own stores. The agent is the one the token proved, so
// the request names no id at all. Each route is the /agents/{id} route of
// the same name, with the id taken from the caller.
// ---------------------------------------------------------------------------

/// The caller's own id, or the 401 that asks for a token (RFC 6750: a
/// request with no credentials gets the bare challenge).
fn me(caller: &Caller) -> Result<String, Response> {
    caller.agent.clone().ok_or_else(|| {
        let mut r = err(
            StatusCode::UNAUTHORIZED,
            "/me means the caller's own stores, and this request did not say who is calling. Send \"Authorization: Bearer <token>\" (the token `git lex identity token` prints), or name the agent: /agents/{id}/...",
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

async fn me_queries_list(s: State<Shared>, Extension(caller): Extension<Caller>) -> Response {
    match me(&caller) {
        Ok(id) => queries_list(s, Extension(caller), Path(id)).await,
        Err(r) => r,
    }
}

async fn me_query_run_named(State(engines): State<Shared>, Extension(caller): Extension<Caller>, Path(name): Path<String>, body: String) -> Response {
    match me(&caller) {
        Ok(id) => query_run(engines, caller, id, None, name, body).await,
        Err(r) => r,
    }
}

async fn me_query_run_in_kit(State(engines): State<Shared>, Extension(caller): Extension<Caller>, Path((kit, name)): Path<(String, String)>, body: String) -> Response {
    match me(&caller) {
        Ok(id) => query_run(engines, caller, id, Some(kit), name, body).await,
        Err(r) => r,
    }
}

async fn me_turns_near_images(s: State<Shared>, Extension(caller): Extension<Caller>, q: Query<HashMap<String, String>>) -> Response {
    match me(&caller) {
        Ok(id) => turns_near_images(s, Extension(caller), Path(id), q).await,
        Err(r) => r,
    }
}

async fn needs_agent() -> Response {
    err(
        StatusCode::BAD_REQUEST,
        "this request names no agent, and Syrinx has no default agent. Ask about your own stores with /me/query or /me/sparql and a token, or put an agent's id in the path: /agents/{id}/query. GET /agents lists them",
    )
}

async fn not_found() -> Response {
    err(StatusCode::NOT_FOUND, "no such route. GET /health, GET /openapi.json, GET /whoami, the same four question routes under /me, GET /agents, GET /agents/{id}, POST /agents/{id}/{engine}/sparql, POST /agents/{id}/query, POST /agents/{id}/sparql, GET /agents/{id}/turns-near-images")
}

/// Every route that answers a question, with its method. The OpenAPI
/// description must list exactly these.
const ROUTES: [(&str, &str); 19] = [
    ("get", "/health"),
    ("get", "/openapi.json"),
    ("get", "/whoami"),
    ("get", "/agents"),
    ("get", "/agents/{id}"),
    ("post", "/agents/{id}/query"),
    ("post", "/agents/{id}/sparql"),
    ("get", "/agents/{id}/turns-near-images"),
    ("post", "/agents/{id}/{engine}/sparql"),
    ("post", "/me/query"),
    ("post", "/me/sparql"),
    ("get", "/me/turns-near-images"),
    ("post", "/me/{engine}/sparql"),
    ("get", "/agents/{id}/queries"),
    ("post", "/agents/{id}/queries/{name}"),
    ("post", "/agents/{id}/queries/{kit}/{name}"),
    ("get", "/me/queries"),
    ("post", "/me/queries/{name}"),
    ("post", "/me/queries/{kit}/{name}"),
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
            let challenge = format!("Bearer error=\"invalid_token\", error_description=\"{}\"", why.replace(['"', '\\'], "'"));
            if let Ok(v) = challenge.parse() {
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
        .route(ROUTES[3].1, get(agents))
        .route(ROUTES[4].1, get(agent))
        .route(ROUTES[5].1, post(query_many))
        .route(ROUTES[6].1, post(sparql_federated))
        .route(ROUTES[7].1, get(turns_near_images))
        .route(ROUTES[8].1, post(sparql_one))
        .route(ROUTES[9].1, post(me_query_many))
        .route(ROUTES[10].1, post(me_sparql_federated))
        .route(ROUTES[11].1, get(me_turns_near_images))
        .route(ROUTES[12].1, post(me_sparql_one))
        .route(ROUTES[13].1, get(queries_list))
        .route(ROUTES[14].1, post(query_run_named))
        .route(ROUTES[15].1, post(query_run_in_kit))
        .route(ROUTES[16].1, get(me_queries_list))
        .route(ROUTES[17].1, post(me_query_run_named))
        .route(ROUTES[18].1, post(me_query_run_in_kit))
        .route("/query", post(needs_agent).get(needs_agent))
        .route("/sparql", post(needs_agent).get(needs_agent))
        .fallback(not_found)
        .with_state(Arc::new(engines))
        .layer(middleware::from_fn(gate))
        .layer(Extension(Arc::new(identity)))
}

pub async fn serve(bind: &str, port: u16, engines: Engines, identity: Identity) -> anyhow::Result<()> {
    let addr = format!("{bind}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(
        "syrinx listening on http://{addr}; gitlexd {}, pand {}, raveld {}",
        engines.base(Engine::GitLex),
        engines.base(Engine::Pan),
        engines.base(Engine::Ravel)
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
