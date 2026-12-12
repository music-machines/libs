//! A CLAP file with three plugins, for headless tests of plugin hosting.
//!
//! - [`GAIN_ID`]: a gain effect whose state is its gain. Setting the `Fault`
//!   parameter makes it crash or hang.
//! - [`SINE_ID`]: a sine instrument.
//! - [`DELAY_ID`]: delays by [`DELAY_FRAMES`] and reports that latency.
//!
//! A copy named `crash-on-scan.clap` or `hang-on-scan.clap` does that while being
//! loaded. [`clap_file`] puts a copy where a test can load it.

#[cfg(unix)]
mod plugin;

pub const GAIN_ID: &str = "org.music-machines.test.gain";
pub const SINE_ID: &str = "org.music-machines.test.sine";
pub const DELAY_ID: &str = "org.music-machines.test.delay";

/// Gain: `0..=2`, default 1. The sine instrument's level has the same id.
pub const PARAM_GAIN: u32 = 1;
/// Stepped: 1 aborts and 2 loops forever in `process`, 3 hangs saving state.
pub const PARAM_FAULT: u32 = 2;

pub const DELAY_FRAMES: usize = 64;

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
    let mut found = Vec::new();
    for dir in exe.ancestors().skip(1).take(5) {
        found.push(dir.join(&file));
        found.push(dir.join("deps").join(&file));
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
