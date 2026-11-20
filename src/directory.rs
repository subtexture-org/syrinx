//! The directory: which squaddies exist, and which engines hold a store for each.
//!
//! Syrinx keeps no list of its own. On every request it asks the four
//! daemons what they serve and lines the answers up by the first six
//! characters of the squaddie's first-commit id, which is the one spelling all
//! three share. Nothing is cached and nothing is written.
//!
//! There is never a default squaddie. An id that is missing, malformed, unknown
//! or ambiguous is an error, every time.

use crate::engines::{Engine, EngineError, Engines};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub const SHORT: usize = 6;

#[derive(Clone, Debug, Serialize)]
pub struct Squaddie {
    /// First six characters of the first-commit id.
    pub id: String,
    /// The full 40-character first-commit id, when gitlexd knows the squaddie.
    pub genesis: Option<String>,
    pub name: Option<String>,
    /// The squaddie's name as it stands in addresses (`m4xx`): one lowercase
    /// word, never all hexadecimal. Accepted wherever an id is.
    pub username: Option<String>,
    /// The squad this one belongs to, as gitlexd reports it. None: not a
    /// squaddie (a project, a shared repository, a test).
    pub squad: Option<String>,
    /// The folder on this machine that holds this one's repository, as the
    /// daemons report it (gitlexd first). A daemon keeps its own store in a
    /// hidden folder inside it (`.pan`, `.horae`). Given here so no daemon
    /// needs a folder list of its own (goodlux, 2026-11-20).
    pub folder: Option<String>,
    /// Engine name -> where every address in that store starts, for the
    /// engines whose daemon says. A store that has not moved to an address
    /// with its squad and name in it reports `https://repolex.ai/`.
    pub roots: BTreeMap<Engine, String>,
    /// Engine name -> the store id as that engine's daemon spells it.
    pub stores: BTreeMap<Engine, String>,
    /// Engine name -> how current that store is, as its daemon reported it
    /// when this request was answered. Absent for engines that report none.
    pub as_of: BTreeMap<Engine, Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EngineState {
    pub daemon: &'static str,
    pub address: String,
    pub up: bool,
    pub stores: usize,
    pub error: Option<String>,
}

pub struct Directory {
    pub squaddies: BTreeMap<String, Squaddie>,
    pub engines: BTreeMap<Engine, EngineState>,
    /// Six-character ids that two different full ids share. Never routed.
    pub(crate) collisions: BTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// Not 6 to 40 hex characters.
    Malformed,
    /// Well formed, and no daemon that answered knows it.
    Unknown,
    /// Not found, but a daemon was down, so "unknown" cannot be claimed.
    CannotTell(Vec<&'static str>),
    /// More than one squaddie matches.
    Ambiguous,
}

impl Squaddie {
    /// Where this squaddie's addresses start: the root its git-lex store
    /// reports, since git-lex is where its documents are, or failing that
    /// one any other engine reports. A caller's query is read against it.
    pub fn root(&self) -> Option<&str> {
        self.roots.get(&Engine::GitLex).or_else(|| self.roots.values().next()).map(String::as_str)
    }
}

impl Directory {
    pub async fn load(engines: &Engines) -> Directory {
        let (lex, pan, ravel, horae) = tokio::join!(
            engines.list(Engine::GitLex),
            engines.list(Engine::Pan),
            engines.list(Engine::Ravel),
            engines.list(Engine::Horae)
        );
        let mut dir = Directory { squaddies: BTreeMap::new(), engines: BTreeMap::new(), collisions: BTreeSet::new() };
        // gitlexd first: it is the one that knows full ids and names.
        for (engine, listed) in [(Engine::GitLex, lex), (Engine::Pan, pan), (Engine::Ravel, ravel), (Engine::Horae, horae)] {
            let mut state = EngineState {
                daemon: engine.daemon(),
                address: engines.base(engine).to_string(),
                up: true,
                stores: 0,
                error: None,
            };
            match listed {
                Ok(entries) => {
                    state.stores = entries.len();
                    for mut entry in entries {
                        // pand names a store by its soul's user name, never by
                        // the first-commit id (goodlux, 2026-11-20). Such a
                        // store is lined up with the squaddie of that name,
                        // whom gitlexd has already listed.
                        if calamus::names::is_name(&entry.id) {
                            let found = dir.squaddies.values_mut().find(|s| s.username.as_deref() == Some(entry.id.as_str()));
                            match found {
                                Some(squaddie) if !squaddie.stores.contains_key(&engine) => {
                                    squaddie.stores.insert(engine, std::mem::take(&mut entry.id));
                                }
                                _ => tracing::warn!(engine = engine.name(), id = %entry.id, "daemon listed a store by a name no other daemon knows, or twice; skipped"),
                            }
                            continue;
                        }
                        let (username, root, squad) = (entry.username.clone(), entry.root.clone(), entry.squad.clone());
                        let folder = entry.folder.clone();
                        let short = entry.id.get(..SHORT).map(str::to_string);
                        dir.add(engine, entry.id, entry.name, entry.as_of);
                        if let Some(squaddie) = short.and_then(|s| dir.squaddies.get_mut(&s)) {
                            if squaddie.username.is_none() {
                                squaddie.username = username;
                            }
                            if squaddie.squad.is_none() {
                                squaddie.squad = squad;
                            }
                            if squaddie.folder.is_none() {
                                squaddie.folder = folder;
                            }
                            if let Some(root) = root {
                                squaddie.roots.entry(engine).or_insert(root);
                            }
                        }
                    }
                }
                Err(err) => {
                    state.up = false;
                    state.error = Some(match err {
                        EngineError::Down(m) | EngineError::NoStore(m) | EngineError::BadQuery(m) | EngineError::Failed(m) => m,
                    });
                }
            }
            dir.engines.insert(engine, state);
        }
        dir
    }

    fn add(&mut self, engine: Engine, store_id: String, name: Option<String>, as_of: Option<Value>) {
        if store_id.len() < SHORT || !is_hex(&store_id) {
            tracing::warn!(engine = engine.name(), id = %store_id, "daemon listed a store whose id is not hex; skipped");
            return;
        }
        let short = store_id[..SHORT].to_string();
        let full = (store_id.len() == 40).then(|| store_id.clone());
        let squaddie = self.squaddies.entry(short.clone()).or_insert_with(|| Squaddie {
            id: short.clone(),
            genesis: None,
            name: None,
            username: None,
            squad: None,
            folder: None,
            roots: BTreeMap::new(),
            stores: BTreeMap::new(),
            as_of: BTreeMap::new(),
        });
        match (&squaddie.genesis, &full) {
            (Some(have), Some(new)) if have != new => {
                tracing::warn!(id = %short, "two different full ids share this short id; it will not be routed");
                self.collisions.insert(short);
                return;
            }
            (None, Some(_)) => squaddie.genesis = full,
            _ => {}
        }
        if squaddie.name.is_none() {
            squaddie.name = name;
        }
        if squaddie.stores.contains_key(&engine) {
            tracing::warn!(engine = engine.name(), id = %short, "daemon listed two stores with this short id; it will not be routed");
            self.collisions.insert(short);
            return;
        }
        squaddie.stores.insert(engine, store_id);
        if let Some(v) = as_of {
            squaddie.as_of.insert(engine, v);
        }
    }

    pub fn down(&self) -> Vec<&'static str> {
        self.engines.values().filter(|s| !s.up).map(|s| s.daemon).collect()
    }

    /// The members of a squad, and nothing else (goodlux, 2026-11-20: a
    /// list called squad holds squad members only).
    pub fn squad(&self) -> Vec<&Squaddie> {
        self.listed().into_iter().filter(|a| a.squad.is_some()).collect()
    }

    /// Everything the daemons list that can be routed to: squaddies and the
    /// stores that belong to no squad.
    pub fn listed(&self) -> Vec<&Squaddie> {
        self.squaddies.values().filter(|a| !self.collisions.contains(&a.id)).collect()
    }

    /// Turn the id or the name a caller sent into one squaddie, or refuse.
    pub fn resolve(&self, id: &str) -> Result<&Squaddie, ResolveError> {
        // A name has a letter from g to z, so it is never mistaken for an id.
        if calamus::names::is_name(id) {
            let mut named = self.listed().into_iter().filter(|a| a.username.as_deref() == Some(id));
            return match (named.next(), named.next()) {
                (Some(squaddie), None) => Ok(squaddie),
                (Some(_), Some(_)) => Err(ResolveError::Ambiguous),
                _ if self.down().is_empty() => Err(ResolveError::Unknown),
                _ => Err(ResolveError::CannotTell(self.down())),
            };
        }
        let id = id.to_ascii_lowercase();
        if id.len() < SHORT || id.len() > 40 || !is_hex(&id) {
            return Err(ResolveError::Malformed);
        }
        let short = &id[..SHORT];
        if self.collisions.contains(short) {
            return Err(ResolveError::Ambiguous);
        }
        let not_found = || {
            let down = self.down();
            if down.is_empty() { ResolveError::Unknown } else { ResolveError::CannotTell(down) }
        };
        let squaddie = self.squaddies.get(short).ok_or_else(not_found)?;
        if id.len() > SHORT {
            // A longer id must match the full id. If no daemon has told us
            // the full id, the extra characters cannot be checked, and an id
            // that cannot be checked is not accepted.
            match &squaddie.genesis {
                Some(full) if full.starts_with(&id) => {}
                _ => return Err(not_found()),
            }
        }
        Ok(squaddie)
    }
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> Directory {
        let mut d = Directory { squaddies: BTreeMap::new(), engines: BTreeMap::new(), collisions: BTreeSet::new() };
        d.add(Engine::GitLex, "b5f080a1bd3c1c143c7397f8835157363e990d7b".into(), Some("m4xx".into()), None);
        d.add(Engine::Ravel, "b5f080".into(), None, None);
        d.add(Engine::Pan, "000000".into(), None, None);
        let me = d.squaddies.get_mut("b5f080").unwrap();
        me.username = Some("m4xx".into());
        me.roots.insert(Engine::GitLex, "https://repolex.ai/7r1pl3f0rc3/m4xx/".into());
        d
    }

    #[test]
    fn a_name_resolves_like_an_id_and_is_never_read_as_one() {
        let d = dir();
        assert_eq!(d.resolve("m4xx").unwrap().id, "b5f080");
        assert_eq!(d.resolve("m4xx").unwrap().root(), Some("https://repolex.ai/7r1pl3f0rc3/m4xx/"));
        // Not a store's name, and not an id either.
        assert!(matches!(d.resolve("s3lk13"), Err(ResolveError::Unknown)));
        assert!(matches!(d.resolve("M4XX"), Err(ResolveError::Malformed)));
        // A store whose daemon gives no root has none: nothing is made up.
        assert_eq!(d.resolve("000000").unwrap().root(), None);
    }

    #[test]
    fn malformed_ids_are_refused() {
        let d = dir();
        // "zzzzzz" has the shape of a name now, so it is unknown and not malformed.
        assert_eq!(d.resolve("zzzzzz").unwrap_err(), ResolveError::Unknown);
        for bad in ["", "b5f08", "zz-zz", "../../etc/passwd", "b5f080a1bd3c1c143c7397f8835157363e990d7b0"] {
            assert_eq!(d.resolve(bad).unwrap_err(), ResolveError::Malformed, "{bad:?}");
        }
    }

    #[test]
    fn short_and_full_ids_resolve_to_the_same_squaddie() {
        let d = dir();
        let a = d.resolve("b5f080").unwrap();
        assert_eq!(a.name.as_deref(), Some("m4xx"));
        assert_eq!(a.stores.len(), 2);
        assert_eq!(d.resolve("B5F080A1BD3C1C143C7397F8835157363E990D7B").unwrap().id, "b5f080");
        assert_eq!(d.resolve("b5f080a1").unwrap().id, "b5f080");
    }

    #[test]
    fn a_longer_id_must_match_the_full_id() {
        let d = dir();
        assert_eq!(d.resolve("b5f080ff").unwrap_err(), ResolveError::Unknown);
        // 000000 is known only by six characters, so a longer spelling cannot be checked.
        assert_eq!(d.resolve("0000000").unwrap_err(), ResolveError::Unknown);
        assert!(d.resolve("000000").is_ok());
    }

    #[test]
    fn unknown_is_unknown_and_never_a_default() {
        assert_eq!(dir().resolve("abcdef").unwrap_err(), ResolveError::Unknown);
    }

    #[test]
    fn shared_short_ids_are_not_routed() {
        let mut d = dir();
        d.add(Engine::GitLex, "b5f080ffffffffffffffffffffffffffffffffff".into(), None, None);
        assert_eq!(d.resolve("b5f080").unwrap_err(), ResolveError::Ambiguous);
        assert!(d.listed().iter().all(|a| a.id != "b5f080"));
    }
}
