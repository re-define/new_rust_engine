//! Windows runtime lookup is independent of SDK linkage and GPU availability.
use anyhow::{Context, Result, ensure};
use std::{
    os::windows::ffi::OsStrExt,
    path::{Component, Path, PathBuf, Prefix},
};

/// NGX expects conventional drive or UNC syntax. Preserve the original UTF-16.
pub(super) fn wide(path: &Path) -> Vec<u16> {
    let mut units: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        match prefix.kind() {
            Prefix::VerbatimDisk(_) => {
                units.drain(..4);
            }
            Prefix::VerbatimUNC(_, _) => {
                units.drain(2..8);
            }
            _ => {}
        }
    }
    units
}

pub(super) fn runtime_dir(
    binary: &str,
    runtime: Option<PathBuf>,
    sdk_root: Option<PathBuf>,
) -> Result<PathBuf> {
    let dir = if let Some(path) = runtime {
        ensure!(path.is_absolute(), "NGX_RUNTIME_DIR must be absolute");
        path
    } else {
        let exe = std::env::current_exe().context("locating NGX host executable")?;
        let dir = exe.parent().context("executable directory")?;
        if dir.join(binary).is_file() {
            return Ok(dir.to_owned());
        }
        // Developer lookup never embeds the builder's source checkout.
        let sdk = sdk_root
            .or_else(|| {
                dir.ancestors()
                    .find(|p| p.ends_with("target"))
                    .map(|p| p.join("ngx-sdk"))
            })
            .with_context(|| {
                format!(
                    "{binary} not found. Set NGX_RUNTIME_DIR or install it beside the executable"
                )
            })?;
        let rel = sdk.join("lib/Windows_x86_64/rel");
        rel.canonicalize()
            .with_context(|| format!("locating {binary} in {}", rel.display()))?
    };
    ensure!(
        dir.join(binary).is_file(),
        "{binary} missing in {}",
        dir.display()
    );
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    #[test]
    fn ngx_paths_keep_network_roots_and_non_unicode_names() {
        for (source, expected) in [
            (r"\\?\C:\sdk\rel", r"C:\sdk\rel"),
            (r"\\?\UNC\server\share\rel", r"\\server\share\rel"),
            (r"\\server\share\rel", r"\\server\share\rel"),
        ] {
            let mut path = OsString::from(source);
            path.push(OsString::from_wide(&[0xd800]));
            let actual = wide(Path::new(&path));
            assert!(
                actual
                    .into_iter()
                    .eq(expected.encode_utf16().chain([0xd800, 0]))
            );
        }
    }

    #[test]
    fn packaged_binary_precedes_sdk_but_never_masks_a_bad_runtime_override() -> Result<()> {
        // Use the test executable itself as an existing sibling. No GPU, SDK,
        // mutable process environment, or temporary installation is needed.
        let exe = std::env::current_exe()?;
        let binary = exe.file_name().unwrap().to_str().unwrap();
        let dir = exe.parent().unwrap();
        assert_eq!(runtime_dir(binary, None, Some(exe.clone()))?, dir);
        assert_eq!(runtime_dir(binary, Some(dir.to_owned()), None)?, dir);
        let missing = runtime_dir(binary, Some(exe.clone()), None).unwrap_err();
        assert!(missing.to_string().contains(binary));
        let relative = runtime_dir(binary, Some(".".into()), None).unwrap_err();
        assert!(relative.to_string().contains("must be absolute"));
        Ok(())
    }
}
