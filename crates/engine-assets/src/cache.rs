//! Content-addressed asset cooks may race another loader or writer.
//! Publish a complete file in one same-directory rename. A failed cook
//! leaves the old cache usable and drops the private temporary file.
use std::{fs, io, path::Path};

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
