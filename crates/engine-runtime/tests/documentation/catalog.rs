//! The catalog is a projection of Cargo packages, layer policy and manual titles.
//! Checks never write files. A mismatch prints the complete replacement section.
use super::{Workspace, layers, markdown, read};
use anyhow::{Context, Result, ensure};
use pulldown_cmark::{Event, Tag};
use std::fmt::Write;
use std::path::Path;

const HEADING: &str = "## 六层模块目录";

fn manual<'a>(name: &str, directory: &Path, source: &'a str) -> Result<&'a str> {
    let mut lines = source.lines().filter(|line| !line.is_empty());
    let title = lines
        .next()
        .and_then(|s| s.strip_prefix(&format!("# `{name}` — ")))
        .filter(|s| !s.trim().is_empty() && !s.contains('|'))
        .with_context(|| format!("expected '# `{name}` — <summary>'"))?;
    let path = directory.to_string_lossy().replace('\\', "/");
    let link = format!("[`{path}`](../../{path}/Cargo.toml)");
    ensure!(
        lines
            .next()
            .and_then(|s| s.strip_prefix("- **Crate 路径**"))
            .map(str::trim)
            == Some(&link),
        "expected manifest link {link}"
    );
    Ok(title)
}

fn render(repo: &Workspace) -> Result<String> {
    let mut rows = Vec::new();
    for (name, dir) in &repo.packages {
        let layer = layers::layer(name).with_context(|| format!("unclassified package: {name}"))?;
        let path = repo.root.join(format!("docs/modules/{name}.md"));
        let source = read(&path)?;
        let summary = manual(name, dir, &source).with_context(|| path.display().to_string())?;
        rows.push((layer, name, summary.to_owned()));
    }
    rows.sort_unstable();
    let mut result = format!("{HEADING}\n\n| 层级 | 模块手册 | 职责 |\n| --- | --- | --- |\n");
    for (layer, name, summary) in rows {
        writeln!(
            result,
            "| {layer} | [`{name}`](modules/{name}.md) | {summary} |"
        )?;
    }
    Ok(result)
}

fn matches_index(index: &str, expected: &str) -> bool {
    // Only a real heading may start the catalog, never a fenced example.
    let Some(offset) = index.find(HEADING) else {
        return false;
    };
    index[offset..].lines().eq(expected.lines())
        && markdown(index).into_offset_iter().any(|(event, range)| {
            range.start == offset && matches!(event, Event::Start(Tag::Heading { .. }))
        })
}

pub(super) fn check(repo: &Workspace) -> Result<()> {
    let expected = render(repo)?;
    let index = read(&repo.root.join("docs/README.md"))?;
    ensure!(
        matches_index(&index, &expected),
        "docs/README.md: replace the final section with:\n\n{expected}"
    );
    Ok(())
}

#[test]
fn catalog_rejects_missing_duplicate_mislabeled_and_misplaced_entries() {
    let expected = render(&super::WORKSPACE).unwrap();
    assert!(matches_index(&expected.replace('\n', "\r\n"), &expected));
    let row = expected.lines().find(|s| s.contains("(modules/")).unwrap();
    for bad in [
        expected.replace(row, ""),
        expected.replace(row, &format!("{row}\n{row}")),
        expected.replace("[`", "[`wrong-"),
        expected.replace("(modules/", "(other/"),
        expected.replace("| 0 |", "| 2 |"),
        format!("[引导](modules/a.md)\n\n```text\n{expected}"),
    ] {
        assert!(!matches_index(&bad, &expected));
    }
}

#[test]
fn a_real_but_unrelated_manual_or_package_link_is_rejected() {
    let intro = "# `engine-runtime` — 运行时\n\n- **Crate 路径** [`crates/engine-runtime`](../../crates/engine-runtime/Cargo.toml)\n";
    fn check(source: &str) -> Result<&str> {
        manual("engine-runtime", Path::new("crates/engine-runtime"), source)
    }
    assert_eq!(check(intro).unwrap(), "运行时");
    for bad in [
        intro.replace("`engine-runtime`", "`engine-ui`"),
        intro.replace("`crates/engine-runtime`", "`crates/engine-ui`"),
        intro.replace("engine-runtime/Cargo.toml", "engine-ui/Cargo.toml"),
        intro.replace(
            "[`crates/engine-runtime`](../../crates/engine-runtime/Cargo.toml)",
            "`crates/engine-runtime`",
        ),
    ] {
        assert!(check(&bad).is_err(), "{bad}");
    }
}
