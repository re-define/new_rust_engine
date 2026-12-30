//! Check the checked-out manuals against Cargo and the filesystem, without Git or network access.

#[path = "documentation/catalog.rs"]
mod catalog;
#[path = "module_boundaries/layers.rs"]
mod layers;
#[path = "documentation/maintenance.rs"]
mod maintenance;
#[path = "module_boundaries/metadata.rs"]
mod metadata;
#[path = "documentation/references.rs"]
mod references;

use anyhow::{Context, Result, ensure};
use pulldown_cmark::{Options, Parser};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

struct Workspace {
    root: PathBuf,
    packages: BTreeMap<String, PathBuf>,
}

static WORKSPACE: LazyLock<Workspace> = LazyLock::new(|| {
    #[derive(Deserialize)]
    struct Metadata {
        workspace_root: PathBuf,
        packages: Vec<Package>,
    }
    #[derive(Deserialize)]
    struct Package {
        name: String,
        manifest_path: PathBuf,
    }

    let data: Metadata = metadata::read();
    let mut packages = BTreeMap::new();
    for package in data.packages {
        let dir = package
            .manifest_path
            .parent()
            .unwrap()
            .strip_prefix(&data.workspace_root)
            .expect("package outside workspace");
        assert!(
            packages.insert(package.name, dir.to_owned()).is_none(),
            "ambiguous package name"
        );
    }
    Workspace {
        root: data.workspace_root,
        packages,
    }
});

fn markdown(source: &str) -> Parser<'_> {
    Parser::new_ext(source, Options::ENABLE_TABLES)
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("read {}", path.display()))
}

fn files_below(dir: &Path, extension: &str, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("list {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            files_below(&path, extension, files)?;
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        {
            files.push(path);
        }
    }
    Ok(())
}

#[test]
fn manuals_and_layers_match_workspace() -> Result<()> {
    let repo = &WORKSPACE;
    let mut manuals = Vec::new();
    files_below(&repo.root.join("docs/modules"), "md", &mut manuals)?;
    let manuals: BTreeSet<_> = manuals.into_iter().collect();
    let expected: BTreeSet<_> = repo
        .packages
        .keys()
        .map(|name| repo.root.join(format!("docs/modules/{name}.md")))
        .collect();
    if let Some(path) = manuals.symmetric_difference(&expected).next() {
        let problem = if expected.contains(path) {
            "missing"
        } else {
            "unexpected"
        };
        anyhow::bail!("{problem} manual: {}", path.display());
    }
    for path in manuals {
        let name = path.file_stem().unwrap().to_str().unwrap();
        let source = read(&path)?;
        catalog::manual(name, &repo.packages[name], &source)
            .with_context(|| path.display().to_string())?;
    }
    catalog::check(repo)
}

#[test]
fn local_links_and_source_references_resolve() -> Result<()> {
    let repo = &WORKSPACE;
    let mut documents = vec![repo.root.join("README.md"), repo.root.join("AGENTS.md")];
    files_below(&repo.root.join("docs"), "md", &mut documents)?;
    documents.sort();
    let mut errors = Vec::new();
    for path in documents {
        let document = path.strip_prefix(&repo.root)?;
        let source = read(&path)?;
        errors.extend(references::check(repo, document, &source));
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}
