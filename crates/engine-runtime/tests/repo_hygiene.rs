//! Mechanical repository hygiene contracts enforced in `-Suite Contracts`, `-Suite Workspace`,
//! `-Suite All`, and `.githooks/pre-push`. Rules checked here replace manual prose reminders
//! that previously lived in `AGENTS.md`.

#[path = "repo_hygiene/lexer.rs"]
mod lexer;
#[path = "module_boundaries/metadata.rs"]
mod metadata;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

const MAX_PROD_RS_LINES: usize = 700;
const MAX_TEST_RS_LINES: usize = 800;

const ALLOWED_ENV_VARS: &[&str] = &[
    // Cargo / build toolchain
    "CARGO",
    "CARGO_CFG_TARGET_ENV",
    "CARGO_CFG_TARGET_FEATURE",
    "CARGO_MANIFEST_DIR",
    "NUM_JOBS",
    "OUT_DIR",
    "TARGET",
    // External compiler / SDK / platform directories
    "LOCALAPPDATA",
    "NGX_RUNTIME_DIR",
    "NGX_SDK_ROOT",
    "SLANGC",
    "VULKAN_SDK",
];

const ALLOWED_SHADER_DIRS: &[&str] = &[
    "core",
    "denoise",
    "effects",
    "geometry",
    "lighting",
    "lighting/direct",
    "lighting/gi",
    "lighting/radiance",
    "lighting/world_cache",
    "material",
    "post",
    "raytracing",
    "sampling",
    "shadow",
    "tests",
];

/// Consolidated low-level RHI / render-core unit test files that intentionally create a
/// `VulkanDevice` during `cargo test --workspace`. Do not add new un-ignored device startups;
/// merge into these consolidated suites or place end-to-end GPU tests in `engine-gpu-tests`.
const ALLOWED_UNIGNORED_VULKAN_TEST_FILES: &[&str] = &[
    "crates/engine-render-core/src/geometry_streaming/tests.rs",
    "crates/engine-render-core/src/gpu_scene/pools/tests.rs",
    "crates/engine-render-core/src/ray_scene/khr_blas/tests.rs",
    "crates/engine-render-core/src/virtual_texture/tests.rs",
    "crates/engine-rhi-vulkan/src/batch_pool.rs",
    "crates/engine-rhi-vulkan/src/mega/tests.rs",
    "crates/engine-rhi-vulkan/src/memory/tests.rs",
    "crates/engine-rhi-vulkan/src/pipelines.rs",
    "crates/engine-rhi-vulkan/src/rhi_thread/tests.rs",
];

static WORKSPACE_ROOT: LazyLock<PathBuf> = LazyLock::new(|| {
    #[derive(Deserialize)]
    struct Meta {
        workspace_root: PathBuf,
    }
    metadata::read::<Meta>().workspace_root
});

fn rel_slash(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .expect("path inside workspace")
        .to_string_lossy()
        .replace('\\', "/")
}

fn walk_ext(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            walk_ext(&path, ext, out)?;
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        {
            out.push(path);
        }
    }
    Ok(())
}

// All hygiene tests in this process inspect one deterministic source snapshot.
struct Source {
    rel: String,
    lines: usize,
    facts: lexer::Facts,
}

fn rust_sources() -> Result<&'static [Source]> {
    static SOURCES: LazyLock<Result<Vec<Source>>> = LazyLock::new(|| {
        let root = &*WORKSPACE_ROOT;
        let mut files = Vec::new();
        for top in ["crates", "apps", "scenes", "games"] {
            walk_ext(&root.join(top), "rs", &mut files)?;
        }
        files.sort();
        files
            .into_iter()
            .map(|path| {
                let rel = rel_slash(root, &path);
                let text = fs::read_to_string(&path)
                    .with_context(|| format!("read {}", path.display()))?;
                let facts = lexer::scan(&text, is_test_file(&rel))
                    .with_context(|| format!("scan {rel}"))?;
                Ok(Source {
                    rel,
                    lines: text.lines().count(),
                    facts,
                })
            })
            .collect()
    });
    SOURCES
        .as_ref()
        .map(Vec::as_slice)
        .map_err(|e| anyhow::anyhow!("{e:#}"))
}

fn check_rust_sources(check: impl Fn(&Source, &mut Vec<String>)) -> Result<()> {
    let mut errors = Vec::new();
    for source in rust_sources()? {
        check(source, &mut errors);
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

fn is_test_file(rel: &str) -> bool {
    rel.ends_with("/tests.rs") || rel.contains("/tests/") || rel.ends_with("_tests.rs")
}

fn check_allow_source(facts: &lexer::Facts, rel: &str, errors: &mut Vec<String>) {
    for line in &facts.allow {
        errors.push(format!(
            "{rel}:{line}: forbidden `#[allow]` — fix the lint or remove the unused code"
        ));
    }
}

fn check_env_source(facts: &lexer::Facts, rel: &str, errors: &mut Vec<String>) {
    for (line, var) in &facts.env {
        match var {
            Some(name) if ALLOWED_ENV_VARS.contains(&name.as_str()) => {}
            Some(name) => errors.push(format!(
                "{rel}:{line}: disallowed env var `{name}` — select behavior via capabilities, RenderConfig, or CLI flags"
            )),
            None => errors.push(format!(
                "{rel}:{line}: dynamic env::var/env! lookup is disallowed — only allowlisted toolchain/SDK literals are permitted"
            )),
        }
    }
}

fn check_isolation(facts: &lexer::Facts, rel: &str, errors: &mut Vec<String>) {
    if rel.starts_with("crates/engine-gpu-tests/tests/") {
        for test in &facts.tests {
            if test.ignore.is_none() {
                errors.push(format!(
                    "{rel}:{}: test `{}` requires unconditional `#[ignore]` for serial GPU execution",
                    test.line, test.name
                ));
            }
        }
        return;
    }
    let optics = rel == "crates/engine-render-core/src/optics_tests.rs";
    let optical_test = facts
        .tests
        .iter()
        .position(|t| t.name == "optical_shader_contracts");
    let optical_ignore = optical_test.and_then(|i| facts.tests[i].ignore);
    if optics && optical_ignore.is_none() {
        errors.push(format!(
            "{rel}: optical_shader_contracts requires `#[ignore]`"
        ));
    }
    for (i, line) in facts.ignore.iter().enumerate() {
        if !optics || Some(i) != optical_ignore {
            errors.push(format!(
                "{rel}:{line}: unexpected `#[ignore]` outside the serial GPU gates"
            ));
        }
    }
    if !ALLOWED_UNIGNORED_VULKAN_TEST_FILES.contains(&rel) {
        for &(line, owner) in &facts.vulkan {
            if !optics || owner != optical_test {
                errors.push(format!("{rel}:{line}: merge new test device startups into an existing device suite or engine-gpu-tests"));
            }
        }
    }
}

#[test]
fn no_forbidden_allow_attributes() -> Result<()> {
    check_rust_sources(|s, errors| check_allow_source(&s.facts, &s.rel, errors))
}

#[test]
fn env_vars_restricted_to_toolchain_allowlist() -> Result<()> {
    check_rust_sources(|s, errors| check_env_source(&s.facts, &s.rel, errors))
}

#[test]
fn shader_directory_layout_and_no_orphans() -> Result<()> {
    let root = &*WORKSPACE_ROOT;
    let shaders_root = root.join("shaders");
    let mut shaders = Vec::new();
    walk_ext(&shaders_root, "slang", &mut shaders)?;
    shaders.sort();

    let mut errors = Vec::new();
    let allowed: BTreeSet<&str> = ALLOWED_SHADER_DIRS.iter().copied().collect();
    for path in &shaders {
        let rel_shader = path
            .strip_prefix(&shaders_root)
            .expect("under shaders/")
            .to_string_lossy()
            .replace('\\', "/");
        match rel_shader.rsplit_once('/') {
            None => errors.push(format!(
                "shaders/{rel_shader}: `.slang` files are forbidden in shaders/ root"
            )),
            Some((dir, _)) if !allowed.contains(dir) => errors.push(format!(
                "shaders/{rel_shader}: unapproved shader directory `{dir}`"
            )),
            Some(_) => {}
        }
    }

    let sources = rust_sources()?;
    let entries = sources.iter().flat_map(|s| {
        s.facts
            .shader_targets
            .iter()
            .filter(|_| s.rel.ends_with("/build.rs"))
            .chain(s.facts.test_shaders.iter().filter(|_| is_test_file(&s.rel)))
    });
    let reachable = engine_shader_build::shader_dependencies(&shaders_root, entries)?;
    for path in &shaders {
        if !reachable.contains(path) {
            errors.push(format!(
                "{}: orphan shader is unreachable from ShaderTarget entries or device tests",
                rel_slash(root, path)
            ));
        }
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

#[test]
fn rust_source_file_size_ceiling() -> Result<()> {
    check_rust_sources(|src, errors| {
        let rel = &src.rel;
        let lines = src.lines;
        let limit = if is_test_file(rel) {
            MAX_TEST_RS_LINES
        } else {
            MAX_PROD_RS_LINES
        };
        if lines > limit {
            errors.push(format!(
                "{rel}: {lines} lines exceeds ceiling ({limit}); split along responsibility boundaries"
            ));
        }
    })
}

#[test]
fn test_ignore_and_vulkan_device_isolation() -> Result<()> {
    check_rust_sources(|s, errors| check_isolation(&s.facts, &s.rel, errors))
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Gate {
    label: String,
    tests: Vec<String>,
}

fn check_gates(groups: &[Gate], sources: &[Source]) -> Result<()> {
    // These independent floors protect the required suites even if a whole
    // group vanishes from the manifest. They are not a census of the workspace.
    let policy = [
        (
            "boundaries",
            "crates/engine-runtime/tests/module_boundaries",
            3,
        ),
        (
            "documentation",
            "crates/engine-runtime/tests/documentation",
            3,
        ),
        ("hygiene", "crates/engine-runtime/tests/repo_hygiene", 6),
        ("audio-example", "crates/engine-sim/src/", 1),
        ("headless-tests", "apps/citadel-studio/src/", 1),
        ("native-input", "crates/engine-input/src/", 1),
        ("native-audio", "crates/engine-audio/src/", 2),
        ("optics", "crates/engine-render-core/src/optics_tests.rs", 1),
        ("gpu", "crates/engine-gpu-tests/tests/", 4),
        ("dlss", "crates/engine-gpu-tests/tests/", 2),
    ];
    let mut names = BTreeSet::new();
    for (label, path, minimum) in policy {
        let group = groups
            .iter()
            .find(|g| g.label == label)
            .with_context(|| format!("missing test group {label}"))?;
        ensure!(
            group.tests.len() >= minimum,
            "{label}: expected at least {minimum} cases"
        );
        for name in &group.tests {
            ensure!(
                names.insert(name),
                "{label}: duplicate required test {name}"
            );
            let mut found = sources
                .iter()
                .filter(|s| s.rel.starts_with(path))
                .flat_map(|s| &s.facts.tests)
                .filter(|test| test.name == *name);
            let test = found
                .next()
                .with_context(|| format!("{label}: missing #[test] {name} under {path}"))?;
            ensure!(found.next().is_none(), "{label}: ambiguous test {name}");
            let device = matches!(label, "gpu" | "dlss" | "optics");
            ensure!(
                test.ignore.is_some() == device,
                "{label}: wrong ignore mode for {name}"
            );
        }
    }
    ensure!(
        groups.len() == policy.len(),
        "unknown or repeated group in scripts/required-tests.json"
    );
    Ok(())
}

fn gates() -> Result<Vec<Gate>> {
    Ok(serde_json::from_str(include_str!(
        "../../../scripts/required-tests.json"
    ))?)
}

#[test]
fn gate_scripts_pinned_tests_exist() -> Result<()> {
    check_gates(&gates()?, rust_sources()?)
}

#[test]
fn gate_registry_rejects_omissions_wrong_owners_and_repeated_cases() -> Result<()> {
    let groups = gates()?;
    let sources = rust_sources()?;
    let rejects = |edit: fn(&mut Vec<Gate>)| {
        let mut broken = groups.clone();
        edit(&mut broken);
        assert!(check_gates(&broken, sources).is_err());
    };
    rejects(|g| g.retain(|item| item.label != "gpu"));
    rejects(|g| g.push(g[0].clone()));
    rejects(|g| g[0].tests.clear());
    rejects(|g| g[0].tests[0] = "absent_test".into());
    rejects(|g| g[0].tests[0] = g[1].tests[0].clone());
    rejects(|g| {
        let a = g.iter().position(|s| s.label == "optics").unwrap();
        let b = g.iter().position(|s| s.label == "audio-example").unwrap();
        (g[a].tests[0], g[b].tests[0]) = (g[b].tests[0].clone(), g[a].tests[0].clone());
    });
    Ok(())
}

#[test]
fn hygiene_guards_reject_real_violations_and_skip_literals() {
    // 1. Forbidden allow attributes caught in code, ignored in comments and string literals
    let mut errs = Vec::new();
    let sample_allow = r##"
        // #[allow(dead_code)]
        const TEMPLATE: &str = "#[allow(dead_code)]\n#[allow(clippy::too_many_arguments)]";
        #[allow(dead_code)]
        fn stale() {}
        #[allow(clippy::too_many_arguments)]
        fn wide() {}
        #[allow(warnings)]
        fn noisy() {}
        #[cfg_attr(windows, allow(clippy::all))]
        fn hidden() {}
    "##;
    check_allow_source(
        &lexer::scan(sample_allow, false).unwrap(),
        "sample.rs",
        &mut errs,
    );
    assert_eq!(errs.len(), 4, "expected 4 allow violations, got {errs:?}");

    // 2. Disallowed env vars & dynamic lookups caught; allowlisted & comments ignored
    errs.clear();
    let sample_env = r#"
        // std::env::var("COMMENTED_OUT")
        let _ = std::env::var("OUT_DIR");
        let _ = std::env::var_os("SLANGC");
        let _ = std::env::var("USE_OLD_SHADOW");
        let k = "DYNAMIC";
        let _ = std::env::var(k);
        let _ = std :: env :: var_os /* literal */ ("NEW_RENDER_FLAG");
        let _ = option_env! ("BRANCH_DISABLED");
    "#;
    check_env_source(
        &lexer::scan(sample_env, false).unwrap(),
        "sample.rs",
        &mut errs,
    );
    assert_eq!(errs.len(), 4, "expected 4 env violations, got {errs:?}");

    // 3. GPU test ignore enforcement and non-GPU stray ignore rejection
    errs.clear();
    let gpu = lexer::scan(
        "#[test] #[cfg_attr(windows, ignore)] fn missing_ignore() {}
        #[test] #[ignore] fn ok() {}
        #[test] fn not_ignored() {} #[test] #[ignore] fn next() {}",
        true,
    )
    .unwrap();
    check_isolation(&gpu, "crates/engine-gpu-tests/tests/gpu.rs", &mut errs);
    assert_eq!(errs.len(), 2, "expected 2 missing ignores, got {errs:?}");
    assert!(errs[1].contains("not_ignored"));

    errs.clear();
    let cpu = lexer::scan(
        "// #[ignore]\n#[test]\n#[ignore = \"flaky\"]\nfn skipped() {}
        #[cfg(test)] mod probes { fn setup() { VulkanDevice :: new(false); } }
        fn runtime() { VulkanDevice::new(true); }",
        false,
    )
    .unwrap();
    check_isolation(&cpu, "cpu.rs", &mut errs);
    assert_eq!(
        errs.len(),
        2,
        "expected stray ignore and test-only device startup, got {errs:?}"
    );
}

#[test]
fn shader_entries_use_the_source_argument_and_skip_comments_and_symbol_names() {
    let build = lexer::scan(
        r#"
        // ShaderTarget::cs("unreachable/header")
        ShaderTarget::cs_entry("duplicate", "geometry/duplicate", "cs_main");
        ShaderTarget::raster("spec", "post/output", "vs_main", "vertex", "artifact", &[]);
        ShaderTarget::cs("effects/trace").precise();
    "#,
        false,
    )
    .unwrap();
    assert_eq!(
        build.shader_targets,
        [
            "geometry/duplicate.slang",
            "post/output.slang",
            "effects/trace.slang"
        ]
    );
    let sample = r#"
        // engine_shader_build::compile_test_compute("tests/orphan", None, &[], 8);
        let diagnostic = "../../shaders/tests/orphan.slang";
        other::compile_test_compute("tests/unrelated", None, &[], 8);
        engine_shader_build::compile_test_compute("tests/optical_contracts", None, &[], 8);
    "#;
    assert_eq!(
        lexer::scan(sample, true).unwrap().test_shaders,
        ["tests/optical_contracts.slang"]
    );
    assert!(lexer::scan(sample, false).unwrap().test_shaders.is_empty());
}
