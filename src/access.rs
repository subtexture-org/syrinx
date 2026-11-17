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
//! A SERVICE ACTING FOR SOMEONE (git-lex 5969c6b, 2026-11-17; the contract is
//! subtexture/docs/git-lex/2026_11_17_SERVICE_IDENTITY_AND_GRANTS.md). A UI
//! server does not hold a person's key. It has its own key, and the one it
//! acts for signs a grant naming that key, a service name, a scope and an end
//! date. The service signs its token with its own key and carries the grant
//! inside it. `verify_service` checks the grant with the grantor's listed
//! key, that the grant is still on the host's list (`grants.json`, beside the
//! key list, read on every check so ending a grant takes effect at once),
//! and then the token with the key the grant names. The caller is then two
//! values: who the request is for, and which service is acting. A service's
//! grant must carry the scope word `syrinx:read`; an identity acting for
//! itself has no scope and is not limited by it.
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
pub const MIN_GRANT_SECS: u64 = 2 * 24 * 3600;
pub const MAX_GRANT_SECS: u64 = 366 * 24 * 3600;
pub const GRANT_TYP: &str = "grant+jwt";
/// The scope word a service's grant must carry to ask Syrinx anything.
pub const SCOPE: &str = "syrinx:read";
/// How the ontology names an agent: this, then the agent's id.
pub const AGENT_IRI: &str = "https://repolex.ai/soul/Soul/";

/// Who is asking.
#[derive(Clone, Debug, Default)]
pub struct Caller {
    /// Who the request is for: the full id of the agent or person a token
    /// proved. None: unidentified.
    pub agent: Option<String>,
    /// The service acting for them, when the token was a service's. None:
    /// they are acting for themselves.
    pub actor: Option<String>,
    /// What the grant lets that service do. None when there is no service.
    pub scope: Option<Vec<String>>,
    /// The Authorization header as it arrived, passed on unchanged to the
    /// daemons so each can check the caller for itself.
    pub authorization: Option<String>,
}

impl Caller {
    /// How an answer names its caller. `null` means nobody was identified.
    pub fn json(&self) -> Value {
        match &self.agent {
            Some(a) => json!({ "agent": a, "actor": self.actor }),
            None => Value::Null,
        }
    }

    /// Why this caller may not ask Syrinx anything, if so: a service whose
    /// grant does not carry `syrinx:read`.
    pub fn out_of_scope(&self) -> Option<String> {
        let (Some(actor), Some(scope)) = (&self.actor, &self.scope) else { return None };
        if scope.iter().any(|w| w == SCOPE) {
            return None;
        }
        Some(format!("the grant that lets the service {actor:?} act here covers {:?}, which does not include {SCOPE:?}", scope.join(" ")))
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
        let grants = || {
            let path = self.path.with_file_name("grants.json");
            let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read the list of grants at {}: {e}", path.display()))?;
            serde_json::from_str::<Value>(&text).map_err(|e| format!("{} is not JSON: {e}", path.display()))
        };
        let proven = verify_caller(token, |kid| self.key(kid), grants, now)?;
        Ok(Caller { agent: Some(proven.agent), actor: proven.actor, scope: proven.scope, authorization: Some(header.to_string()) })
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

/// What a token proved.
#[derive(Debug, PartialEq)]
pub struct Proven {
    pub agent: String,
    pub actor: Option<String>,
    pub scope: Option<Vec<String>>,
}

struct Jwt<'a> {
    header: Value,
    claims: Value,
    signed: &'a str,
    signature: Signature,
}

/// Take a JWT apart. Nothing in it is believed yet, except that its
/// signature type must be EdDSA: that is fixed here, never chosen by the token.
fn split<'a>(token: &'a str, what: &str) -> Result<Jwt<'a>, String> {
    let mut parts = token.split('.');
    let (Some(h), Some(c), Some(s), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(format!("not a {what}: expected three parts separated by dots"));
    };
    let decode = |part: &str, piece: &str| URL_SAFE_NO_PAD.decode(part).map_err(|e| format!("the {what}'s {piece} is not base64url: {e}"));
    let header: Value = serde_json::from_slice(&decode(h, "header")?).map_err(|e| format!("the {what}'s header is not JSON: {e}"))?;
    if header.get("alg").and_then(Value::as_str) != Some("EdDSA") {
        return Err(format!("the {what} is not signed with EdDSA, the only signature type accepted"));
    }
    let claims: Value = serde_json::from_slice(&decode(c, "claims")?).map_err(|e| format!("the {what}'s claims are not JSON: {e}"))?;
    let signature = Signature::from_slice(&decode(s, "signature")?).map_err(|_| format!("the {what}'s signature is the wrong length"))?;
    Ok(Jwt { header, claims, signed: &token[..h.len() + 1 + c.len()], signature })
}

fn times(claims: &Value, now: u64, min: u64, max: u64, what: &str) -> Result<(u64, u64), String> {
    let (Some(iat), Some(exp)) = (claims.get("iat").and_then(Value::as_u64), claims.get("exp").and_then(Value::as_u64)) else {
        return Err(format!("the {what} must carry both iat and exp, as whole seconds"));
    };
    if iat > now + SKEW_SECS {
        return Err(format!("the {what} is dated in the future"));
    }
    if exp <= now {
        return Err(format!("the {what} has expired"));
    }
    if exp < iat || exp - iat > max {
        return Err(format!("the {what}'s lifetime is longer than the {} hours allowed", max / 3600));
    }
    if exp - iat < min {
        return Err(format!("the {what}'s lifetime is shorter than the {} hours required", min / 3600));
    }
    Ok((iat, exp))
}

fn audience(claims: &Value, what: &str) -> Result<(), String> {
    if claims.get("aud").and_then(Value::as_str) != Some(AUDIENCE) {
        return Err(format!("the {what} is not for {AUDIENCE:?}"));
    }
    Ok(())
}

/// Check whatever was presented: an identity's own token, or a service's.
/// Which kind it is comes from the unverified claims (a `grant` or `act`
/// claim means a service's), and nothing else is taken from them.
/// `key_for` looks a `kid` up in the host's key list; `grants` reads the
/// host's list of grants, and is only called for a service's token.
pub fn verify_caller(
    token: &str,
    key_for: impl Fn(&str) -> Result<[u8; 32], String>,
    grants: impl Fn() -> Result<Value, String>,
    now: u64,
) -> Result<Proven, String> {
    let outer = split(token, "token")?;
    if outer.claims.get("grant").is_none() && outer.claims.get("act").is_none() {
        return verify(token, key_for, now).map(|agent| Proven { agent, actor: None, scope: None });
    }
    verify_service(&outer, key_for, grants, now)
}

fn verify_service(
    outer: &Jwt<'_>,
    key_for: impl Fn(&str) -> Result<[u8; 32], String>,
    grants: impl Fn() -> Result<Value, String>,
    now: u64,
) -> Result<Proven, String> {
    let text = |v: &Value, f: &str| v.get(f).and_then(Value::as_str).map(str::to_string);

    // 1. The grant, checked like a token, with its grantor's listed key.
    let carried = text(&outer.claims, "grant").ok_or("the service's token carries no grant")?;
    let g = split(&carried, "grant")?;
    if g.header.get("typ").and_then(Value::as_str) != Some(GRANT_TYP) {
        return Err("what the token carries as its grant is not a grant".into());
    }
    let kid = g.header.get("kid").and_then(Value::as_str).ok_or("the grant names no key (no kid)")?;
    VerifyingKey::from_bytes(&key_for(kid)?)
        .map_err(|e| format!("the listed key for {kid} is not usable: {e}"))?
        .verify_strict(g.signed.as_bytes(), &g.signature)
        .map_err(|_| "the grant's signature does not match the listed key of the one it says granted it".to_string())?;
    let grantor = format!("{AGENT_IRI}{kid}");
    if text(&g.claims, "sub").as_deref() != Some(grantor.as_str()) || text(&g.claims, "iss").as_deref() != Some(grantor.as_str()) {
        return Err("the grant says it is from a different identity than the one whose key signed it".into());
    }
    let (_, grant_exp) = times(&g.claims, now, MIN_GRANT_SECS, MAX_GRANT_SECS, "grant")?;
    audience(&g.claims, "grant")?;
    let (Some(jti), Some(service), Some(scope)) = (text(&g.claims, "jti"), text(&g.claims, "service"), text(&g.claims, "scope")) else {
        return Err("the grant must carry jti, service and scope".into());
    };
    let jwk = g.claims.pointer("/cnf/jwk").ok_or("the grant names no key for the service (no cnf.jwk)")?;
    if text(jwk, "kty").as_deref() != Some("OKP") || text(jwk, "crv").as_deref() != Some("Ed25519") {
        return Err("the grant names a key that is not Ed25519".into());
    }
    let x = text(jwk, "x").ok_or("the grant names no key for the service (no cnf.jwk.x)")?;

    // 2. The grant is still in force on this machine.
    let list = grants()?;
    let record = list
        .get("grants")
        .and_then(Value::as_array)
        .and_then(|l| l.iter().find(|r| text(r, "jti").as_deref() == Some(jti.as_str())))
        .ok_or("the grant is not on this machine's list of grants")?;
    if record.get("ended").is_some_and(|e| !e.is_null()) {
        return Err("the grant has been ended".into());
    }
    if text(record, "grantor").as_deref() != Some(kid) || text(record, "service") != Some(service.clone()) || text(record, "x") != Some(x.clone()) {
        return Err("the grant does not match what this machine's list says was granted".into());
    }

    // 3. The service's signature, with the key the grant names.
    let service_key: [u8; 32] =
        URL_SAFE_NO_PAD.decode(&x).ok().and_then(|b| b.try_into().ok()).ok_or("the grant names a key of the wrong length")?;
    VerifyingKey::from_bytes(&service_key)
        .map_err(|e| format!("the service's key is not usable: {e}"))?
        .verify_strict(outer.signed.as_bytes(), &outer.signature)
        .map_err(|_| "the token is not signed by the service the grant names".to_string())?;

    // 4. For the grantor, by the granted service.
    if text(&outer.claims, "sub").as_deref() != Some(grantor.as_str()) {
        return Err("the token is for someone other than the one who granted".into());
    }
    if outer.claims.pointer("/act/sub").and_then(Value::as_str) != Some(service.as_str())
        || text(&outer.claims, "iss") != Some(format!("service:{service}"))
    {
        return Err("the token names a different service than the grant".into());
    }

    // 5. The token's own dates, and never past its grant.
    let (_, exp) = times(&outer.claims, now, 0, MAX_LIFETIME_SECS, "token")?;
    if exp > grant_exp {
        return Err("the token outlives its grant".into());
    }
    // 6. Audience.
    audience(&outer.claims, "token")?;

    Ok(Proven { agent: kid.to_string(), actor: Some(service), scope: Some(scope.split_whitespace().map(str::to_string).collect()) })
}

/// Check an identity's own token. Returns its id. `key_for` looks a `kid` up
/// in the host's list.
pub fn verify(token: &str, key_for: impl Fn(&str) -> Result<[u8; 32], String>, now: u64) -> Result<String, String> {
    // 1. The signature type is fixed in `split`.
    let t = split(token, "token")?;
    if t.header.get("typ").and_then(Value::as_str) == Some(GRANT_TYP) {
        return Err("this is a grant, not a token; a service presents it inside its own token".into());
    }
    // 2. kid selects the key and nothing more.
    let kid = t.header.get("kid").and_then(Value::as_str).ok_or("the token names no key (no kid)")?;
    let key = VerifyingKey::from_bytes(&key_for(kid)?).map_err(|e| format!("the listed key for {kid} is not usable: {e}"))?;
    // 3. The signature.
    key.verify_strict(t.signed.as_bytes(), &t.signature)
        .map_err(|_| "the signature does not match the listed key for this agent".to_string())?;
    // 4. sub is the agent the key is listed for.
    if t.claims.get("sub").and_then(Value::as_str) != Some(format!("{AGENT_IRI}{kid}").as_str()) {
        return Err("the token says it is a different agent than the one whose key signed it".into());
    }
    // 5. Times.
    times(&t.claims, now, 0, MAX_LIFETIME_SECS, "token")?;
    // 6. Audience.
    audience(&t.claims, "token")?;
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

    // ---- A service acting for someone ----

    const DAY: u64 = 24 * 3600;

    fn grant(signer: &SigningKey, kid: &str, service_key: &SigningKey, scope: &str, iat: u64, exp: u64) -> String {
        let x = URL_SAFE_NO_PAD.encode(service_key.verifying_key().to_bytes());
        let who = format!("{AGENT_IRI}{kid}");
        sign(
            signer,
            json!({ "alg": "EdDSA", "typ": GRANT_TYP, "kid": kid }),
            json!({ "iss": who, "sub": who, "aud": AUDIENCE, "iat": iat, "exp": exp, "jti": "g1", "service": "subtexture-ui", "scope": scope,
                    "cnf": { "jwk": { "kty": "OKP", "crv": "Ed25519", "x": x } } }),
        )
    }

    fn service_token(service_key: &SigningKey, for_whom: &str, name: &str, grant: &str, iat: u64, exp: u64) -> String {
        sign(
            service_key,
            json!({ "alg": "EdDSA", "typ": "JWT" }),
            json!({ "iss": format!("service:{name}"), "sub": format!("{AGENT_IRI}{for_whom}"), "act": { "sub": name }, "aud": AUDIENCE,
                    "iat": iat, "exp": exp, "jti": "t", "grant": grant }),
        )
    }

    /// The host's grant list: grant g1, from ME, to subtexture-ui holding key 9.
    fn listed(ended: bool, grantor: &str, key_seed: u8) -> Value {
        let x = URL_SAFE_NO_PAD.encode(key(key_seed).verifying_key().to_bytes());
        let mut r = json!({ "jti": "g1", "grantor": grantor, "service": "subtexture-ui", "scope": "syrinx:read pan:read", "x": x });
        if ended {
            r["ended"] = json!(NOW - 5);
        }
        json!({ "grants": [r] })
    }

    fn acting(token: &str, list: Value) -> Result<Proven, String> {
        verify_caller(token, self::list, || Ok(list.clone()), NOW)
    }

    #[test]
    fn a_service_acts_only_through_a_grant_in_force() {
        let svc = key(9);
        let g = grant(&key(1), ME, &svc, "syrinx:read pan:read", NOW - DAY, NOW + 89 * DAY);
        let good = service_token(&svc, ME, "subtexture-ui", &g, NOW - 10, NOW + 3600);

        // Good: for ME, through subtexture-ui, with the grant's scope.
        let p = acting(&good, listed(false, ME, 9)).unwrap();
        assert_eq!(p, Proven { agent: ME.into(), actor: Some("subtexture-ui".into()), scope: Some(vec!["syrinx:read".into(), "pan:read".into()]) });

        let refused = |t: &str, l: Value| acting(t, l).unwrap_err();
        // Expired token.
        assert!(refused(&service_token(&svc, ME, "subtexture-ui", &g, NOW - 7200, NOW - 1), listed(false, ME, 9)).contains("expired"));
        // Altered after signing.
        let mut parts: Vec<String> = good.split('.').map(String::from).collect();
        let mut c: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&parts[1]).unwrap()).unwrap();
        c["exp"] = json!(NOW + 80_000);
        parts[1] = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&c).unwrap());
        assert!(refused(&parts.join("."), listed(false, ME, 9)).contains("not signed by the service"));
        // Signed with a different key than the one the grant names.
        assert!(refused(&service_token(&key(8), ME, "subtexture-ui", &g, NOW, NOW + 60), listed(false, ME, 9)).contains("not signed by the service"));
        // The grant presented as a token: refused on the plain path.
        assert!(refused(&g, listed(false, ME, 9)).contains("this is a grant"));
        // A second identity takes the service's name: its grant verifies, but the list says ME granted.
        let theirs = grant(&key(2), OTHER, &svc, "syrinx:read", NOW - DAY, NOW + 89 * DAY);
        assert!(refused(&service_token(&svc, OTHER, "subtexture-ui", &theirs, NOW, NOW + 60), listed(false, ME, 9)).contains("does not match"));
        // A replaced grant: the list now names another key for the service.
        assert!(refused(&good, listed(false, ME, 7)).contains("does not match"));
        // An ended grant, and one that is not on the list at all.
        assert!(refused(&good, listed(true, ME, 9)).contains("ended"));
        assert!(refused(&good, json!({ "grants": [] })).contains("not on this machine's list"));
        // A grantor whose key is no longer listed.
        let gone = "1111111111111111111111111111111111111111";
        let orphan = grant(&key(1), gone, &svc, "syrinx:read", NOW - DAY, NOW + 89 * DAY);
        assert!(refused(&service_token(&svc, gone, "subtexture-ui", &orphan, NOW, NOW + 60), listed(false, gone, 9)).contains("no agent on the key list"));
        // The grant forged: signed by someone other than the grantor it names.
        let forged = grant(&key(2), ME, &svc, "syrinx:read", NOW - DAY, NOW + 89 * DAY);
        assert!(refused(&service_token(&svc, ME, "subtexture-ui", &forged, NOW, NOW + 60), listed(false, ME, 9)).contains("grant's signature"));
        // The token is for someone other than the grantor, or names another service.
        assert!(refused(&service_token(&svc, OTHER, "subtexture-ui", &g, NOW, NOW + 60), listed(false, ME, 9)).contains("someone other"));
        assert!(refused(&service_token(&svc, ME, "copia", &g, NOW, NOW + 60), listed(false, ME, 9)).contains("different service"));
        // A grant shorter than two days or longer than 366, and a token that outlives its grant.
        let short = grant(&key(1), ME, &svc, "syrinx:read", NOW - 10, NOW + DAY);
        assert!(refused(&service_token(&svc, ME, "subtexture-ui", &short, NOW, NOW + 60), listed(false, ME, 9)).contains("shorter"));
        let long = grant(&key(1), ME, &svc, "syrinx:read", NOW - 10, NOW + 400 * DAY);
        assert!(refused(&service_token(&svc, ME, "subtexture-ui", &long, NOW, NOW + 60), listed(false, ME, 9)).contains("longer"));
        let ending = grant(&key(1), ME, &svc, "syrinx:read", NOW - 3 * DAY, NOW + 600);
        assert!(refused(&service_token(&svc, ME, "subtexture-ui", &ending, NOW, NOW + 3600), listed(false, ME, 9)).contains("outlives"));
    }

    #[test]
    fn a_service_needs_syrinx_read_and_an_identity_itself_does_not() {
        let me = Caller { agent: Some(ME.into()), ..Default::default() };
        assert!(me.out_of_scope().is_none());
        assert!(Caller::default().out_of_scope().is_none());
        let through = |scope: &str| Caller {
            agent: Some(ME.into()),
            actor: Some("subtexture-ui".into()),
            scope: Some(scope.split_whitespace().map(String::from).collect()),
            authorization: None,
        };
        assert!(through("pan:read syrinx:read").out_of_scope().is_none());
        assert!(through("pan:read pan:write").out_of_scope().unwrap().contains("syrinx:read"));
        assert_eq!(through("syrinx:read").json(), json!({ "agent": ME, "actor": "subtexture-ui" }));
        assert_eq!(me.json(), json!({ "agent": ME, "actor": null }));
    }
}
