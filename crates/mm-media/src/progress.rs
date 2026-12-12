//! How long operations report on themselves and are stopped.

/// Told how far an operation has got, from 0 to 1. Returning `false` stops it,
/// and it fails with [`Cancelled`].
pub type Progress<'a> = dyn FnMut(f32) -> bool + 'a;

/// The error of an operation its [`Progress`] stopped.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}
