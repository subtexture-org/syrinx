//! `syrinx daemon run|start|stop|restart|status`: Syrinx managed the way the
//! other daemons of the stack manage theirs. The process id is kept in
//! ~/.local/state/subtexture/run/syrinx.pid and the log in
//! ~/.local/state/subtexture/logs/syrinx.log (tessera's SubtexturePaths).

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use clap::Subcommand;
use tessera::SubtexturePaths;

#[derive(Subcommand)]
pub enum Verb {
    /// Serve in the foreground and record the process id (for launchd or a terminal)
    Run,
    /// Start Syrinx in the background, logging to the stack's log folder
    Start,
    /// Stop the Syrinx that `start` or `run` recorded
    Stop,
    /// Stop, then start
    Restart,
    /// Whether Syrinx is running, and what its health answer says
    Status {
        /// Print the whole health answer as JSON
        #[arg(long)]
        json: bool,
    },
}

pub struct Files {
    pid: PathBuf,
    log: PathBuf,
}

impl Files {
    pub fn new(paths: &SubtexturePaths) -> Files {
        Files { pid: paths.pid_file("syrinx"), log: paths.log_file("syrinx") }
    }

    /// The recorded process, when it is alive and is Syrinx. A process id
    /// can be given to another program after Syrinx exits, so the name is
    /// checked before anything is stopped.
    fn running(&self) -> Option<u32> {
        let pid: u32 = fs::read_to_string(&self.pid).ok()?.trim().parse().ok()?;
        let out = Command::new("ps").args(["-p", &pid.to_string(), "-o", "comm="]).stderr(Stdio::null()).output().ok()?;
        let name = String::from_utf8_lossy(&out.stdout);
        is_syrinx(name.trim()).then_some(pid)
    }

    fn make_dirs(&self) -> anyhow::Result<()> {
        for file in [&self.pid, &self.log] {
            if let Some(dir) = file.parent() {
                fs::create_dir_all(dir)?;
            }
        }
        Ok(())
    }
}

/// True when `ps` names a Syrinx process: the bare name or its full path.
fn is_syrinx(comm: &str) -> bool {
    comm.rsplit('/').next() == Some("syrinx")
}

pub fn act(verb: Verb, files: &Files, address: &str) -> anyhow::Result<bool> {
    match verb {
        Verb::Run => run(files),
        Verb::Start => start(files),
        Verb::Stop => stop(files),
        Verb::Restart => {
            stop(files)?;
            start(files)
        }
        Verb::Status { json } => status(files, address, json),
    }
}

/// Become `syrinx serve`, with this process id recorded.
fn run(files: &Files) -> anyhow::Result<bool> {
    use std::os::unix::process::CommandExt;
    if let Some(pid) = files.running() {
        eprintln!("syrinx: already running (pid {pid})");
        return Ok(false);
    }
    files.make_dirs()?;
    fs::write(&files.pid, std::process::id().to_string())?;
    let me = std::env::current_exe()?;
    let err = Command::new(&me).arg("serve").exec();
    anyhow::bail!("could not run {} serve: {err}", me.display())
}

fn start(files: &Files) -> anyhow::Result<bool> {
    if let Some(pid) = files.running() {
        println!("syrinx already running (pid {pid})");
        return Ok(true);
    }
    files.make_dirs()?;
    let log = fs::OpenOptions::new().create(true).append(true).open(&files.log)?;
    let me = std::env::current_exe()?;
    let child = Command::new(&me).arg("serve").stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log).spawn()?;
    fs::write(&files.pid, child.id().to_string())?;
    // A setting that stops Syrinx at start does so at once; say so here
    // rather than report a start that did not happen.
    std::thread::sleep(Duration::from_millis(500));
    if files.running().is_none() {
        eprintln!("syrinx: exited at start; the reason is at the end of {}", files.log.display());
        let _ = fs::remove_file(&files.pid);
        return Ok(false);
    }
    println!("syrinx started (pid {}), log at {}", child.id(), files.log.display());
    Ok(true)
}

fn stop(files: &Files) -> anyhow::Result<bool> {
    let Some(pid) = files.running() else {
        println!("syrinx is not running");
        let _ = fs::remove_file(&files.pid);
        return Ok(true);
    };
    Command::new("kill").arg(pid.to_string()).status()?;
    for _ in 0..50 {
        if files.running().is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if files.running().is_some() {
        Command::new("kill").args(["-9", &pid.to_string()]).status()?;
    }
    let _ = fs::remove_file(&files.pid);
    println!("syrinx stopped (pid {pid})");
    Ok(true)
}

fn status(files: &Files, address: &str, json: bool) -> anyhow::Result<bool> {
    let pid = files.running();
    let url = format!("{}/syrinx/health", address.trim_end_matches('/'));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let answer = rt.block_on(async {
        let resp = reqwest::Client::builder().timeout(Duration::from_secs(5)).build()?.get(&url).send().await?;
        resp.json::<serde_json::Value>().await
    });
    let health = match (answer, pid) {
        (Ok(h), _) => h,
        (Err(e), Some(p)) => {
            eprintln!("syrinx: running (pid {p}), but no health answer at {url}: {e}");
            return Ok(false);
        }
        (Err(_), None) => {
            eprintln!("syrinx: not running (no answer at {url})");
            return Ok(false);
        }
    };
    if json {
        println!("{health}");
        return Ok(true);
    }
    println!("{}", summary(&health, pid, address));
    Ok(health["ok"].as_bool().unwrap_or(false))
}

/// One line from the health answer: who is up, and what Syrinx holds.
fn summary(h: &serde_json::Value, pid: Option<u32>, address: &str) -> String {
    let who = match pid {
        Some(p) => format!("syrinx running (pid {p})"),
        None => "syrinx running (not started by `syrinx daemon`)".to_string(),
    };
    let engines = h["engines"].as_object().map(|m| {
        m.iter()
            .map(|(name, e)| format!("{name} {}", if e["up"].as_bool() == Some(true) { "up" } else { "down" }))
            .collect::<Vec<_>>()
            .join(", ")
    });
    format!(
        "{who} at {address}: v{}, auth {}, {} squaddies, {} stores; {}",
        h["version"].as_str().unwrap_or("?"),
        h["authMode"].as_str().unwrap_or("unknown"),
        h["squaddies"],
        h["stores"].as_array().map(Vec::len).unwrap_or(0),
        engines.unwrap_or_else(|| "no daemons listed".to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_syrinx_process_counts_as_syrinx() {
        assert!(is_syrinx("syrinx"));
        assert!(is_syrinx("/home/juniper7/.cargo/bin/syrinx"));
        assert!(!is_syrinx("syrinxd"));
        assert!(!is_syrinx("bash"));
        assert!(!is_syrinx(""));
    }

    #[test]
    fn status_says_who_is_up_in_one_line() {
        let h = serde_json::json!({
            "ok": true, "version": "1.2.3", "authMode": "permissive", "squaddies": 3,
            "stores": [{}, {}],
            "engines": {"pan": {"up": true}, "ravel": {"up": false}},
        });
        assert_eq!(
            summary(&h, Some(42), "http://127.0.0.1:7400"),
            "syrinx running (pid 42) at http://127.0.0.1:7400: v1.2.3, auth permissive, 3 squaddies, 2 stores; pan up, ravel down"
        );
    }
}
