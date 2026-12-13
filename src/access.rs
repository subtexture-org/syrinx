//! WHO IS ASKING, AND MAY THEY.
//!
//! WHO IS ASKING is answered by tessera, the stack's shared library for it,
//! so every daemon checks a caller the same way, with the same code. A
//! squaddie proves who it is with a token it signs itself, a
//! JSON Web Token (RFC 7519) signed with its Ed25519 key, sent as
//! `Authorization: Bearer <token>`. git-lex binds the keys and lists their
//! public halves in `~/.lex/identity/jwks.json`; a service acting for someone
//! also carries a grant, listed in `grants.json` beside it. What exactly is
//! checked is written down in tessera's README and tested there, including
//! the cases Syrinx's own checker was tested with until 0.13.0.
//!
//! Syrinx adds two things of its own:
//!
//!   - A request with no Authorization header is still answered, by an
//!     unidentified caller. A header that fails the check is refused (401).
//!   - The header is passed on unchanged to each daemon, so each can check
//!     the caller for itself. Syrinx never makes a token and never asks a
//!     daemon as anyone but the caller.
//!
//! MAY THEY is worked out for every read. Every read Syrinx makes of a
//! squaddie's store passes through `allow` first. `allow` works out the answer
//! (`check`) and writes it down (`Watch`, shown in /health). What happens next
//! follows the stack's `auth_mode` (`~/.config/subtexture/config.toml`, or
//! `SUBTEXTURE_AUTH_MODE`):
//!
//!   - `permissive` (the default): the read goes ahead either way, and a
//!     refusal is only counted, as what `enforced` would refuse.
//!   - `enforced`: a refused read is not made. The caller gets 401 when it
//!     sent no token and 403 when it did.
//!
//! The mode is read again at most every two seconds, so switching it in the
//! file takes effect without a restart. A file that cannot be read as a mode
//! counts as `enforced`: a broken setting closes, it never opens.
//!
//! The rule `check` applies. Syrinx reads a store, and cannot know which of
//! the store's graphs a query will touch, so its question is coarser than a
//! daemon's: may this caller read ANY graph this store describes? Each graph
//! is judged by tessera's `check_read` from the description the store itself
//! gave (owner, visibility, readableBy: see graphs.rs). A store that
//! describes no graphs is taken as private to its owner. The daemon stays
//! the judge of each graph.

use crate::directory::Squaddie;
use crate::engines::Engine;
use crate::graphs::Gathered;
use oxrdf::{GraphNameRef, TermRef};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The scope word for asking Syrinx anything. Not enforced yet:
/// kept so the word has one home when it is.
#[allow(dead_code)]
pub const SCOPE: &str = "syrinx:read";

/// Who is asking.
#[derive(Clone, Debug, Default)]
pub struct Caller {
    /// Who the request is for: the user name of the squaddie or person a
    /// token proved. None: unidentified.
    pub squaddie: Option<String>,
    /// The service acting for them, when the token was a service's. None:
    /// they are acting for themselves.
    pub actor: Option<String>,
    /// What the grant lets that service do. None when there is no service.
    pub scope: Option<Vec<String>>,
    /// The Authorization header as it arrived, passed on unchanged to the
    /// daemons so each can check the caller for itself.
    pub authorization: Option<String>,
    /// Everything tessera proved about the caller (address, squad, expiry),
    /// in the form its access checks take.
    pub proven: Option<tessera::Caller>,
    /// The owner of this machine, as recorded beside the key list when the
    /// request arrived. The machine's owner may read every store on it.
    pub machine_owner: Option<tessera::Owner>,
}

impl Caller {
    /// How an answer names its caller. `null` means nobody was identified.
    pub fn json(&self) -> Value {
        match &self.squaddie {
            Some(a) => json!({ "squaddie": a, "actor": self.actor }),
            None => Value::Null,
        }
    }
}

/// What one store says about one of its graphs: owner, visibility, readableBy.
type Described = (Option<String>, Option<String>, Vec<String>);

/// Would this caller be let read this store? `Err` is the reason not.
pub fn check(caller: &Caller, squaddie: &Squaddie, engine: Engine, held: &Gathered) -> Result<(), String> {
    let (proven, machine_owner) = (caller.proven.as_ref(), caller.machine_owner.as_ref());
    // The store's own squaddie, known by the first commit its token proved.
    if let (Some(p), Some(g)) = (proven, squaddie.genesis.as_ref()) {
        if &p.genesis == g {
            return Ok(());
        }
    }
    // Each engine states these under its own name (git-lex:owner, pan:owner),
    // so the last word of the name is what is read.
    // Or by squad and user name, where no daemon gives a first-commit id.
    if let Some(p) = proven {
        if p.username.is_some() && p.username == squaddie.username && p.squad.is_some() && p.squad == squaddie.squad {
            return Ok(());
        }
    }
    let address = crate::graphs::address(squaddie, engine);
    let mut graphs: BTreeMap<String, Described> = BTreeMap::new();
    for q in held.dataset.iter() {
        let GraphNameRef::NamedNode(store) = q.graph_name else { continue };
        if store.as_str() != address {
            continue;
        }
        let entry = graphs.entry(q.subject.to_string()).or_default();
        let Some(word) = q.predicate.as_str().strip_prefix("https://subtexture.org/ontology/").and_then(|r| r.rsplit_once('/')).map(|(_, w)| w) else { continue };
        let value = match q.object {
            TermRef::NamedNode(n) => n.as_str().to_string(),
            TermRef::Literal(l) => l.value().to_string(),
            _ => continue,
        };
        match word {
            "owner" => entry.0 = Some(value),
            "visibility" => entry.1 = Some(value),
            "readableBy" => entry.2.push(value),
            _ => {}
        }
    }
    if graphs.is_empty() {
        return tessera::check_read(proven, &tessera::GraphAccess::default(), machine_owner)
            .map_err(|d| format!("{} (Syrinx holds no graph descriptions for this store, so it is taken as private to its owner)", d.reason()));
    }
    let mut first = None;
    for (owner, visibility, readable) in graphs.values() {
        // A visibility word nobody defined is read as private, never as open.
        let visibility = tessera::Visibility::parse(visibility.as_deref()).unwrap_or_default();
        let readable: Vec<&str> = readable.iter().map(String::as_str).collect();
        match tessera::check_read(proven, &tessera::GraphAccess { owner: owner.as_deref(), visibility, readable_by: &readable }, machine_owner) {
            Ok(()) => return Ok(()),
            Err(d) => {
                first.get_or_insert(d.reason().to_string());
            }
        }
    }
    Err(format!("none of the {} graphs this store describes may be read by this caller. The first: {}", graphs.len(), first.unwrap_or_default()))
}

/// The record of what `check` said. Nothing is refused on the strength of it.
#[derive(Default)]
pub struct Watch {
    /// A mode fixed for good (tests). Takes the place of the file.
    fixed: OnceLock<tessera::AuthMode>,
    /// Where the stack's settings are, once Syrinx is serving. Unset and
    /// not fixed: permissive.
    paths: OnceLock<tessera::SubtexturePaths>,
    /// The mode last read from the file, and when.
    read: Mutex<Option<(Instant, tessera::AuthMode)>>,
    checked: AtomicU64,
    would_refuse: AtomicU64,
    recent: Mutex<VecDeque<Value>>,
}

impl Watch {
    const KEPT: usize = 20;

    /// How long a reading of the mode is used before the file is read again.
    const FRESH: Duration = Duration::from_secs(2);

    /// Fix the mode for good, in place of the file.
    #[cfg(test)]
    pub fn set_mode(&self, mode: tessera::AuthMode) {
        let _ = self.fixed.set(mode);
    }

    /// Follow the stack's settings: the mode is read from them from now on.
    pub fn follow(&self, paths: tessera::SubtexturePaths) {
        let _ = self.paths.set(paths);
    }

    pub fn mode(&self) -> tessera::AuthMode {
        if let Some(m) = self.fixed.get() {
            return *m;
        }
        let Some(paths) = self.paths.get() else { return tessera::AuthMode::default() };
        let mut read = self.read.lock().unwrap();
        if let Some((at, m)) = *read {
            if at.elapsed() < Self::FRESH {
                return m;
            }
        }
        let m = paths.auth_mode().unwrap_or_else(|e| {
            tracing::warn!("auth_mode could not be read ({e}); taken as enforced until it can");
            tessera::AuthMode::Enforced
        });
        if read.map(|(_, was)| was) != Some(m) {
            tracing::info!("auth_mode is {}", m.as_str());
        }
        *read = Some((Instant::now(), m));
        m
    }

    fn note(&self, caller: &Caller, squaddie: &Squaddie, engine: Engine, verdict: &Result<(), String>) {
        self.checked.fetch_add(1, Ordering::Relaxed);
        let Err(why) = verdict else { return };
        self.would_refuse.fetch_add(1, Ordering::Relaxed);
        tracing::info!("access (not enforced): would refuse {:?} reading {} {}: {why}", caller.squaddie, squaddie.shown(), engine.name());
        let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mut recent = self.recent.lock().unwrap();
        if recent.len() == Self::KEPT {
            recent.pop_front();
        }
        recent.push_back(json!({ "at": at, "caller": caller.json(), "squaddie": squaddie.shown(), "engine": engine, "why": why }));
    }

    /// For /health.
    pub fn status(&self) -> Value {
        json!({
            "mode": self.mode().as_str(),
            "enforced": self.mode().is_enforced(),
            "note": if self.mode().is_enforced() {
                "every read is checked, and a read the check refuses is not made. would_refuse counts those refusals"
            } else {
                "every read is checked and none is refused. would_refuse counts the reads that would be refused in enforced mode"
            },
            "checked": self.checked.load(Ordering::Relaxed),
            "would_refuse": self.would_refuse.load(Ordering::Relaxed),
            "recent_would_refuse": *self.recent.lock().unwrap(),
        })
    }
}

/// Every read passes through here. Works out the answer and writes it down.
/// In enforced mode a refusal stops the read; in permissive mode the read
/// goes ahead.
pub fn allow(watch: &Watch, caller: &Caller, squaddie: &Squaddie, engine: Engine, held: &Gathered) -> Result<(), String> {
    let verdict = check(caller, squaddie, engine, held);
    watch.note(caller, squaddie, engine, &verdict);
    if watch.mode().is_enforced() {
        verdict
    } else {
        Ok(())
    }
}

/// The host's list of squaddies' public keys, read from the file git-lex writes.
pub struct Identity {
    keys: tessera::HostKeys,
}

impl Identity {
    pub fn new(path: PathBuf) -> Self {
        let keys = tessera::HostKeys::new(path);
        if let Some(e) = keys.status().error {
            tracing::warn!("{e}. Callers that send a token will be refused until it can be read");
        }
        Identity { keys }
    }

    /// For /health: where the list is and how many squaddies are on it.
    pub fn status(&self) -> Value {
        serde_json::to_value(self.keys.status()).unwrap_or(Value::Null)
    }

    /// The caller of a request, from its Authorization header. `Err` is the
    /// reason a presented token was refused.
    pub fn caller(&self, authorization: Option<&str>, now: u64) -> Result<Caller, String> {
        match self.keys.identify(authorization, now).map_err(|e| e.0)? {
            None => Ok(Caller::default()),
            Some(p) => Ok(Caller {
                squaddie: Some(p.username.clone().unwrap_or_else(|| p.subject.clone())),
                actor: p.actor.clone(),
                scope: p.scope.clone(),
                authorization: authorization.map(str::to_string),
                machine_owner: self.keys.owner().ok().flatten(),
                proven: Some(p),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        // A key list that does not exist: nobody can be proved.
        Identity::new(PathBuf::from("/nonexistent/syrinx-test/jwks.json"))
    }

    #[test]
    fn no_header_is_an_unidentified_caller_not_a_refusal() {
        let c = identity().caller(None, 0).unwrap();
        assert!(c.squaddie.is_none() && c.authorization.is_none());
        assert_eq!(c.json(), Value::Null);
    }

    #[test]
    fn a_header_that_is_not_a_bearer_token_is_refused() {
        assert!(identity().caller(Some("Basic abc"), 0).unwrap_err().contains("Bearer"));
        assert!(identity().caller(Some("Bearer "), 0).is_err());
    }

    #[test]
    fn a_token_nobody_can_vouch_for_is_refused() {
        assert!(identity().caller(Some("Bearer a.b.c"), 0).is_err());
    }

    #[test]
    fn an_answer_names_its_caller_by_squaddie_and_actor() {
        let me = Caller { squaddie: Some("juniper7".into()), ..Default::default() };
        let through = Caller { squaddie: Some("juniper7".into()), actor: Some("subtexture-ui".into()), ..Default::default() };
        assert_eq!(me.json(), json!({ "squaddie": "juniper7", "actor": null }));
        assert_eq!(through.json(), json!({ "squaddie": "juniper7", "actor": "subtexture-ui" }));
    }

    fn proven(user: &str, genesis: &str) -> Caller {
        let p = tessera::Caller {
            subject: format!("https://subtexture.org/0rchard/{user}/soul/Soul/{user}"),
            genesis: genesis.into(),
            username: Some(user.into()),
            squad: Some("0rchard".into()),
            actor: None,
            scope: None,
            expires: 0,
        };
        Caller { squaddie: Some(user.into()), proven: Some(p), ..Default::default() }
    }

    fn store(visibility: &str, readable_by: Option<&str>) -> (Squaddie, Gathered) {
        use oxrdf::{GraphName, Literal, NamedNode, Quad};
        let s = Squaddie {
            id: "a1b2c3".into(),
            genesis: Some("a1b2c3dd".into()),
            name: None,
            username: Some("juniper7".into()), squad: None, folder: None,
            roots: [(Engine::GitLex, "https://subtexture.org/0rchard/juniper7/".to_string())].into(),
            stores: Default::default(),
            as_of: Default::default(),
            graphs: Default::default(),
        };
        let n = |x: &str| NamedNode::new(x).unwrap();
        let (g, at) = (n("https://subtexture.org/0rchard/juniper7/pan/NamedGraph/pan"), GraphName::NamedNode(n("https://subtexture.org/0rchard/juniper7/pan/")));
        let mut held = Gathered::default();
        held.dataset.insert(&Quad::new(g.clone(), n("https://subtexture.org/ontology/pan/owner"), n("https://subtexture.org/0rchard/juniper7/soul/Soul/juniper7"), at.clone()));
        held.dataset.insert(&Quad::new(g.clone(), n("https://subtexture.org/ontology/pan/visibility"), Literal::new_simple_literal(visibility), at.clone()));
        if let Some(r) = readable_by {
            held.dataset.insert(&Quad::new(g, n("https://subtexture.org/ontology/pan/readableBy"), n(r), at));
        }
        (s, held)
    }

    #[test]
    fn a_private_store_would_be_read_by_its_owner_and_nobody_else() {
        let (s, held) = store("private", None);
        assert!(check(&proven("juniper7", "a1b2c3dd"), &s, Engine::Pan, &held).is_ok());
        // Known by the graph's stated owner too, not only by the first commit.
        assert!(check(&proven("juniper7", "another"), &s, Engine::Pan, &held).is_ok());
        assert!(check(&proven("wr3n", "9e8d7c"), &s, Engine::Pan, &held).unwrap_err().contains("not permitted"));
        assert!(check(&Caller::default(), &s, Engine::Pan, &held).unwrap_err().contains("Bearer"));
    }

    #[test]
    fn a_store_shared_with_the_squad_would_be_read_by_a_squaddie() {
        let (s, held) = store("shared", Some("https://subtexture.org/0rchard"));
        assert!(check(&proven("wr3n", "9e8d7c"), &s, Engine::Pan, &held).is_ok());
        assert!(check(&Caller::default(), &s, Engine::Pan, &held).is_err());
        let (s, held) = store("public", None);
        assert!(check(&Caller::default(), &s, Engine::Pan, &held).is_ok());
    }

    #[test]
    fn the_machine_owner_would_read_every_store() {
        let (s, held) = store("private", None);
        let mut person = proven("goodlux", "feed");
        person.machine_owner = Some(tessera::Owner { owner: "someone".into(), genesis: "feed".into(), since: 0 });
        assert!(check(&person, &s, Engine::Pan, &held).is_ok());
    }

    #[test]
    fn a_store_with_no_descriptions_held_is_taken_as_private_to_its_owner() {
        let (s, held) = store("public", None);
        // Held for pan only: the same squaddie's ravel store describes nothing.
        assert!(check(&proven("juniper7", "a1b2c3dd"), &s, Engine::Ravel, &held).is_ok());
        assert!(check(&proven("wr3n", "9e8d7c"), &s, Engine::Ravel, &held).unwrap_err().contains("no graph descriptions"));
    }

    #[test]
    fn a_would_be_refusal_is_written_down_and_the_read_goes_ahead() {
        let (s, held) = store("private", None);
        let watch = Watch::default();
        assert!(allow(&watch, &proven("wr3n", "9e8d7c"), &s, Engine::Pan, &held).is_ok());
        assert!(allow(&watch, &proven("juniper7", "a1b2c3dd"), &s, Engine::Pan, &held).is_ok());
        let st = watch.status();
        assert_eq!((st["checked"].as_u64(), st["would_refuse"].as_u64()), (Some(2), Some(1)));
        assert_eq!(st["recent_would_refuse"][0]["squaddie"], "juniper7");
    }

    #[test]
    fn in_enforced_mode_a_refused_read_is_not_made() {
        let (s, held) = store("private", None);
        let watch = Watch::default();
        watch.set_mode(tessera::AuthMode::Enforced);
        assert!(allow(&watch, &proven("wr3n", "9e8d7c"), &s, Engine::Pan, &held).is_err());
        assert!(allow(&watch, &Caller::default(), &s, Engine::Pan, &held).is_err());
        assert!(allow(&watch, &proven("juniper7", "a1b2c3dd"), &s, Engine::Pan, &held).is_ok());
        assert_eq!(watch.status()["enforced"], true);
        assert_eq!(Watch::default().status()["mode"], "permissive");
    }

    #[test]
    fn the_mode_follows_the_file_and_a_broken_file_closes() {
        let dir = std::env::temp_dir().join(format!("syrinx-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "auth_mode = \"permissive\"\n").unwrap();
        let watch = Watch::default();
        watch.follow(tessera::SubtexturePaths::for_home(&dir).with_subtexture_config(&dir));
        assert_eq!(watch.mode(), tessera::AuthMode::Permissive);
        std::fs::write(&file, "auth_mode = \"enforcd\"\n").unwrap();
        *watch.read.lock().unwrap() = None;
        assert_eq!(watch.mode(), tessera::AuthMode::Enforced);
        std::fs::write(&file, "auth_mode = \"enforced\"\n").unwrap();
        *watch.read.lock().unwrap() = None;
        assert_eq!(watch.mode(), tessera::AuthMode::Enforced);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
