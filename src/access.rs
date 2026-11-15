//! Who is asking, and whether they may read a store. The one place in
//! Syrinx that decides either.
//!
//! WHO IS ASKING. An agent proves who it is with a token it signs itself
//! (git-lex, 2026-11-15): a JSON Web Token (RFC 7519) signed with the agent's
//! own Ed25519 key, sent as `Authorization: Bearer <token>` (RFC 6750). The
//! public halves of every agent's key are in one file on the host, a JSON Web
//! Key Set (RFC 7517) that git-lex writes: `~/.lex/identity/jwks.json`. Each
//! key's `kid` is the agent's id, the full hash of its repo's first commit.
//!
//! Nothing else in a request can say who is calling: not the path, not a
//! body field, not another header.
//!
//!   - No Authorization header: the request proceeds and the caller is
//!     unidentified. Every answer says so.
//!   - A header that fails any check below: 401. A broken token is a fault
//!     someone needs to see, so it is never treated as "no token".
//!
//! The checks, in order (the same six as git-lex's own verifier, which is
//! the reference; Syrinx shares no code with it):
//!   1. The signature type is EdDSA, fixed here. The token's header is not
//!      allowed to choose it.
//!   2. The header's `kid` only selects which listed key to try.
//!   3. The signature is verified with that key.
//!   4. `sub` must be the agent that key is listed for. The agent writes its
//!      own token, so nothing it writes about itself is believed.
//!   5. `iat` is not in the future, `exp` is in the future, and they are no
//!      more than 24 hours apart. Together: no accepted token is good for
//!      more than 24 hours from now.
//!   6. `aud` is "subtexture".
//!
//! MAY THEY READ. Today everything is allowed (goodlux, 2026-11-13: identify,
//! do not refuse). When stores carry reader lists, the check goes in `allow`.
//! Every read Syrinx makes of an agent's store passes through `allow` first
//! (see `ask` in serve.rs, the only caller of `Engines::sparql`).

use crate::directory::Agent;
use crate::engines::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::RwLock;

pub const AUDIENCE: &str = "subtexture";
pub const MAX_LIFETIME_SECS: u64 = 24 * 3600;
pub const SKEW_SECS: u64 = 60;
/// How the ontology names an agent: this, then the agent's id.
pub const AGENT_IRI: &str = "https://repolex.ai/soul/Soul/";

/// Who is asking.
#[derive(Clone, Debug, Default)]
pub struct Caller {
    /// The agent's full id, when a token proved it. None: unidentified.
    pub agent: Option<String>,
    /// The Authorization header as it arrived, passed on unchanged to the
    /// daemons so each can check the caller for itself.
    pub authorization: Option<String>,
}

impl Caller {
    /// How an answer names its caller. `null` means nobody was identified.
    pub fn json(&self) -> Value {
        match &self.agent {
            Some(a) => json!({ "agent": a }),
            None => Value::Null,
        }
    }
}

pub fn allow(_caller: &Caller, _agent: &Agent, _engine: Engine) -> Result<(), String> {
    Ok(())
}

/// The host's list of agents' public keys, read from the file git-lex writes.
pub struct Identity {
    path: PathBuf,
    keys: RwLock<HashMap<String, [u8; 32]>>,
}

impl Identity {
    pub fn new(path: PathBuf) -> Self {
        let id = Identity { path, keys: RwLock::new(HashMap::new()) };
        if let Err(e) = id.reload() {
            tracing::warn!("{e}. Callers that send a token will be refused until it can be read");
        }
        id
    }

    /// Read the key file again. Called at start and whenever a token names
    /// a key that is not known yet (an agent bound since the last read).
    fn reload(&self) -> Result<usize, String> {
        let text = std::fs::read_to_string(&self.path)
            .map_err(|e| format!("cannot read the list of agents' keys at {}: {e}", self.path.display()))?;
        let keys = parse_jwks(&text).map_err(|e| format!("{} is not a usable key list: {e}", self.path.display()))?;
        let n = keys.len();
        *self.keys.write().unwrap() = keys;
        Ok(n)
    }

    fn key(&self, kid: &str) -> Result<[u8; 32], String> {
        if let Some(k) = self.keys.read().unwrap().get(kid) {
            return Ok(*k);
        }
        self.reload()?;
        self.keys.read().unwrap().get(kid).copied().ok_or_else(|| format!("no agent on the key list has the id {kid}"))
    }

    /// For /health: where the list is and how many agents are on it.
    pub fn status(&self) -> Value {
        match self.reload() {
            Ok(n) => json!({ "keys_file": self.path, "agents_with_a_key": n, "error": null }),
            Err(e) => json!({ "keys_file": self.path, "agents_with_a_key": 0, "error": e }),
        }
    }

    /// The caller of a request, from its Authorization header. `Err` is the
    /// reason a presented token was refused.
    pub fn caller(&self, authorization: Option<&str>, now: u64) -> Result<Caller, String> {
        let Some(header) = authorization else { return Ok(Caller::default()) };
        let token = header
            .strip_prefix("Bearer ")
            .or_else(|| header.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or("the Authorization header is not \"Bearer <token>\", the only form accepted")?;
        let agent = verify(token, |kid| self.key(kid), now)?;
        Ok(Caller { agent: Some(agent), authorization: Some(header.to_string()) })
    }
}

fn parse_jwks(text: &str) -> Result<HashMap<String, [u8; 32]>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let list = v.get("keys").and_then(Value::as_array).ok_or("no \"keys\" list")?;
    let mut out = HashMap::new();
    for k in list {
        let s = |f: &str| k.get(f).and_then(Value::as_str);
        // Only Ed25519 keys are identities here. Any other kind is not used.
        if s("kty") != Some("OKP") || s("crv") != Some("Ed25519") {
            continue;
        }
        let (Some(kid), Some(x)) = (s("kid"), s("x")) else { continue };
        let bytes = URL_SAFE_NO_PAD.decode(x).map_err(|e| format!("key {kid}: {e}"))?;
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| format!("key {kid} is not 32 bytes"))?;
        out.insert(kid.to_string(), bytes);
    }
    Ok(out)
}

/// Check a token. Returns the agent's id. `key_for` looks a `kid` up in
/// the host's list.
pub fn verify(token: &str, key_for: impl Fn(&str) -> Result<[u8; 32], String>, now: u64) -> Result<String, String> {
    let mut parts = token.split('.');
    let (Some(h), Some(c), Some(s), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err("not a token: expected three parts separated by dots".into());
    };
    let decode = |part: &str, what: &str| URL_SAFE_NO_PAD.decode(part).map_err(|e| format!("the token's {what} is not base64url: {e}"));
    let header: Value = serde_json::from_slice(&decode(h, "header")?).map_err(|e| format!("the token's header is not JSON: {e}"))?;
    // 1. The signature type is fixed here.
    if header.get("alg").and_then(Value::as_str) != Some("EdDSA") {
        return Err("the token is not signed with EdDSA, the only signature type accepted".into());
    }
    // 2. kid selects the key and nothing more.
    let kid = header.get("kid").and_then(Value::as_str).ok_or("the token names no key (no kid)")?;
    let key = VerifyingKey::from_bytes(&key_for(kid)?).map_err(|e| format!("the listed key for {kid} is not usable: {e}"))?;
    // 3. The signature.
    let signature = Signature::from_slice(&decode(s, "signature")?).map_err(|_| "the token's signature is the wrong length".to_string())?;
    key.verify_strict(format!("{h}.{c}").as_bytes(), &signature)
        .map_err(|_| "the signature does not match the listed key for this agent".to_string())?;
    let claims: Value = serde_json::from_slice(&decode(c, "claims")?).map_err(|e| format!("the token's claims are not JSON: {e}"))?;
    // 4. sub is the agent the key is listed for.
    if claims.get("sub").and_then(Value::as_str) != Some(format!("{AGENT_IRI}{kid}").as_str()) {
        return Err("the token says it is a different agent than the one whose key signed it".into());
    }
    // 5. Times.
    let (Some(iat), Some(exp)) = (claims.get("iat").and_then(Value::as_u64), claims.get("exp").and_then(Value::as_u64)) else {
        return Err("the token must carry both iat and exp, as whole seconds".into());
    };
    if iat > now + SKEW_SECS {
        return Err("the token is dated in the future".into());
    }
    if exp <= now {
        return Err("the token has expired".into());
    }
    if exp < iat || exp - iat > MAX_LIFETIME_SECS {
        return Err(format!("the token's lifetime is longer than the {} hours allowed", MAX_LIFETIME_SECS / 3600));
    }
    // 6. Audience.
    if claims.get("aud").and_then(Value::as_str) != Some(AUDIENCE) {
        return Err(format!("the token is not for {AUDIENCE:?}"));
    }
    Ok(kid.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    const NOW: u64 = 1_794_700_000;
    const ME: &str = "b5f080a1bd3c1c143c7397f8835157363e990d7b";
    const OTHER: &str = "495d8c70114a9918ecba0bc4d49ba3653b5930fb";

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn sign(k: &SigningKey, header: Value, claims: Value) -> String {
        let enc = |v: &Value| URL_SAFE_NO_PAD.encode(serde_json::to_vec(v).unwrap());
        let body = format!("{}.{}", enc(&header), enc(&claims));
        let sig = k.sign(body.as_bytes());
        format!("{body}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()))
    }

    fn header(kid: &str) -> Value {
        json!({ "alg": "EdDSA", "typ": "JWT", "kid": kid })
    }

    fn claims(agent: &str, iat: u64, exp: u64) -> Value {
        json!({ "iss": format!("{AGENT_IRI}{agent}"), "sub": format!("{AGENT_IRI}{agent}"), "aud": AUDIENCE, "iat": iat, "exp": exp, "jti": "t" })
    }

    /// The host list: ME has key 1, OTHER has key 2.
    fn list(kid: &str) -> Result<[u8; 32], String> {
        match kid {
            ME => Ok(key(1).verifying_key().to_bytes()),
            OTHER => Ok(key(2).verifying_key().to_bytes()),
            _ => Err(format!("no agent on the key list has the id {kid}")),
        }
    }

    fn check(token: &str) -> Result<String, String> {
        verify(token, list, NOW)
    }

    #[test]
    fn a_good_token_names_its_agent() {
        assert_eq!(check(&sign(&key(1), header(ME), claims(ME, NOW - 10, NOW + 3600))).unwrap(), ME);
    }

    #[test]
    fn the_header_cannot_choose_the_signature_type() {
        for alg in ["none", "HS256", "ES256"] {
            let t = sign(&key(1), json!({ "alg": alg, "kid": ME }), claims(ME, NOW, NOW + 60));
            assert!(check(&t).unwrap_err().contains("EdDSA"), "{alg}");
        }
    }

    #[test]
    fn a_key_that_is_not_listed_is_refused() {
        let t = sign(&key(1), header("0000000000000000000000000000000000000000"), claims(ME, NOW, NOW + 60));
        assert!(check(&t).unwrap_err().contains("no agent on the key list"));
    }

    #[test]
    fn another_agents_key_cannot_sign_as_me() {
        // Signed with OTHER's key but claiming ME's kid: the signature fails.
        let t = sign(&key(2), header(ME), claims(ME, NOW, NOW + 60));
        assert!(check(&t).unwrap_err().contains("signature does not match"));
        // Signed with OTHER's key under OTHER's kid, but sub says ME.
        let t = sign(&key(2), header(OTHER), claims(ME, NOW, NOW + 60));
        assert!(check(&t).unwrap_err().contains("different agent"));
    }

    #[test]
    fn a_changed_token_is_refused() {
        let t = sign(&key(1), header(ME), claims(ME, NOW, NOW + 60));
        let mut parts: Vec<String> = t.split('.').map(String::from).collect();
        parts[1] = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims(ME, NOW, NOW + 86_000)).unwrap());
        assert!(check(&parts.join(".")).unwrap_err().contains("signature does not match"));
    }

    #[test]
    fn times_are_held_to_twenty_four_hours_from_now() {
        let t = |iat, exp| check(&sign(&key(1), header(ME), claims(ME, iat, exp)));
        assert!(t(NOW - 7200, NOW - 1).unwrap_err().contains("expired"));
        assert!(t(NOW + 3600, NOW + 7200).unwrap_err().contains("future"));
        assert!(t(NOW, NOW + MAX_LIFETIME_SECS + 1).unwrap_err().contains("lifetime"));
        // Dated a year ahead with a short life: refused for the date, so the cap cannot be slid forward.
        assert!(t(NOW + 31_536_000, NOW + 31_536_000 + 3600).unwrap_err().contains("future"));
        assert!(t(NOW + SKEW_SECS, NOW + 3600).is_ok());
        let no_exp = sign(&key(1), header(ME), json!({ "sub": format!("{AGENT_IRI}{ME}"), "aud": AUDIENCE, "iat": NOW }));
        assert!(check(&no_exp).unwrap_err().contains("both iat and exp"));
    }

    #[test]
    fn a_token_for_something_else_is_refused() {
        let mut c = claims(ME, NOW, NOW + 60);
        c["aud"] = json!("somewhere-else");
        assert!(check(&sign(&key(1), header(ME), c)).unwrap_err().contains("not for"));
    }

    #[test]
    fn no_header_is_unidentified_and_a_bad_header_is_an_error() {
        let dir = std::env::temp_dir().join(format!("syrinx-keys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("jwks.json");
        let x = URL_SAFE_NO_PAD.encode(key(1).verifying_key().to_bytes());
        std::fs::write(&path, json!({ "keys": [{ "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig", "kid": ME, "x": x }] }).to_string()).unwrap();
        let id = Identity::new(path.clone());
        assert!(id.caller(None, NOW).unwrap().agent.is_none());
        assert!(id.caller(Some("Basic abc"), NOW).is_err());
        assert!(id.caller(Some("Bearer not.a.token"), NOW).is_err());
        let good = format!("Bearer {}", sign(&key(1), header(ME), claims(ME, NOW, NOW + 60)));
        let c = id.caller(Some(&good), NOW).unwrap();
        assert_eq!(c.agent.as_deref(), Some(ME));
        assert_eq!(c.authorization.as_deref(), Some(good.as_str()));
        // An agent bound after Syrinx started is found by re-reading the file.
        let x2 = URL_SAFE_NO_PAD.encode(key(2).verifying_key().to_bytes());
        std::fs::write(&path, json!({ "keys": [{ "kty": "OKP", "crv": "Ed25519", "kid": OTHER, "x": x2 }] }).to_string()).unwrap();
        let late = format!("Bearer {}", sign(&key(2), header(OTHER), claims(OTHER, NOW, NOW + 60)));
        assert_eq!(id.caller(Some(&late), NOW).unwrap().agent.as_deref(), Some(OTHER));
        std::fs::remove_dir_all(&dir).ok();
    }
}
