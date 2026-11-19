//! Saved queries, run by name, with parameters.
//!
//! A saved query is a document in an agent's git-lex repo (a
//! `subtexture:Query`, goodlux 2026-11-17). git-lex writes two things about
//! it into the graph, and Syrinx reads both from the agent's git-lex store:
//!
//!   git-lex:sparql     the query on one line, prefixes expanded
//!   git-lex:parameter  one value per parameter: name[:kind][=default]
//!
//! Its address is `https://repolex.ai/<kit>/Query/<name>`, so it is asked
//! for as `<kit>/<name>`, or as `<name>` alone when only one kit has it.
//!
//! A query whose text has SERVICE blocks is run across the agent's stores,
//! like any SERVICE query sent to Syrinx. One with none is a question for
//! the git-lex store it was saved in, and is sent there as written.
//!
//! PARAMETERS are bound by calamus (repolex-ai/calamus, `bind`), the code
//! every engine of the stack shares. Its rule is git-lex's:
//!   - No default means the parameter must be given.
//!   - No kind means text, always. Nothing is guessed from how a value
//!     looks. A stated kind is checked.
//!   - A value is put into the parsed query in place of the variable and the
//!     query is printed back by the SPARQL printer. It is never pasted into
//!     the text, so nothing a caller sends can change what the query asks.
//!   - Every refusal names the parameter.

pub use calamus::bind::Param;
use spargebra::algebra::GraphPattern;
use spargebra::{Query, SparqlParser};

/// Where a saved query's address, and a short document address, is rooted.
pub const ADDRESS_ROOT: &str = "https://repolex.ai/";
pub const GITLEX: &str = "https://repolex.ai/ontology/git-lex/";
/// The graph of a git-lex store that holds how things stand now, written
/// short. gitlexd reads a short address against the store's own root
/// (git-lex d6feaca, 2026-11-19), which carries the squad and the store's
/// name once that store has been rebuilt and is plain `https://repolex.ai/`
/// until then. So the short form is right on both sides of that change, and
/// a full address written here would be refused by a rebuilt store.
const NOW_GRAPH: &str = "git-lex/NamedGraph/now";

/// A word that can name a saved query or a kit: letters, digits, dashes and
/// underscores. It is the only thing from a caller that is written into the
/// text of the lookup below, so it is held to this.
pub fn is_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Every declared parameter, in name order. A short address in a default is
/// read against `base`: the root of the store the query is for.
pub fn declarations(entries: &[String], base: &str) -> Result<Vec<Param>, String> {
    calamus::bind::declarations(entries, base).map_err(|e| e.0)
}

fn param_json(p: &Param) -> serde_json::Value {
    serde_json::json!({ "name": p.name, "kind": p.kind.word(), "default": p.default, "required": p.default.is_none() })
}

/// The query's text with every declared parameter put in as a value, by
/// calamus, in the parsed query. A query that declares none and is given
/// none comes back word for word. Syrinx sends text to the daemons, so the
/// bound query is printed, and checked to read back.
pub fn bind(text: &str, declared: &[Param], given: &[(String, String)], base: &str) -> Result<String, String> {
    if declared.is_empty() && given.is_empty() {
        return Ok(text.to_string());
    }
    let mut query = SparqlParser::new().parse_query(text).map_err(|e| format!("The saved query does not parse: {e}"))?;
    calamus::bind::bind(&mut query, declared, given, base).map_err(|e| e.0)?;
    let bound = query.to_string();
    SparqlParser::new().parse_query(&bound).map_err(|e| format!("With its parameters filled in, the query no longer parses ({e})"))?;
    Ok(bound)
}

/// Whether a query names another store anywhere, so it is one for Syrinx to
/// run across stores and not one for a single store.
pub fn has_service(text: &str) -> Result<bool, String> {
    fn walk(p: &GraphPattern) -> bool {
        match p {
            GraphPattern::Service { .. } => true,
            GraphPattern::Join { left, right } | GraphPattern::Union { left, right } | GraphPattern::Minus { left, right } | GraphPattern::LeftJoin { left, right, .. } => {
                walk(left) || walk(right)
            }
            GraphPattern::Filter { inner, .. }
            | GraphPattern::Graph { inner, .. }
            | GraphPattern::Extend { inner, .. }
            | GraphPattern::OrderBy { inner, .. }
            | GraphPattern::Project { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. }
            | GraphPattern::Group { inner, .. } => walk(inner),
            _ => false,
        }
    }
    let q = SparqlParser::new().parse_query(text).map_err(|e| format!("The saved query does not parse: {e}"))?;
    Ok(match &q {
        Query::Select { pattern, .. } | Query::Construct { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. } => walk(pattern),
    })
}

/// The question that lists an agent's saved queries: one row per query and
/// parameter. `only` narrows it to one name; both words have passed `is_name`.
pub fn lookup(kit: Option<&str>, name: Option<&str>) -> String {
    let narrow = match (kit, name) {
        (Some(k), Some(n)) => format!("FILTER(?q = <{k}/Query/{n}>)"),
        (None, Some(n)) => format!("FILTER(STRENDS(STR(?q), \"/Query/{n}\"))"),
        _ => String::new(),
    };
    format!(
        "SELECT ?q ?sparql ?parameter ?title ?description ?cue WHERE {{ GRAPH <{NOW_GRAPH}> {{ ?q <{GITLEX}sparql> ?sparql . \
         OPTIONAL {{ ?q <{GITLEX}parameter> ?parameter }} OPTIONAL {{ ?q <{GITLEX}title> ?title }} \
         OPTIONAL {{ ?q <{GITLEX}description> ?description }} OPTIONAL {{ ?q <{GITLEX}cue> ?cue }} }} {narrow} }} ORDER BY ?q"
    )
}

/// One saved query, as read from the graph.
#[derive(Debug, Clone)]
pub struct Saved {
    pub iri: String,
    /// `<kit>/<name>`.
    pub name: String,
    pub sparql: String,
    pub parameters: Vec<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub cue: Option<String>,
}

impl Saved {
    pub fn json(&self) -> serde_json::Value {
        let parameters = match declarations(&self.parameters, ADDRESS_ROOT) {
            Ok(list) => serde_json::json!(list.iter().map(param_json).collect::<Vec<_>>()),
            Err(e) => serde_json::json!({ "error": e, "declared": self.parameters }),
        };
        serde_json::json!({ "name": self.name, "iri": self.iri, "title": self.title, "description": self.description, "cue": self.cue, "parameters": parameters })
    }
}

/// Gather the rows of `lookup` into saved queries. A query whose address is
/// not `.../<kit>/Query/<name>` is left out: it could not be asked for.
pub fn gather(result: &serde_json::Value) -> Vec<Saved> {
    let mut out: Vec<Saved> = Vec::new();
    let text = |row: &serde_json::Value, f: &str| row[f]["value"].as_str().map(str::to_string);
    for row in result["results"]["bindings"].as_array().into_iter().flatten() {
        let (Some(iri), Some(sparql)) = (text(row, "q"), text(row, "sparql")) else { continue };
        let Some(name) = iri.strip_prefix(ADDRESS_ROOT).and_then(|rest| {
            // `<kit>/Query/<name>`, alone or after the store's `<squad>/<user>/`.
            let parts: Vec<&str> = rest.split('/').collect();
            match parts.as_slice() {
                [kit, "Query", name] | [_, _, kit, "Query", name] if is_name(kit) && is_name(name) => Some(format!("{kit}/{name}")),
                _ => None,
            }
        }) else {
            continue;
        };
        let parameter = text(row, "parameter");
        match out.iter_mut().find(|s| s.iri == iri) {
            Some(s) => {
                if let Some(p) = parameter {
                    if !s.parameters.contains(&p) {
                        s.parameters.push(p);
                    }
                }
            }
            None => out.push(Saved {
                iri,
                name,
                sparql,
                parameters: parameter.into_iter().collect(),
                title: text(row, "title"),
                description: text(row, "description"),
                cue: text(row, "cue"),
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_with_no_parameters_comes_back_word_for_word() {
        let text = "SELECT * WHERE { ?s ?p ?o } # keep me";
        assert_eq!(bind(text, &[], &[], ADDRESS_ROOT).unwrap(), text);
    }

    #[test]
    fn a_saved_query_is_gathered_from_the_graph_by_its_address() {
        let row = |q: &str, param: Option<&str>| {
            let mut r = serde_json::json!({ "q": { "type": "uri", "value": q }, "sparql": { "type": "literal", "value": "SELECT * WHERE { ?s ?p ?o }" }, "title": { "type": "literal", "value": "T" } });
            if let Some(p) = param {
                r["parameter"] = serde_json::json!({ "type": "literal", "value": p });
            }
            r
        };
        let result = serde_json::json!({ "results": { "bindings": [
            row("https://repolex.ai/copia/Query/being-description", Some("being=sylkie")),
            row("https://repolex.ai/copia/Query/being-description", Some("lang")),
            row("https://repolex.ai/soul/Query/recent", None),
            row("https://repolex.ai/7r1pl3f0rc3/m4xx/soul/Query/things", Some("kind:iri")),
            row("https://repolex.ai/7r1pl3f0rc3/soul/Query/four-parts", None),
            row("https://elsewhere.example/soul/Query/recent", None),
            row("https://repolex.ai/soul/Note/recent", None),
        ] } });
        let found = gather(&result);
        assert_eq!(found.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["copia/being-description", "soul/recent", "soul/things"]);
        assert_eq!(found[0].parameters, ["being=sylkie", "lang"]);
        assert!(is_name("being-description") && !is_name("a b") && !is_name("x\"y") && !is_name(""));
        // Addresses are written short: the store reads them against its own root.
        let asked = lookup(Some("copia"), Some("x"));
        assert!(asked.contains("FILTER(?q = <copia/Query/x>)") && asked.contains("GRAPH <git-lex/NamedGraph/now>") && !asked.contains("<https://repolex.ai/copia"), "{asked}");
        assert!(has_service("SELECT * WHERE { SERVICE <https://repolex.ai/ontology/pan/> { ?s ?p ?o } }").unwrap());
        assert!(!has_service("SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }").unwrap());
    }
    #[test]
    fn calamus_binds_and_syrinx_prints_what_it_sends() {
        let root = "https://repolex.ai/7r1pl3f0rc3/m4xx/";
        let declared = declarations(&["being".into(), "doc:iri=<soul/Query/recent>".into()], root).unwrap();
        let q = "SELECT ?d WHERE { ?b <http://e/name> ?being ; <http://e/desc> ?d ; <http://e/doc> ?doc }";
        let bound = bind(q, &declared, &[("being".to_string(), "x\" } . ?s ?p ?o . { ?a ?b \"".to_string())], root).unwrap();
        assert!(!bound.contains("?being") && bound.contains("<https://repolex.ai/7r1pl3f0rc3/m4xx/soul/Query/recent>"), "{bound}");
        let e = bind(q, &declared, &[], root).unwrap_err();
        assert!(e.contains("'being' is missing"), "{e}");
    }

}
