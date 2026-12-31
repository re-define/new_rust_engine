//! Shared Slang-to-SPIR-V build helper used by `engine-render-core` and shader-owning render features.
//!
//! Each render crate owns its own `build.rs` and compiles only its own shaders against
//! the shared `engine_layout.slang` GPU constants header, keeping shader ownership
//! decentralized and enabling fast crate-local incremental rebuilds.

use std::collections::{BTreeSet, HashSet};
use std::env;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

mod spirv;
mod structs;

/// Descriptor for one Slang shader entry point compiled into SPIR-V.
#[derive(Clone, Debug)]
pub struct ShaderTarget {
    pub symbol: String,
    pub source: &'static str,
    pub entry: &'static str,
    pub stage: &'static str,
    pub output: String,
    pub per_primitive: &'static [u32],
    pub precise: bool,
    pub defines: Vec<(&'static str, &'static str)>,
}

impl ShaderTarget {
    /// Compute shader with `entry = "cs_main"`; `source` may include a subdirectory
    /// (e.g. `"geometry/hiz_build"` -> symbol `HIZ_BUILD_COMP`, output `hiz_build.comp.spv`).
    pub fn cs(source: &'static str) -> Self {
        let name = source.rsplit('/').next().unwrap();
        Self::cs_entry(name, source, "cs_main")
    }

    /// Compute shader with explicit source stem and entry point.
    pub fn cs_entry(name: &'static str, source: &'static str, entry: &'static str) -> Self {
        Self {
            symbol: format!("{}_COMP", name.to_ascii_uppercase()),
            source,
            entry,
            stage: "compute",
            output: format!("{name}.comp.spv"),
            per_primitive: &[],
            precise: false,
            defines: Vec::new(),
        }
    }

    /// Graphics / mesh / task / fragment shader stage.
    pub fn raster(
        symbol: &'static str,
        source: &'static str,
        entry: &'static str,
        stage: &'static str,
        output_stem: &'static str,
        per_primitive: &'static [u32],
    ) -> Self {
        Self {
            symbol: symbol.into(),
            source,
            entry,
            stage,
            output: format!("{output_stem}.spv"),
            per_primitive,
            precise: false,
            defines: Vec::new(),
        }
    }

    pub fn precise(mut self) -> Self {
        self.precise = true;
        self
    }

    /// Add a Slang preprocessor macro (`-D KEY=VAL`), eliminating tiny `#define` wrapper `.slang` files.
    pub fn define(mut self, key: &'static str, value: &'static str) -> Self {
        self.defines.push((key, value));
        self
    }

    pub fn output_stem(mut self, stem: &'static str) -> Self {
        self.output = if self.stage == "compute" {
            format!("{stem}.comp.spv")
        } else {
            format!("{stem}.spv")
        };
        self
    }
}

/// Write the shared `engine_layout.slang` header into `out_dir` directly from
/// [`engine_gpu_abi::ALL_SLANG_TABLES`].
fn write_engine_layout(out_dir: &Path) {
    let mut header = String::new();
    for &(name, value) in engine_gpu_abi::ALL_SLANG_TABLES.iter().copied().flatten() {
        writeln!(header, "static const uint {name} = {value}u;").unwrap();
    }
    fs::write(out_dir.join("engine_layout.slang"), header).expect("write shared GPU layout");
}

/// Normalize path without Windows `\\?\` verbatim prefixes so Cargo `rerun-if-changed` caches cleanly.
fn clean_watch_path(path: &Path) -> PathBuf {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        if let Some(s) = resolved.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            return PathBuf::from(s);
        }
    }
    resolved
}

/// Walk `#include "..."` and `import <module>;` references so each crate's `build.rs`
/// only watches real existing shader files on disk (never emitting Cargo watch paths for
/// `OUT_DIR`-generated headers such as `engine_layout.slang` or `engine_structs.slang`,
/// which would otherwise force Cargo to treat `build.rs` as permanently dirty).
/// Entries are paths relative to `shader_dir` including `.slang`. The build and
/// repository audit use the same dependency closure, including local includes.
pub fn shader_dependencies(
    shader_dir: &Path,
    entries: impl IntoIterator<Item = impl AsRef<Path>>,
) -> std::io::Result<BTreeSet<PathBuf>> {
    let mut watched = BTreeSet::new();
    let mut queue: Vec<_> = entries.into_iter().map(|p| shader_dir.join(p)).collect();
    while let Some(path) = queue.pop() {
        let clean = clean_watch_path(&path);
        if !watched.insert(clean.clone()) {
            continue;
        }
        let src = fs::read_to_string(&clean).map_err(|e| {
            std::io::Error::new(
                e.kind(),
                format!("read shader dependency {}: {e}", clean.display()),
            )
        })?;
        let parent = clean.parent().unwrap_or(shader_dir);
        for line in src.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("#include") {
                let rest = rest.trim();
                if let Some(quoted) = rest.strip_prefix('"').and_then(|s| s.split('"').next()) {
                    let local = parent.join(quoted);
                    if local.is_file() {
                        queue.push(local);
                    } else {
                        let global = shader_dir.join(quoted);
                        if global.is_file() {
                            queue.push(global);
                        }
                    }
                }
            } else if let Some(rest) = trimmed.strip_prefix("import ") {
                let module = rest.split_once(';').map_or(rest, |(name, _)| name).trim();
                if !module.is_empty() && !module.contains(' ') {
                    let rel = format!("{}.slang", module.replace('.', "/"));
                    let candidate = shader_dir.join(&rel);
                    if candidate.is_file() {
                        queue.push(candidate);
                    }
                }
            }
        }
    }
    Ok(watched)
}

fn emit_transitive_shader_watches(shader_dir: &Path, targets: &[ShaderTarget]) {
    let entries = targets.iter().map(|t| format!("{}.slang", t.source));
    for clean in shader_dependencies(shader_dir, entries).expect("resolve shader dependencies") {
        println!("cargo:rerun-if-changed={}", clean.display());
    }
}

/// Compile a crate's shaders from workspace `shaders/` into `OUT_DIR/compiled_shaders.rs`.
pub fn compile_crate_shaders(targets: &[ShaderTarget]) {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shader_dir = manifest_dir.join("../../shaders");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    emit_transitive_shader_watches(&shader_dir, targets);
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SLANGC");

    write_engine_layout(&out_dir);
    structs::write_engine_structs(&out_dir);

    let mut outputs = HashSet::new();
    let mut symbols = HashSet::new();
    for t in targets {
        assert!(
            outputs.insert(&t.output),
            "duplicate SPIR-V output: {}",
            t.output
        );
        assert!(
            symbols.insert(&t.symbol),
            "duplicate shader binding: {}",
            t.symbol
        );
    }

    let compiler = env::var_os("SLANGC").unwrap_or_else(|| "slangc".into());
    let push_sizes: Vec<AtomicUsize> = (0..targets.len()).map(|_| AtomicUsize::new(0)).collect();
    let next_idx = AtomicUsize::new(0);

    let workers = env::var("NUM_JOBS")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
        .or_else(|| std::thread::available_parallelism().ok().map(|n| n.get()))
        .unwrap_or(1)
        .clamp(1, targets.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= targets.len() {
                        break;
                    }
                    let bytes = compile_target(&targets[idx], &compiler, &shader_dir, &out_dir);
                    push_sizes[idx].store(bytes, Ordering::Relaxed);
                }
            });
        }
    });

    let mut code = String::new();
    for (idx, t) in targets.iter().enumerate() {
        let push_bytes = push_sizes[idx].load(Ordering::Relaxed);
        writeln!(
            code,
            "pub const {}: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{}\"));\n#[allow(dead_code)]\npub const {}_PUSH_BYTES: usize = {};",
            t.symbol, t.output, t.symbol, push_bytes
        )
        .unwrap();
    }
    fs::write(out_dir.join("compiled_shaders.rs"), code).unwrap();
}

fn compile_target(t: &ShaderTarget, compiler: &OsStr, shader_dir: &Path, out_dir: &Path) -> usize {
    let file = format!("{}.slang", t.source);
    let src = shader_dir.join(&file);
    let dst = out_dir.join(&t.output);
    let mut command = Command::new(compiler);
    if t.precise {
        command.args(["-fp-mode", "precise"]);
    }
    for &(k, v) in &t.defines {
        command.arg(format!("-D{k}={v}"));
    }
    let status = command
        .arg(&src)
        .arg("-I")
        .arg(shader_dir)
        .arg("-I")
        .arg(out_dir)
        .args([
            "-O2",
            "-target",
            "spirv",
            "-profile",
            "spirv_1_6",
            "-matrix-layout-column-major",
            "-fvk-use-scalar-layout",
            "-entry",
            t.entry,
            "-stage",
            t.stage,
        ])
        .arg("-o")
        .arg(&dst)
        .status()
        .expect("invoke slangc");
    assert!(status.success(), "slangc failed on {file}:{}", t.entry);
    let raw = fs::read(&dst).expect("read compiled SPIR-V");
    let bytes = if !t.per_primitive.is_empty() {
        let patched = spirv::inject_per_primitive_ext(&raw, t.per_primitive)
            .unwrap_or_else(|e| panic!("PerPrimitiveEXT patch failed for {file}: {e}"));
        fs::write(&dst, &patched).expect("write patched SPIR-V");
        patched
    } else {
        raw
    };
    let push_bytes = spirv::reflect_push_constant_bytes(&bytes).unwrap_or_else(|e| {
        panic!(
            "SPIR-V push-constant reflection failed for {} ({}): {e}",
            t.symbol, t.output
        )
    });
    assert!(
        push_bytes <= 128,
        "shader {} push constant block ({push_bytes} B) exceeds Vulkan 128 B limit",
        t.symbol
    );
    push_bytes
}

#[cfg(test)]
mod tests;
