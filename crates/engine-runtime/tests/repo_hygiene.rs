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

const FORBIDDEN_ALLOW_LINTS: &[&str] = &[
    "dead_code",
    "too_many_arguments",
    "clippy::too_many_arguments",
    "warnings",
    "clippy::all",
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

fn all_rust_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for top in ["crates", "apps", "scenes", "games"] {
        walk_ext(&root.join(top), "rs", &mut files)?;
    }
    files.sort();
    Ok(files)
}

fn is_test_file(rel: &str) -> bool {
    rel.ends_with("/tests.rs") || rel.contains("/tests/") || rel.ends_with("_tests.rs")
}

fn check_allow_source(rel: &str, src: &str, errors: &mut Vec<String>) {
    let stripped = lexer::strip_comments_and_strings(src);
    for (line, body) in lexer::allow_attributes(&stripped) {
        for lint in body.split(',') {
            if FORBIDDEN_ALLOW_LINTS.contains(&lint) {
                errors.push(format!(
                    "{rel}:{line}: forbidden `#[allow({lint})]` — delete dead code or group long parameter lists into a typed struct"
                ));
            }
        }
    }
}

fn check_env_source(rel: &str, src: &str, errors: &mut Vec<String>) {
    for (line, var) in lexer::env_var_invocations(src) {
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

fn check_gpu_tests_ignored_source(rel: &str, src: &str, errors: &mut Vec<String>) {
    let stripped = lexer::strip_comments_and_strings(src);
    let lines: Vec<&str> = stripped.lines().collect();
    let is_attr_or_blank = |line: &str| {
        let t = line.trim();
        t.is_empty() || t.starts_with('#')
    };
    for (idx, line) in lines.iter().enumerate() {
        let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.contains("#[test]") {
            let mut start = idx;
            while start > 0 && is_attr_or_blank(lines[start - 1]) {
                start -= 1;
            }
            let mut end = idx;
            while end + 1 < lines.len() && is_attr_or_blank(lines[end + 1]) {
                end += 1;
            }
            let has_ignore = (start..=end).any(|j| {
                let c: String = lines[j].chars().filter(|ch| !ch.is_whitespace()).collect();
                c.contains("#[ignore")
            });
            if !has_ignore {
                errors.push(format!(
                    "{rel}:{}: `#[test]` in engine-gpu-tests must carry `#[ignore]` for serial GPU execution",
                    idx + 1
                ));
            }
        }
    }
}

fn check_non_gpu_ignore_source(rel: &str, src: &str, errors: &mut Vec<String>) {
    let stripped = lexer::strip_comments_and_strings(src);
    for (idx, line) in stripped.lines().enumerate() {
        let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.contains("#[ignore") {
            errors.push(format!(
                "{rel}:{}: unexpected `#[ignore]` outside engine-gpu-tests / optical_shader_contracts",
                idx + 1
            ));
        }
    }
}

#[test]
fn no_forbidden_allow_attributes() -> Result<()> {
    let root = &*WORKSPACE_ROOT;
    let mut errors = Vec::new();
    for path in all_rust_files(root)? {
        let rel = rel_slash(root, &path);
        let src = fs::read_to_string(&path)?;
        check_allow_source(&rel, &src, &mut errors);
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

#[test]
fn env_vars_restricted_to_toolchain_allowlist() -> Result<()> {
    let root = &*WORKSPACE_ROOT;
    let mut errors = Vec::new();
    for path in all_rust_files(root)? {
        let rel = rel_slash(root, &path);
        let src = fs::read_to_string(&path)?;
        check_env_source(&rel, &src, &mut errors);
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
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

    let mut corpus = String::new();
    for path in &shaders {
        corpus.push_str(&fs::read_to_string(path)?);
        corpus.push('\n');
    }
    for path in all_rust_files(root)? {
        corpus.push_str(&fs::read_to_string(&path)?);
        corpus.push('\n');
    }
    for path in &shaders {
        let rel = rel_slash(root, path);
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .context("utf-8 shader stem")?;
        if !corpus.contains(&rel) && !corpus.contains(stem) {
            errors.push(format!(
                "{rel}: orphan shader is not referenced by any build.rs, Rust source, or .slang file"
            ));
        }
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

#[test]
fn rust_source_file_size_ceiling() -> Result<()> {
    let root = &*WORKSPACE_ROOT;
    let mut errors = Vec::new();
    for path in all_rust_files(root)? {
        let rel = rel_slash(root, &path);
        let lines = fs::read_to_string(&path)?.lines().count();
        let limit = if is_test_file(&rel) {
            MAX_TEST_RS_LINES
        } else {
            MAX_PROD_RS_LINES
        };
        if lines > limit {
            errors.push(format!(
                "{rel}: {lines} lines exceeds ceiling ({limit}); split along responsibility boundaries"
            ));
        }
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

#[test]
fn test_ignore_and_vulkan_device_isolation() -> Result<()> {
    let root = &*WORKSPACE_ROOT;
    let allowed_vk: BTreeSet<&str> = ALLOWED_UNIGNORED_VULKAN_TEST_FILES
        .iter()
        .copied()
        .collect();
    let mut errors = Vec::new();
    for path in all_rust_files(root)? {
        let rel = rel_slash(root, &path);
        let src = fs::read_to_string(&path)?;
        if rel.starts_with("crates/engine-gpu-tests/tests/") {
            check_gpu_tests_ignored_source(&rel, &src, &mut errors);
            continue;
        }
        if rel == "crates/engine-render-core/src/optics_tests.rs" {
            continue;
        }
        check_non_gpu_ignore_source(&rel, &src, &mut errors);
        if is_test_file(&rel) && !allowed_vk.contains(rel.as_str()) {
            let stripped = lexer::strip_comments_and_strings(&src);
            if stripped.contains("VulkanDevice::new(") {
                errors.push(format!(
                    "{rel}: new un-ignored `VulkanDevice::new(` in workspace tests; merge into existing device tests or move to engine-gpu-tests"
                ));
            }
        }
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

#[test]
fn gate_scripts_pinned_tests_exist() -> Result<()> {
    let root = &*WORKSPACE_ROOT;
    let mut rust_corpus = String::new();
    for path in all_rust_files(root)? {
        rust_corpus.push_str(&fs::read_to_string(&path)?);
        rust_corpus.push('\n');
    }

    let pinned_in_scripts = [
        (
            "scripts/check.ps1",
            "feature_packages_do_not_import_their_consumers_or_peers",
        ),
        ("scripts/check.ps1", "rdg_core_has_zero_vulkan_imports"),
        (
            "scripts/check.ps1",
            "render_features_and_reconstruction_have_zero_vulkan_leaks",
        ),
        ("scripts/check.ps1", "manuals_and_layers_match_workspace"),
        (
            "scripts/check.ps1",
            "local_links_and_source_references_resolve",
        ),
        ("scripts/check.ps1", "no_forbidden_allow_attributes"),
        (
            "scripts/check.ps1",
            "env_vars_restricted_to_toolchain_allowlist",
        ),
        (
            "scripts/check.ps1",
            "shader_directory_layout_and_no_orphans",
        ),
        (
            "scripts/check.ps1",
            "reference_tours_reject_overrides_in_either_order",
        ),
        (
            "scripts/check.ps1",
            "owned_and_standalone_windows_release_hooks_and_route_keyboard_and_mouse",
        ),
        ("scripts/check-gpu.ps1", "optical_shader_contracts"),
        (
            "scripts/check-gpu.ps1",
            "afterlight_daylight_vsm_shades_the_market_and_recovers",
        ),
        (
            "scripts/check-gpu.ps1",
            "parent_culling_preserves_ordered_froxel_lists",
        ),
        (
            "scripts/check-gpu.ps1",
            "startup_and_evaluation_failure_leave_a_complete_native_frame",
        ),
        (
            "scripts/check-gpu.ps1",
            "ngx_evaluates_both_resolutions_and_resets_on_camera_cuts",
        ),
        (
            "scripts/check-gpu.ps1",
            "swapchain_receives_the_full_resolved_image",
        ),
    ];

    let mut errors = Vec::new();
    for (script, test_name) in pinned_in_scripts {
        let script_src = fs::read_to_string(root.join(script))?;
        if !script_src.contains(test_name) {
            errors.push(format!(
                "{script}: missing expected gate entry `{test_name}`"
            ));
        }
        let fn_decl = format!("fn {test_name}(");
        if !rust_corpus.contains(&fn_decl) {
            errors.push(format!(
                "{script}: pinned test `{test_name}` has no `{fn_decl}` definition in workspace"
            ));
        }
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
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
    "##;
    check_allow_source("sample.rs", sample_allow, &mut errs);
    assert_eq!(errs.len(), 3, "expected 3 allow violations, got {errs:?}");

    // 2. Disallowed env vars & dynamic lookups caught; allowlisted & comments ignored
    errs.clear();
    let sample_env = r#"
        // std::env::var("COMMENTED_OUT")
        let _ = std::env::var("OUT_DIR");
        let _ = std::env::var_os("SLANGC");
        let _ = std::env::var("USE_OLD_SHADOW");
        let k = "DYNAMIC";
        let _ = std::env::var(k);
    "#;
    check_env_source("sample.rs", sample_env, &mut errs);
    assert_eq!(errs.len(), 2, "expected 2 env violations, got {errs:?}");

    // 3. GPU test ignore enforcement and non-GPU stray ignore rejection
    errs.clear();
    check_gpu_tests_ignored_source(
        "gpu.rs",
        "#[test]\nfn missing_ignore() {}\n#[test]\n#[ignore]\nfn ok() {}",
        &mut errs,
    );
    assert_eq!(errs.len(), 1, "expected 1 missing ignore, got {errs:?}");

    errs.clear();
    check_non_gpu_ignore_source(
        "cpu.rs",
        "// #[ignore]\n#[test]\n#[ignore = \"flaky\"]\nfn skipped() {}",
        &mut errs,
    );
    assert_eq!(errs.len(), 1, "expected 1 stray ignore, got {errs:?}");
}
