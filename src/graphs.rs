//! The graph of graphs: what every store says about its own named graphs,
//! gathered into one place so a query can find the stores worth asking.
//!
//! Each store describes its named graphs (their kind, owner, visibility and
//! who else may read them: the subtexture named-graph standard). Syrinx asks each store for those descriptions and nothing
//! else: no documents, media, turns or counts.
//!
//! WHAT IS KEPT. The descriptions, in memory only, and rebuilt from the
//! stores. Each store stays the source of truth; nothing here is written to
//! disk, and nothing a query fetches from a store is ever added to it.
//!
//! HOW IT IS LAID OUT. One store's descriptions sit in one named graph, and
//! that graph's name is the store's own address (per tr1pl3x):
//! `https://subtexture.org/{squad}/{user}/{engine}/`, or
//! `https://subtexture.org/store/{name}/{engine}/` while a squaddie's stores have
//! no {squad}/{user} address yet. No port and no host. So the standard pattern
//! says both things at once, with no vocabulary of Syrinx's own:
//!
//!   GRAPH ?store { ?g a git-lex:NamedGraph ; git-lex:owner ?owner }
//!   SERVICE ?store { ... }
//!
//! Two stores may use the same name for a graph (every pand store does
//! today); keeping each store's statements in its own graph keeps them apart.

use crate::directory::{Directory, Squaddie};
use crate::engines::{Engine, Engines};
use oxrdf::{Dataset, GraphName, NamedNode, NamedOrBlankNode, Quad, Term};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock, RwLock};

/// The one question a store is asked. The shared class is used so each store
/// rewrites it to its own (a store states its own subclass, never the base).
pub const QUERY: &str = "SELECT ?g ?p ?o WHERE { ?g a <https://subtexture.org/ontology/subtexture/NamedGraph> ; ?p ?o }";

#[derive(Default)]
pub struct Gathered {
    pub dataset: Dataset,
    /// One entry per store asked, for /health.
    pub stores: Vec<Value>,
    pub at: Option<String>,
}

/// The shared names and each engine's own, read from the ontologies, so a
/// question asked in shared names (subtexture:owner) finds what each engine
/// stores under its own (git-lex:owner, pan:owner).
pub struct Ontology {
    pub index: calamus::ontology::Index,
    pub status: Value,
}

const STACK: [&str; 6] = ["subtexture", "git-lex", "pan", "ravel", "horae", "punctum"];

/// The same six, built into the binary, used when no folder is given. See
/// ontology/README.md for where they come from.
const BUILT_IN: [(&str, &str); 6] = [
    ("subtexture", include_str!("../ontology/subtexture/subtexture.ttl")),
    ("git-lex", include_str!("../ontology/git-lex/git-lex.ttl")),
    ("pan", include_str!("../ontology/pan/pan.ttl")),
    ("ravel", include_str!("../ontology/ravel/ravel.ttl")),
    ("horae", include_str!("../ontology/horae/horae.ttl")),
    ("punctum", include_str!("../ontology/punctum/punctum.ttl")),
];

#[derive(Default)]
pub struct Graphs {
    ontology: OnceLock<Ontology>,
    held: RwLock<Arc<Gathered>>,
}

impl Graphs {
    /// Read the stack's ontologies from a folder laid out as
    /// `<dir>/<name>/<name>.ttl`. Called once at start. One that is missing
    /// or does not parse is named in /health; the rest are still used.
    pub fn load_ontologies(&self, dir: &std::path::Path) {
        let files = STACK.map(|name| {
            let path = dir.join(name).join(format!("{name}.ttl"));
            (name, std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display())))
        });
        self.load(json!({ "source": "folder", "folder": dir }), files.to_vec());
    }

    /// Use the ontologies built into the binary. Called at start when no
    /// folder is given.
    pub fn load_built_in(&self) {
        self.load(json!({ "source": "built-in" }), BUILT_IN.iter().map(|(n, t)| (*n, Ok(t.to_string()))).collect());
    }

    fn load(&self, mut status: Value, files: Vec<(&'static str, Result<String, String>)>) {
        let mut texts = Vec::new();
        let (mut read, mut problems) = (Vec::new(), Vec::new());
        for (name, text) in files {
            match text {
                // Each is tried alone first, so one bad file is named and left out.
                Ok(t) => match calamus::ontology::Index::from_turtle(&[t.as_str()], &[]) {
                    Ok(_) => {
                        texts.push(t);
                        read.push(name);
                    }
                    Err(e) => problems.push(format!("{name}: {e}")),
                },
                Err(e) => problems.push(e),
            }
        }
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let index = calamus::ontology::Index::from_turtle(&refs, &["https://subtexture.org/ontology/subtexture/"]).unwrap_or_default();
        status["read"] = json!(read);
        status["properties_and_classes"] = json!(index.len());
        status["problems"] = json!(problems);
        tracing::info!("ontologies: {status}");
        let _ = self.ontology.set(Ontology { index, status });
    }

    pub fn ontology(&self) -> Option<&Ontology> {
        self.ontology.get()
    }

    pub fn snapshot(&self) -> Arc<Gathered> {
        Arc::clone(&self.held.read().unwrap())
    }

    pub fn status(&self) -> Value {
        let g = self.snapshot();
        json!({ "gathered_at": g.at, "statements": g.dataset.len(), "stores": g.stores, "ontologies": self.ontology().map(|o| o.status.clone()) })
    }
}

pub const PLATFORM: &str = "https://subtexture.org/";

/// The address of one of a squaddie's stores.
pub fn address(squaddie: &Squaddie, engine: Engine) -> String {
    // A store that has not moved to its own {squad}/{user} address reports
    // the platform root itself, the same for all of them. That names nobody.
    match squaddie.root().filter(|r| r.trim_end_matches('/') != PLATFORM.trim_end_matches('/')) {
        Some(root) => format!("{}/{}/", root.trim_end_matches('/'), engine.name()),
        None => format!("{PLATFORM}store/{}/{}/", squaddie.label().unwrap_or("unnamed"), engine.name()),
    }
}

/// The squaddie and engine a store address names, if the daemons list it.
pub fn store_of<'a>(dir: &'a Directory, iri: &str) -> Option<(&'a Squaddie, Engine)> {
    let (owner, engine) = iri.strip_suffix('/')?.rsplit_once('/')?;
    let engine = Engine::parse(engine)?;
    let squaddie = match owner.strip_prefix(PLATFORM).and_then(|r| r.strip_prefix("store/")) {
        Some(id) => dir.resolve(id).ok()?,
        None if owner != PLATFORM.trim_end_matches('/') => dir.listed().into_iter().find(|s| s.root().map(|r| r.trim_end_matches('/')) == Some(owner))?,
        None => return None,
    };
    Some((squaddie, engine))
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
        // A store no daemon gives a name for cannot be named in an address,
        // so nothing is gathered from it.
        if !wanted || squaddie.label().is_none() {
            continue;
        }
        for (engine, store) in &squaddie.stores {
            let address = address(squaddie, *engine);
            // The daemon listed this store's graphs with its stores: they are
            // taken from there, and the store is not queried at all.
            if let Some(list) = squaddie.graphs.get(engine) {
                let Ok(graph) = NamedNode::new(&address) else { continue };
                // An empty list means one private graph owned by the store's
                // soul (tessera's rule): the store itself is described that
                // way, so it can still be found by its address.
                let whole;
                let list = if list.is_empty() {
                    let owner = match (squaddie.squad.as_deref(), squaddie.username.as_deref()) {
                        (Some(org), Some(store)) => Some(tessera::StoreIdentity::new(org, store).owner_soul_iri()),
                        _ => None,
                    };
                    whole = vec![tessera::GraphDescriptor { graph: address.clone(), kind: Some("store".into()), owner, ..Default::default() }];
                    &whole
                } else {
                    list
                };
                let n = described(&mut dataset, &graph, *engine, list);
                stores.push(json!({ "name": squaddie.label(), "engine": engine, "address": address, "from": "stores list", "graphs": list.len(), "statements": n, "error": null }));
                continue;
            }
            let mut entry = json!({ "name": squaddie.label(), "engine": engine, "address": address, "from": "sparql", "graphs": 0, "statements": 0, "error": null });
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

/// Write a daemon's graph descriptions into the held dataset under that
/// app's own names (pan:owner, ravel:visibility), the same statements the
/// store gives when its graphs are queried. A question in the shared names
/// is rewritten to the apps' own names before it reaches what is held, so
/// descriptions written in the shared names would never be found.
/// Returns how many statements were written.
fn described(dataset: &mut Dataset, store: &NamedNode, engine: Engine, list: &[tessera::GraphDescriptor]) -> usize {
    let own = format!("https://subtexture.org/ontology/{}/", engine.name());
    let name = |w: &str| NamedNode::new_unchecked(format!("{own}{w}"));
    let at = GraphName::NamedNode(store.clone());
    let before = dataset.len();
    for d in list {
        let Ok(g) = NamedNode::new(&d.graph) else { continue };
        let mut put = |p: NamedNode, o: Term| {
            dataset.insert(&Quad::new(g.clone(), p, o, at.clone()));
        };
        put(NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"), name("NamedGraph").into());
        if let Some(owner) = d.owner.as_deref().and_then(|o| NamedNode::new(o).ok()) {
            put(name("owner"), owner.into());
        }
        put(name("visibility"), oxrdf::Literal::new_simple_literal(d.visibility.as_str()).into());
        for r in d.readable_by.iter().filter_map(|r| NamedNode::new(r).ok()) {
            put(name("readableBy"), r.into());
        }
    }
    dataset.len() - before
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphs_listed_with_the_stores_are_held_as_if_queried() {
        let list: Vec<tessera::GraphDescriptor> = serde_json::from_value(json!([
            { "graph": "https://subtexture.org/0rchard/juniper7/pan/NamedGraph/pan", "kind": "media",
              "owner": "https://subtexture.org/0rchard/juniper7/soul/Soul/juniper7", "visibility": "shared",
              "readableBy": ["https://subtexture.org/0rchard"] }
        ])).unwrap();
        let store = NamedNode::new("https://subtexture.org/0rchard/juniper7/pan/").unwrap();
        let mut dataset = Dataset::new();
        assert_eq!(described(&mut dataset, &store, Engine::Pan, &list), 4);
        // Written in Pan's own names, where a rewritten question looks.
        let owner = NamedNode::new("https://subtexture.org/ontology/pan/owner").unwrap();
        assert_eq!(dataset.iter().filter(|q| q.predicate == owner.as_ref()).count(), 1);
        let held = Gathered { dataset, stores: vec![], at: None };
        let s = Squaddie { id: "x".into(), genesis: None, name: None, username: Some("juniper7".into()), squad: Some("0rchard".into()), folder: None, roots: [(Engine::Pan, "https://subtexture.org/0rchard/juniper7/".to_string())].into(), stores: Default::default(), as_of: Default::default(), graphs: Default::default() };
        // Nobody identified: refused, because the graph is not public.
        assert!(crate::access::check(&crate::access::Caller::default(), &s, Engine::Pan, &held).is_err());
    }

    #[test]
    fn an_empty_graphs_list_is_the_whole_store_private_to_its_soul() {
        let d = tessera::GraphDescriptor::default();
        assert_eq!(d.visibility, tessera::Visibility::Private);
        assert_eq!(tessera::StoreIdentity::new("0rchard", "juniper7").owner_soul_iri(), "https://subtexture.org/0rchard/juniper7/soul/Soul/juniper7");
    }

    #[test]
    fn the_built_in_ontologies_all_read() {
        let g = Graphs::default();
        g.load_built_in();
        let status = &g.ontology().unwrap().status;
        assert_eq!(status["source"], "built-in");
        assert_eq!(status["read"].as_array().unwrap().len(), 6, "{status}");
        assert!(status["problems"].as_array().unwrap().is_empty(), "{status}");
        assert!(status["properties_and_classes"][0].as_u64().is_some_and(|n| n > 0), "{status}");
    }

    #[test]
    fn a_store_address_has_no_host_or_port_and_reads_back() {
        let mut dir = Directory { squaddies: Default::default(), engines: Default::default(), collisions: Default::default() };
        let named = Squaddie { id: "a1b2c3".into(), genesis: None, name: None, username: Some("juniper7".into()), squad: None, folder: None, roots: [(Engine::GitLex, "https://subtexture.org/0rchard/juniper7/".to_string())].into(), stores: Default::default(), as_of: Default::default(), graphs: Default::default() };
        let old = Squaddie { id: "0f1e2d".into(), roots: [(Engine::GitLex, "https://subtexture.org/".to_string())].into(), username: None, name: Some("commonplace".into()), ..named.clone() };
        dir.squaddies.insert(named.id.clone(), named.clone());
        dir.squaddies.insert(old.id.clone(), old.clone());

        let a = address(&named, Engine::Pan);
        assert_eq!(a, "https://subtexture.org/0rchard/juniper7/pan/");
        assert_eq!(store_of(&dir, &a).map(|(s, e)| (s.id.as_str(), e)), Some(("a1b2c3", Engine::Pan)));

        let b = address(&old, Engine::GitLex);
        assert_eq!(b, "https://subtexture.org/store/commonplace/git-lex/");
        assert_eq!(store_of(&dir, &b).map(|(s, e)| (s.id.as_str(), e)), Some(("0f1e2d", Engine::GitLex)));

        assert!(store_of(&dir, "https://subtexture.org/git-lex/").is_none());
        assert!(store_of(&dir, "https://subtexture.org/0rchard/nobody/pan/").is_none());
        assert!(store_of(&dir, "https://subtexture.org/0rchard/juniper7/nothing/").is_none());
        assert!(store_of(&dir, "http://elsewhere.example/0rchard/juniper7/pan/").is_none());
    }
}
