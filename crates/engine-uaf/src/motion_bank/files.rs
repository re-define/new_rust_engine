//! Record paths and content stamps from real reads, including optional inputs.
//! Standalone tools may link external libraries and do not produce a publishable set.
use anyhow::{Context, Result, ensure};
use serde::de::DeserializeOwned;
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

pub(super) type Inputs = BTreeMap<PathBuf, (u64, u32)>;

pub(crate) struct BankFiles {
    dir: PathBuf,
    project: Option<(PathBuf, Inputs)>,
}

fn relative(path: &Path) -> Result<()> {
    ensure!(
        path.components().all(|c| matches!(c, Component::Normal(_)))
            && path.to_str().is_some_and(|s| !s.contains(':')
                && s.split(['/', '\\'])
                    .all(|part| !matches!(part, "." | ".." | ""))),
        "expected relative motion asset path: {}",
        path.display()
    );
    Ok(())
}

impl BankFiles {
    pub(crate) fn standalone(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            project: None,
        }
    }

    pub(super) fn project(root: &Path, dir: &Path) -> Result<Self> {
        if !dir.as_os_str().is_empty() {
            relative(dir)?;
        }
        let root = root
            .canonicalize()
            .with_context(|| format!("resolve motion asset root {}", root.display()))?;
        Ok(Self {
            dir: dir.to_owned(),
            project: Some((root, Inputs::new())),
        })
    }

    pub(super) fn finish(self) -> Option<Inputs> {
        self.project.map(|(_, files)| files)
    }

    pub(super) fn required(&mut self, path: &Path) -> Result<Vec<u8>> {
        self.optional(path)?
            .with_context(|| format!("missing motion asset {}", self.dir.join(path).display()))
    }

    pub(crate) fn optional_json<T: DeserializeOwned>(&mut self, path: &Path) -> Result<Option<T>> {
        let Some(bytes) = self.optional(path)? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("parse {}", self.dir.join(path).display()))
    }

    pub(crate) fn optional(&mut self, path: &Path) -> Result<Option<Vec<u8>>> {
        let name = self.dir.join(path);
        let Some((root, files)) = &mut self.project else {
            return match fs::read(&name) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e).with_context(|| format!("read {}", name.display())),
            };
        };
        // Validate the authored path before joining it to the asset root. A
        // rooted library under this machine's assets would still break relocation.
        relative(path)?;
        let file = root.join(&name);
        let resolved = match file.canonicalize() {
            Ok(resolved) => resolved,
            Err(e) if e.kind() == ErrorKind::NotFound && !files.contains_key(&name) => {
                return Ok(None);
            }
            Err(e) => {
                return Err(e).with_context(|| format!("resolve motion asset {}", name.display()));
            }
        };
        ensure!(
            resolved.starts_with(root.as_path()) && resolved.is_file(),
            "motion asset outside root or not a file: {}",
            name.display()
        );
        let bytes = fs::read(&resolved).with_context(|| format!("read {}", name.display()))?;
        // This stamp detects changes between CPU builds. Package integrity
        // continues to use the player's SHA-256 index.
        let stamp = (bytes.len() as u64, engine_assets::crc32(&bytes));
        ensure!(
            files
                .insert(name.clone(), stamp)
                .is_none_or(|previous| previous == stamp),
            "motion asset changed during load: {}",
            name.display()
        );
        Ok(Some(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MotionBank;
    use serde_json::json;
    use std::collections::BTreeSet;

    #[test]
    fn motion_inputs_follow_the_loaded_graph_tracks_and_retargeted_library() -> Result<()> {
        let fixture = crate::test_motion::directory();
        let root = fixture.path();
        let main = root.join("bank.json");
        let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read(&main)?)?;
        let child = root.join("clips/shared");
        fs::create_dir_all(&child)?;
        let mut library = manifest.clone();
        library["bones"][0] = json!("pelvis_alt");
        fs::write(child.join("bank.json"), library.to_string())?;
        fs::copy(root.join("poses.bin"), child.join("poses.bin"))?;
        fs::write(
            child.join("abstract-skeleton.json"),
            r#"{"labels":{"Pelvis":"pelvis_alt"}}"#,
        )?;
        // Imported clip libraries do not contribute their own graph or search index.
        fs::write(child.join("search.json"), "unused")?;
        manifest["libraries"] = json!([{"namespace":"park","path":"clips/shared"}]);
        fs::write(main, manifest.to_string())?;
        fs::write(
            root.join("abstract-skeleton.json"),
            r#"{"labels":{"Pelvis":"hips"}}"#,
        )?;
        fs::write(
            root.join("pose-search.json"),
            r#"{"channels":[{"feature":{"kind":"speed"},"weight":1.0}]}"#,
        )?;
        let graphs = root.join("pose-graphs");
        fs::create_dir(&graphs)?;
        fs::write(
            graphs.join("evaluation.json"),
            r#"{
            "root":"take","nodes":[{"id":"take","op":"sequence","clip":"park/run_41"}]
        }"#,
        )?;
        fs::write(
            graphs.join("locomotion.json"),
            r#"{
            "priority":["run","walk","idle"],"walk_threshold":0.2,"run_threshold":4.0,
            "blend_s":0.1,"landing_s":0.2,"hit_threshold":1.0,"hit_s":0.3
        }"#,
        )?;
        let bank = MotionBank::load_from_assets(root, Path::new(""))?;
        assert!(bank.kd_tree.is_some());
        assert_eq!(bank.pose_search_dimensions(), Some(1));
        assert_eq!(bank.graph.locomotion(3.).0, "walk");
        let mut inputs = bank
            .asset_inputs()?
            .map(|(name, _, _)| name)
            .collect::<BTreeSet<_>>();
        for name in [
            "bank.json",
            "poses.bin",
            "search.json",
            "pose-search.json",
            "character-profile.json",
            "abstract-skeleton.json",
            "pose-graphs/locomotion.json",
            "pose-graphs/evaluation.json",
            "clips/shared/bank.json",
            "clips/shared/poses.bin",
            "clips/shared/abstract-skeleton.json",
        ] {
            assert!(inputs.remove(Path::new(name)), "missing input {name}");
        }
        for name in bank.profile.as_ref().unwrap().actions.keys() {
            let path = Path::new("traversal").join(format!("{name}.bin"));
            assert!(inputs.remove(path.as_path()), "missing track {name}");
        }
        assert!(inputs.is_empty(), "unexpected motion inputs {inputs:?}");
        Ok(())
    }

    #[test]
    fn project_banks_reject_nonportable_imports_before_parsing_external_content() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let external = root.join("elsewhere");
        fs::create_dir(&external)?;
        fs::write(external.join("bank.json"), "not a motion bank")?;
        let dir = root.join("actor");
        fs::create_dir(&dir)?;
        fs::write(dir.join("poses.bin"), [])?;
        for path in [
            external,
            PathBuf::from("../elsewhere"),
            PathBuf::from(r"..\elsewhere"),
        ] {
            let manifest = json!({
                "version":1,"fps":30,"bones":["hips"],"clips":[],
                "libraries":[{"namespace":"park","path":path}]
            });
            fs::write(dir.join("bank.json"), manifest.to_string())?;
            let error = MotionBank::load_from_assets(root, Path::new("actor"))
                .err()
                .context("accepted nonportable library")?;
            let message = format!("{error:#}");
            assert!(
                message.contains("expected relative motion asset path") && message.contains("park"),
                "{message}"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_motion_directory_link_cannot_redirect_reads_outside_the_asset_root() -> Result<()> {
        let assets = tempfile::tempdir()?;
        let external = tempfile::tempdir()?;
        fs::write(external.path().join("bank.json"), "not a motion bank")?;
        std::os::unix::fs::symlink(external.path(), assets.path().join("actor"))?;
        let error = MotionBank::load_from_assets(assets.path(), Path::new("actor"))
            .err()
            .context("accepted linked bank")?;
        assert!(format!("{error:#}").contains("motion asset outside root"));
        Ok(())
    }
}
