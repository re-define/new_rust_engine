//! Shared SPIR-V word-stream parser, `PerPrimitiveEXT` bytecode patcher, and
//! push-constant block size reflector used by `engine-shader-build`.

use std::collections::{HashMap, HashSet};

const SPIRV_MAGIC: u32 = 0x0723_0203;

const OP_EXTENSION: u16 = 10;
const OP_EXT_INST_IMPORT: u16 = 11;
const OP_MEMORY_MODEL: u16 = 14;
const OP_CAPABILITY: u16 = 17;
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

const CAP_MESH_SHADING_EXT: u32 = 5283;
const DEC_ARRAY_STRIDE: u32 = 6;
const DEC_MATRIX_STRIDE: u32 = 7;
const DEC_LOCATION: u32 = 30;
const DEC_OFFSET: u32 = 35;
const DEC_PER_PRIMITIVE_EXT: u32 = 5271;
const STORAGE_INPUT: u32 = 1;
const STORAGE_PUSH_CONSTANT: u32 = 9;

fn parse_words(bytes: &[u8]) -> Result<Vec<u32>, String> {
    if bytes.len() < 20 || !bytes.len().is_multiple_of(4) {
        return Err("invalid SPIR-V byte length".into());
    }
    let words: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    if words[0] != SPIRV_MAGIC {
        return Err("invalid SPIR-V magic".into());
    }
    Ok(words)
}

fn for_each_instruction(
    words: &[u32],
    mut f: impl FnMut(u16, &[u32]),
) -> Result<(), String> {
    let mut i = 5usize;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xFFFF) as u16;
        if wc == 0 || i + wc > words.len() {
            return Err("corrupt SPIR-V stream".into());
        }
        f(op, &words[i + 1..i + wc]);
        i += wc;
    }
    Ok(())
}

/// Inject `OpCapability MeshShadingEXT`, `OpExtension "SPV_EXT_mesh_shader"`, and
/// `OpDecorate %inVar PerPrimitiveEXT` on fragment shader input variables whose `Location`
/// matches `locations` (required when pairing Slang fragment shaders with `out primitives` mesh shaders).
pub(crate) fn inject_per_primitive_ext(bytes: &[u8], locations: &[u32]) -> Result<Vec<u8>, String> {
    if locations.is_empty() {
        return Ok(bytes.to_vec());
    }
    let words = parse_words(bytes)?;

    let mut has_cap = false;
    let mut has_ext = false;
    let mut input_vars = HashSet::new();
    let mut var_location = HashMap::<u32, u32>::new();
    let mut member_locations = HashSet::<u32>::new();
    let mut already_per_prim = HashSet::new();

    for_each_instruction(&words, |op, args| match op {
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
    })?;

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

    let mut i = 5;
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
pub(crate) fn reflect_push_constant_bytes(bytes: &[u8]) -> Result<usize, String> {
    let words = parse_words(bytes)?;

    #[derive(Clone)]
    enum SpvType {
        Scalar(usize),
        Vector(u32, usize),
        Matrix(u32, usize),
        Array(u32, u32),
        Struct(Vec<u32>),
        Pointer(u32),
    }

    let mut types = HashMap::<u32, SpvType>::new();
    let mut constants = HashMap::<u32, u64>::new();
    let mut array_strides = HashMap::<u32, usize>::new();
    let mut member_offsets = HashMap::<(u32, usize), usize>::new();
    let mut member_mat_strides = HashMap::<(u32, usize), usize>::new();
    let mut push_ptr_types = Vec::<u32>::new();

    for_each_instruction(&words, |op, args| match op {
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
    })?;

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
