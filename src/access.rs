//! WHO IS ASKING, AND MAY THEY.
//!
//! WHO IS ASKING is answered by tessera, the stack's shared library for it
//! (goodlux, 2026-11-19: every daemon checks a caller the same way, with the
//! same code). A squaddie proves who it is with a token it signs itself, a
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
//! MAY THEY is not decided here yet. Every read Syrinx makes of a squaddie's
//! store passes through `allow` first, and `allow` lets everything through
//! until goodlux says to switch the check on.

use crate::directory::Squaddie;
use crate::engines::Engine;
use serde_json::{json, Value};
use std::path::PathBuf;

/// The scope word for asking Syrinx anything. Not enforced yet (goodlux,
/// 2026-11-18): kept so the word has one home when it is.
#[allow(dead_code)]
pub const SCOPE: &str = "syrinx:read";

/// Who is asking.
#[derive(Clone, Debug, Default)]
pub struct Caller {
    /// Who the request is for: the full id of the squaddie or person a token
    /// proved. None: unidentified.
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
    #[allow(dead_code)]
    pub proven: Option<tessera::Caller>,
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

pub fn allow(_caller: &Caller, _squaddie: &Squaddie, _engine: Engine) -> Result<(), String> {
    Ok(())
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
                squaddie: Some(p.genesis.clone()),
                actor: p.actor.clone(),
                scope: p.scope.clone(),
                authorization: authorization.map(str::to_string),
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
        let me = Caller { squaddie: Some("b5f0".into()), ..Default::default() };
        let through = Caller { squaddie: Some("b5f0".into()), actor: Some("subtexture-ui".into()), ..Default::default() };
        assert_eq!(me.json(), json!({ "squaddie": "b5f0", "actor": null }));
        assert_eq!(through.json(), json!({ "squaddie": "b5f0", "actor": "subtexture-ui" }));
    }
}
