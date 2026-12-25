//! Shared Slang-to-SPIR-V build helper used by `engine-render-core` and all `render-*` crates.
//!
//! Each render crate owns its own `build.rs` and compiles only its own shaders against
//! the shared `engine_layout.slang` GPU constants header, keeping shader ownership
//! decentralized and enabling fast crate-local incremental rebuilds.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use engine_gpu_abi as layout;
mod structs;

pub use structs::write_engine_structs;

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
}

impl ShaderTarget {
    /// Compute shader with `source = name`, `entry = "cs_main"`.
    pub fn cs(name: &'static str) -> Self {
        Self::cs_entry(name, name, "cs_main")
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
        }
    }

    pub fn precise(mut self) -> Self {
        self.precise = true;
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

/// Inject `OpCapability MeshShadingEXT`, `OpExtension "SPV_EXT_mesh_shader"`, and
/// `OpDecorate %inVar PerPrimitiveEXT` on fragment shader input variables whose `Location`
/// matches `locations` (required when pairing Slang fragment shaders with `out primitives` mesh shaders).
fn inject_per_primitive_ext(bytes: &[u8], locations: &[u32]) -> Result<Vec<u8>, String> {
    if locations.is_empty() {
        return Ok(bytes.to_vec());
    }
    if bytes.len() < 20 || !bytes.len().is_multiple_of(4) {
        return Err("invalid SPIR-V byte length".into());
    }
    let words: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    if words[0] != 0x0723_0203 {
        return Err("invalid SPIR-V magic".into());
    }
    const OP_CAPABILITY: u16 = 17;
    const OP_EXTENSION: u16 = 10;
    const OP_EXT_INST_IMPORT: u16 = 11;
    const OP_MEMORY_MODEL: u16 = 14;
    const OP_DECORATE: u16 = 71;
    const OP_MEMBER_DECORATE: u16 = 72;
    const OP_VARIABLE: u16 = 59;
    const CAP_MESH_SHADING_EXT: u32 = 5283;
    const DEC_LOCATION: u32 = 30;
    const DEC_PER_PRIMITIVE_EXT: u32 = 5271;
    const STORAGE_INPUT: u32 = 1;

    let mut has_cap = false;
    let mut has_ext = false;
    let mut input_vars = HashSet::new();
    let mut var_location = HashMap::<u32, u32>::new();
    let mut member_locations = HashSet::<u32>::new();
    let mut already_per_prim = HashSet::new();

    let mut i = 5usize;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xFFFF) as u16;
        if wc == 0 || i + wc > words.len() {
            return Err("corrupt SPIR-V stream".into());
        }
        let args = &words[i + 1..i + wc];
        match op {
            OP_CAPABILITY if args.first() == Some(&CAP_MESH_SHADING_EXT) => has_cap = true,
            OP_EXTENSION => {
                let mut raw = Vec::new();
                'ext: for &w in args {
                    for b in w.to_le_bytes() {
                        if b == 0 {
                            break 'ext;
                        }
                        raw.push(b);
                    }
                }
                if raw == b"SPV_EXT_mesh_shader" {
                    has_ext = true;
                }
            }
            OP_VARIABLE if args.len() >= 3 && args[2] == STORAGE_INPUT => {
                input_vars.insert(args[1]);
            }
            OP_DECORATE if args.len() >= 3 && args[1] == DEC_LOCATION => {
                var_location.insert(args[0], args[2]);
            }
            OP_DECORATE if args.len() >= 2 && args[1] == DEC_PER_PRIMITIVE_EXT => {
                already_per_prim.insert(args[0]);
            }
            OP_MEMBER_DECORATE if args.len() >= 4 && args[2] == DEC_LOCATION => {
                member_locations.insert(args[3]);
            }
            _ => {}
        }
        i += wc;
    }

    let mut matched_locations = HashSet::new();
    let mut targets: Vec<u32> = Vec::new();
    for id in input_vars {
        if let Some(&loc) = var_location.get(&id)
            && locations.contains(&loc)
        {
            matched_locations.insert(loc);
            if !already_per_prim.contains(&id) {
                targets.push(id);
            }
        }
    }
    let missing: Vec<u32> = locations
        .iter()
        .copied()
        .filter(|loc| !matched_locations.contains(loc))
        .collect();
    if !missing.is_empty() {
        let in_struct: Vec<u32> = missing
            .iter()
            .copied()
            .filter(|loc| member_locations.contains(loc))
            .collect();
        if !in_struct.is_empty() {
            return Err(format!(
                "PerPrimitiveEXT locations {in_struct:?} are inside OpMemberDecorate structs instead of standalone input OpVariables"
            ));
        }
        return Err(format!(
            "requested PerPrimitiveEXT location(s) {missing:?} not found among SPIR-V fragment input variables"
        ));
    }
    targets.sort_unstable();
    if targets.is_empty() {
        return Ok(bytes.to_vec());
    }

    let mut out = Vec::with_capacity(words.len() + 16 + targets.len() * 3);
    out.extend_from_slice(&words[..5]);
    let mut cap_emitted = has_cap;
    let mut ext_emitted = has_ext;
    let mut dec_emitted = false;
    let emit_ext = |dst: &mut Vec<u32>| {
        let name = b"SPV_EXT_mesh_shader\0";
        let word_len = name.len().div_ceil(4);
        dst.push((((1 + word_len) as u32) << 16) | u32::from(OP_EXTENSION));
        for chunk in name.chunks(4) {
            let mut buf = [0u8; 4];
            buf[..chunk.len()].copy_from_slice(chunk);
            dst.push(u32::from_le_bytes(buf));
        }
    };

    i = 5;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xFFFF) as u16;
        if !cap_emitted && op != OP_CAPABILITY {
            out.push((2u32 << 16) | u32::from(OP_CAPABILITY));
            out.push(CAP_MESH_SHADING_EXT);
            cap_emitted = true;
        }
        if !ext_emitted && matches!(op, OP_EXT_INST_IMPORT | OP_MEMORY_MODEL) {
            emit_ext(&mut out);
            ext_emitted = true;
        }
        if !dec_emitted && op == OP_DECORATE {
            for &id in &targets {
                out.push((3u32 << 16) | u32::from(OP_DECORATE));
                out.push(id);
                out.push(DEC_PER_PRIMITIVE_EXT);
            }
            dec_emitted = true;
        }
        out.extend_from_slice(&words[i..i + wc]);
        i += wc;
    }
    if !dec_emitted {
        return Err("SPIR-V missing OpDecorate section for PerPrimitiveEXT".into());
    }
    let mut patched = Vec::with_capacity(out.len() * 4);
    for w in out {
        patched.extend_from_slice(&w.to_le_bytes());
    }
    Ok(patched)
}

/// Reflect the exact byte span of a shader's `StorageClass::PushConstant` block directly from
/// compiled SPIR-V (`OpVariable` -> `OpTypePointer` -> `OpTypeStruct` + `OpMemberDecorate Offset`),
/// enabling compile-time Rust↔Slang push-constant ABI verification and enforcing Vulkan's 128 B cap.
fn reflect_push_constant_bytes(bytes: &[u8]) -> Result<usize, String> {
    if bytes.len() < 20 || !bytes.len().is_multiple_of(4) {
        return Err("invalid SPIR-V byte length".into());
    }
    let words: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    if words[0] != 0x0723_0203 {
        return Err("invalid SPIR-V magic".into());
    }

    const OP_TYPE_INT: u16 = 21;
    const OP_TYPE_FLOAT: u16 = 22;
    const OP_TYPE_VECTOR: u16 = 23;
    const OP_TYPE_MATRIX: u16 = 24;
    const OP_TYPE_ARRAY: u16 = 28;
    const OP_TYPE_STRUCT: u16 = 30;
    const OP_TYPE_POINTER: u16 = 32;
    const OP_CONSTANT: u16 = 43;
    const OP_VARIABLE: u16 = 59;
    const OP_DECORATE: u16 = 71;
    const OP_MEMBER_DECORATE: u16 = 72;
    const STORAGE_PUSH_CONSTANT: u32 = 9;
    const DEC_ARRAY_STRIDE: u32 = 6;
    const DEC_MATRIX_STRIDE: u32 = 7;
    const DEC_OFFSET: u32 = 35;

    #[derive(Clone)]
    enum SpvType {
        Scalar(usize),
        Vector(u32, usize),
        Matrix(u32, usize),
        Array(u32, u32),
        Struct(Vec<u32>),
        Pointer(u32), // pointee type id
    }

    let mut types = HashMap::<u32, SpvType>::new();
    let mut constants = HashMap::<u32, u64>::new();
    let mut array_strides = HashMap::<u32, usize>::new();
    let mut member_offsets = HashMap::<(u32, usize), usize>::new();
    let mut member_mat_strides = HashMap::<(u32, usize), usize>::new();
    let mut push_ptr_types = Vec::<u32>::new();

    let mut i = 5usize;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xFFFF) as u16;
        if wc == 0 || i + wc > words.len() {
            return Err("corrupt SPIR-V stream".into());
        }
        let args = &words[i + 1..i + wc];
        match op {
            OP_TYPE_INT | OP_TYPE_FLOAT if args.len() >= 2 => {
                types.insert(args[0], SpvType::Scalar((args[1] as usize).div_ceil(8)));
            }
            OP_TYPE_VECTOR if args.len() >= 3 => {
                types.insert(args[0], SpvType::Vector(args[1], args[2] as usize));
            }
            OP_TYPE_MATRIX if args.len() >= 3 => {
                types.insert(args[0], SpvType::Matrix(args[1], args[2] as usize));
            }
            OP_TYPE_ARRAY if args.len() >= 3 => {
                types.insert(args[0], SpvType::Array(args[1], args[2]));
            }
            OP_TYPE_STRUCT if !args.is_empty() => {
                types.insert(args[0], SpvType::Struct(args[1..].to_vec()));
            }
            OP_TYPE_POINTER if args.len() >= 3 => {
                types.insert(args[0], SpvType::Pointer(args[2]));
            }
            OP_CONSTANT if args.len() >= 3 => {
                let lo = u64::from(args[2]);
                let hi = args.get(3).map_or(0, |&w| u64::from(w) << 32);
                constants.insert(args[1], lo | hi);
            }
            OP_VARIABLE if args.len() >= 3 && args[2] == STORAGE_PUSH_CONSTANT => {
                push_ptr_types.push(args[0]);
            }
            OP_DECORATE if args.len() >= 3 && args[1] == DEC_ARRAY_STRIDE => {
                array_strides.insert(args[0], args[2] as usize);
            }
            OP_MEMBER_DECORATE if args.len() >= 4 && args[2] == DEC_OFFSET => {
                member_offsets.insert((args[0], args[1] as usize), args[3] as usize);
            }
            OP_MEMBER_DECORATE if args.len() >= 4 && args[2] == DEC_MATRIX_STRIDE => {
                member_mat_strides.insert((args[0], args[1] as usize), args[3] as usize);
            }
            _ => {}
        }
        i += wc;
    }

    fn size_of_type(
        ty_id: u32,
        types: &HashMap<u32, SpvType>,
        constants: &HashMap<u32, u64>,
        array_strides: &HashMap<u32, usize>,
        member_offsets: &HashMap<(u32, usize), usize>,
        member_mat_strides: &HashMap<(u32, usize), usize>,
    ) -> Result<usize, String> {
        let Some(ty) = types.get(&ty_id) else {
            return Err(format!("unknown SPIR-V type id {ty_id}"));
        };
        match ty {
            SpvType::Scalar(b) => Ok(*b),
            SpvType::Vector(elem, n) => {
                Ok(size_of_type(
                    *elem,
                    types,
                    constants,
                    array_strides,
                    member_offsets,
                    member_mat_strides,
                )? * *n)
            }
            SpvType::Matrix(col, cols) => {
                Ok(size_of_type(
                    *col,
                    types,
                    constants,
                    array_strides,
                    member_offsets,
                    member_mat_strides,
                )? * *cols)
            }
            SpvType::Array(elem, len_id) => {
                let len = *constants
                    .get(len_id)
                    .ok_or_else(|| format!("unknown SPIR-V array length constant {len_id}"))?
                    as usize;
                let stride = match array_strides.get(&ty_id) {
                    Some(&s) => s,
                    None => size_of_type(
                        *elem,
                        types,
                        constants,
                        array_strides,
                        member_offsets,
                        member_mat_strides,
                    )?,
                };
                Ok(stride * len)
            }
            SpvType::Pointer(_) => Ok(8),
            SpvType::Struct(members) => {
                let mut max_end = 0usize;
                for (m_idx, &m_ty) in members.iter().enumerate() {
                    let off = member_offsets.get(&(ty_id, m_idx)).copied().unwrap_or(0);
                    let sz = if let Some(SpvType::Matrix(_, cols)) = types.get(&m_ty)
                        && let Some(&stride) = member_mat_strides.get(&(ty_id, m_idx))
                    {
                        stride * *cols
                    } else {
                        size_of_type(
                            m_ty,
                            types,
                            constants,
                            array_strides,
                            member_offsets,
                            member_mat_strides,
                        )?
                    };
                    max_end = max_end.max(off + sz);
                }
                Ok(max_end)
            }
        }
    }

    let mut max_push = 0usize;
    for ptr_ty in push_ptr_types {
        if let Some(SpvType::Pointer(pointee)) = types.get(&ptr_ty) {
            let sz = size_of_type(
                *pointee,
                &types,
                &constants,
                &array_strides,
                &member_offsets,
                &member_mat_strides,
            )?;
            max_push = max_push.max(sz);
        }
    }
    Ok(max_push)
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
    let compile = |t: &ShaderTarget| {
        let file = format!("{}.slang", t.source);
        let src = shader_dir.join(&file);
        let dst = out_dir.join(&t.output);
        let mut command = Command::new(&compiler);
        if t.precise {
            command.args(["-fp-mode", "precise"]);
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
        if !t.per_primitive.is_empty() {
            let raw = fs::read(&dst).expect("read compiled SPIR-V");
            let patched = inject_per_primitive_ext(&raw, t.per_primitive)
                .unwrap_or_else(|e| panic!("PerPrimitiveEXT patch failed for {file}: {e}"));
            fs::write(&dst, patched).expect("write patched SPIR-V");
        }
    };

    let workers = env::var("NUM_JOBS")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, 6);
    std::thread::scope(|scope| {
        for i in 0..workers {
            let tasks = targets.iter().skip(i).step_by(workers);
            scope.spawn(move || tasks.for_each(compile));
        }
    });

    let mut code = String::new();
    for t in targets {
        let spv_bytes = fs::read(out_dir.join(&t.output)).expect("read compiled SPIR-V");
        let push_bytes = reflect_push_constant_bytes(&spv_bytes).unwrap_or_else(|e| {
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
        let cs = ShaderTarget::cs("foo").output_stem("bar");
        assert_eq!(cs.output, "bar.comp.spv");
        let fs = ShaderTarget::raster("FS", "foo", "fs_main", "fragment", "foo.frag", &[])
            .output_stem("bar.frag");
        assert_eq!(fs.output, "bar.frag.spv");
    }

    #[test]
    fn transitive_watches_ignore_missing_generated_headers() {
        let shader_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shaders");
        let watched = collect_transitive_shader_watches(&shader_dir, &[ShaderTarget::cs("hiz_build")]);
        assert!(!watched.is_empty());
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
        assert!(inject_per_primitive_ext(&raw, &[0]).is_ok());
        let err = inject_per_primitive_ext(&raw, &[1]).unwrap_err();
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
        assert_eq!(reflect_push_constant_bytes(&raw).unwrap(), 20);
    }
}
