//! The soul registry: `storage_id → repo root`.
//!
//! Source of truth is the machine registry `~/.lex/repos` (one absolute repo
//! path per line — the same file git-lex maintains), joined with each repo's
//! `.lex/identity.yml` `genesis_sha:` (the storage_id). A line whose repo has
//! no identity.yml is skipped — it isn't a synced soul.
//!
//! The registry is scanned PER REQUEST: always fresh (a newly-synced soul is
//! routable without restarting Syrinx), and cheap at machine scale (a handful
//! of small file reads).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// One routable soul.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Soul {
    /// The soul's storage_id = its genesis (first-commit) SHA, 40 hex chars.
    pub storage_id: String,
    /// Absolute repo root.
    pub root: PathBuf,
}

/// Path of the machine registry file.
pub fn registry_path() -> Option<PathBuf> {
    dirs_home().map(|h| h.join(".lex").join("repos"))
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn genesis_sha_of(root: &std::path::Path) -> Option<String> {
    let content = fs::read_to_string(root.join(".lex").join("identity.yml")).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.trim().strip_prefix("genesis_sha:") {
            let sha = rest.trim().to_string();
            if sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(sha);
            }
        }
    }
    None
}

/// Scan the registry: every listed repo that has an identity becomes a Soul.
/// Duplicate storage_ids keep the FIRST occurrence (registry order) — a
/// duplicate is logged, never silently re-routed.
pub fn scan() -> BTreeMap<String, Soul> {
    let mut out: BTreeMap<String, Soul> = BTreeMap::new();
    let Some(path) = registry_path() else { return out };
    let Ok(content) = fs::read_to_string(&path) else { return out };
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let root = PathBuf::from(line);
        if !root.exists() {
            continue;
        }
        let Some(sha) = genesis_sha_of(&root) else { continue };
        if let Some(existing) = out.get(&sha) {
            tracing::warn!(
                storage_id = %sha,
                kept = %existing.root.display(),
                ignored = %root.display(),
                "duplicate storage_id in registry — keeping first"
            );
            continue;
        }
        out.insert(sha.clone(), Soul { storage_id: sha, root });
    }
    out
}

/// Resolve one storage_id. `Err` distinguishes the caller's two mistakes —
/// malformed id vs unknown id — so the HTTP layer can 400 vs 404 precisely.
/// There is NO fallback of any kind: a missing/blank/unknown id never routes
/// anywhere (the boundary-identity rule; the old Door's home-fallback bug is
/// unrepresentable here by construction).
pub fn resolve(storage_id: &str) -> Result<Soul, ResolveError> {
    if storage_id.len() != 40 || !storage_id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ResolveError::Malformed);
    }
    scan()
        .remove(storage_id)
        .ok_or(ResolveError::Unknown)
}

#[derive(Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// Not a 40-hex genesis SHA — the caller sent garbage (HTTP 400).
    Malformed,
    /// Well-formed but not a soul this machine knows (HTTP 404).
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_ids_never_scan_the_registry() {
        assert_eq!(resolve("").unwrap_err(), ResolveError::Malformed);
        assert_eq!(resolve("short").unwrap_err(), ResolveError::Malformed);
        assert_eq!(
            resolve("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz").unwrap_err(),
            ResolveError::Malformed
        );
        // path-traversal-shaped ids are malformed long before any path join
        assert_eq!(resolve("../../etc/passwd").unwrap_err(), ResolveError::Malformed);
    }

    #[test]
    fn wellformed_unknown_is_unknown() {
        // 40 hex chars that no real soul has.
        assert_eq!(
            resolve("0123456789abcdef0123456789abcdef01234567").unwrap_err(),
            ResolveError::Unknown
        );
    }
}
