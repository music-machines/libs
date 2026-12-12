#![allow(dead_code)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use mm_plugin::{Config, HostCommand, Plugin, PluginProcessor, Status};

pub const RATE: f64 = 48_000.0;
pub const BLOCK: usize = 256;

pub fn host() -> HostCommand {
    HostCommand::new(env!("CARGO_BIN_EXE_mm-plugin-host"))
}

/// A folder of our own holding a copy of the test plugin.
pub struct Fixture {
    pub dir: PathBuf,
    pub clap: PathBuf,
}

impl Fixture {
    pub fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("mm-plugin-{}-{test}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clap = mm_plugin_test::clap_file(&dir, "test.clap").unwrap();
        Self { dir, clap }
    }

    pub fn load(&self, id: &str, config: &Config) -> Plugin {
        Plugin::load(&host(), &self.clap, id, config).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Run one block of a constant signal, returning the left output.
pub fn block(processor: &PluginProcessor, level: f32) -> Vec<f32> {
    let input = vec![level; BLOCK];
    let (mut l, mut r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    processor.process(&input, &input, &mut l, &mut r);
    l
}

/// Keep processing, at about the speed of a device, until `done` or a few
/// seconds pass.
pub fn pump_until(processor: &PluginProcessor, mut done: impl FnMut(&[f32]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let out = block(processor, 0.5);
        if done(&out) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out: {:?}",
            processor.status()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn wait_status(processor: &PluginProcessor, status: Status) {
    pump_until(processor, |_| processor.status() == status);
}

pub fn all(out: &[f32], value: f32) -> bool {
    out.iter().all(|&s| (s - value).abs() < 1e-6)
}
