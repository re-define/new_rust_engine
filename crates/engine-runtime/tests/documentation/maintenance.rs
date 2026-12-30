//! Check the information a maintainer must be able to locate. Use parsed
//! Markdown so a fenced example cannot supply a missing heading or source link.
use super::{WORKSPACE, markdown, read};
use anyhow::{Context, Result, ensure};
use pulldown_cmark::{Event, HeadingLevel, Tag, TagEnd};
use std::path::Path;

const SECTIONS: [&str; 4] = ["职责与边界", "数据流与生命周期", "修改与扩展", "验证与排障"];

fn is_command(s: &str) -> bool {
    s.lines().map(str::trim).any(|line| {
        [
            "cargo test ",
            "cargo run ",
            "cargo build ",
            "cargo clippy ",
            "pwsh -NoProfile -File ",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
    })
}

fn check(directory: &Path, source: &str) -> Result<()> {
    let prefix = format!("../../{}/", directory.to_string_lossy().replace('\\', "/"));
    let mut sections = 0;
    let mut heading = None;
    let mut title = String::new();
    let mut body = [false; SECTIONS.len()];
    let (mut path, mut layer, mut implementation, mut command) = (false, false, false, false);
    for event in markdown(source) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                title.clear();
                heading = Some(level);
            }
            Event::End(TagEnd::Heading(level)) => {
                heading = None;
                if level == HeadingLevel::H2 {
                    ensure!(
                        SECTIONS.get(sections).copied() == Some(title.trim()),
                        "section {} should be {:?}, found {title:?}",
                        sections + 1,
                        SECTIONS.get(sections)
                    );
                    sections += 1;
                }
            }
            Event::Start(Tag::Link { dest_url, .. }) if sections == 0 => {
                if let Some(file) = dest_url.strip_prefix(&prefix) {
                    implementation |= file.ends_with(".rs")
                        && !file.contains("../")
                        && (file == "build.rs"
                            || file.starts_with("src/")
                            || file.starts_with("tests/"));
                }
            }
            Event::Text(text) | Event::Code(text) => {
                if heading.is_some() {
                    title.push_str(&text);
                } else if sections == 0 {
                    path |= text.as_ref() == "Crate 路径";
                    layer |= text.as_ref() == "所属层级";
                } else {
                    body[sections - 1] |= !text.trim().is_empty();
                    command |= sections == SECTIONS.len() && is_command(&text);
                }
            }
            _ => {}
        }
    }
    ensure!(
        path && layer && implementation,
        "missing layer, package path or local implementation link"
    );
    for (section, has_body) in SECTIONS.iter().zip(body) {
        ensure!(has_body, "missing or empty section {section}");
    }
    ensure!(
        command,
        "include a runnable check in the verification section"
    );
    Ok(())
}

#[test]
fn module_manuals_follow_maintenance_guide() -> Result<()> {
    let repo = &WORKSPACE;
    let guide = read(&repo.root.join("docs/writing-guide.md"))?;
    for section in SECTIONS {
        ensure!(
            guide.lines().any(|s| s == format!("### {section}")),
            "missing guidance for {section}"
        );
    }
    for (name, directory) in &repo.packages {
        let path = repo.root.join("docs/modules").join(format!("{name}.md"));
        check(directory, &read(&path)?).with_context(|| path.display().to_string())?;
    }
    Ok(())
}

#[test]
fn examples_and_foreign_links_cannot_stand_in_for_a_manual() {
    let valid = "# `engine-world`\n\n- **所属层级** Layer 1\n- **Crate 路径** `crates/engine-world`\n- [入口](../../crates/engine-world/src/lib.rs)\n\n## 职责与边界\n实体\n## 数据流与生命周期\n整页卸载\n## 修改与扩展\n新增组件\n## 验证与排障\n`cargo test -p engine-world`\n";
    let validate = |s: &str| check(Path::new("crates/engine-world"), s);
    validate(valid).unwrap();
    for bad in [
        valid.replace("engine-world/src", "engine-sim/src"),
        valid.replace("整页卸载", ""),
        valid.replace("## 修改与扩展", "```text\n## 修改与扩展\n```"),
        valid.replace("## 修改与扩展", "## 验证与排障"),
        valid.replace("cargo test -p engine-world", "see tests"),
    ] {
        assert!(validate(&bad).is_err(), "{bad}");
    }
}
