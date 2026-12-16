//! A CLAP file with five plugins, for headless tests of plugin hosting.
//!
//! - [`GAIN_ID`]: a gain effect whose state is its gain. Setting the `Fault`
//!   parameter makes it crash or hang.
//! - [`SINE_ID`]: a sine instrument.
//! - [`DELAY_ID`]: delays by [`DELAY_FRAMES`] and reports that latency and tail.
//! - [`LATE_ID`]: a delay that, like many lookahead plugins, only finds out its
//!   latency while processing: it then asks for a callback, and from there for a
//!   restart. The [`PARAM_DELAY`] parameter changes the delay the same way.
//! - [`CLOCK_ID`]: writes the transport into its output.
//! - [`PORTS_ID`]: one stereo input and [`PORT_COUNT`] stereo outputs, of which
//!   the first carries the input, like a multi-output sampler.
//!
//! A copy named `crash-on-scan.clap` or `hang-on-scan.clap` does that while being
//! loaded. [`clap_file`] puts a copy where a test can load it.

#[cfg(unix)]
mod plugin;

pub const GAIN_ID: &str = "org.music-machines.test.gain";
pub const SINE_ID: &str = "org.music-machines.test.sine";
pub const DELAY_ID: &str = "org.music-machines.test.delay";
pub const LATE_ID: &str = "org.music-machines.test.late";
pub const PORTS_ID: &str = "org.music-machines.test.ports";
/// Writes the transport it is given into its output: the tempo over 1000 on the
/// left, negative while stopped, and the song position in quarter notes over
/// 1000 on the right. Silent without one.
pub const CLOCK_ID: &str = "org.music-machines.test.clock";

/// Has a sidechain input, which it adds to its main input.
pub const SIDECHAIN_ID: &str = "org.music-machines.test.sidechain";

/// Gain: `0..=2`, default 1. The sine instrument's level has the same id.
pub const PARAM_GAIN: u32 = 1;
/// Stepped, `1..=8`, default 1, on the gain plugin: its output is divided by it.
pub const PARAM_DIVIDE: u32 = 4;
/// Stepped: 1 aborts and 2 loops forever in `process`, 3 hangs saving state.
pub const PARAM_FAULT: u32 = 2;

/// Stepped, `1..=4096`, default [`DELAY_FRAMES`]: the delay of [`LATE_ID`].
pub const PARAM_DELAY: u32 = 3;

pub const DELAY_FRAMES: usize = 64;
pub const MAX_DELAY_FRAMES: usize = 4096;
pub const PORT_COUNT: u32 = 20;

/// Whether `name` is the library with cargo's hash in it.
fn is_hashed(name: &str) -> bool {
    name.strip_prefix(std::env::consts::DLL_PREFIX)
        .and_then(|n| n.strip_prefix("mm_plugin_test-"))
        .and_then(|n| n.strip_suffix(std::env::consts::DLL_SUFFIX))
        .is_some_and(|hash| !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Copy the built plugin into `dir` as `name`. Only for tests run by cargo from a
/// package that depends on this one: the library is found in the build folder of
/// the test executable.
pub fn clap_file(dir: &std::path::Path, name: &str) -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    let file = format!(
        "{}mm_plugin_test{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    // Cargo has used `<profile>/deps/` and `<profile>/build/<package>/<hash>/out/`.
    // When this package is a git or registry dependency, the name in `deps/`
    // carries a hash: `libmm_plugin_test-<hash>.so`.
    let mut found = Vec::new();
    for dir in exe.ancestors().skip(1).take(5) {
        found.push(dir.join(&file));
        found.push(dir.join("deps").join(&file));
        let deps = std::fs::read_dir(dir.join("deps"));
        found.extend(
            deps.into_iter()
                .flatten()
                .flatten()
                .filter(|e| is_hashed(&e.file_name().to_string_lossy()))
                .map(|e| e.path()),
        );
        let hashes = std::fs::read_dir(dir.join("build").join("mm-plugin-test"));
        for hash in hashes.into_iter().flatten().flatten() {
            found.push(hash.path().join("out").join(&file));
        }
        // Stop at the profile folder, so another profile's build is not used.
        if dir.join(".fingerprint").is_dir() || dir.join("build").is_dir() {
            break;
        }
    }
    let built = found
        .into_iter()
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .max_by_key(|(modified, _)| *modified)
        .ok_or_else(|| std::io::Error::other(format!("{file} has not been built")))?
        .1;
    let to = dir.join(name);
    std::fs::copy(built, &to)?;
    Ok(to)
}
