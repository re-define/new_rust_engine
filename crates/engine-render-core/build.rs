use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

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
    const OP_VARIABLE: u16 = 59;
    const CAP_MESH_SHADING_EXT: u32 = 5283;
    const DEC_LOCATION: u32 = 30;
    const DEC_PER_PRIMITIVE_EXT: u32 = 5271;
    const STORAGE_INPUT: u32 = 1;

    let mut has_cap = false;
    let mut has_ext = false;
    let mut input_vars = HashSet::new();
    let mut var_location = HashMap::<u32, u32>::new();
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
            _ => {}
        }
        i += wc;
    }

    let mut targets: Vec<u32> = input_vars
        .into_iter()
        .filter(|id| {
            var_location
                .get(id)
                .is_some_and(|loc| locations.contains(loc))
                && !already_per_prim.contains(id)
        })
        .collect();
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

#[path = "src/layout.rs"]
mod layout;

#[path = "src/lighting_luts/blue_noise.rs"]
mod blue_noise;
mod shader_catalog;
use shader_catalog::Target;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shader_dir = manifest_dir.join("../../shaders");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed={}", shader_dir.display());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=shader_catalog.rs");
    println!("cargo:rerun-if-changed=src/lighting_luts/blue_noise.rs");

    let compiler = env::var_os("SLANGC").unwrap_or_else(|| "slangc".into());
    println!("cargo:rerun-if-changed=src/layout.rs");
    println!("cargo:rerun-if-changed=../engine-assets/src/dag_bvh/limits.rs");
    println!("cargo:rerun-if-env-changed=SLANGC");
    let constants = [
        ("VIS_DIRECT_PRIM_BITS", layout::VIS_DIRECT_PRIM_BITS),
        ("VIS_INDEXED_PRIM_BITS", layout::VIS_INDEXED_PRIM_BITS),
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
        ("VF_W", layout::FOG_TILE[0]),
        ("VF_H", layout::FOG_TILE[1]),
        ("VF_SIDE", layout::FOG_ATLAS_SIDE),
        ("VSM_LEVELS", layout::VSM_PAGE_WIDTHS.len() as u32),
        ("FAR_RECEIVER_SIDE", layout::FAR_RECEIVER_SIDE),
        ("MATERIAL_MODEL_COUNT", layout::MATERIAL_MODEL_COUNT as u32),
        (
            "MATERIAL_PBR_EXTENDED",
            layout::MATERIAL_PBR_EXTENDED as u32,
        ),
        ("MATERIAL_BIN_COUNT", layout::MATERIAL_BIN_COUNT as u32),
        ("GEOM_ROOT_BANK_PAGES", layout::GEOM_ROOT_BANK_PAGES),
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
        .chain(layout::lighting_stride::SLANG.iter().copied())
        .map(|(name, value)| format!("static const uint {name} = {value}u;\n"))
        .collect();
    fs::write(out_dir.join("engine_layout.slang"), header).expect("write shared GPU layout");
    let (targets, table) = shader_catalog::catalog();
    let mut outputs = HashSet::new();
    let mut symbols = HashSet::new();
    for t in &targets {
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
    let compile = |t: &Target| {
        let file = format!("{}.slang", t.source);
        let src = shader_dir.join(&file);
        let dst = out_dir.join(&t.output);
        let entry = t.entry;
        let stage = t.stage;
        let per_prim_locs = t.per_primitive;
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
            .arg(entry)
            .arg("-stage")
            .arg(stage)
            .arg("-o")
            .arg(&dst)
            .status()
            .expect("invoke slangc");
        assert!(status.success(), "slangc failed on {file}:{entry}");
        if !per_prim_locs.is_empty() {
            let raw = fs::read(&dst).expect("read compiled SPIR-V");
            let patched = inject_per_primitive_ext(&raw, per_prim_locs)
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
        scope.spawn(|| {
            // Changing a shader should not re-bake millions of noise ranks.
            let atlas = out_dir.join("stbn.rgba8");
            let stamp = out_dir.join("stbn.source");
            let key = format!(
                "{}x{}:{}",
                layout::NOISE_TILE_SIDE,
                layout::NOISE_FRAMES_PER_ROW,
                include_str!("src/lighting_luts/blue_noise.rs")
            );
            let size = 4 * u64::from(layout::NOISE_ATLAS_SIDE).pow(2);
            if fs::metadata(&atlas).is_ok_and(|m| m.len() == size)
                && fs::read_to_string(&stamp).is_ok_and(|s| s == key)
            {
                return;
            }
            fs::write(atlas, blue_noise::bake()).expect("write sampling atlas");
            fs::write(stamp, key).expect("write sampling source stamp");
        });
        for i in 0..workers {
            let tasks = targets.iter().skip(i).step_by(workers);
            scope.spawn(move || tasks.for_each(compile));
        }
    });
    let mut code = String::new();
    for t in &targets {
        code.push_str(&format!(
            "pub const {}: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{}\"));\n",
            t.symbol, t.output
        ));
    }
    fs::write(out_dir.join("compute_pipelines.rs"), table).unwrap();
    fs::write(out_dir.join("compiled_shaders.rs"), code).unwrap();
}
