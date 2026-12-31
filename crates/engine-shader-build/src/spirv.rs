//! Shared SPIR-V word-stream parser, `PerPrimitiveEXT` bytecode patcher, and
//! push-constant block size reflector used by `engine-shader-build`.

use engine_gpu_abi::bindless::Binding;
use std::collections::{BTreeMap, HashMap, HashSet};

const SPIRV_MAGIC: u32 = 0x0723_0203;

const OP_EXTENSION: u16 = 10;
const OP_EXT_INST_IMPORT: u16 = 11;
const OP_MEMORY_MODEL: u16 = 14;
const OP_CAPABILITY: u16 = 17;
const OP_TYPE_INT: u16 = 21;
const OP_TYPE_FLOAT: u16 = 22;
const OP_TYPE_VECTOR: u16 = 23;
const OP_TYPE_MATRIX: u16 = 24;
const OP_TYPE_IMAGE: u16 = 25;
const OP_TYPE_SAMPLER: u16 = 26;
const OP_TYPE_ARRAY: u16 = 28;
const OP_TYPE_RUNTIME_ARRAY: u16 = 29;
const OP_TYPE_STRUCT: u16 = 30;
const OP_TYPE_POINTER: u16 = 32;
const OP_CONSTANT: u16 = 43;
const OP_VARIABLE: u16 = 59;
const OP_DECORATE: u16 = 71;
const OP_MEMBER_DECORATE: u16 = 72;

const CAP_MESH_SHADING_EXT: u32 = 5283;
const EXT_MESH_SHADER: &[u8] = b"SPV_EXT_mesh_shader";
const DEC_ARRAY_STRIDE: u32 = 6;
const DEC_MATRIX_STRIDE: u32 = 7;
const DEC_LOCATION: u32 = 30;
const DEC_BINDING: u32 = 33;
const DEC_DESCRIPTOR_SET: u32 = 34;
const DEC_OFFSET: u32 = 35;
const DEC_PER_PRIMITIVE_EXT: u32 = 5271;
const STORAGE_INPUT: u32 = 1;
const STORAGE_UNIFORM_CONSTANT: u32 = 0;
const STORAGE_PUSH_CONSTANT: u32 = 9;

fn parse_words(bytes: &[u8]) -> Result<Vec<u32>, String> {
    let (chunks, tail) = bytes.as_chunks::<4>();
    if chunks.len() < 5 || !tail.is_empty() {
        return Err("invalid SPIR-V byte length".into());
    }
    let words: Vec<u32> = chunks.iter().copied().map(u32::from_le_bytes).collect();
    if words[0] != SPIRV_MAGIC {
        return Err("invalid SPIR-V magic".into());
    }
    Ok(words)
}

fn for_each_instruction<'a>(
    words: &'a [u32],
    mut f: impl FnMut(u16, &'a [u32]),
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

fn op_header(word_count: usize, opcode: u16) -> u32 {
    ((word_count as u32) << 16) | u32::from(opcode)
}

fn matches_spv_string(words: &[u32], expected: &[u8]) -> bool {
    words
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .take_while(|&b| b != 0)
        .eq(expected.iter().copied())
}

fn emit_extension(dst: &mut Vec<u32>, name: &[u8]) {
    let word_len = (name.len() + 1).div_ceil(4);
    dst.push(op_header(1 + word_len, OP_EXTENSION));
    for word_idx in 0..word_len {
        let start = word_idx * 4;
        let mut buf = [0u8; 4];
        if start < name.len() {
            let end = (start + 4).min(name.len());
            buf[..end - start].copy_from_slice(&name[start..end]);
        }
        dst.push(u32::from_le_bytes(buf));
    }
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
        OP_EXTENSION if matches_spv_string(args, EXT_MESH_SHADER) => has_ext = true,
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

    rewrite_with_per_primitive(&words, has_cap, has_ext, &targets)
}

fn rewrite_with_per_primitive(
    words: &[u32],
    has_cap: bool,
    has_ext: bool,
    targets: &[u32],
) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(words.len() + 16 + targets.len() * 3);
    out.extend_from_slice(&words[..5]);
    let mut cap_emitted = has_cap;
    let mut ext_emitted = has_ext;
    let mut dec_emitted = false;

    let mut i = 5;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xFFFF) as u16;
        if !cap_emitted && op != OP_CAPABILITY {
            out.push(op_header(2, OP_CAPABILITY));
            out.push(CAP_MESH_SHADING_EXT);
            cap_emitted = true;
        }
        if !ext_emitted && matches!(op, OP_EXT_INST_IMPORT | OP_MEMORY_MODEL) {
            emit_extension(&mut out, EXT_MESH_SHADER);
            ext_emitted = true;
        }
        if !dec_emitted && op == OP_DECORATE {
            for &id in targets {
                out.push(op_header(3, OP_DECORATE));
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

enum SpvType<'a> {
    Scalar(usize),
    Vector(u32, usize),
    Matrix(u32, usize),
    Array(u32, u32),
    RuntimeArray(u32),
    Resource(Binding),
    Struct(&'a [u32]),
    Pointer { storage: u32, pointee: u32 },
}

impl SpvType<'_> {
    fn by_value_children(&self) -> &[u32] {
        match self {
            Self::Struct(members) => members,
            Self::Vector(elem, _) | Self::Matrix(elem, _) | Self::Array(elem, _) => {
                std::slice::from_ref(elem)
            }
            Self::Scalar(_) | Self::Pointer { .. } | Self::Resource(_) | Self::RuntimeArray(_) => {
                &[]
            }
        }
    }
}

#[derive(Default)]
struct PushLayout<'a> {
    types: HashMap<u32, SpvType<'a>>,
    constants: HashMap<u32, u64>,
    array_strides: HashMap<u32, usize>,
    member_offsets: HashMap<(u32, usize), usize>,
    member_mat_strides: HashMap<(u32, usize), usize>,
}

impl PushLayout<'_> {
    fn size(&self, root: u32) -> Result<usize, String> {
        // Evaluate only reachable types, once each. A pending entry marks the active
        // path so cyclic or deeply nested bytecode cannot exhaust the call stack.
        let mut sizes = HashMap::<u32, Option<usize>>::new();
        let mut stack = vec![(root, false)];
        while let Some((id, finish)) = stack.pop() {
            let ty = self
                .types
                .get(&id)
                .ok_or_else(|| format!("unknown SPIR-V type id {id}"))?;
            if !finish {
                match sizes.get(&id) {
                    Some(Some(_)) => continue,
                    Some(None) => return Err(format!("recursive SPIR-V type id {id}")),
                    None => {}
                }
                sizes.insert(id, None);
                stack.push((id, true));
                stack.extend(
                    ty.by_value_children()
                        .iter()
                        .rev()
                        .map(|&child| (child, false)),
                );
                continue;
            }
            let child_size = |child: &u32| sizes[child].expect("child evaluated before parent");
            let overflow = || format!("SPIR-V type {id} byte span overflow");
            let bytes = match ty {
                SpvType::Scalar(bytes) => *bytes,
                SpvType::Vector(elem, count) | SpvType::Matrix(elem, count) => {
                    child_size(elem).checked_mul(*count).ok_or_else(overflow)?
                }
                SpvType::Array(elem, len_id) => {
                    let len = self
                        .constants
                        .get(len_id)
                        .ok_or_else(|| format!("unknown SPIR-V array length constant {len_id}"))?;
                    let len = usize::try_from(*len).map_err(|_| overflow())?;
                    let size = child_size(elem);
                    let stride = self.array_strides.get(&id).copied().unwrap_or(size);
                    if len == 0 || stride < size {
                        return Err(format!(
                            "invalid SPIR-V array {id} length {len} or stride {stride}"
                        ));
                    }
                    stride.checked_mul(len).ok_or_else(overflow)?
                }
                SpvType::Resource(_) | SpvType::RuntimeArray(_) => {
                    return Err(format!("invalid inline SPIR-V push type {id}"));
                }
                SpvType::Pointer { .. } => 8,
                SpvType::Struct(members) => {
                    let mut end = 0;
                    for (index, member) in members.iter().enumerate() {
                        let key = (id, index);
                        let offset = self.member_offsets.get(&key).ok_or_else(|| {
                            format!("missing Offset for SPIR-V struct {id} member {index}")
                        })?;
                        let size = match (&self.types[member], self.member_mat_strides.get(&key)) {
                            (SpvType::Matrix(_, cols), Some(stride)) => {
                                stride.checked_mul(*cols).ok_or_else(overflow)?
                            }
                            _ => child_size(member),
                        };
                        end = end.max(offset.checked_add(size).ok_or_else(overflow)?);
                    }
                    end
                }
            };
            sizes.insert(id, Some(bytes));
        }
        Ok(sizes[&root].expect("evaluated root type"))
    }
}

// Decorations precede declarations. Check only descriptors used in the compiled
// entry point. Slang trims unused heaps from each variant.
#[derive(Default)]
struct Descriptor {
    set: Option<u32>,
    binding: Option<u32>,
    pointer: Option<u32>,
    repeated: bool,
}

fn check_descriptors(
    descriptors: BTreeMap<u32, Descriptor>,
    types: &HashMap<u32, SpvType<'_>>,
) -> Result<(), String> {
    let mut used = HashSet::new();
    for (id, desc) in descriptors {
        if desc.set != Some(0) || desc.repeated {
            return Err(format!(
                "descriptor %{id} needs one set 0 and one binding, got set {:?} and binding {:?}",
                desc.set, desc.binding
            ));
        }
        let kind = desc
            .pointer
            .and_then(|ptr| types.get(&ptr))
            .and_then(|pointer| match pointer {
                SpvType::Pointer {
                    storage: STORAGE_UNIFORM_CONSTANT,
                    pointee,
                } => types.get(pointee),
                _ => None,
            })
            .and_then(|array| match array {
                SpvType::RuntimeArray(element) => types.get(element),
                _ => None,
            });
        let Some(SpvType::Resource(kind)) = kind else {
            return Err(format!(
                "descriptor %{id} must point to a runtime array of 2D images or samplers"
            ));
        };
        let expected = *kind as u32;
        if desc.binding != Some(expected) || !used.insert(expected) {
            return Err(format!(
                "descriptor %{id} ({kind:?}) needs unique binding {expected}, got {:?}",
                desc.binding
            ));
        }
    }
    Ok(())
}

/// Check the global descriptor ABI and resolve the byte span of push constants
/// from the same instruction stream. Rust checks each span at its call site.
pub(crate) fn reflect_shader_interface(bytes: &[u8]) -> Result<usize, String> {
    let words = parse_words(bytes)?;
    let mut layout = PushLayout::default();
    let mut push_ptr_types = Vec::<u32>::new();
    let mut descriptors = BTreeMap::<u32, Descriptor>::new();

    for_each_instruction(&words, |op, args| match op {
        OP_TYPE_INT | OP_TYPE_FLOAT if args.len() >= 2 => {
            layout
                .types
                .insert(args[0], SpvType::Scalar((args[1] as usize).div_ceil(8)));
        }
        OP_TYPE_VECTOR if args.len() >= 3 => {
            layout
                .types
                .insert(args[0], SpvType::Vector(args[1], args[2] as usize));
        }
        OP_TYPE_MATRIX if args.len() >= 3 => {
            layout
                .types
                .insert(args[0], SpvType::Matrix(args[1], args[2] as usize));
        }
        OP_TYPE_IMAGE if matches!(args, [_, _, 1, _, 0, 0, 1 | 2, _, ..]) => {
            // Dim 2D, non-arrayed, single sample. The Sampled operand selects read or write.
            let kind = if args[6] == 1 {
                Binding::Sampled
            } else {
                Binding::Storage
            };
            layout.types.insert(args[0], SpvType::Resource(kind));
        }
        OP_TYPE_SAMPLER if !args.is_empty() => {
            layout
                .types
                .insert(args[0], SpvType::Resource(Binding::Samplers));
        }
        OP_TYPE_RUNTIME_ARRAY if args.len() >= 2 => {
            layout.types.insert(args[0], SpvType::RuntimeArray(args[1]));
        }
        OP_TYPE_ARRAY if args.len() >= 3 => {
            layout
                .types
                .insert(args[0], SpvType::Array(args[1], args[2]));
        }
        OP_TYPE_STRUCT if !args.is_empty() => {
            layout.types.insert(args[0], SpvType::Struct(&args[1..]));
        }
        OP_TYPE_POINTER if args.len() >= 3 => {
            layout.types.insert(
                args[0],
                SpvType::Pointer {
                    storage: args[1],
                    pointee: args[2],
                },
            );
        }
        OP_CONSTANT if args.len() >= 3 => {
            let lo = u64::from(args[2]);
            let hi = args.get(3).map_or(0, |&w| u64::from(w) << 32);
            layout.constants.insert(args[1], lo | hi);
        }
        OP_DECORATE if args.len() >= 3 && matches!(args[1], DEC_BINDING | DEC_DESCRIPTOR_SET) => {
            let d = descriptors.entry(args[0]).or_default();
            let field = if args[1] == DEC_BINDING {
                &mut d.binding
            } else {
                &mut d.set
            };
            d.repeated |= field.replace(args[2]).is_some();
        }
        OP_VARIABLE if args.len() >= 3 && args[2] == STORAGE_UNIFORM_CONSTANT => {
            let d = descriptors.entry(args[1]).or_default();
            d.repeated |= d.pointer.replace(args[0]).is_some();
        }
        OP_VARIABLE if args.len() >= 3 && args[2] == STORAGE_PUSH_CONSTANT => {
            push_ptr_types.push(args[0]);
        }
        OP_DECORATE if args.len() >= 3 && args[1] == DEC_ARRAY_STRIDE => {
            layout.array_strides.insert(args[0], args[2] as usize);
        }
        OP_MEMBER_DECORATE if args.len() >= 4 && args[2] == DEC_OFFSET => {
            layout
                .member_offsets
                .insert((args[0], args[1] as usize), args[3] as usize);
        }
        OP_MEMBER_DECORATE if args.len() >= 4 && args[2] == DEC_MATRIX_STRIDE => {
            layout
                .member_mat_strides
                .insert((args[0], args[1] as usize), args[3] as usize);
        }
        _ => {}
    })?;

    check_descriptors(descriptors, &layout.types)?;
    let mut max_push = 0;
    for ptr in push_ptr_types {
        if let Some(SpvType::Pointer {
            storage: STORAGE_PUSH_CONSTANT,
            pointee: block,
        }) = layout.types.get(&ptr)
            && matches!(layout.types.get(block), Some(SpvType::Struct(_)))
        {
            max_push = max_push.max(layout.size(*block)?);
        } else {
            return Err(format!("invalid SPIR-V push-constant pointer type {ptr}"));
        }
    }
    Ok(max_push)
}
