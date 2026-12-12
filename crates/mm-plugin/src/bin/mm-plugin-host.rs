//! The process that loads plugins for `mm-plugin`. It is started by the engine,
//! not by hand, except for `mm-plugin-host scan <file.clap>`.

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    mm_plugin::host::run(std::env::args_os().skip(1))
}

#[cfg(not(unix))]
fn main() {}
