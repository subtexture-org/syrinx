//! One SPARQL question across a squaddie's stores, the standard way.
//!
//! SPARQL 1.1 Federated Query lets one query name other endpoints with
//! `SERVICE <iri> { ... }`. Syrinx evaluates the caller's query with
//! oxigraph's evaluator (the `spareval` crate) over an EMPTY dataset, so
//! Syrinx still holds no data, and answers each SERVICE block by sending it
//! to one of the squaddie's stores:
//!
//!   SERVICE <https://repolex.ai/ontology/git-lex/> { ... }   on gitlexd
//!   SERVICE <https://repolex.ai/ontology/pan/>     { ... }   on pand
//!   SERVICE <https://repolex.ai/ontology/ravel/>   { ... }   on raveld
//!
//! The name of an engine is its ontology namespace (goodlux, 2026-09-03 for
//! Pan and 2026-11-13 for all three), so a query that declares `PREFIX pan:`
//! writes `SERVICE pan: { ... }`.
//!
//! The squaddie is the one in the request path. A SERVICE block cannot name
//! another squaddie, and any other IRI is refused: Syrinx never sends a query
//! to an address the query supplies.
//!
//! What the evaluator does and does not do (read from spareval 0.2.8):
//!   - It sends each SERVICE block as written. It does not push the values
//!     already found into the block, so a block has to bound itself (a date
//!     FILTER, a LIMIT in a subquery, a VALUES list).
//!   - It may evaluate the same block once per row from the other side of a
//!     join. Identical blocks are asked once per request and reused here.

use crate::access::Caller;
use crate::directory::{Squaddie, Directory};
use crate::engines::{Engine, Engines};
use crate::serve::ask;
use oxrdf::{NamedNode, Variable};
use serde_json::{json, Value};
use sparesults::{QueryResultsFormat, QueryResultsParser, QueryResultsSerializer, QuerySolution, SliceQueryResultsParserOutput};
use spareval::{DefaultServiceHandler, QueryEvaluator, QueryResults, QuerySolutionIter};
use spargebra::algebra::GraphPattern;
use spargebra::{Query, SparqlParser};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub const ONTOLOGY: &str = "https://repolex.ai/ontology/";

/// Which engine a SERVICE IRI names: the engine's ontology namespace and
/// nothing else.
pub fn engine_for(iri: &str) -> Option<Engine> {
    Engine::parse(iri.strip_prefix(ONTOLOGY)?.strip_suffix('/')?)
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

pub(crate) type Rows = Arc<(Arc<[Variable]>, Vec<QuerySolution>)>;

/// One SERVICE block that was sent to a daemon, for the answer's `sources`.
struct Call {
    id: String,
    engine: Engine,
    summary: Value,
    rows: usize,
    ms: u128,
    reused: u32,
    query: String,
    /// Something the caller should know about this block, or nothing.
    note: Option<String>,
}

struct Handler {
    engines: Arc<Engines>,
    dir: Arc<Directory>,
    squaddie: Squaddie,
    caller: Caller,
    rt: tokio::runtime::Handle,
    cache: Mutex<HashMap<(String, Engine, String), Result<Rows, String>>>,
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
        // An engine's namespace means that engine's store for the squaddie in
        // the request path. A store's own address (the name of its graph in
        // the graph of graphs) means that store, whoever's it is.
        let name = service_name.as_str();
        let mut own_base: Option<Option<oxiri::Iri<String>>> = None;
        let (squaddie, engine) = if let Some(engine) = engine_for(name) {
            (self.squaddie.clone(), engine)
        } else if let Some((found, engine)) = crate::graphs::store_of(&self.dir, name) {
            // A block for someone else's store is read against THAT store's
            // root, never the root of the squaddie in the request path
            // (found by tr1pl3x, 2026-11-19: every block carried the path
            // squaddie's BASE, which gitlexd refuses for another's store).
            own_base = Some(found.roots.get(&engine).and_then(|r| oxiri::Iri::parse(r.clone()).ok()));
            (found.clone(), engine)
        } else {
            return Err(ServiceError(format!(
                "SERVICE <{name}> is not a store Syrinx knows. Syrinx answers SERVICE <https://repolex.ai/ontology/git-lex/>, <https://repolex.ai/ontology/pan/>, <https://repolex.ai/ontology/ravel/>, <https://repolex.ai/ontology/horae/> and <https://repolex.ai/ontology/punctum/> for the squaddie in the request path, and a store's own address as the graph of graphs gives it (GRAPH ?store {{ ... }} SERVICE ?store {{ ... }}). It never sends a query to any other address"
            )));
        };
        let text = match &own_base {
            Some(base) => block_text(pattern, base.as_ref()),
            None => block_text(pattern, base_iri),
        };
        let key = (squaddie.id.clone(), engine, text.clone());

        if let Some(hit) = self.cache.lock().unwrap().get(&key).cloned() {
            if let Some(c) = self.calls.lock().unwrap().iter_mut().find(|c| c.id == squaddie.id && c.engine == engine && c.query == text) {
                c.reused += 1;
            }
            return hit.map(iter_of).map_err(ServiceError);
        }
        let outcome = self.rt.block_on(self.fetch(&squaddie, engine, text));
        outcome.map(iter_of).map_err(ServiceError)
    }
}

/// The text one SERVICE block is sent as.
fn block_text(pattern: &GraphPattern, base_iri: Option<&oxiri::Iri<String>>) -> String {
    Query::Select { dataset: None, pattern: pattern.clone(), base_iri: base_iri.cloned() }.to_string()
}

impl Handler {
    /// Send one block to its engine, and keep the answer for the rest of
    /// this request.
    /// While stores change the shape of their addresses one engine at a
    /// time, a block can name an address under this squaddie's root and be sent
    /// to a store that does not use that root. Nothing there can match it,
    /// and the answer would not say so. This says so.
    fn other_root(&self, squaddie: &Squaddie, engine: Engine, text: &str) -> Option<String> {
        let root = squaddie.root()?;
        let theirs = squaddie.roots.get(&engine).map(String::as_str);
        if theirs == Some(root) || !text.contains(&format!("<{root}")) {
            return None;
        }
        Some(match theirs {
            Some(theirs) => format!("this block names an address under {root}, and {}'s store for this squaddie starts its addresses with {theirs}, so that address matches nothing there", engine.daemon()),
            None => format!("this block names an address under {root}, and {} does not say where its store's addresses start, so that address may match nothing there", engine.daemon()),
        })
    }

    async fn fetch(&self, squaddie: &Squaddie, engine: Engine, text: String) -> Result<Rows, String> {
        let started = Instant::now();
        let answer = ask(&self.engines, &self.dir, &self.caller, squaddie, engine, &text).await;
        let ms = started.elapsed().as_millis();
        let outcome: Result<Rows, String> = match (&answer.result, answer.status) {
            (Some(v), "ok") => parse(v).map_err(|e| format!("{} answered in a shape that is not SPARQL results: {e}", engine.daemon())),
            _ => Err(format!(
                "SERVICE <{ONTOLOGY}{}/>: {}: {}",
                engine.name(),
                answer.status,
                answer.error.clone().unwrap_or_default()
            )),
        };
        self.calls.lock().unwrap().push(Call {
            id: squaddie.id.clone(),
            engine,
            summary: answer.summary(),
            rows: outcome.as_ref().map(|r| r.1.len()).unwrap_or(0),
            ms,
            reused: 0,
            note: self.other_root(squaddie, engine, &text),
            query: text.clone(),
        });
        self.cache.lock().unwrap().insert((squaddie.id.clone(), engine, text), outcome.clone());
        outcome
    }

    /// Ask every SERVICE block in the query before evaluating it. Blocks are
    /// sent as written and take nothing from each other, so they can all be
    /// asked at once: different engines together, and the blocks for one
    /// engine one after another, so no daemon gets two of this request's
    /// questions at the same time. The evaluator then finds every answer
    /// already here.
    fn ask_ahead(&self, query: &Query) {
        let (pattern, base_iri) = match query {
            Query::Select { pattern, base_iri, .. }
            | Query::Construct { pattern, base_iri, .. }
            | Query::Describe { pattern, base_iri, .. }
            | Query::Ask { pattern, base_iri, .. } => (pattern, base_iri.as_ref()),
        };
        // The evaluator does not send a block as the caller wrote it: it
        // rewrites the whole query first (sparopt) and sends each block as
        // rewritten. Do the same rewrite here, so the text asked ahead is
        // the text the evaluator will ask for. If the two ever differ the
        // answer is still right; the block is only asked a second time, and
        // `sources` shows it.
        let rewritten = GraphPattern::from(&sparopt::Optimizer::optimize_graph_pattern(sparopt::algebra::GraphPattern::from(pattern)));
        let mut blocks: Vec<(Engine, String)> = Vec::new();
        services(&rewritten, base_iri, &mut blocks);
        let mut per_engine: HashMap<Engine, Vec<String>> = HashMap::new();
        for (engine, text) in blocks {
            let list = per_engine.entry(engine).or_default();
            if !list.contains(&text) {
                list.push(text);
            }
        }
        self.rt.block_on(futures_util::future::join_all(per_engine.into_iter().map(|(engine, texts)| async move {
            for text in texts {
                let _ = self.fetch(&self.squaddie, engine, text).await;
            }
        })));
    }
}

/// Every SERVICE block in a pattern that names one of the engines.
fn services(p: &GraphPattern, base: Option<&oxiri::Iri<String>>, out: &mut Vec<(Engine, String)>) {
    use spargebra::term::NamedNodePattern;
    match p {
        GraphPattern::Service { name: NamedNodePattern::NamedNode(n), inner, .. } => {
            if let Some(engine) = engine_for(n.as_str()) {
                out.push((engine, block_text(inner, base)));
            }
        }
        GraphPattern::Join { left, right } | GraphPattern::Union { left, right } | GraphPattern::Minus { left, right } | GraphPattern::LeftJoin { left, right, .. } => {
            services(left, base, out);
            services(right, base, out);
        }
        GraphPattern::Filter { inner, .. }
        | GraphPattern::Graph { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Group { inner, .. } => services(inner, base, out),
        // Anything else holds no block this walk knows how to reach. A block
        // it misses is still asked, later, when the evaluator gets to it.
        _ => {}
    }
}

/// A SERVICE whose address is a variable has to be run once per row found so
/// far, or the evaluator reaches it not knowing which store to call
/// ("the variable encoding the service name is unbound"; tested against
/// oxigraph 0.5.9, 2026-11-19). The caller writes the plain standard form,
///
///   { GRAPH ?store { ... }  SERVICE ?store { ... } }
///
/// and this turns that join into LATERAL (SPARQL proposal SEP-0006, which
/// the evaluator supports), whichever side the SERVICE was written on.
fn lateral(p: &mut GraphPattern) {
    use spargebra::term::NamedNodePattern;
    let by_variable = |x: &GraphPattern| matches!(x, GraphPattern::Service { name: NamedNodePattern::Variable(_), .. });
    match p {
        GraphPattern::Join { left, right } => {
            lateral(left);
            lateral(right);
            if by_variable(left) && !by_variable(right) {
                std::mem::swap(left, right);
            }
            if by_variable(right) {
                let empty = || Box::new(GraphPattern::Bgp { patterns: Vec::new() });
                let (l, r) = (std::mem::replace(left, empty()), std::mem::replace(right, empty()));
                *p = GraphPattern::Lateral { left: l, right: r };
            }
        }
        GraphPattern::Union { left, right } | GraphPattern::Minus { left, right } | GraphPattern::LeftJoin { left, right, .. } | GraphPattern::Lateral { left, right } => {
            lateral(left);
            lateral(right);
        }
        GraphPattern::Filter { inner, .. }
        | GraphPattern::Graph { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Group { inner, .. }
        | GraphPattern::Service { inner, .. } => lateral(inner),
        _ => {}
    }
}

fn iter_of(rows: Rows) -> QuerySolutionIter<'static> {
    let vars = Arc::clone(&rows.0);
    let n = rows.1.len();
    QuerySolutionIter::new(Arc::clone(&vars), (0..n).map(move |i| Ok(QuerySolution::from((Arc::clone(&vars), rows.1[i].values().to_vec())))))
}

pub(crate) fn parse(v: &Value) -> Result<Rows, String> {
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

/// Evaluate one federated query for one squaddie. Blocking: call it from
/// `tokio::task::spawn_blocking`.
pub fn run(engines: Arc<Engines>, dir: Arc<Directory>, squaddie: Squaddie, caller: Caller, rt: tokio::runtime::Handle, query: &str) -> Outcome {
    // A short address (<soul/Note/x>) is read against the root of the store
    // being asked, never the caller's (goodlux, 2026-11-18).
    let parser = match squaddie.root() {
        Some(root) => match SparqlParser::new().with_base_iri(root) {
            Ok(p) => p,
            Err(e) => return Outcome::BadQuery(format!("this squaddie's root address {root} is not usable: {e}")),
        },
        None => SparqlParser::new(),
    };
    let mut parsed = match parser.parse_query(query) {
        Ok(q) => q,
        Err(e) => return Outcome::BadQuery(e.to_string()),
    };
    match &mut parsed {
        Query::Select { .. } | Query::Construct { .. } | Query::Describe { .. } | Query::Ask { .. } => {}
    }
    // The part of a query outside every SERVICE block is answered here, from
    // the stores' graph descriptions, and each engine wrote those in its own
    // names. Rewriting from the ontologies lets one question in shared names
    // (subtexture:owner) find all of them. SERVICE blocks are left alone:
    // each store rewrites its own.
    if let Some(o) = engines.graphs.ontology() {
        if let Err(e) = calamus::rewrite::rewrite(&mut parsed, &o.index, &calamus::rewrite::Options::default()) {
            return Outcome::BadQuery(format!("the query could not be rewritten from the ontologies: {e}"));
        }
    }
    match &mut parsed {
        Query::Select { pattern, .. } | Query::Construct { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. } => lateral(pattern),
    }
    let graphs = engines.graphs.snapshot();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let handler = Handler { engines, dir, squaddie, caller, rt, cache: Mutex::new(HashMap::new()), calls: Arc::clone(&calls) };
    handler.ask_ahead(&parsed);
    let evaluator = QueryEvaluator::new().with_default_service_handler(handler);
    let evaluated = evaluator.prepare(&parsed).execute(&graphs.dataset).map_err(|e| e.to_string()).and_then(render);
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
            if let Some(note) = &c.note {
                s["note"] = json!(note);
            }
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
    use oxrdf::Dataset;

    fn after_lateral(q: &str) -> String {
        let mut parsed = SparqlParser::new().parse_query(q).unwrap();
        if let Query::Select { pattern, .. } = &mut parsed {
            lateral(pattern);
        }
        parsed.to_string()
    }

    #[test]
    fn a_service_named_by_a_variable_is_run_once_per_row() {
        let first = after_lateral("SELECT * WHERE { GRAPH ?s { ?g a <http://e/G> } SERVICE ?s { ?m a <http://e/M> } }");
        assert!(first.contains("LATERAL"), "{first}");
        // Written the other way round, the store-finding part still comes first.
        let second = after_lateral("SELECT * WHERE { SERVICE ?s { ?m a <http://e/M> } GRAPH ?s { ?g a <http://e/G> } }");
        assert!(second.find("GRAPH").unwrap() < second.find("LATERAL").unwrap(), "{second}");
        // A SERVICE with a fixed address is left exactly as written.
        let fixed = after_lateral("SELECT * WHERE { ?g a <http://e/G> SERVICE <https://repolex.ai/ontology/pan/> { ?m a <http://e/M> } }");
        assert!(!fixed.contains("LATERAL"), "{fixed}");
    }

    #[test]
    fn only_the_three_engines_are_a_service() {
        assert_eq!(engine_for("https://repolex.ai/ontology/pan/"), Some(Engine::Pan));
        assert_eq!(engine_for("https://repolex.ai/ontology/ravel/"), Some(Engine::Ravel));
        assert_eq!(engine_for("https://repolex.ai/ontology/git-lex/"), Some(Engine::GitLex));
        assert_eq!(engine_for("https://repolex.ai/ontology/soul/"), None);
        assert_eq!(engine_for("http://127.0.0.1:7401/query"), None);
        assert_eq!(engine_for("https://repolex.ai/ontology/pan/x"), None);
        assert_eq!(engine_for("syrinx:pan"), None);
    }

    #[test]
    fn every_block_is_found_ahead_and_is_the_text_the_evaluator_sends() {
        let q = SparqlParser::new()
            .parse_query(
                "PREFIX pan: <https://repolex.ai/ontology/pan/> PREFIX ravel: <https://repolex.ai/ontology/ravel/>
                 SELECT ?i ?t WHERE {
                   SERVICE pan: { SELECT ?i ?d WHERE { ?i pan:renderRequestDate ?d } LIMIT 5 }
                   OPTIONAL { SERVICE ravel: { GRAPH ?g { ?t ravel:timestamp ?ts } } }
                   { SERVICE pan: { ?i a pan:Image } } UNION { SERVICE <http://elsewhere.example/sparql> { ?i ?p ?o } }
                   FILTER(?ts > ?d)
                 }",
            )
            .unwrap();
        let Query::Select { pattern, base_iri, .. } = &q else { panic!() };
        let mut found = Vec::new();
        services(pattern, base_iri.as_ref(), &mut found);
        let engines: Vec<Engine> = found.iter().map(|f| f.0).collect();
        assert_eq!(engines.iter().filter(|e| **e == Engine::Pan).count(), 2);
        assert_eq!(engines.iter().filter(|e| **e == Engine::Ravel).count(), 1);
        assert_eq!(found.len(), 3, "the address that is not an engine is not asked");
        assert!(found.iter().all(|f| f.1.starts_with("SELECT")));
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
