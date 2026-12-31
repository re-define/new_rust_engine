//! Content-addressed asset cooks may race another loader or writer.
//! Publish a complete file in one same-directory rename. A failed cook
//! leaves the old cache usable and drops the private temporary file.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Two independent sources for one archive format. Installed files are
/// authoritative and immutable. Only the optional user cache accepts writes.
/// With neither directory, generated pages stay in memory.
#[derive(Clone, Debug, Default)]
pub struct ArchiveDirs {
    pub installed: Option<PathBuf>,
    pub writable: Option<PathBuf>,
}

impl ArchiveDirs {
    /// Host-independent directory names. Published games own their separate DAG path.
    pub const DEV_DAG_DIR: &str = "baked_dag";
    pub const VTEX_DIR: &str = "baked_vtex";
    pub const PIPELINE_CACHE_DIR: &str = "pipeline_cache";

    pub fn cache(path: impl Into<PathBuf>) -> Self {
        Self {
            installed: None,
            writable: Some(path.into()),
        }
    }

    pub fn sibling(&self, name: &str) -> Self {
        let map = |dir: &PathBuf| dir.parent().map(|p| p.join(name));
        Self {
            installed: self.installed.as_ref().and_then(map),
            writable: self.writable.as_ref().and_then(map),
        }
    }

    pub fn load<T>(&self, name: &str, read: impl Fn(&Path) -> Option<T>) -> Option<T> {
        self.installed
            .iter()
            .chain(&self.writable)
            .find_map(|d| read(&d.join(name)))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.installed.is_none() && self.writable.is_none()
    }
}

pub(crate) fn publish(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    write(tmp.as_file_mut())?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn failed_and_overlapping_cooks_never_expose_an_incomplete_archive() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("x/mesh.ndag");
        publish(&p, |f| f.write_all(b"old"))?;
        let err = publish(&p, |f| {
            f.write_all(b"partial")?;
            assert_eq!(fs::read(&p)?, b"old");
            publish(&p, |f| f.write_all(b"new"))?;
            Err(io::Error::other("interrupted"))
        });
        assert!(err.is_err());
        assert_eq!(fs::read(&p)?, b"new");
        assert_eq!(fs::read_dir(p.parent().unwrap())?.count(), 1);
        Ok(())
    }
}
