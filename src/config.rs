//! Where Syrinx's settings come from.
//!
//! Each setting is taken from the first of these that gives it:
//!
//!   1. the command line, or the setting's SYRINX_ environment variable
//!   2. Syrinx's own file, ~/.config/subtexture/syrinx/config.toml
//!   3. for a port, the `[ports]` table of ~/.config/subtexture/config.toml
//!   4. the built-in default
//!
//! Neither file has to exist: with none, Syrinx runs on the built-in
//! defaults. A file that is there and cannot be read as written stops Syrinx
//! with the reason, so a mistyped setting is never passed over in silence.
//! The folders are found by `tessera::paths::SubtexturePaths`, the same for
//! every program in the stack.

use crate::engines::Engine;
use anyhow::Context;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tessera::paths::SubtexturePaths;

/// The port Syrinx listens on when nothing says otherwise.
pub const PORT: u16 = 7400;

/// Syrinx's own file. Every setting is optional.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Own {
    pub port: Option<u16>,
    pub bind: Option<String>,
    /// Seconds to wait for one daemon to answer one question.
    pub timeout: Option<u64>,
    pub graphs_from: Option<Vec<String>>,
    pub ontologies: Option<PathBuf>,
    pub identity_keys: Option<PathBuf>,
    /// A daemon's whole address, by app name, for one that is not on this
    /// machine or not on the port the shared table gives:
    /// `[daemons]` then `pan = "http://127.0.0.1:7403"`.
    pub daemons: BTreeMap<String, String>,
}

/// The part of the shared file Syrinx reads: the ports, by app name. git-lex
/// is written `gitlex` there, and `git-lex` is read as the same.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Shared {
    ports: BTreeMap<String, u16>,
}

#[derive(Debug, Default)]
pub struct Config {
    pub own: Own,
    ports: BTreeMap<String, u16>,
    own_file: PathBuf,
    shared_file: PathBuf,
    own_found: bool,
    shared_found: bool,
    paths: Option<SubtexturePaths>,
}

/// A file's settings, or the defaults when there is no such file.
fn read<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> anyhow::Result<(T, bool)> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok((toml::from_str(&text).with_context(|| format!("{} could not be read as settings", path.display()))?, true)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((T::default(), false)),
        Err(e) => Err(e).with_context(|| format!("{} could not be opened", path.display())),
    }
}

impl Config {
    pub fn load() -> anyhow::Result<Config> {
        let paths = SubtexturePaths::from_env().map_err(|e| anyhow::anyhow!("{e}"))?;
        let mut config = Self::from_files(&paths.subtexture_app_config_file("syrinx"), &paths.global_config_file())?;
        config.paths = Some(paths);
        Ok(config)
    }

    fn from_files(own_file: &Path, shared_file: &Path) -> anyhow::Result<Config> {
        let (own, own_found): (Own, bool) = read(own_file)?;
        let (shared, shared_found): (Shared, bool) = read(shared_file)?;
        for app in own.daemons.keys() {
            if Engine::parse(app).is_none() {
                anyhow::bail!("{} names a daemon for {app:?}, and no app has that name. The apps are git-lex, pan, ravel, horae and punctum", own_file.display());
            }
        }
        Ok(Config { own, ports: shared.ports, own_file: own_file.into(), shared_file: shared_file.into(), own_found, shared_found, paths: None })
    }

    /// The port Syrinx listens on.
    pub fn port(&self, given: Option<u16>) -> u16 {
        given.or(self.own.port).or_else(|| self.ports.get("syrinx").copied()).unwrap_or(PORT)
    }

    /// Where one daemon listens.
    pub fn daemon(&self, engine: Engine, given: Option<&str>) -> String {
        if let Some(address) = given.or_else(|| self.own.daemons.get(engine.name()).map(String::as_str)) {
            return address.to_string();
        }
        let shared = match engine {
            Engine::GitLex => self.ports.get("gitlex").or_else(|| self.ports.get("git-lex")),
            other => self.ports.get(other.name()),
        };
        let port = shared.copied().unwrap_or(match engine {
            Engine::GitLex => 7401,
            Engine::Pan => 7403,
            Engine::Ravel => 7402,
            Engine::Horae => 7405,
            Engine::Punctum => 7404,
        });
        format!("http://127.0.0.1:{port}")
    }

    /// The list of squaddies' public keys: the one given, or where the
    /// stack keeps it.
    pub fn identity_keys(&self, given: Option<PathBuf>) -> PathBuf {
        given.or_else(|| self.own.identity_keys.clone()).or_else(|| self.paths.as_ref().map(SubtexturePaths::jwks_file)).unwrap_or_else(|| PathBuf::from("jwks.json"))
    }

    /// The stack's auth_mode: SUBTEXTURE_AUTH_MODE, else `auth_mode` in the
    /// shared file, else permissive. A value that is neither word stops
    /// Syrinx, so a typo never opens what was meant to be closed.
    pub fn auth_mode(&self) -> anyhow::Result<tessera::AuthMode> {
        match &self.paths {
            Some(p) => p.auth_mode().map_err(|e| anyhow::anyhow!("auth_mode: {e}")),
            None => Ok(tessera::AuthMode::default()),
        }
    }

    /// Where the stack's settings are, when they could be found.
    pub fn paths(&self) -> Option<&SubtexturePaths> {
        self.paths.as_ref()
    }

    /// For /syrinx/health: which files were looked for, and which were there.
    pub fn status(&self) -> serde_json::Value {
        serde_json::json!({
            "file": self.own_file,
            "found": self.own_found,
            "shared_file": self.shared_file,
            "shared_found": self.shared_found,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(own: Option<&str>, shared: Option<&str>) -> anyhow::Result<Config> {
        let dir = std::env::temp_dir().join(format!("syrinx-config-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (own_file, shared_file) = (dir.join("own.toml"), dir.join("shared.toml"));
        if let Some(text) = own {
            std::fs::write(&own_file, text).unwrap();
        }
        if let Some(text) = shared {
            std::fs::write(&shared_file, text).unwrap();
        }
        let config = Config::from_files(&own_file, &shared_file);
        let _ = std::fs::remove_dir_all(&dir);
        config
    }

    #[test]
    fn with_no_file_the_built_in_defaults_stand() {
        let c = files(None, None).unwrap();
        assert_eq!(c.port(None), 7400);
        assert_eq!(c.daemon(Engine::Pan, None), "http://127.0.0.1:7403");
        assert_eq!(c.daemon(Engine::Horae, None), "http://127.0.0.1:7405");
        assert_eq!(c.status()["found"], false);
    }

    #[test]
    fn the_command_line_beats_the_own_file_which_beats_the_shared_ports() {
        let c = files(Some("port = 7500\n[daemons]\npan = \"http://10.0.0.2:7401\"\n"), Some("agents_root = \"/somewhere\"\n[ports]\nsyrinx = 7600\npan = 7700\nravel = 7800\n")).unwrap();
        assert_eq!(c.port(Some(7410)), 7410);
        assert_eq!(c.port(None), 7500);
        assert_eq!(c.daemon(Engine::Pan, Some("http://127.0.0.1:1")), "http://127.0.0.1:1");
        assert_eq!(c.daemon(Engine::Pan, None), "http://10.0.0.2:7401");
        assert_eq!(c.daemon(Engine::Ravel, None), "http://127.0.0.1:7800");
        let shared_only = files(None, Some("[ports]\nsyrinx = 7600\n")).unwrap();
        assert_eq!(shared_only.port(None), 7600);
        for key in ["gitlex", "git-lex"] {
            let c = files(None, Some(&format!("[ports]\n{key} = 7900\n"))).unwrap();
            assert_eq!(c.daemon(Engine::GitLex, None), "http://127.0.0.1:7900", "{key}");
        }
    }

    #[test]
    fn a_mistyped_setting_stops_syrinx_and_says_which_file() {
        let why = format!("{:#}", files(Some("prot = 7500\n"), None).unwrap_err());
        assert!(why.contains("own.toml") && why.contains("prot"), "{why}");
        let why = format!("{:#}", files(Some("[daemons]\npool = \"http://127.0.0.1:1\"\n"), None).unwrap_err());
        assert!(why.contains("no app has that name"), "{why}");
    }
}
