use super::{Workspace, files_below, markdown, read};
use anyhow::{Context, Result, ensure};
use pulldown_cmark::{Event, HeadingLevel, Tag, TagEnd};
use std::collections::BTreeMap;
use std::path::Path;

type Layers = BTreeMap<String, u8>;

fn plain_text<'a>(events: &mut impl Iterator<Item = Event<'a>>, end: TagEnd) -> String {
    events
        .by_ref()
        .take_while(|event| *event != Event::End(end))
        .filter_map(|event| match event {
            Event::Text(text) | Event::Code(text) => Some(text.into_string()),
            _ => None,
        })
        .collect()
}

pub(super) fn manual(name: &str, directory: &Path, source: &str) -> Result<()> {
    let mut events = markdown(source);
    events
        .find(|e| {
            matches!(
                e,
                Event::Start(Tag::Heading {
                    level: HeadingLevel::H1,
                    ..
                })
            )
        })
        .context("missing level-one heading")?;
    let title = plain_text(&mut events, TagEnd::Heading(HeadingLevel::H1));
    ensure!(
        title.split_whitespace().next() == Some(name),
        "first heading must identify {name}"
    );
    let (mut found_layer, mut found_path) = (false, false);
    let mut path_field = false;
    while let Some(event) = events.next() {
        match event {
            Event::Start(Tag::Heading { .. }) => break,
            Event::Text(text) => {
                if text.as_ref() == "Crate 路径" {
                    path_field = true;
                }
                for marker in ["Layer ", "第 "] {
                    if let Some((_, suffix)) = text.split_once(marker)
                        && suffix.starts_with(|c: char| c.is_ascii_digit())
                        && let Some(number) = layer(&format!("{marker}{suffix}"))?
                    {
                        ensure!(
                            Some(number) == super::layers::layer(name),
                            "wrong layer for {name}: {number}"
                        );
                        found_layer = true;
                    }
                }
            }
            Event::Start(Tag::Link { dest_url, .. }) if path_field => {
                let path = plain_text(&mut events, TagEnd::Link);
                let package = directory.to_string_lossy().replace('\\', "/");
                ensure!(
                    path == package && dest_url.as_ref() == format!("../../{package}/Cargo.toml"),
                    "wrong package link for {name}: {path} -> {dest_url}"
                );
                found_path = true;
                path_field = false;
            }
            Event::SoftBreak | Event::HardBreak | Event::End(TagEnd::Item) => path_field = false,
            _ => {}
        }
    }
    ensure!(
        found_layer && found_path,
        "{name} needs an explicit layer and a link to its package manifest"
    );
    Ok(())
}

// "Layer 2A", "Layer 2B" and "第 2 层" all describe the same top-level layer.
fn layer(label: &str) -> Result<Option<u8>> {
    let Some(suffix) = label
        .strip_prefix("Layer ")
        .or_else(|| label.strip_prefix("第 ").filter(|s| s.contains(" 层")))
    else {
        return Ok(None);
    };
    let number = suffix.split(|c: char| !c.is_ascii_digit()).next().unwrap();
    Ok(Some(
        number
            .parse()
            .with_context(|| format!("invalid layer {label}"))?,
    ))
}

fn count(label: &str) -> Result<usize> {
    let (_, amount) = label
        .rsplit_once(['(', '（'])
        .with_context(|| format!("missing package count in {label}"))?;
    Ok(amount
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()?)
}

fn add(layers: &mut Layers, number: u8, name: &str) -> Result<()> {
    ensure!(
        layers.insert(name.to_owned(), number).is_none(),
        "duplicate package {name}"
    );
    Ok(())
}

fn add_group<'a>(
    layers: &mut Layers,
    number: u8,
    expected: usize,
    names: impl Iterator<Item = &'a str>,
) -> Result<()> {
    let before = layers.len();
    for name in names {
        add(layers, number, name.trim())?;
    }
    let actual = layers.len() - before;
    ensure!(
        actual == expected,
        "layer {number} declares {expected} packages but lists {actual}"
    );
    Ok(())
}

// The root overview and the architecture table use different count columns.
// Only read package names from their designated cell, never the description.
fn tables(source: &str) -> Result<Layers> {
    let mut layers = Layers::new();
    let mut events = markdown(source);
    let mut section = None;
    let mut counts = BTreeMap::new();
    while let Some(event) = events.next() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                let label = plain_text(&mut events, TagEnd::Heading(level));
                section = layer(&label)?;
                if let Some(number) = section
                    && label.contains("Crate")
                {
                    counts.insert(number, count(&label)?);
                }
            }
            Event::Start(Tag::TableRow) => {
                let mut cells = Vec::<String>::new();
                let mut link = None;
                for event in events
                    .by_ref()
                    .take_while(|e| *e != Event::End(TagEnd::TableRow))
                {
                    match event {
                        Event::Start(Tag::TableCell) => cells.push(String::new()),
                        Event::Start(Tag::Link { dest_url, .. }) if cells.len() == 1 => {
                            link = Some(dest_url)
                        }
                        Event::Text(text) | Event::Code(text) => {
                            cells.last_mut().unwrap().push_str(&text)
                        }
                        _ => {}
                    }
                }
                let Some(label) = cells.first() else { continue };
                if let Some(number) = layer(label)? {
                    let (expected, names) = if label.contains(['(', '（']) {
                        (count(label)?, cells.get(1))
                    } else {
                        (
                            cells.get(1).context("missing count")?.parse()?,
                            cells.get(2),
                        )
                    };
                    add_group(
                        &mut layers,
                        number,
                        expected,
                        names.context("missing package list")?.split([',', '·']),
                    )?;
                } else if let Some(dest) = link
                    && let Some(file) = dest.strip_prefix("modules/")
                {
                    let name = file
                        .strip_suffix(".md")
                        .context("manual needs .md suffix")?;
                    ensure!(
                        label == dest.as_ref() || label.split('（').next() == Some(name),
                        "manual label {label} disagrees with {dest}"
                    );
                    add(
                        &mut layers,
                        section.context("manual outside a layer heading")?,
                        name,
                    )?;
                }
            }
            _ => {}
        }
    }
    for (number, expected) in counts {
        let actual = layers.values().filter(|&&value| value == number).count();
        ensure!(
            expected == actual,
            "layer {number} declares {expected} manuals but links {actual}"
        );
    }
    Ok(layers)
}

fn diagram(source: &str) -> Result<Layers> {
    let mut layers = Layers::new();
    for line in source.lines() {
        let Some((_, node)) = line.split_once("[\"Layer ") else {
            continue;
        };
        let (heading, list) = node
            .split_once("<br/>")
            .context("layer node is missing its package list")?;
        let number = layer(&format!("Layer {heading}"))?.unwrap();
        let names = list
            .trim_end_matches("\"]")
            .split("<br/>")
            .flat_map(|row| row.split('·'))
            .filter_map(|name| name.split_whitespace().next());
        add_group(&mut layers, number, count(heading)?, names)?;
    }
    Ok(layers)
}

pub(super) fn check(repo: &Workspace) -> Result<()> {
    let index = read(&repo.root.join("docs/README.md"))?;
    let mut shaders = Vec::new();
    files_below(&repo.root.join("shaders"), "slang", &mut shaders)?;
    let summary = plain_text(&mut markdown(&index), TagEnd::Paragraph);
    for (label, actual) in [
        ("个 Crate", repo.packages.len()),
        ("个 Slang 源文件", shaders.len()),
    ] {
        let (before, _) = summary
            .split_once(label)
            .with_context(|| format!("missing {label} count in docs/README.md"))?;
        let declared = before
            .trim_end()
            .rsplit(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap()
            .parse::<usize>()?;
        ensure!(
            declared == actual,
            "docs/README.md: found {actual} {label}, index says {declared}"
        );
    }
    let layers = tables(&index).context("docs/README.md")?;
    for name in repo.packages.keys() {
        let number =
            super::layers::layer(name).with_context(|| format!("unclassified package: {name}"))?;
        ensure!(
            layers.get(name) == Some(&number),
            "docs/README.md: {name} must appear in layer {number}"
        );
    }
    ensure!(
        layers.len() == repo.packages.len(),
        "docs/README.md includes non-workspace packages"
    );
    for name in ["README.md", "docs/architecture.md", "docs/module-review.md"] {
        let source = read(&repo.root.join(name))?;
        let listed = tables(&source).context(name)?;
        assert_eq!(
            listed, layers,
            "layer assignments in {name} vs docs/README.md"
        );
        if name == "docs/architecture.md" {
            assert_eq!(
                diagram(&source)?,
                layers,
                "Mermaid diagram vs docs/README.md"
            );
        }
    }
    Ok(())
}

#[test]
fn duplicate_mislabeled_and_miscounted_entries_are_rejected() {
    let header = "### Layer 2（2 Crates）\n\n| Manual | Notes |\n| --- | --- |\n";
    let row = "| [a](modules/a.md) | `b` |\n";
    let source = format!("{header}{row}| [b](modules/b.md) | `a` |\n");
    assert_eq!(tables(&source).unwrap()["b"], 2);
    assert!(tables(&format!("{header}{row}{row}")).is_err());
    assert!(tables(&source.replace("[b]", "[c]")).is_err());
    assert!(tables(&source.replace("2 Crates", "1 Crate")).is_err());
}

#[test]
fn a_real_but_unrelated_package_path_or_layer_is_rejected() {
    let intro = "# `engine-runtime`\n\n- **所属层级**：Layer 4B\n- **Crate 路径** [`crates/engine-runtime`](../../crates/engine-runtime/Cargo.toml)\n";
    let check = |source: &str| manual("engine-runtime", Path::new("crates/engine-runtime"), source);
    check(intro).unwrap();
    assert!(check(&intro.replace("Layer 4B", "Layer 3")).is_err());
    assert!(check(&intro.replace("`crates/engine-runtime`", "`crates/engine-ui`")).is_err());
    assert!(check(&intro.replace("engine-runtime/Cargo.toml", "engine-ui/Cargo.toml")).is_err());
    assert!(
        check(&intro.replace(
            "[`crates/engine-runtime`](../../crates/engine-runtime/Cargo.toml)",
            "`crates/engine-runtime`"
        ))
        .is_err()
    );
}
