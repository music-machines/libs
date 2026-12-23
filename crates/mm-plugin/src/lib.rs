//! CLAP, LV2 and VST3 plugin hosting in a separate process.
//!
//! The engine side ([`Plugin`], [`PluginProcessor`], [`PluginEffect`],
//! [`PluginInstrument`]) never loads plugin code. It starts a host process, sends
//! it audio and events through shared memory, and keeps running if that process
//! crashes or hangs: the plugin is then bypassed.
//!
//! The host side is the `host` module behind the `host` feature. Run it from the
//! `mm-plugin-host` binary, or call `host::run` from a subcommand of your own
//! executable.
//!
//! Unix only. Elsewhere, including `wasm32`, only the plain data types exist.

mod types;
pub use types::*;

#[cfg(unix)]
mod client;
#[cfg(unix)]
mod nodes;
#[cfg(unix)]
mod scan;
#[cfg(unix)]
mod shm;
#[cfg(unix)]
mod wire;

#[cfg(unix)]
pub use client::{Config, HostCommand, Mode, Plugin, PluginProcessor};
#[cfg(unix)]
pub use nodes::{PluginEffect, PluginInstrument};
#[cfg(unix)]
pub use scan::{default_search_paths, find_plugin_files, scan_file, scan_files};

#[cfg(all(unix, feature = "host"))]
pub mod host;

// Compiles the README's Rust examples as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
