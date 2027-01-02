use super::{Workspace, markdown};
use anyhow::{Context, Result, bail, ensure};
use pulldown_cmark::{CodeBlockKind, Event, Tag, TagEnd};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

// Path::exists() alone accepts the wrong case on Windows. Walk actual directory
// entries, and never follow a parent reference beyond the checkout.
fn resolve(root: &Path, base: &Path, target: &str, allow_glob: bool) -> Result<PathBuf> {
    ensure!(
        !target.contains(['\\', ':']) && !target.starts_with('/'),
        "expected relative path: {target}"
    );
    let mut path = base.to_owned();
    let mut is_dir = true;
    for name in target.split('/') {
        ensure!(is_dir, "expected directory in {target}: {}", path.display());
        match name {
            "" | "." => continue,
            ".." => {
                ensure!(path.pop(), "path leaves workspace: {target}");
                continue;
            }
            _ => {}
        }
        let parent = root.join(&path);
        let pattern = name.split_once('*').filter(|_| allow_glob);
        let mut found = false;
        for entry in fs::read_dir(&parent).with_context(|| format!("list {}", parent.display()))? {
            let entry = entry?;
            let filename = entry.file_name();
            let matches = match pattern {
                Some((prefix, suffix)) => filename
                    .to_str()
                    .is_some_and(|s| s.starts_with(prefix) && s.ends_with(suffix)),
                None => filename == name,
            };
            if matches {
                let kind = entry.file_type()?;
                ensure!(!kind.is_symlink(), "symlink in {target}");
                is_dir = kind.is_dir();
                path.push(filename);
                found = true;
                break;
            }
        }
        if !found {
            bail!(
                "missing or incorrectly capitalized path: {target} (at {})",
                path.join(name).display()
            );
        }
    }
    Ok(path)
}

// Match the local manual's heading convention, including inline code, CJK
// and repeated headings. Never use a line inside a fenced example as a title.
fn anchors(source: &str) -> BTreeSet<String> {
    let mut result = BTreeSet::new();
    let mut title = None;
    for event in markdown(source) {
        match event {
            Event::Start(Tag::Heading { .. }) => title = Some(String::new()),
            Event::Text(text) | Event::Code(text) => {
                if let Some(title) = &mut title {
                    title.push_str(&text);
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                let slug: String = title
                    .take()
                    .unwrap()
                    .trim()
                    .to_lowercase()
                    .chars()
                    .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' '))
                    .map(|c| if c == ' ' { '-' } else { c })
                    .collect();
                if !result.insert(slug.clone()) {
                    let mut n = 1;
                    while !result.insert(format!("{slug}-{n}")) {
                        n += 1;
                    }
                }
            }
            _ => {}
        }
    }
    result
}

fn link(root: &Path, document: &Path, source: &str, url: &str) -> Result<()> {
    let (path, fragment) = url.split_once('#').unwrap_or((url, ""));
    let target = path.split('?').next().unwrap();
    if target.starts_with("//")
        || target.contains("://")
        || target.starts_with("mailto:")
        || target.starts_with("data:")
    {
        return Ok(());
    }
    let path = if target.is_empty() {
        document.to_owned()
    } else {
        let decoded = urlencoding::decode(target)
            .with_context(|| format!("invalid URL encoding: {target}"))?;
        resolve(root, document.parent().unwrap(), &decoded, false)?
    };
    if !fragment.is_empty() && path.extension().is_some_and(|e| e == "md") {
        let contents;
        let page = if path == document {
            source
        } else {
            contents = super::read(&root.join(path))?;
            &contents
        };
        let id = urlencoding::decode(fragment)?;
        ensure!(
            anchors(page).contains(id.as_ref()),
            "missing heading: {url}"
        );
    }
    Ok(())
}

// Limit interpretation to literal root commands. Never execute the Markdown.
fn command(repo: &Workspace, line: &str) -> Result<()> {
    let mut words = line.split_whitespace();
    match words.next() {
        Some("cargo") => {
            let mut args = words.take_while(|w| *w != "--");
            while let Some(arg) = args.next() {
                let name = match arg {
                    "-p" | "--package" => Some(args.next().context("missing Cargo package")?),
                    _ => arg.strip_prefix("--package="),
                };
                if let Some(name) = name
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                {
                    ensure!(
                        repo.packages.contains_key(name),
                        "unknown package in command: {name}"
                    );
                }
            }
        }
        Some("pwsh") => {
            if let Some(file) = words
                .skip_while(|w| *w != "-File")
                .nth(1)
                .map(|s| s.trim_matches(['"', '\'']))
                && (file.starts_with("scripts/") || file.starts_with("games/"))
            {
                resolve(&repo.root, Path::new(""), file, false)?;
            }
        }
        _ => {}
    }
    Ok(())
}

// Only unambiguous current source paths count. Do not guess where a bare
// filename lives, or confuse a Cargo feature, generated output or command with a file.
fn source_path(repo: &Workspace, package: Option<&Path>, code: &str) -> Result<()> {
    let Some((prefix, tail)) = code.split_once('/') else {
        return Ok(());
    };
    if !code
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_-./*".contains(&b))
        || code.contains("*/")
        || code.contains("**")
    {
        return Ok(());
    }
    let root = Path::new("");
    let (base, path) = match prefix.to_ascii_lowercase().as_str() {
        "crates" | "apps" | "scenes" | "games" | "shaders" | "docs" | "scripts" | ".github" => {
            (root, code)
        }
        "assets" if code.ends_with(".json") => (root, code),
        "src" | "tests" if !tail.is_empty() => {
            let Some(dir) = package else { return Ok(()) };
            (dir, code)
        }
        _ if tail.starts_with("src/") || tail == "build.rs" => {
            let dir = repo
                .packages
                .get(prefix)
                .with_context(|| format!("unknown package in {code}"))?;
            (dir.as_path(), tail)
        }
        _ => return Ok(()),
    };
    resolve(&repo.root, base, path, true)?;
    Ok(())
}

fn source_tree(
    root: &Path,
    package: &Path,
    block: &str,
    location: impl Fn(usize) -> String,
) -> Result<()> {
    let mut lines = block.lines();
    let Some(header) = lines.next() else {
        return Ok(());
    };
    if !block.contains("── ") {
        return Ok(());
    }
    let dir = resolve(root, Path::new(""), header, false).with_context(|| location(1))?;
    ensure!(
        dir.starts_with(package) && root.join(&dir).is_dir(),
        "{}: source tree {header} must start in {}",
        location(1),
        package.display()
    );
    let mut stack = vec![dir];
    for (row, line) in lines.enumerate() {
        if !line.trim().is_empty() {
            tree_entry(root, &mut stack, line).with_context(|| location(row + 2))?;
        }
    }
    Ok(())
}

fn tree_entry(root: &Path, stack: &mut Vec<PathBuf>, line: &str) -> Result<()> {
    let (prefix, names) = line
        .split_once("── ")
        .with_context(|| format!("malformed source tree: {line}"))?;
    let indent = prefix
        .strip_suffix(['├', '└'])
        .context("missing tree branch")?
        .chars()
        .count();
    let depth = indent / 4;
    ensure!(
        indent.is_multiple_of(4) && depth < stack.len(),
        "invalid source tree indentation: {line}"
    );
    stack.truncate(depth + 1);
    let mut child = None;
    for entry in names.split('#').next().unwrap().split(" & ") {
        let name = entry
            .split_whitespace()
            .next()
            .context("empty source tree entry")?;
        let path = resolve(root, &stack[depth], name, true)?;
        // Rust submodules under foo.rs live in the sibling foo/ directory.
        child = Some(if name.ends_with(".rs") {
            path.with_extension("")
        } else {
            path
        });
    }
    stack.push(child.context("missing source tree entry")?);
    Ok(())
}

pub(super) fn check(repo: &Workspace, document: &Path, source: &str) -> Vec<String> {
    let package = document
        .file_stem()
        .filter(|_| document.starts_with("docs/modules"))
        .and_then(|name| name.to_str())
        .and_then(|name| repo.packages.get(name))
        .map(PathBuf::as_path);
    // The audit explicitly records retired paths. Its Markdown links remain live.
    let history = if document == Path::new("docs/architecture-audit.md") {
        source.find("## 历史审计记录").unwrap_or(source.len())
    } else {
        source.len()
    };
    let mut errors = Vec::new();
    let mut events = markdown(source).into_offset_iter();
    while let Some((event, range)) = events.next() {
        let location = |offset: usize| {
            let line = source[..range.start]
                .bytes()
                .filter(|&b| b == b'\n')
                .count()
                + 1
                + offset;
            format!("{}:{line}", document.display())
        };
        let result = match event {
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                link(&repo.root, document, source, &dest_url).with_context(|| location(0))
            }
            Event::Code(code) if range.start < history => command(repo, &code)
                .and_then(|()| source_path(repo, package, &code))
                .with_context(|| location(0)),
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(kind)))
                if matches!(
                    kind.as_ref(),
                    "text" | "powershell" | "pwsh" | "sh" | "bash"
                ) =>
            {
                let mut block = String::new();
                for (event, _) in events
                    .by_ref()
                    .take_while(|(e, _)| *e != Event::End(TagEnd::CodeBlock))
                {
                    if let Event::Text(text) = event {
                        block.push_str(&text);
                    }
                }
                if kind.as_ref() == "text" {
                    let Some(package) = package else { continue };
                    source_tree(&repo.root, package, &block, location)
                } else {
                    block.lines().enumerate().try_for_each(|(i, line)| {
                        command(repo, line).with_context(|| location(i + 1))
                    })
                }
            }
            _ => continue,
        };
        if let Err(error) = result {
            errors.push(format!("{error:#}"));
        }
    }
    errors
}

#[test]
fn markdown_checks_local_links_images_and_case_but_skips_examples() {
    let repo = &super::WORKSPACE;
    let doc = Path::new("docs/README.md");
    let good = r#"# Heading
## 单元 `Test_Name`
## 单元 `Test_Name`
[duplicate](#单元-test_name-1) [encoded](#%E5%8D%95%E5%85%83-test_name) [cross](modules/engine-mover.md#项目移动策略)
[`cargo`][manifest] [docs](./modules/) [fragment](#heading) [remote](https://example.org)

[manifest]: ../Cargo%2Etoml?raw=1#workspace "manifest"

`[dummy](missing.md)`

```rust
[dummy](missing.md)
cargo test -p this-is-not-a-shell-command
```

```powershell
cargo test --locked -p engine-world --lib -- -p not-a-package
pwsh -NoProfile -File scripts/check.ps1 -Suite Contracts
```"#;
    assert!(check(repo, doc, good).is_empty());
    for bad in [
        "# Actual\n\n[x](#retired)",
        "```text\n# example\n```\n[x](#example)",
        "[x](modules/engine-sim.md?plain=1#missing-title)",
        "`cargo test -p missing-library --lib`",
        "```powershell\npwsh -NoProfile -File scripts/missing.ps1\n```",
        "[x](../cargo.toml)",
        "[x](Modules/engine-ui.md)",
        "[x](README.md/)",
        "![x](missing.png)",
        "[x](../../outside.md)",
        "`shaders/missing.slang`",
        "`games/missing/game.json`",
    ] {
        assert_eq!(check(repo, doc, bad).len(), 1, "missed {bad}");
    }
}

#[test]
fn source_tree_checks_rust_module_nesting_and_all_siblings() {
    let repo = &super::WORKSPACE;
    let doc = Path::new("docs/modules/engine-runtime.md");
    let tree = "```text\ncrates/engine-runtime/tests/\n└── documentation.rs\n    └── catalog.rs & references.rs\n```";
    assert!(check(repo, doc, tree).is_empty());
    let errors = check(repo, doc, &tree.replace("references.rs", "missing.rs"));
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("engine-runtime.md:4:") && errors[0].contains("missing.rs"));
    assert_eq!(check(repo, doc, &tree.replace("    └", "└")).len(), 1);
}
