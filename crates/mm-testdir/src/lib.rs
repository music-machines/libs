//! Temporary folders for tests, removed when the value is dropped, so that a
//! test cleans up whether it passes or panics.
//!
//! Keep the value alive as long as the folder is needed: `let (app, _) = ...`
//! drops it at once, `let (app, _dir) = ...` does not. Declare it before
//! whatever uses the folder, such as a child process, so that it goes last.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug)]
pub struct TestDir(PathBuf);

impl TestDir {
    /// A new, empty folder in the system temp directory, named
    /// `PREFIX-PID-NUMBER`.
    #[track_caller]
    pub fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "{prefix}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Self(path),
                // Left by an earlier process that had our id and was killed.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("creating {}: {e}", path.display()),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

// So that it can be a command's argument, or become a `PathBuf`.
impl AsRef<OsStr> for TestDir {
    fn as_ref(&self) -> &OsStr {
        self.0.as_os_str()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// This test's folder called `prefix`: made on first use, the same one for every
/// later call on this thread, and removed when the thread ends. libtest runs each
/// test on a thread of its own, so that is when the test ends, passed or not.
///
/// For helpers that hand out paths and cannot hand out a guard. Not for the main
/// thread of a program, whose folder may never be removed.
#[track_caller]
pub fn scratch(prefix: &str) -> PathBuf {
    thread_local!(static DIRS: RefCell<HashMap<String, TestDir>> = RefCell::default());
    DIRS.with_borrow_mut(|dirs| {
        dirs.entry(prefix.to_owned())
            .or_insert_with(|| TestDir::new(prefix))
            .to_path_buf()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_separate_and_go_on_success_and_panic() {
        let a = TestDir::new("mm-testdir");
        let b = TestDir::new("mm-testdir");
        assert_ne!(a.path(), b.path());
        std::fs::write(a.join("file"), "x").unwrap();
        let gone = a.to_path_buf();
        drop(a);
        assert!(!gone.exists() && b.is_dir());

        let mut seen = PathBuf::new();
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let d = TestDir::new("mm-testdir");
            seen = d.to_path_buf();
            panic!("the test fails");
        }));
        assert!(failed.is_err() && !seen.exists());
    }

    #[test]
    fn scratch_is_one_folder_per_thread_and_goes_with_it() {
        let seen = std::thread::spawn(|| {
            let first = scratch("mm-testdir-scratch");
            assert_eq!(first, scratch("mm-testdir-scratch"));
            assert_ne!(first, scratch("mm-testdir-other"));
            std::fs::write(first.join("file"), "x").unwrap();
            first
        })
        .join()
        .unwrap();
        assert!(!seen.exists());
    }
}
