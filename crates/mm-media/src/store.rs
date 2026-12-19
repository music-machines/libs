//! A content-addressed file store: an asset is named by the BLAKE3 hash of its
//! bytes, so it never changes and identical imports are stored once.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, Context, Result};

/// 64 lowercase hex digits. Parsing accepts nothing else, so an id received
/// from a client can never name a path outside the store.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AssetId(String);

impl AssetId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for AssetId {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let hex = s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !hex {
            return Err(anyhow!("not an asset id"));
        }
        Ok(Self(s.to_owned()))
    }
}

impl fmt::Display for AssetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for AssetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AssetId({})", &self.0[..12])
    }
}

pub struct AssetStore {
    root: PathBuf,
}

impl AssetStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        Ok(Self { root })
    }

    /// Where an asset lives, whether or not it has been stored.
    pub fn path(&self, id: &AssetId) -> PathBuf {
        self.root.join(&id.0[..2]).join(&id.0)
    }

    pub fn contains(&self, id: &AssetId) -> bool {
        self.path(id).is_file()
    }

    pub fn put_file(&self, source: impl AsRef<Path>) -> Result<AssetId> {
        let source = source.as_ref();
        let file = File::open(source).with_context(|| format!("opening {}", source.display()))?;
        self.put(file)
    }

    /// As [`AssetStore::put_file`], also saying whether the asset is new: false
    /// if the store held it already. Whoever cleans a store up needs to know
    /// which assets it added.
    pub fn put_file_new(&self, source: impl AsRef<Path>) -> Result<(AssetId, bool)> {
        let source = source.as_ref();
        let file = File::open(source).with_context(|| format!("opening {}", source.display()))?;
        self.put_new(file)
    }

    /// Stream `source` into the store. The asset appears under its id only once
    /// it is complete, so a crash cannot leave a truncated asset behind.
    pub fn put(&self, source: impl Read) -> Result<AssetId> {
        Ok(self.put_new(source)?.0)
    }

    fn put_new(&self, mut source: impl Read) -> Result<(AssetId, bool)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let temp = self.root.join(format!(
            ".incoming-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let result = self.put_via(&temp, &mut source);
        if result.is_err() || temp.exists() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    fn put_via(&self, temp: &Path, source: &mut dyn Read) -> Result<(AssetId, bool)> {
        let mut file = File::options().write(true).create_new(true).open(temp)?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match source.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])?;
        }
        file.sync_all()?;
        let id = AssetId(hasher.finalize().to_hex().to_string());
        let dest = self.path(&id);
        let new = !dest.is_file();
        if new {
            fs::create_dir_all(dest.parent().expect("asset paths have a parent"))?;
            fs::rename(temp, &dest)?;
        }
        Ok((id, new))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_put_says_whether_the_asset_is_new() {
        let dir = mm_testdir::TestDir::new("mm-store");
        std::fs::write(dir.join("a"), b"audio").unwrap();
        let store = AssetStore::open(dir.join("assets")).unwrap();
        let (id, new) = store.put_file_new(dir.join("a")).unwrap();
        assert!(new);
        assert_eq!(store.put_file_new(dir.join("a")).unwrap(), (id, false));
    }
}
