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
    let watched =
        collect_transitive_shader_watches(&shader_dir, &[ShaderTarget::cs("geometry/hiz_build")]);
    assert!(
        watched.len() >= 2,
        "expected hiz_build and imported core.common"
    );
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
        0x0723_0203,
        0x0001_0600,
        0,
        20,
        0,
        (3 << 16) | 14,
        0,
        1, // OpMemoryModel Logical GLSL450
        (4 << 16) | 71,
        10,
        30,
        0, // OpDecorate %10 Location 0
        (4 << 16) | 59,
        9,
        10,
        1, // OpVariable %9 %10 Input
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
        0x0723_0203,
        0x0001_0600,
        0,
        20,
        0,
        (4 << 16) | 21,
        1,
        64,
        0, // OpTypeInt %1 64 0
        (4 << 16) | 21,
        2,
        32,
        0, // OpTypeInt %2 32 0
        (5 << 16) | 30,
        3,
        1,
        1,
        2, // OpTypeStruct %3 %1 %1 %2
        (4 << 16) | 32,
        4,
        9,
        3, // OpTypePointer %4 PushConstant %3
        (4 << 16) | 59,
        4,
        5,
        9, // OpVariable %4 %5 PushConstant
        (5 << 16) | 72,
        3,
        0,
        35,
        0, // MemberDecorate %3 0 Offset 0
        (5 << 16) | 72,
        3,
        1,
        35,
        8, // MemberDecorate %3 1 Offset 8
        (5 << 16) | 72,
        3,
        2,
        35,
        16, // MemberDecorate %3 2 Offset 16
    ];
    let raw: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    assert_eq!(spirv::reflect_push_constant_bytes(&raw).unwrap(), 20);
    // Missing the last Offset must not silently place that member at byte zero.
    let missing = &raw[..raw.len() - 5 * 4];
    assert!(
        spirv::reflect_push_constant_bytes(missing)
            .unwrap_err()
            .contains("missing Offset")
    );
}
