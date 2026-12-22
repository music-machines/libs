//! Finding `.clap` files and `.lv2` and `.vst3` bundles and reading what is in them, one
//! process each so that a bad plugin cannot take the caller down.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::client::HostCommand;
use crate::types::{PluginDescriptor, ScanReport, ScannedPlugin};

/// `$CLAP_PATH`, then the standard CLAP, LV2 and VST3 folders (and `$VST3_PATH`). `$LV2_PATH`, when
/// set, stands in for the standard LV2 ones, as LV2 has it.
pub fn default_search_paths() -> Vec<PathBuf> {
    let listed = |name: &str| {
        std::env::var_os(name).map(|list| {
            std::env::split_paths(&list)
                .filter(|p| !p.as_os_str().is_empty())
                .collect::<Vec<_>>()
        })
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut paths = listed("CLAP_PATH").unwrap_or_default();
    paths.extend(home.as_ref().map(|h| h.join(".clap")));
    paths.extend(["/usr/lib/clap", "/usr/lib64/clap", "/usr/local/lib/clap"].map(PathBuf::from));
    paths.extend(listed("LV2_PATH").unwrap_or_else(|| {
        let system = ["/usr/lib/lv2", "/usr/lib64/lv2", "/usr/local/lib/lv2"];
        home.iter()
            .map(|h| h.join(".lv2"))
            .chain(system.map(PathBuf::from))
            .collect()
    }));
    paths.extend(listed("VST3_PATH").unwrap_or_default());
    paths.extend(home.as_ref().map(|h| h.join(".vst3")));
    paths.extend(["/usr/lib/vst3", "/usr/lib64/vst3", "/usr/local/lib/vst3"].map(PathBuf::from));
    paths
}

/// Every `.clap` file and `.lv2` and `.vst3` bundle under `dirs`, sorted, without
/// duplicates. Missing folders are skipped.
pub fn find_plugin_files(dirs: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let extension = |e: &str| path.extension().is_some_and(|x| x == e);
            if path.is_dir() {
                let bundle = (extension("lv2") && path.join("manifest.ttl").is_file())
                    || (extension("vst3") && path.join("Contents").is_dir());
                if bundle {
                    out.push(path);
                } else if depth > 0 {
                    walk(&path, depth - 1, out);
                }
            } else if extension("clap") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    for dir in dirs {
        walk(dir, 4, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

/// List the plugins in one file, using a separate process.
pub fn scan_file(
    command: &HostCommand,
    path: &Path,
    timeout: Duration,
) -> Result<Vec<PluginDescriptor>> {
    let mut child = command
        .command()
        .arg("scan")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", command.program.display()))?;
    let mut stdout = child.stdout.take().context("no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).map(|_| out)
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("scanning timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let out = reader
        .join()
        .map_err(|_| anyhow::anyhow!("reading the scan result failed"))??;
    if !status.success() {
        // A scan that failed, rather than crashed, says why.
        let why = String::from_utf8_lossy(&out[..out.len().min(2000)]);
        match why.trim() {
            "" => bail!("scanning failed: {status}"),
            why => bail!("{why}"),
        }
    }
    serde_json::from_slice(&out).context("unreadable scan result")
}

/// Scan several files. A failure is recorded and the rest continue.
pub fn scan_files(command: &HostCommand, files: &[PathBuf], timeout: Duration) -> ScanReport {
    let mut report = ScanReport::default();
    for path in files {
        match scan_file(command, path, timeout) {
            Ok(found) => report
                .plugins
                .extend(found.into_iter().map(|descriptor| ScannedPlugin {
                    path: path.clone(),
                    descriptor,
                })),
            Err(e) => report.failures.push((path.clone(), format!("{e:#}"))),
        }
    }
    report
}
