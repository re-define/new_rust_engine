//! Asset imports publish only complete files. JSON glTF dependencies share
//! a private directory, so equal sibling names in distinct models never alias.
use super::{canonicalize_base, display_path_string, infer_asset_id};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, ErrorKind},
    path::{Component, Path, PathBuf},
};

pub fn copy_asset_into_project(src: &Path, scene_dir: &Path) -> Result<PathBuf> {
    ensure!(
        src.is_file(),
        "asset file does not exist: {}",
        src.display()
    );
    let canon_dir = canonicalize_base(scene_dir);
    let canon_src = src.canonicalize()?;
    if let Ok(rel) = canon_src.strip_prefix(&canon_dir) {
        return Ok(PathBuf::from(display_path_string(rel)));
    }

    let assets = scene_dir.join("assets");
    fs::create_dir_all(&assets).with_context(|| format!("create {}", assets.display()))?;
    let name = src.file_name().context("asset path has no file name")?;
    let dst = if src
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("gltf"))
    {
        let staging = tempfile::Builder::new()
            .prefix(&format!("{}_", infer_asset_id(src)))
            .tempdir_in(&assets)?;
        copy_gltf(src, staging.path()).with_context(|| format!("import {}", src.display()))?;
        staging.keep().join(name)
    } else {
        copy_unique(src, &assets)?
    };
    Ok(PathBuf::from(display_path_string(
        dst.strip_prefix(scene_dir)?,
    )))
}

fn copy_unique(src: &Path, assets: &Path) -> Result<PathBuf> {
    let mut staging = tempfile::NamedTempFile::new_in(assets)?;
    io::copy(&mut fs::File::open(src)?, &mut staging)?;
    let name = src.file_name().context("missing asset file name")?;
    let mut dst = assets.join(name);
    for suffix in 1u64.. {
        match staging.persist_noclobber(&dst) {
            Ok(_) => return Ok(dst),
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => staging = err.file,
            Err(err) => return Err(err.error).with_context(|| format!("save {}", dst.display())),
        }
        let mut next = src.file_stem().unwrap_or(name).to_os_string();
        next.push(format!("_{suffix}"));
        if let Some(ext) = src.extension() {
            next.push(".");
            next.push(ext);
        }
        dst = assets.join(next);
    }
    anyhow::bail!("asset suffix space exhausted")
}

fn copy_gltf(src: &Path, dst: &Path) -> Result<()> {
    let base = src
        .parent()
        .context("missing glTF parent")?
        .canonicalize()?;
    let bytes = fs::read(src)?;
    let document: serde_json::Value = serde_json::from_slice(&bytes)?;
    let mut copied = BTreeSet::new();
    for item in ["buffers", "images"]
        .iter()
        .filter_map(|section| document.get(section)?.as_array())
        .flatten()
    {
        let Some(uri) = item.get("uri").and_then(|u| u.as_str()) else {
            continue;
        };
        if uri.starts_with("data:") {
            continue;
        }
        let decoded = urlencoding::decode(uri)?;
        let relative = Path::new(decoded.as_ref());
        ensure!(
            !decoded.contains(':')
                && relative
                    .components()
                    .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
            "invalid relative glTF dependency {uri:?}"
        );
        if !copied.insert(relative.to_owned()) {
            continue;
        }
        let input = base
            .join(relative)
            .canonicalize()
            .with_context(|| format!("resolve {uri}"))?;
        ensure!(
            input.starts_with(&base) && input.is_file(),
            "invalid glTF dependency {uri:?}"
        );
        let output = dst.join(relative);
        fs::create_dir_all(output.parent().unwrap())?;
        io::copy(
            &mut fs::File::open(input)?,
            &mut fs::File::create_new(output)?,
        )?;
    }
    use io::Write;
    fs::File::create_new(dst.join(src.file_name().unwrap()))?.write_all(&bytes)?;
    Ok(())
}
