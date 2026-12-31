//! Shared Slang-to-SPIR-V build helper used by `engine-render-core` and shader-owning render features.
//!
//! Each render crate owns its own `build.rs` and compiles only its own shaders against
//! the shared `engine_layout.slang` GPU constants header, keeping shader ownership
//! decentralized and enabling fast crate-local incremental rebuilds.

use engine_gpu_abi::bindless::{BINDINGS, Binding, PUSH_BYTES, SAMPLERS};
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

/// Slang stages with their conventional SPIR-V filename extensions.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Compute,
    Vertex,
    Fragment,
    Mesh,
    Task,
}

impl ShaderStage {
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Compute => ("compute", "comp"),
            Self::Vertex => ("vertex", "vert"),
            Self::Fragment => ("fragment", "frag"),
            Self::Mesh => ("mesh", "mesh"),
            Self::Task => ("task", "task"),
        }
    }
}

/// One entry point and its exact preprocessor / patch variant.
/// The target name and stage determine both the Rust symbol and the output path.
#[derive(Clone, Debug)]
pub struct ShaderTarget {
    symbol: String,
    source: &'static str,
    entry: &'static str,
    stage: ShaderStage,
    output: String,
    per_primitive: &'static [u32],
    precise: bool,
    defines: Vec<(&'static str, &'static str)>,
}

impl ShaderTarget {
    /// Compute shader with entry `cs_main`, named after its source stem.
    pub fn cs(source: &'static str) -> Self {
        let name = source.rsplit('/').next().unwrap();
        Self::cs_entry(name, source, "cs_main")
    }

    pub fn cs_entry(name: &'static str, source: &'static str, entry: &'static str) -> Self {
        Self::new(name, source, entry, ShaderStage::Compute, &[])
    }

    pub fn new(
        name: &'static str,
        source: &'static str,
        entry: &'static str,
        stage: ShaderStage,
        per_primitive: &'static [u32],
    ) -> Self {
        let (_, ext) = stage.names();
        Self {
            symbol: format!("{name}_{ext}").to_ascii_uppercase(),
            source,
            entry,
            stage,
            output: format!("{name}.{ext}.spv"),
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
}

// Reject aliases before parallel compilers can overwrite each other's files.
// Defines are compared independent of ordering. Their original order is passed to Slang.
fn validate_targets(targets: &[ShaderTarget]) -> Result<(), String> {
    let mut symbols = HashSet::new();
    let mut variants = std::collections::HashMap::new();
    for t in targets {
        if t.output.starts_with('.')
            || !t
                .symbol
                .starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            || !t
                .symbol
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(format!(
                "invalid shader target {} for {}:{}",
                t.output, t.source, t.entry
            ));
        }
        // The extension is part of the symbol. This also rejects case-only path collisions.
        if !symbols.insert(&t.symbol) {
            return Err(format!(
                "duplicate shader binding {} ({})",
                t.symbol, t.output
            ));
        }
        let mut defines = t.defines.clone();
        defines.sort_unstable();
        if let Some(pair) = defines.windows(2).find(|p| p[0].0 == p[1].0) {
            return Err(format!(
                "{}: repeated shader define {}",
                t.symbol, pair[0].0
            ));
        }
        let key = (
            t.source,
            t.entry,
            t.stage,
            t.precise,
            t.per_primitive,
            defines,
        );
        if let Some(first) = variants.insert(key, &t.symbol) {
            return Err(format!(
                "{}:{}: identical shader variants {first} and {}",
                t.source, t.entry, t.symbol
            ));
        }
    }
    Ok(())
}

/// Write the shared `engine_layout.slang` header into `out_dir` directly from
/// [`engine_gpu_abi::ALL_SLANG_TABLES`].
fn write_engine_layout(out_dir: &Path) {
    let mut header = String::new();
    let mut names = HashSet::new();
    for &(name, value) in engine_gpu_abi::ALL_SLANG_TABLES.iter().copied().flatten() {
        assert!(names.insert(name), "duplicate Slang constant {name}");
        writeln!(header, "static const uint {name} = {value}u;").unwrap();
    }
    for (slot, (name, _)) in SAMPLERS.into_iter().enumerate() {
        assert!(names.insert(name), "duplicate sampler constant {name}");
        // Slang array indices use the signed literal type. Keep the existing SPIR-V constant pool.
        writeln!(header, "static const int {name} = {slot};").unwrap();
    }
    for binding in BINDINGS {
        let resource = match binding {
            Binding::Sampled => "Texture2D<float4> gTextures",
            Binding::Storage => "RWTexture2D<float4> gStorageImages",
            Binding::Samplers => "SamplerState gSamplers",
        };
        writeln!(
            header,
            "[[vk::binding({}, 0)]] {resource}[];",
            binding as u32
        )
        .unwrap();
    }
    fs::write(out_dir.join("engine_layout.slang"), header).expect("write shared GPU layout");
}

/// Normalize path without Windows `\\?\` verbatim prefixes so Cargo `rerun-if-changed` caches cleanly.
fn clean_watch_path(path: &Path) -> PathBuf {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        if let Some(path) = resolved.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            if let Some(share) = path.strip_prefix(r"UNC\") {
                return PathBuf::from(format!(r"\\{share}"));
            }
            if Path::new(path).is_absolute() {
                return PathBuf::from(path);
            }
        }
    }
    resolved
}

fn dependency_path(
    line: &str,
    parent: &Path,
    shader_dir: &Path,
    watched: &BTreeSet<PathBuf>,
) -> Option<PathBuf> {
    let line = line.trim_start();
    let candidate = if let Some(rest) = line.strip_prefix('#') {
        let rest = rest.trim_start().strip_prefix("include")?.trim_start();
        let (quoted, _) = rest.strip_prefix('"')?.split_once('"')?;
        let local = parent.join(quoted);
        if watched.contains(&local) {
            return None;
        }
        if local.is_file() {
            return Some(local);
        }
        shader_dir.join(quoted)
    } else {
        let rest = line
            .strip_prefix("import")?
            .strip_prefix(char::is_whitespace)?;
        let module = rest.split_once(';').map_or(rest, |(name, _)| name).trim();
        if module.is_empty() || module.contains(char::is_whitespace) {
            return None;
        }
        shader_dir.join(format!("{}.slang", module.replace('.', "/")))
    };
    (!watched.contains(&candidate) && candidate.is_file()).then_some(candidate)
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
    // Many stages share an entry or import core.common. Normalize the root
    // once so the common case can skip both metadata and canonicalization.
    let shader_dir = clean_watch_path(shader_dir);
    let mut watched = BTreeSet::new();
    let mut queue: Vec<_> = entries.into_iter().map(|p| shader_dir.join(p)).collect();
    while let Some(path) = queue.pop() {
        if watched.contains(&path) {
            continue;
        }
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
        let parent = clean.parent().unwrap_or(&shader_dir);
        for line in src.lines() {
            if let Some(dependency) = dependency_path(line, parent, &shader_dir, &watched) {
                queue.push(dependency);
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

    validate_targets(targets).unwrap_or_else(|error| panic!("{error}"));
    emit_transitive_shader_watches(&shader_dir, targets);
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SLANGC");

    write_engine_layout(&out_dir);
    structs::write_engine_structs(&out_dir);

    let compiler = env::var_os("SLANGC").unwrap_or_else(|| "slangc".into());
    // A compiler replaced in place leaves SLANGC unchanged. Never register
    // a bare command found through PATH as a nonexistent file in this crate.
    if Path::new(&compiler).is_file() {
        println!(
            "cargo:rerun-if-changed={}",
            clean_watch_path(Path::new(&compiler)).display()
        );
    }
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
            "pub const {}: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{}\"));\npub const {}_PUSH_BYTES: usize = {};",
            t.symbol, t.output, t.symbol, push_bytes
        )
        .unwrap();
    }
    fs::write(out_dir.join("compiled_shaders.rs"), code).unwrap();
}

fn compiler_command(
    compiler: &OsStr,
    t: &ShaderTarget,
    shader_dir: &Path,
    generated: Option<&Path>,
) -> Command {
    let mut command = Command::new(compiler);
    if t.precise {
        command.args(["-fp-mode", "precise"]);
    }
    for &(k, v) in &t.defines {
        command.arg(format!("-D{k}={v}"));
    }
    command
        .arg(shader_dir.join(format!("{}.slang", t.source)))
        .arg("-I")
        .arg(shader_dir);
    if let Some(dir) = generated {
        command.arg("-I").arg(dir);
    }
    command.args([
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
        t.stage.names().0,
    ]);
    command
}

/// Device tests compile only on demand. Use the production SPIR-V options,
/// reflect the host push layout and keep diagnostics separate from the module.
pub fn compile_test_compute(
    source: &'static str,
    generated: Option<&Path>,
    capabilities: &[&str],
    push_bytes: usize,
) -> std::io::Result<Vec<u8>> {
    use std::io::Error;
    let shaders = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders");
    let t = ShaderTarget::cs_entry("test", source, "main");
    let compiler = env::var_os("SLANGC").unwrap_or_else(|| "slangc".into());
    let mut command = compiler_command(&compiler, &t, &shaders, generated);
    for capability in capabilities {
        command.args(["-capability", capability]);
    }
    let output = command
        .output()
        .map_err(|e| Error::other(format!("invoke {compiler:?} for {source}: {e}")))?;
    if !output.status.success() {
        return Err(Error::other(format!(
            "compile {source} ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let actual = spirv::reflect_shader_interface(&output.stdout)
        .map_err(|e| Error::other(format!("reflect {source}: {e}")))?;
    if actual != push_bytes {
        return Err(Error::other(format!(
            "{source} requires {actual} push bytes, host supplied {push_bytes}"
        )));
    }
    Ok(output.stdout)
}

fn compile_target(t: &ShaderTarget, compiler: &OsStr, shader_dir: &Path, out_dir: &Path) -> usize {
    let file = format!("{}.slang", t.source);
    let dst = out_dir.join(&t.output);
    let status = compiler_command(compiler, t, shader_dir, Some(out_dir))
        .arg("-o")
        .arg(&dst)
        .status()
        .unwrap_or_else(|e| panic!("invoke {compiler:?} for {file}:{}: {e}", t.entry));
    assert!(
        status.success(),
        "slangc failed on {file}:{} ({status})",
        t.entry
    );
    let raw = fs::read(&dst).unwrap_or_else(|e| panic!("read {}: {e}", dst.display()));
    let bytes = if !t.per_primitive.is_empty() {
        let patched = spirv::inject_per_primitive_ext(&raw, t.per_primitive)
            .unwrap_or_else(|e| panic!("PerPrimitiveEXT patch failed for {file}: {e}"));
        fs::write(&dst, &patched).unwrap_or_else(|e| panic!("write {}: {e}", dst.display()));
        patched
    } else {
        raw
    };
    let push_bytes = spirv::reflect_shader_interface(&bytes).unwrap_or_else(|e| {
        panic!(
            "SPIR-V interface reflection failed for {} ({}): {e}",
            t.symbol, t.output
        )
    });
    assert!(
        push_bytes <= PUSH_BYTES as usize,
        "shader {} push constant block ({push_bytes} B) exceeds pipeline limit {PUSH_BYTES} B",
        t.symbol
    );
    push_bytes
}

#[cfg(test)]
mod tests;
