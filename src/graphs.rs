//! The graph of graphs: what every store says about its own named graphs,
//! gathered into one place so a query can find the stores worth asking.
//!
//! Each store describes its named graphs (their kind, owner, visibility and
//! who else may read them: the subtexture named-graph ruling, goodlux,
//! 2026-11-19). Syrinx asks each store for those descriptions and nothing
//! else: no documents, media, turns or counts.
//!
//! WHAT IS KEPT. The descriptions, in memory only, and rebuilt from the
//! stores. Each store stays the source of truth; nothing here is written to
//! disk, and nothing a query fetches from a store is ever added to it.
//!
//! HOW IT IS LAID OUT. One store's descriptions sit in one named graph, and
//! that graph's name is the address the store answers SPARQL at through this
//! Syrinx (`<base>/squad/{id}/{engine}/sparql`). So the standard pattern
//! says both things at once, with no vocabulary of Syrinx's own:
//!
//!   GRAPH ?store { ?g a git-lex:NamedGraph ; git-lex:owner ?owner }
//!   SERVICE ?store { ... }
//!
//! Two stores may use the same name for a graph (every pand store does
//! today); keeping each store's statements in its own graph keeps them apart.

use crate::directory::Directory;
use crate::engines::{Engine, Engines};
use oxrdf::{Dataset, GraphName, NamedNode, NamedOrBlankNode, Quad, Term};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock, RwLock};

/// The one question a store is asked. The shared class is used so each store
/// rewrites it to its own (a store states its own subclass, never the base).
pub const QUERY: &str = "SELECT ?g ?p ?o WHERE { ?g a <https://repolex.ai/ontology/subtexture/NamedGraph> ; ?p ?o }";

#[derive(Default)]
pub struct Gathered {
    pub dataset: Dataset,
    /// One entry per store asked, for /health.
    pub stores: Vec<Value>,
    pub at: Option<String>,
}

#[derive(Default)]
pub struct Graphs {
    base: OnceLock<String>,
    held: RwLock<Arc<Gathered>>,
}

impl Graphs {
    /// Where this Syrinx answers, e.g. `http://127.0.0.1:7405`. Set once.
    pub fn set_base(&self, base: String) {
        let _ = self.base.set(base);
    }

    pub fn base(&self) -> &str {
        self.base.get().map(String::as_str).unwrap_or("http://127.0.0.1:7405")
    }

    pub fn snapshot(&self) -> Arc<Gathered> {
        Arc::clone(&self.held.read().unwrap())
    }

    /// The address one store answers SPARQL at through this Syrinx.
    pub fn address(&self, id: &str, engine: Engine) -> String {
        format!("{}/squad/{id}/{}/sparql", self.base(), engine.name())
    }

    /// The squaddie and engine a store address names, if it is one of ours.
    pub fn store_of(&self, iri: &str) -> Option<(String, Engine)> {
        let rest = iri.strip_prefix(self.base())?.strip_prefix("/squad/")?.strip_suffix("/sparql")?;
        let (id, engine) = rest.split_once('/')?;
        Some((id.to_string(), Engine::parse(engine)?))
    }

    pub fn status(&self) -> Value {
        let g = self.snapshot();
        json!({ "gathered_at": g.at, "statements": g.dataset.len(), "stores": g.stores })
    }
}

/// Ask the stores of everyone in `who` (ids or names; `all` for everyone the
/// daemons list) to describe their named graphs, and replace what is held.
pub async fn gather(engines: &Engines, who: &[String]) {
    let dir = Directory::load(engines).await;
    let everyone = who.iter().any(|w| w == "all");
    let mut dataset = Dataset::new();
    let mut stores = Vec::new();
    for squaddie in dir.listed() {
        let wanted = everyone || who.iter().any(|w| dir.resolve(w).map(|s| s.id == squaddie.id).unwrap_or(false));
        if !wanted {
            continue;
        }
        for (engine, store) in &squaddie.stores {
            let address = engines.graphs.address(&squaddie.id, *engine);
            let mut entry = json!({ "squaddie": squaddie.id, "name": squaddie.username.as_ref().or(squaddie.name.as_ref()), "engine": engine, "address": address, "graphs": 0, "statements": 0, "error": null });
            let rows = match engines.sparql(*engine, store, QUERY, None).await {
                Ok(v) => crate::federate::parse(&v),
                Err(e) => Err(format!("{e:?}")),
            };
            match rows {
                Err(e) => entry["error"] = json!(e),
                Ok(rows) => {
                    let Ok(graph) = NamedNode::new(&address) else { continue };
                    let mut named = BTreeSet::new();
                    let mut n = 0;
                    for row in &rows.1 {
                        let (Some(g), Some(Term::NamedNode(p)), Some(o)) = (row.get("g"), row.get("p"), row.get("o")) else { continue };
                        let subject: NamedOrBlankNode = match g {
                            Term::NamedNode(x) => x.clone().into(),
                            Term::BlankNode(x) => x.clone().into(),
                            _ => continue,
                        };
                        named.insert(g.to_string());
                        dataset.insert(&Quad::new(subject, p.clone(), o.clone(), GraphName::NamedNode(graph.clone())));
                        n += 1;
                    }
                    entry["graphs"] = json!(named.len());
                    entry["statements"] = json!(n);
                }
            }
            stores.push(entry);
        }
    }
    tracing::info!("graph of graphs: {} statements from {} stores", dataset.len(), stores.len());
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    *engines.graphs.held.write().unwrap() = Arc::new(Gathered { dataset, stores, at: Some(at) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_address_reads_back_as_the_store() {
        let g = Graphs::default();
        g.set_base("http://127.0.0.1:7405".into());
        let a = g.address("b5f080", Engine::Pan);
        assert_eq!(a, "http://127.0.0.1:7405/squad/b5f080/pan/sparql");
        assert_eq!(g.store_of(&a), Some(("b5f080".into(), Engine::Pan)));
        assert_eq!(g.store_of("http://elsewhere.example/squad/b5f080/pan/sparql"), None);
        assert_eq!(g.store_of("http://127.0.0.1:7405/squad/b5f080/nothing/sparql"), None);
    }
}
