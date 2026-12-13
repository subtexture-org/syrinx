//! The directory: which squaddies exist, and which engines hold a store for each.
//!
//! Syrinx keeps no list of its own. It asks the daemons what they serve and
//! lines the answers up by name. The answer is kept in memory for a few
//! seconds (`Directory::FRESH`) so a burst of requests asks the daemons once,
//! and it is read again at once when a name is not found in the kept copy.
//! Nothing is written.
//!
//! There is never a default squaddie. An id that is missing, malformed, unknown
//! or ambiguous is an error, every time.

use crate::engines::{Engine, EngineError, Engines};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const SHORT: usize = 6;

#[derive(Clone, Debug)]
pub struct Squaddie {
    /// First six characters of the first-commit id. INTERNAL: it is how the
    /// daemons' lists are lined up, and it is never shown, never accepted in
    /// a request and never put in an address: people and
    /// stores are known by their readable names, everywhere.
    pub id: String,
    /// The full 40-character first-commit id, when gitlexd knows the
    /// squaddie. INTERNAL, as above: used to send gitlexd its own id and to
    /// recognise the owner of a store from a token.
    pub genesis: Option<String>,
    pub name: Option<String>,
    /// The squaddie's name as it stands in addresses (`juniper7`): one lowercase
    /// word, never all hexadecimal. Accepted wherever an id is.
    pub username: Option<String>,
    /// The squad this one belongs to, as gitlexd reports it. None: not a
    /// squaddie (a project, a shared repository, a test).
    pub squad: Option<String>,
    /// The folder on this machine that holds this one's repository, as the
    /// daemons report it (gitlexd first). A daemon keeps its own store in a
    /// hidden folder inside it (`.pan`, `.horae`). Given here so no daemon
    /// needs a folder list of its own.
    pub folder: Option<String>,
    /// Engine name -> where every address in that store starts, for the
    /// engines whose daemon says. A store that has not moved to an address
    /// with its squad and name in it reports `https://subtexture.org/`.
    pub roots: BTreeMap<Engine, String>,
    /// Engine name -> the store id as that engine's daemon spells it.
    pub stores: BTreeMap<Engine, String>,
    /// Engine name -> how current that store is, as its daemon reported it
    /// when this request was answered. Absent for engines that report none.
    pub as_of: BTreeMap<Engine, Value>,
    /// Engine name -> the store's named graphs and who may read each, for
    /// the engines whose daemon lists them with its stores.
    pub graphs: BTreeMap<Engine, Vec<tessera::GraphDescriptor>>,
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

impl Serialize for Squaddie {
    /// What is shown of a squaddie. No first-commit id, and no store ids:
    /// the engines that hold a store are listed by name.
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serde_json::json!({
            "name": self.label(),
            "squad": self.squad,
            "folder": self.folder,
            "roots": self.roots,
            "stores": self.stores.keys().collect::<Vec<_>>(),
            "as_of": self.as_of,
        })
        .serialize(s)
    }
}

impl Squaddie {
    /// The readable name this one is known by: its user name, or for a store
    /// that belongs to no squad the name gitlexd gives its repository.
    pub fn label(&self) -> Option<&str> {
        self.username.as_deref().or(self.name.as_deref())
    }

    /// The same, for messages and records, where a store with no name at all
    /// still has to be mentioned.
    pub fn shown(&self) -> &str {
        self.label().unwrap_or("(a store with no name)")
    }

    /// Where this squaddie's addresses start: the root its git-lex store
    /// reports, since git-lex is where its documents are, or failing that
    /// one any other engine reports. A caller's query is read against it.
    pub fn root(&self) -> Option<&str> {
        self.roots.get(&Engine::GitLex).or_else(|| self.roots.values().next()).map(String::as_str)
    }
}

/// The directory as it was last read, and when.
#[derive(Default)]
pub struct Kept(Mutex<Option<(Instant, Arc<Directory>)>>);

impl Kept {
    /// The kept copy and its age, however old. None before the first read.
    pub fn last(&self) -> Option<(Duration, Arc<Directory>)> {
        self.0.lock().unwrap().as_ref().map(|(at, dir)| (at.elapsed(), Arc::clone(dir)))
    }
}

impl Directory {
    /// How long a read of the daemons' lists is used before they are asked again.
    pub const FRESH: Duration = Duration::from_secs(5);

    /// The directory, and whether it is the kept copy (true) or was read from
    /// the daemons just now (false).
    pub async fn current(engines: &Engines) -> (Arc<Directory>, bool) {
        match engines.directory.last() {
            Some((age, dir)) if age < Self::FRESH => (dir, true),
            _ => (Self::reload(engines).await, false),
        }
    }

    /// Ask the daemons now, and keep the answer.
    pub async fn reload(engines: &Engines) -> Arc<Directory> {
        let dir = Arc::new(Self::load(engines).await);
        *engines.directory.0.lock().unwrap() = Some((Instant::now(), Arc::clone(&dir)));
        dir
    }

    pub async fn load(engines: &Engines) -> Directory {
        let (lex, pan, ravel, horae, punctum) = tokio::join!(
            engines.list(Engine::GitLex),
            engines.list(Engine::Pan),
            engines.list(Engine::Ravel),
            engines.list(Engine::Horae),
            engines.list(Engine::Punctum)
        );
        let mut dir = Directory { squaddies: BTreeMap::new(), engines: BTreeMap::new(), collisions: BTreeSet::new() };
        // gitlexd first: it is the one that lists everybody.
        for (engine, listed) in [(Engine::GitLex, lex), (Engine::Pan, pan), (Engine::Ravel, ravel), (Engine::Horae, horae), (Engine::Punctum, punctum)] {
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
                        // A store is lined up with the others of the same
                        // user name (names, never the
                        // first-commit id). A daemon that still lists by that
                        // id and gives no name falls through to the old way.
                        let hex = entry.id.len() >= SHORT && is_hex(&entry.id);
                        let by_name = entry.username.clone().or_else(|| (!hex && calamus::names::is_name(&entry.id)).then(|| entry.id.clone()));
                        if let Some(n) = by_name.as_deref() {
                            // A store is its squad and its name together: two
                            // squads may each have a store of the same name.
                            let org = entry.squad.clone();
                            let same = |s: &Squaddie| s.username.as_deref() == Some(n) && s.squad == org;
                            let known = dir.squaddies.values().any(same);
                            if !known && !hex {
                                // The first daemon to name this one. The key is
                                // the squad and name; there is no id to key by.
                                let key = format!("name:{}/{n}", org.as_deref().unwrap_or(""));
                                dir.squaddies.insert(key.clone(), Squaddie {
                                    id: key,
                                    genesis: None,
                                    name: entry.name.clone(),
                                    username: Some(n.to_string()),
                                    squad: org.clone(),
                                    folder: None,
                                    roots: BTreeMap::new(),
                                    stores: BTreeMap::new(),
                                    as_of: BTreeMap::new(),
                                    graphs: BTreeMap::new(),
                                });
                            }
                            if known || !hex {
                                let squaddie = dir.squaddies.values_mut().find(|s| same(s)).expect("just found or made");
                                if squaddie.stores.contains_key(&engine) {
                                    tracing::warn!(engine = engine.name(), name = n, "daemon listed two stores by this name; the second is skipped");
                                    continue;
                                }
                                if hex && squaddie.genesis.is_none() && entry.id.len() == 40 {
                                    squaddie.genesis = Some(entry.id.clone());
                                }
                                squaddie.stores.insert(engine, std::mem::take(&mut entry.id));
                                if let Some(v) = entry.as_of.take() {
                                    squaddie.as_of.insert(engine, v);
                                }
                                if let Some(g) = entry.graphs.take() {
                                    squaddie.graphs.insert(engine, g);
                                }
                                if squaddie.squad.is_none() {
                                    squaddie.squad = entry.squad.take();
                                }
                                if squaddie.folder.is_none() {
                                    squaddie.folder = entry.folder.take();
                                }
                                if let Some(root) = entry.root.take() {
                                    squaddie.roots.entry(engine).or_insert(root);
                                }
                                continue;
                            }
                        } else if !hex {
                            tracing::warn!(engine = engine.name(), id = %entry.id, "daemon listed a store with no name and no id; skipped");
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
            graphs: BTreeMap::new(),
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

    /// The members of a squad, and nothing else: a
    /// list called squad holds squad members only.
    pub fn squad(&self) -> Vec<&Squaddie> {
        // "default" is what a daemon calls a standalone store with no squad.
        self.listed().into_iter().filter(|a| a.squad.as_deref().is_some_and(|s| s != "default")).collect()
    }

    /// Everything the daemons list that can be routed to: squaddies and the
    /// stores that belong to no squad.
    pub fn listed(&self) -> Vec<&Squaddie> {
        self.squaddies.values().filter(|a| !self.collisions.contains(&a.id)).collect()
    }

    /// Turn the name a caller sent into one squaddie, or refuse. Only a
    /// name is accepted. A first-commit id, short or long, is not a name.
    /// The same name in two squads is ambiguous here; `resolve_in` names
    /// the squad too.
    pub fn resolve(&self, name: &str) -> Result<&Squaddie, ResolveError> {
        self.resolve_where(None, name)
    }

    /// The store with this name in this squad: the pair is what identifies
    /// a store, so this is what a path with both in it uses.
    pub fn resolve_in(&self, squad: &str, name: &str) -> Result<&Squaddie, ResolveError> {
        self.resolve_where(Some(squad), name)
    }

    fn resolve_where(&self, squad: Option<&str>, name: &str) -> Result<&Squaddie, ResolveError> {
        let fits = |w: &str| !w.is_empty() && w.len() <= 64 && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !fits(name) || squad.is_some_and(|s| !fits(s)) {
            return Err(ResolveError::Malformed);
        }
        let mut named = self.listed().into_iter().filter(|a| a.label() == Some(name) && squad.map_or(true, |s| a.squad.as_deref() == Some(s)));
        match (named.next(), named.next()) {
            (Some(squaddie), None) => Ok(squaddie),
            (Some(_), Some(_)) => Err(ResolveError::Ambiguous),
            _ if self.down().is_empty() => Err(ResolveError::Unknown),
            _ => Err(ResolveError::CannotTell(self.down())),
        }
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
        d.add(Engine::GitLex, "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".into(), Some("juniper7".into()), None);
        d.add(Engine::Ravel, "a1b2c3".into(), None, None);
        d.add(Engine::Pan, "000000".into(), None, None);
        let me = d.squaddies.get_mut("a1b2c3").unwrap();
        me.username = Some("juniper7".into());
        me.roots.insert(Engine::GitLex, "https://subtexture.org/0rchard/juniper7/".into());
        d
    }

    #[test]
    fn a_squaddie_is_found_by_name_and_never_by_a_first_commit_id() {
        let d = dir();
        assert_eq!(d.resolve("juniper7").unwrap().id, "a1b2c3");
        assert_eq!(d.resolve("juniper7").unwrap().root(), Some("https://subtexture.org/0rchard/juniper7/"));
        assert_eq!(d.resolve("juniper7").unwrap().stores.len(), 2);
        assert!(matches!(d.resolve("r0wan"), Err(ResolveError::Unknown)));
        for hex in ["a1b2c3", "a1b2c3d4", "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678", "000000"] {
            assert_eq!(d.resolve(hex).unwrap_err(), ResolveError::Unknown, "{hex}");
        }
        for bad in ["", "zz zz", "../../etc/passwd"] {
            assert_eq!(d.resolve(bad).unwrap_err(), ResolveError::Malformed, "{bad:?}");
        }
    }

    #[test]
    fn what_is_shown_of_a_squaddie_carries_no_first_commit_id() {
        let shown = serde_json::to_string(d_me()).unwrap();
        assert!(shown.contains("\"name\":\"juniper7\"") && !shown.contains("a1b2c3"), "{shown}");
    }

    fn d_me() -> &'static Squaddie {
        Box::leak(Box::new(dir().resolve("juniper7").unwrap().clone()))
    }

    #[test]
    fn the_same_name_in_two_squads_is_two_stores() {
        let mut d = dir();
        for (key, squad) in [("name:0rchard/wr3n", "0rchard"), ("name:harbor/wr3n", "harbor")] {
            d.squaddies.insert(key.into(), Squaddie {
                id: key.into(),
                genesis: None,
                name: None,
                username: Some("wr3n".into()),
                squad: Some(squad.into()),
                folder: None,
                roots: BTreeMap::new(),
                stores: BTreeMap::new(),
                as_of: BTreeMap::new(),
                graphs: BTreeMap::new(),
            });
        }
        assert_eq!(d.resolve_in("0rchard", "wr3n").unwrap().id, "name:0rchard/wr3n");
        assert_eq!(d.resolve_in("harbor", "wr3n").unwrap().id, "name:harbor/wr3n");
        assert_eq!(d.resolve("wr3n").unwrap_err(), ResolveError::Ambiguous);
        assert_eq!(d.resolve_in("elsewhere", "wr3n").unwrap_err(), ResolveError::Unknown);
        assert_eq!(d.resolve_in("../x", "wr3n").unwrap_err(), ResolveError::Malformed);
    }

    #[test]
    fn unknown_is_unknown_and_never_a_default() {
        assert_eq!(dir().resolve("nobody").unwrap_err(), ResolveError::Unknown);
    }

    #[test]
    fn shared_short_ids_are_not_routed() {
        let mut d = dir();
        d.add(Engine::GitLex, "a1b2c3ffffffffffffffffffffffffffffffffff".into(), None, None);
        assert_eq!(d.resolve("juniper7").unwrap_err(), ResolveError::Unknown);
        assert!(d.listed().iter().all(|a| a.id != "a1b2c3"));
    }
}
