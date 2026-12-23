//! A CLAP file with five plugins (and an LV2 bundle, see [`lv2_bundle`], and a
//! VST3 one, see [`vst3_bundle`]), for headless tests of plugin hosting.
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
mod gui;
#[cfg(unix)]
mod lv2;
mod lv2_ui;
mod plugin;
#[cfg(unix)]
mod vst3;
mod vst3_view;

pub const GAIN_ID: &str = "org.music-machines.test.gain";
pub const SINE_ID: &str = "org.music-machines.test.sine";
pub const DELAY_ID: &str = "org.music-machines.test.delay";
pub const LATE_ID: &str = "org.music-machines.test.late";
pub const PORTS_ID: &str = "org.music-machines.test.ports";
/// An instrument with [`MULTI_PORTS`] stereo outputs, named `Out 1` on. While a
/// key is held, its velocity (0 to 1) is added to port `key % MULTI_PORTS`.
pub const MULTI_ID: &str = "org.music-machines.test.multi";
pub const MULTI_PORTS: u32 = 4;
/// A note effect with no audio: every note comes out [`TRANSPOSE`] keys up, on
/// the frame it went in.
pub const TRANSPOSE_ID: &str = "org.music-machines.test.transpose";
pub const TRANSPOSE: u8 = 12;
/// The test windows open at this size.
pub const GUI_SIZE: (u32, u32) = (300, 200);
/// Once shown, the CLAP gain plugin's window turns its gain down to
/// [`GUI_GAIN`] and asks to be this wide, plus `parent % 100`.
pub const GUI_WIDTH: u32 = 400;
pub const GUI_GAIN: f64 = 0.25;
/// A parent the CLAP test window cannot be put into.
pub const GUI_REFUSED_PARENT: u64 = 0xdead;
/// A parent whose window closes itself soon after.
pub const GUI_CLOSING_PARENT: u64 = 0xc105ed;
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

/// Make a VST3 bundle folder `name` (ending `.vst3`) in `dir` holding the
/// built plugin. As [`clap_file`], only for tests.
pub fn vst3_bundle(dir: &std::path::Path, name: &str) -> std::io::Result<std::path::PathBuf> {
    let bundle = dir.join(name);
    let code = bundle
        .join("Contents")
        .join(format!("{}-linux", std::env::consts::ARCH));
    std::fs::create_dir_all(&code)?;
    let stem = name.strip_suffix(".vst3").unwrap_or(name);
    clap_file(&code, &format!("{stem}.so"))?;
    Ok(bundle)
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

/// Class ids of the VST3 plugins in [`vst3_bundle`]. The gain has a controller
/// of its own that its processor sends a message to, and an output-gain
/// parameter in `0..=1` for `0..=2`, a stepped `Fault` and a read-only `Heard`.
pub const VST3_GAIN: &str = "6D6D0001746573740000000000000001";
/// A sine instrument. Its `Volume` is moved by controller 7, and pitch bend
/// moves a parameter that is not a setting.
pub const VST3_SINE: &str = "6D6D0001746573740000000000000002";
/// Delays by [`DELAY_FRAMES`] and reports that latency and tail.
pub const VST3_DELAY: &str = "6D6D0001746573740000000000000003";
/// Like [`LATE_ID`]: says what its latency is only once it is processing.
pub const VST3_LATE: &str = "6D6D0001746573740000000000000004";
/// Writes the transport into its output, as [`CLOCK_ID`] does.
pub const VST3_CLOCK: &str = "6D6D0001746573740000000000000005";
/// Adds its sidechain to its input.
pub const VST3_KEY: &str = "6D6D0001746573740000000000000006";
/// Like [`PORTS_ID`], with notes.
pub const VST3_PORTS: &str = "6D6D0001746573740000000000000007";
/// As [`MULTI_ID`].
pub const VST3_MULTI: &str = "6D6D0001746573740000000000000008";
/// As [`TRANSPOSE_ID`].
pub const VST3_TRANSPOSE: &str = "6D6D0001746573740000000000000009";
/// The LV2 [`MULTI_ID`], with two pairs of outputs: `key % 2`.
pub const LV2_MULTI: &str = "urn:mm:test:multi";
/// The LV2 [`TRANSPOSE_ID`].
pub const LV2_TRANSPOSE: &str = "urn:mm:test:transpose";

/// Ids of the LV2 plugins in [`lv2_bundle`]. Ports are named by symbol.
pub const LV2_GAIN: &str = "urn:mm:test:gain";
pub const LV2_DELAY: &str = "urn:mm:test:delay";
pub const LV2_SINE: &str = "urn:mm:test:sine";
pub const LV2_SIDECHAIN: &str = "urn:mm:test:sidechain";
pub const LV2_CLOCK: &str = "urn:mm:test:clock";
/// Multiplies by twice its `load` port, worked out by its worker and kept as
/// plugin state.
pub const LV2_WORKER: &str = "urn:mm:test:worker";

const PREFIXES: &str = "\
@prefix lv2: <http://lv2plug.in/ns/lv2core#> .
@prefix atom: <http://lv2plug.in/ns/ext/atom#> .
@prefix urid: <http://lv2plug.in/ns/ext/urid#> .
@prefix work: <http://lv2plug.in/ns/ext/worker#> .
@prefix midi: <http://lv2plug.in/ns/ext/midi#> .
@prefix time: <http://lv2plug.in/ns/ext/time#> .
@prefix units: <http://lv2plug.in/ns/extensions/units#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix doap: <http://usefulinc.com/ns/doap#> .
";

fn port(index: usize, types: &str, symbol: &str, name: &str, rest: &str) -> String {
    format!(
        "[ a {types} ; lv2:index {index} ; lv2:symbol \"{symbol}\" ; lv2:name \"{name}\" {rest} ]"
    )
}

fn audio(index: usize, direction: &str, symbol: &str, rest: &str) -> String {
    let types = format!("lv2:{direction}Port, lv2:AudioPort");
    port(index, &types, symbol, symbol, rest)
}

fn control(index: usize, symbol: &str, name: &str, range: (f32, f32, f32), rest: &str) -> String {
    let (min, max, default) = range;
    let range =
        format!("; lv2:minimum {min:.1} ; lv2:maximum {max:.1} ; lv2:default {default:.1} {rest}");
    port(
        index,
        "lv2:InputPort, lv2:ControlPort",
        symbol,
        name,
        &range,
    )
}

fn events(index: usize, supports: &str) -> String {
    let types = "lv2:InputPort, atom:AtomPort";
    let rest = format!("; atom:bufferType atom:Sequence ; atom:supports {supports}");
    port(index, types, "events", "Events", &rest)
}

fn stereo() -> Vec<String> {
    vec![
        audio(0, "Input", "in_l", ""),
        audio(1, "Input", "in_r", ""),
        audio(2, "Output", "out_l", ""),
        audio(3, "Output", "out_r", ""),
    ]
}

/// What the bundle says about its plugins: URI, class, name, extra, ports.
fn plugins() -> Vec<(
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    Vec<String>,
)> {
    let gain = |mut ports: Vec<String>| {
        ports.push(control(
            4,
            "gain",
            "Gain",
            (0.0, 2.0, 1.0),
            "; units:unit units:coef",
        ));
        ports.push(control(
            5,
            "fault",
            "Fault",
            (0.0, 3.0, 0.0),
            "; lv2:portProperty lv2:integer",
        ));
        ports.push(control(
            6,
            "divide",
            "Divide",
            (1.0, 4.0, 1.0),
            "; lv2:portProperty lv2:enumeration ; \
             lv2:scalePoint [ rdfs:label \"Off\" ; rdf:value 1 ], [ rdfs:label \"Half\" ; rdf:value 2 ], \
             [ rdfs:label \"Quarter\" ; rdf:value 4 ]",
        ));
        ports
    };
    let mut delay = stereo();
    delay.push(control(
        4,
        "delay",
        "Delay",
        (1.0, 4096.0, 64.0),
        "; lv2:portProperty lv2:integer",
    ));
    delay.push(port(
        5,
        "lv2:OutputPort, lv2:ControlPort",
        "latency",
        "Latency",
        "; lv2:portProperty lv2:reportsLatency",
    ));
    let sine = vec![
        events(0, "midi:MidiEvent"),
        audio(1, "Output", "out", ""),
        control(2, "gain", "Level", (0.0, 2.0, 1.0), ""),
    ];
    let side = "; lv2:portProperty lv2:isSideChain, lv2:connectionOptional";
    let sidechain = vec![
        audio(0, "Input", "in_l", ""),
        audio(1, "Input", "in_r", ""),
        audio(2, "Input", "key_l", side),
        audio(3, "Input", "key_r", side),
        audio(4, "Output", "out_l", ""),
        audio(5, "Output", "out_r", ""),
    ];
    let clock = vec![
        events(0, "time:Position"),
        audio(1, "Output", "out_l", ""),
        audio(2, "Output", "out_r", ""),
    ];
    let mut worker = stereo();
    worker.push(control(4, "load", "Load", (0.0, 8.0, 0.5), ""));
    let multi = vec![
        events(0, "midi:MidiEvent"),
        audio(1, "Output", "out_l", ""),
        audio(2, "Output", "out_r", ""),
        audio(3, "Output", "two_l", ""),
        audio(4, "Output", "two_r", ""),
    ];
    let transpose = vec![
        events(0, "midi:MidiEvent"),
        port(
            1,
            "lv2:OutputPort, atom:AtomPort",
            "notes",
            "Notes",
            "; atom:bufferType atom:Sequence ; atom:supports midi:MidiEvent",
        ),
    ];
    let state = "; lv2:extensionData <http://lv2plug.in/ns/ext/state#interface>";
    let works = "; lv2:requiredFeature work:schedule ; \
        lv2:extensionData work:interface, <http://lv2plug.in/ns/ext/state#interface>";
    vec![
        (
            LV2_GAIN,
            "lv2:AmplifierPlugin",
            "Test Gain",
            state,
            gain(stereo()),
        ),
        (LV2_DELAY, "lv2:DelayPlugin", "Test Delay", "", delay),
        (LV2_SINE, "lv2:InstrumentPlugin", "Test Sine", "", sine),
        (
            LV2_SIDECHAIN,
            "lv2:UtilityPlugin",
            "Test Sidechain",
            "",
            sidechain,
        ),
        (LV2_CLOCK, "lv2:UtilityPlugin", "Test Clock", "", clock),
        (
            LV2_WORKER,
            "lv2:UtilityPlugin",
            "Test Worker",
            works,
            worker,
        ),
        (LV2_MULTI, "lv2:InstrumentPlugin", "Test Multi", "", multi),
        (
            LV2_TRANSPOSE,
            "lv2:MIDIPlugin",
            "Test Transpose",
            "",
            transpose,
        ),
    ]
}

/// Write an LV2 bundle holding the test plugins into `dir` as `name` (ending in
/// `.lv2`). Like [`clap_file`], only for tests run by cargo.
pub fn lv2_bundle(dir: &std::path::Path, name: &str) -> std::io::Result<std::path::PathBuf> {
    let bundle = dir.join(name);
    std::fs::create_dir_all(&bundle)?;
    let library = format!("plugin{}", std::env::consts::DLL_SUFFIX);
    clap_file(&bundle, &library)?;
    let mut manifest = PREFIXES.to_string();
    let mut described = PREFIXES.to_string();
    for (uri, class, name, extra, ports) in plugins() {
        manifest += &format!(
            "<{uri}> a lv2:Plugin ; lv2:binary <{library}> ; rdfs:seeAlso <plugins.ttl> .\n"
        );
        described += &format!(
            "<{uri}> a lv2:Plugin, {class} ; doap:name \"{name}\" ; \
             lv2:minorVersion 1 ; lv2:microVersion 0 ; \
             lv2:requiredFeature urid:map {extra} ;\n  lv2:port {} .\n",
            ports.join(",\n    ")
        );
    }
    // The gain plugin's window.
    let ui = "http://lv2plug.in/ns/extensions/ui#";
    manifest += &format!(
        "<{LV2_GAIN}> <{ui}ui> <{LV2_GAIN}:ui> .\n\
         <{LV2_GAIN}:ui> a <{ui}X11UI> ; <{ui}binary> <{library}> ; rdfs:seeAlso <ui.ttl> .\n"
    );
    std::fs::write(
        bundle.join("ui.ttl"),
        format!(
            "{PREFIXES}<{LV2_GAIN}:ui> lv2:requiredFeature <{ui}parent> , <{ui}idleInterface> .\n"
        ),
    )?;
    // Published bundles have such IRIs, which are not valid ones.
    described += "<urn:mm:test:preset#a#1> a rdfs:Resource .\n";
    std::fs::write(bundle.join("manifest.ttl"), manifest)?;
    std::fs::write(bundle.join("plugins.ttl"), described)?;
    Ok(bundle)
}
