//! Shared Slang-to-SPIR-V build helper used by `engine-render-core` and all `render-*` crates.
//!
//! Each render crate owns its own `build.rs` and compiles only its own shaders against
//! the shared `engine_layout.slang` GPU constants header, keeping shader ownership
//! decentralized and enabling fast crate-local incremental rebuilds.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use engine_gpu_abi as layout;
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
        let name = source.rsplit('/').next().unwrap_or(source);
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

/// Write the shared `engine_layout.slang` header into `out_dir`.
fn write_engine_layout(out_dir: &Path) {
    let constants = [
        ("VIS_DIRECT_PRIM_BITS", layout::VIS_DIRECT_PRIM_BITS),
        ("VIS_INDEXED_PRIM_BITS", layout::VIS_INDEXED_PRIM_BITS),
        ("GPU_MAX_INSTANCES", layout::GPU_MAX_INSTANCES),
        ("NOISE_TILE_SIDE", layout::NOISE_TILE_SIDE),
        ("NOISE_FRAMES_PER_ROW", layout::NOISE_FRAMES_PER_ROW),
        ("LG_FAR_METRES", layout::LIGHT_GRID_FAR_METRES),
        ("LG_DIM_X", layout::LIGHT_GRID[0]),
        ("LG_DIM_Y", layout::LIGHT_GRID[1]),
        ("LG_DIM_Z", layout::LIGHT_GRID[2]),
        ("LG_STRIDE", layout::LIGHT_CELL_WORDS),
        ("LG_INDEX_BITS", layout::LIGHT_INDEX_BITS),
        ("LG_MAX_LIGHTS", layout::MAX_LIGHTS),
        ("LG_GLOBAL_WORDS", layout::GLOBAL_LIGHT_WORDS),
        ("VSM_LEVELS", layout::VSM_PAGE_WIDTHS.len() as u32),
        ("FAR_RECEIVER_SIDE", layout::FAR_RECEIVER_SIDE),
        ("MATERIAL_MODEL_COUNT", layout::MATERIAL_MODEL_COUNT as u32),
        (
            "MATERIAL_PBR_EXTENDED",
            layout::MATERIAL_PBR_EXTENDED as u32,
        ),
        ("MATERIAL_BIN_COUNT", layout::MATERIAL_BIN_COUNT as u32),
        ("GEOM_ROOT_BANK_PAGES", layout::GEOM_ROOT_BANK_PAGES),
        ("GEOM_STREAM_BANK_PAGES", layout::GEOM_STREAM_BANK_PAGES),
        ("GEOM_MAX_STREAM_PAGES", layout::GEOM_MAX_STREAM_PAGES),
        ("DAG_CELL_WIDTH", layout::DAG_CELL_WIDTH),
        ("DAG_ROW_GROUPS", layout::DAG_ROW_GROUPS),
        ("DAG_TRI_LIMIT", layout::DAG_TRI_LIMIT),
        ("DAG_BRICK_LIMIT", layout::DAG_BRICK_LIMIT),
        ("DAG_FANOUT", layout::DAG_FANOUT),
        ("DAG_MAX_VERTICES", layout::DAG_MAX_VERTICES),
        ("DAG_MAX_TRIANGLES", layout::DAG_MAX_TRIANGLES),
        ("DAG_RANGE_WIDTH", layout::DAG_RANGE_WIDTH),
        ("DAG_BRICK_JOINT_SHIFT", layout::DAG_BRICK_JOINT_SHIFT),
        ("FAR_SHADOW_RES", layout::FAR_SHADOW_RES),
    ];
    let header: String = constants
        .into_iter()
        .chain(layout::cluster_args::SLANG.iter().copied())
        .chain(layout::feedback::SLANG.iter().copied())
        .chain(layout::culling::SLANG.iter().copied())
        .chain(layout::draw_flags::SLANG.iter().copied())
        .chain(layout::svt::SLANG.iter().copied())
        .chain(layout::rvt::SLANG.iter().copied())
        .chain(layout::tess::SLANG.iter().copied())
        .chain(layout::lighting_stride::SLANG.iter().copied())
        .map(|(name, value)| format!("static const uint {name} = {value}u;\n"))
        .collect();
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
fn collect_transitive_shader_watches(shader_dir: &Path, targets: &[ShaderTarget]) -> Vec<PathBuf> {
    let mut visited = HashSet::<PathBuf>::new();
    let mut watched = Vec::new();
    let mut queue: Vec<PathBuf> = targets
        .iter()
        .map(|t| shader_dir.join(format!("{}.slang", t.source)))
        .collect();
    while let Some(path) = queue.pop() {
        if !path.is_file() {
            continue;
        }
        let clean = clean_watch_path(&path);
        if !visited.insert(clean.clone()) {
            continue;
        }
        watched.push(clean.clone());
        let Ok(src) = fs::read_to_string(&clean) else {
            continue;
        };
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
                let module = rest.split(';').next().unwrap_or("").trim();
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
    watched
}

fn emit_transitive_shader_watches(shader_dir: &Path, targets: &[ShaderTarget]) {
    for clean in collect_transitive_shader_watches(shader_dir, targets) {
        println!("cargo:rerun-if-changed={}", clean.display());
    }
}

/// Compile a crate's shaders from workspace `shaders/` into `OUT_DIR/compiled_shaders.rs`.
pub fn compile_crate_shaders(targets: &[ShaderTarget]) {
    compile_crate_shaders_inner(targets, false);
}

/// Compile a crate's shaders and also emit `OUT_DIR/engine_struct_checks.rs` (used by `engine-render-core`).
pub fn compile_crate_shaders_with_struct_checks(targets: &[ShaderTarget]) {
    compile_crate_shaders_inner(targets, true);
}

fn compile_crate_shaders_inner(targets: &[ShaderTarget], emit_struct_checks: bool) {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shader_dir = manifest_dir.join("../../shaders");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    emit_transitive_shader_watches(&shader_dir, targets);
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SLANGC");

    write_engine_layout(&out_dir);
    structs::write_engine_structs(&out_dir, emit_struct_checks);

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

    let compile = |idx: usize| {
        let t = &targets[idx];
        let file = format!("{}.slang", t.source);
        let src = shader_dir.join(&file);
        let dst = out_dir.join(&t.output);
        let mut command = Command::new(&compiler);
        if t.precise {
            command.args(["-fp-mode", "precise"]);
        }
        for &(k, v) in &t.defines {
            command.arg(format!("-D{k}={v}"));
        }
        let status = command
            .arg(&src)
            .arg("-I")
            .arg(&shader_dir)
            .arg("-I")
            .arg(&out_dir)
            .arg("-target")
            .arg("spirv")
            .arg("-profile")
            .arg("spirv_1_6")
            .arg("-matrix-layout-column-major")
            .arg("-fvk-use-scalar-layout")
            .arg("-entry")
            .arg(t.entry)
            .arg("-stage")
            .arg(t.stage)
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
        push_sizes[idx].store(push_bytes, Ordering::Relaxed);
    };

    let workers = env::var("NUM_JOBS")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, 6)
        .min(targets.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= targets.len() {
                        break;
                    }
                    compile(idx);
                }
            });
        }
    });

    let mut code = String::new();
    for (idx, t) in targets.iter().enumerate() {
        let push_bytes = push_sizes[idx].load(Ordering::Relaxed);
        code.push_str(&format!(
            "pub const {}: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{}\"));\n#[allow(dead_code)]\npub const {}_PUSH_BYTES: usize = {};\n",
            t.symbol, t.output, t.symbol, push_bytes
        ));
    }
    fs::write(out_dir.join("compiled_shaders.rs"), code).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_stem_preserves_raster_vs_compute_extension() {
        let nested = ShaderTarget::cs("geometry/hiz_build");
        assert_eq!(nested.symbol, "HIZ_BUILD_COMP");
        assert_eq!(nested.source, "geometry/hiz_build");
        assert_eq!(nested.output, "hiz_build.comp.spv");

        let cs = ShaderTarget::cs("foo").output_stem("bar");
        assert_eq!(cs.output, "bar.comp.spv");
        let fs = ShaderTarget::raster("FS", "foo", "fs_main", "fragment", "foo.frag", &[])
            .output_stem("bar.frag");
        assert_eq!(fs.output, "bar.frag.spv");
    }

    #[test]
    fn transitive_watches_ignore_missing_generated_headers() {
        let shader_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shaders");
        let watched = collect_transitive_shader_watches(
            &shader_dir,
            &[ShaderTarget::cs("geometry/hiz_build")],
        );
        assert!(watched.len() >= 2, "expected hiz_build and imported core.common");
        assert!(watched.iter().all(|p| p.is_file()));
        assert!(!watched.iter().any(|p| {
            p.file_name()
                .is_some_and(|n| n == "engine_layout.slang" || n == "engine_structs.slang")
        }));
    }

    #[test]
    fn per_primitive_patch_errors_when_location_is_missing() {
        // Minimal valid SPIR-V header + OpMemoryModel + OpDecorate(Location=0) + Input OpVariable(%10)
        let words: Vec<u32> = vec![
            0x0723_0203, 0x0001_0600, 0, 20, 0,
            (3 << 16) | 14, 0, 1, // OpMemoryModel Logical GLSL450
            (4 << 16) | 71, 10, 30, 0, // OpDecorate %10 Location 0
            (4 << 16) | 59, 9, 10, 1, // OpVariable %9 %10 Input
        ];
        let raw: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        assert!(spirv::inject_per_primitive_ext(&raw, &[0]).is_ok());
        let err = spirv::inject_per_primitive_ext(&raw, &[1]).unwrap_err();
        assert!(err.contains("not found"), "unexpected error: {err}");
    }

    #[test]
    fn reflect_push_constant_bytes_computes_exact_struct_span() {
        // Struct { u64 @0, u64 @8, u32 @16 } -> 20 bytes
        let words: Vec<u32> = vec![
            0x0723_0203, 0x0001_0600, 0, 20, 0,
            (4 << 16) | 21, 1, 64, 0, // OpTypeInt %1 64 0
            (4 << 16) | 21, 2, 32, 0, // OpTypeInt %2 32 0
            (5 << 16) | 30, 3, 1, 1, 2, // OpTypeStruct %3 %1 %1 %2
            (4 << 16) | 32, 4, 9, 3, // OpTypePointer %4 PushConstant %3
            (4 << 16) | 59, 4, 5, 9, // OpVariable %4 %5 PushConstant
            (5 << 16) | 72, 3, 0, 35, 0, // MemberDecorate %3 0 Offset 0
            (5 << 16) | 72, 3, 1, 35, 8, // MemberDecorate %3 1 Offset 8
            (5 << 16) | 72, 3, 2, 35, 16, // MemberDecorate %3 2 Offset 16
        ];
        let raw: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(spirv::reflect_push_constant_bytes(&raw).unwrap(), 20);
    }
}
