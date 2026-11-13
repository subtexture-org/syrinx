//! One SPARQL question across an agent's stores, the standard way.
//!
//! SPARQL 1.1 Federated Query lets one query name other endpoints with
//! `SERVICE <iri> { ... }`. Syrinx evaluates the caller's query with
//! oxigraph's evaluator (the `spareval` crate) over an EMPTY dataset, so
//! Syrinx still holds no data, and answers each SERVICE block by sending it
//! to one of the agent's stores:
//!
//!   SERVICE <syrinx:git-lex> { ... }   the agent's git-lex store, on gitlexd
//!   SERVICE <syrinx:pan>     { ... }   the agent's Pan store, on pand
//!   SERVICE <syrinx:ravel>   { ... }   the agent's ravel store, on raveld
//!
//! The agent is the one in the request path. A SERVICE block cannot name
//! another agent, and any other IRI is refused: Syrinx never sends a query
//! to an address the query supplies.
//!
//! What the evaluator does and does not do (read from spareval 0.2.8):
//!   - It sends each SERVICE block as written. It does not push the values
//!     already found into the block, so a block has to bound itself (a date
//!     FILTER, a LIMIT in a subquery, a VALUES list).
//!   - It may evaluate the same block once per row from the other side of a
//!     join. Identical blocks are asked once per request and reused here.
//!
//! These IRIs are provisional (2026-11-13); the scheme is not ruled on.

use crate::access::Caller;
use crate::directory::{Agent, Directory};
use crate::engines::{Engine, Engines};
use crate::serve::ask;
use oxrdf::{Dataset, NamedNode, Variable};
use serde_json::{json, Value};
use sparesults::{QueryResultsFormat, QueryResultsParser, QueryResultsSerializer, QuerySolution, SliceQueryResultsParserOutput};
use spareval::{DefaultServiceHandler, QueryEvaluator, QueryResults, QuerySolutionIter};
use spargebra::algebra::GraphPattern;
use spargebra::{Query, SparqlParser};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub const SCHEME: &str = "syrinx:";

/// Which engine a SERVICE IRI names. Two spellings are accepted while the
/// name is undecided: `syrinx:pan`, and the engine's ontology namespace
/// (`https://repolex.ai/ontology/pan/`), which is what git-lex's own SERVICE
/// handler used in September 2026 (git-lex 220af97) and lets a query that
/// declares `PREFIX pan:` write `SERVICE pan: { ... }`.
pub fn engine_for(iri: &str) -> Option<Engine> {
    let name = iri
        .strip_prefix(SCHEME)
        .or_else(|| iri.strip_prefix("https://repolex.ai/ontology/").and_then(|rest| rest.strip_suffix('/')))?;
    Engine::parse(name)
}

/// Why a SERVICE block could not be answered. The text reaches the caller.
#[derive(Debug)]
pub struct ServiceError(String);

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ServiceError {}

type Rows = Arc<(Arc<[Variable]>, Vec<QuerySolution>)>;

/// One SERVICE block that was sent to a daemon, for the answer's `sources`.
struct Call {
    engine: Engine,
    summary: Value,
    rows: usize,
    ms: u128,
    reused: u32,
    query: String,
}

struct Handler {
    engines: Arc<Engines>,
    dir: Arc<Directory>,
    agent: Agent,
    caller: Caller,
    rt: tokio::runtime::Handle,
    cache: Mutex<HashMap<(Engine, String), Result<Rows, String>>>,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl DefaultServiceHandler for Handler {
    type Error = ServiceError;

    fn handle(
        &self,
        service_name: &NamedNode,
        pattern: &GraphPattern,
        base_iri: Option<&oxiri::Iri<String>>,
    ) -> Result<QuerySolutionIter<'static>, ServiceError> {
        let engine = engine_for(service_name.as_str()).ok_or_else(|| {
            ServiceError(format!(
                "SERVICE <{}> is refused. Syrinx answers only SERVICE <syrinx:git-lex>, <syrinx:pan> and <syrinx:ravel>, for the agent in the request path, and never sends a query to any other address",
                service_name.as_str()
            ))
        })?;
        let text = Query::Select { dataset: None, pattern: pattern.clone(), base_iri: base_iri.cloned() }.to_string();
        let key = (engine, text.clone());

        if let Some(hit) = self.cache.lock().unwrap().get(&key).cloned() {
            if let Some(c) = self.calls.lock().unwrap().iter_mut().find(|c| c.engine == engine && c.query == text) {
                c.reused += 1;
            }
            return hit.map(iter_of).map_err(ServiceError);
        }

        let started = Instant::now();
        let answer = self.rt.block_on(ask(&self.engines, &self.dir, &self.caller, &self.agent, engine, &text));
        let ms = started.elapsed().as_millis();
        let outcome: Result<Rows, String> = match (&answer.result, answer.status) {
            (Some(v), "ok") => parse(v).map_err(|e| format!("{} answered in a shape that is not SPARQL results: {e}", engine.daemon())),
            _ => Err(format!(
                "SERVICE <{SCHEME}{}>: {}: {}",
                engine.name(),
                answer.status,
                answer.error.clone().unwrap_or_default()
            )),
        };
        self.calls.lock().unwrap().push(Call {
            engine,
            summary: answer.summary(),
            rows: outcome.as_ref().map(|r| r.1.len()).unwrap_or(0),
            ms,
            reused: 0,
            query: text,
        });
        self.cache.lock().unwrap().insert(key, outcome.clone());
        outcome.map(iter_of).map_err(ServiceError)
    }
}

fn iter_of(rows: Rows) -> QuerySolutionIter<'static> {
    let vars = Arc::clone(&rows.0);
    let n = rows.1.len();
    QuerySolutionIter::new(Arc::clone(&vars), (0..n).map(move |i| Ok(QuerySolution::from((Arc::clone(&vars), rows.1[i].values().to_vec())))))
}

fn parse(v: &Value) -> Result<Rows, String> {
    let bytes = serde_json::to_vec(v).map_err(|e| e.to_string())?;
    match QueryResultsParser::from_format(QueryResultsFormat::Json).for_slice(&bytes).map_err(|e| e.to_string())? {
        SliceQueryResultsParserOutput::Solutions(p) => {
            let vars: Arc<[Variable]> = p.variables().into();
            let rows = p.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
            Ok(Arc::new((vars, rows)))
        }
        SliceQueryResultsParserOutput::Boolean(_) => Err("a yes/no answer where rows were expected".into()),
    }
}

pub enum Outcome {
    /// The query text is not a SPARQL query.
    BadQuery(String),
    /// The query ran; `result` is null when evaluation failed and `error` says why.
    Ran { result: Option<Value>, error: Option<String>, sources: Vec<Value> },
}

/// Evaluate one federated query for one agent. Blocking: call it from
/// `tokio::task::spawn_blocking`.
pub fn run(engines: Arc<Engines>, dir: Arc<Directory>, agent: Agent, caller: Caller, rt: tokio::runtime::Handle, query: &str) -> Outcome {
    let parsed = match SparqlParser::new().parse_query(query) {
        Ok(q) => q,
        Err(e) => return Outcome::BadQuery(e.to_string()),
    };
    let calls = Arc::new(Mutex::new(Vec::new()));
    let handler = Handler { engines, dir, agent, caller, rt, cache: Mutex::new(HashMap::new()), calls: Arc::clone(&calls) };
    let evaluator = QueryEvaluator::new().with_default_service_handler(handler);
    let empty = Dataset::new();
    let evaluated = evaluator.prepare(&parsed).execute(&empty).map_err(|e| e.to_string()).and_then(render);
    let sources = calls
        .lock()
        .unwrap()
        .iter()
        .map(|c| {
            let mut s = c.summary.clone();
            s["rows"] = json!(c.rows);
            s["ms"] = json!(c.ms);
            s["reused"] = json!(c.reused);
            s["sent"] = json!(c.query);
            s
        })
        .collect();
    match evaluated {
        Ok(result) => Outcome::Ran { result: Some(result), error: None, sources },
        Err(e) => Outcome::Ran { result: None, error: Some(e), sources },
    }
}

fn render(results: QueryResults<'_>) -> Result<Value, String> {
    let json_format = QueryResultsSerializer::from_format(QueryResultsFormat::Json);
    let bytes = match results {
        QueryResults::Solutions(solutions) => {
            let mut w = json_format
                .serialize_solutions_to_writer(Vec::new(), solutions.variables().to_vec())
                .map_err(|e| e.to_string())?;
            for row in solutions {
                let row = row.map_err(|e| e.to_string())?;
                w.serialize(&row).map_err(|e| e.to_string())?;
            }
            w.finish().map_err(|e| e.to_string())?
        }
        QueryResults::Boolean(b) => json_format.serialize_boolean_to_writer(Vec::new(), b).map_err(|e| e.to_string())?,
        QueryResults::Graph(triples) => {
            let mut text = String::new();
            for t in triples {
                text.push_str(&t.map_err(|e| e.to_string())?.to_string());
                text.push_str(" .\n");
            }
            return Ok(json!({ "ntriples": text }));
        }
    };
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_three_engines_are_a_service() {
        assert_eq!(engine_for("syrinx:pan"), Some(Engine::Pan));
        assert_eq!(engine_for("https://repolex.ai/ontology/ravel/"), Some(Engine::Ravel));
        assert_eq!(engine_for("syrinx:git-lex"), Some(Engine::GitLex));
        assert_eq!(engine_for("http://127.0.0.1:7401/query"), None);
        assert_eq!(engine_for("https://repolex.ai/ontology/pan/x"), None);
        assert_eq!(engine_for("syrinx:700c5b/pan"), None);
    }

    fn bound(query: &str) -> bool {
        let q = SparqlParser::new().parse_query(query).unwrap();
        let (evaluator, empty) = (QueryEvaluator::new(), Dataset::new());
        let QueryResults::Solutions(mut rows) = evaluator.prepare(&q).execute(&empty).unwrap() else { panic!("not a SELECT") };
        rows.next().unwrap().unwrap().get("x").is_some()
    }

    /// Pins a fault in oxigraph's optimizer (sparopt 0.3.6 to 0.3.9, traced by
    /// w4r3z-lex, 2026-11-13). It treats `+` as commutative and orders the
    /// two sides by hash, and the evaluator has no case for duration +
    /// dateTime, so dateTime + duration is unbound for about half of all
    /// inputs, depending even on a variable's name. Subtraction is not
    /// reordered. Nothing Syrinx ships or documents may add a duration to a
    /// date. When this test fails, an upgrade has fixed it: delete the test
    /// and the warning in the README.
    #[test]
    fn date_plus_duration_is_still_broken_upstream() {
        let x = "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> SELECT ?x WHERE { BIND(";
        assert!(!bound(&format!("{x}\"2026-11-12T23:01:53-08:00\"^^xsd:dateTime + \"PT5M\"^^xsd:dayTimeDuration AS ?x) }}")));
        assert!(bound(&format!("{x}\"2026-11-12T23:01:53-08:00\"^^xsd:dateTime - \"-PT5M\"^^xsd:dayTimeDuration AS ?x) }}")));
    }
}
