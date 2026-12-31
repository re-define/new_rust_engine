use super::*;

#[test]
fn stage_controls_the_command_binding_and_artifact() {
    let nested = ShaderTarget::cs("geometry/hiz_build");
    assert_eq!(nested.source, "geometry/hiz_build");
    assert_eq!(nested.symbol, "HIZ_BUILD_COMP");
    assert_eq!(nested.output, "hiz_build.comp.spv");
    for (stage, entry, compiler_name, artifact, symbol) in [
        (
            ShaderStage::Compute,
            "cs_main",
            "compute",
            "vis.comp.spv",
            "VIS_COMP",
        ),
        (
            ShaderStage::Vertex,
            "vs_main",
            "vertex",
            "vis.vert.spv",
            "VIS_VERT",
        ),
        (
            ShaderStage::Fragment,
            "fs_main",
            "fragment",
            "vis.frag.spv",
            "VIS_FRAG",
        ),
        (
            ShaderStage::Mesh,
            "ms_main",
            "mesh",
            "vis.mesh.spv",
            "VIS_MESH",
        ),
        (
            ShaderStage::Task,
            "as_main",
            "task",
            "vis.task.spv",
            "VIS_TASK",
        ),
    ] {
        let t = ShaderTarget::new("vis", "geometry/vis", entry, stage, &[]);
        let cmd = compiler_command(OsStr::new("slangc"), &t, Path::new("shaders"), None);
        let args = cmd.get_args().collect::<Vec<_>>();
        assert!(
            args.windows(4)
                .any(|a| a == ["-entry", entry, "-stage", compiler_name]),
            "{stage:?}"
        );
        assert_eq!(t.symbol, symbol);
        assert_eq!(t.output, artifact);
    }
}

#[test]
fn variant_validation_distinguishes_compiler_inputs_from_aliases() {
    let target = |name| ShaderTarget::cs_entry(name, "lighting/gi", "cs_main");
    let base = target("gi").define("RT", "1").define("FIXED", "0");
    let verify = |t| validate_targets(&[base.clone(), t]);
    verify(target("gi_fixed").define("FIXED", "1").define("RT", "1")).unwrap();
    verify(
        target("gi_precise")
            .define("RT", "1")
            .define("FIXED", "0")
            .precise(),
    )
    .unwrap();
    for (bad, expected) in [
        (target("gi"), "duplicate shader binding"),
        (target("GI"), "duplicate shader binding"),
        (target("../alias"), "invalid shader target"),
        (
            target("extra").define("RT", "0").define("RT", "1"),
            "define RT",
        ),
        (
            target("alias").define("FIXED", "0").define("RT", "1"),
            "GI_COMP and ALIAS_COMP",
        ),
    ] {
        let error = verify(bad).unwrap_err();
        assert!(error.contains(expected), "expected {expected} in {error}");
    }
}

#[test]
fn transitive_watches_ignore_missing_generated_headers() {
    let shader_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shaders");
    let entries = [
        "geometry/hiz_build.slang",
        "tests/test_ray.slang",
        "post/hud.slang",
        "effects/niagara_common.slang",
    ];
    let watched = shader_dependencies(&shader_dir, entries).unwrap();
    let repeated = entries.into_iter().rev().chain(entries);
    assert_eq!(shader_dependencies(&shader_dir, repeated).unwrap(), watched);
    for path in [
        "geometry/hiz_build.slang",
        "core/common.slang",          // import
        "core/visbuf.slang",          // transitive root include
        "raytracing/ray_query.slang", // include relative to tests/
    ] {
        assert!(
            watched.contains(&clean_watch_path(&shader_dir.join(path))),
            "{path}"
        );
    }
    assert!(watched.iter().all(|p| p.is_file()));
    assert!(!watched.iter().any(|p| {
        p.file_name().is_some_and(|n| {
            n == "engine_layout.slang"
                || n == "engine_structs.slang"
                || n == "hud_structs.slang"
                || n == "vfx_structs.slang"
        })
    }));
}

#[test]
fn dependency_scan_preserves_local_precedence_and_read_context() {
    let root = clean_watch_path(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shaders"));
    let local = root.join("core");
    let common = local.join("common.slang");
    for directive in [
        "# include \"common.slang\"",
        "import\tcore.common; // shared",
    ] {
        let mut watched = BTreeSet::new();
        assert_eq!(
            dependency_path(directive, &local, &root, &watched).as_ref(),
            Some(&common)
        );
        watched.insert(common.clone());
        assert_eq!(dependency_path(directive, &local, &root, &watched), None);
    }
    let err = shader_dependencies(&root, ["missing_entry.slang"]).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    assert!(err.to_string().contains("missing_entry.slang"), "{err}");
}

#[test]
fn per_primitive_patch_is_idempotent_and_rejects_missing_inputs() {
    let raw = spv_module(&[
        (14, &[0, 1]),      // OpMemoryModel Logical GLSL450
        (71, &[10, 30, 0]), // OpDecorate %10 Location 0
        (59, &[9, 10, 1]),  // OpVariable %9 %10 Input
        (71, &[11, 30, 1]), // Outputs must not count as inputs.
        (59, &[9, 11, 3]),
        (72, &[12, 0, 30, 2]), // MemberDecorate %12 0 Location 2
    ]);
    let patched = spirv::inject_per_primitive_ext(&raw, &[0]).unwrap();
    let mut expected = spv_module(&[(17, &[5283])]); // OpCapability MeshShadingEXT
    expected.extend((6_u32 << 16 | 10).to_le_bytes());
    expected.extend(b"SPV_EXT_mesh_shader\0");
    expected.extend(&raw[20..32]); // Memory model before annotations.
    expected.extend(&spv_module(&[(71, &[10, 5271])])[20..]);
    expected.extend(&raw[32..]);
    assert_eq!(patched, expected);
    assert_eq!(
        spirv::inject_per_primitive_ext(&patched, &[0]).unwrap(),
        patched
    );
    for (location, detail) in [(1, "not found"), (2, "OpMemberDecorate")] {
        let err = spirv::inject_per_primitive_ext(&raw, &[location]).unwrap_err();
        assert!(err.contains(detail), "{err}");
    }
}

#[test]
fn reflect_checks_descriptor_sets_kinds_and_unbounded_arrays() {
    let module = |set, binding, sampled, array| {
        spv_module(&[
            (71, &[5, 34, set]), // DescriptorSet
            (71, &[5, 33, binding]),
            (22, &[1, 32]),
            (25, &[2, 1, 1, 2, 0, 0, sampled, 0]), // 2D float image
            (29, &[3, 2]),                         // runtime array of images
            (32, &[4, 0, array]),
            (59, &[4, 5, 0]),
        ])
    };
    for (binding, kind) in [(Binding::Sampled, 1), (Binding::Storage, 2)] {
        let b = binding as u32;
        let reflect =
            |set, sampled, array| spirv::reflect_shader_interface(&module(set, b, sampled, array));
        assert_eq!(reflect(0, kind, 3).unwrap(), 0);
        for (error, expected) in [
            (reflect(1, kind, 3), "set"),
            (reflect(0, 3 - kind, 3), "binding"),
            (reflect(0, kind, 2), "array"),
        ] {
            let message = error.unwrap_err();
            assert!(
                message.contains(expected) && message.contains("%5"),
                "{message}"
            );
        }
    }
    let sampler = |decorations: &[(u16, &[u32])]| {
        let mut raw = spv_module(decorations);
        let block = spv_module(&[
            (26, &[2]),
            (29, &[3, 2]),
            (32, &[4, 0, 3]),
            (59, &[4, 5, 0]),
        ]);
        raw.extend_from_slice(&block[20..]);
        spirv::reflect_shader_interface(&raw)
    };
    let set = (71, [5, 34, 0].as_slice());
    let binding = (71, [5, 33, Binding::Samplers as u32].as_slice());
    sampler(&[set, binding]).unwrap();
    for decorations in [&[binding][..], &[set], &[set, binding, binding]] {
        let error = sampler(decorations).unwrap_err();
        assert!(error.contains("%5") && error.contains("binding"), "{error}");
    }
}

#[test]
fn reflect_push_constant_bytes_computes_exact_struct_span() {
    let raw = spv_module(&[
        (21, &[1, 64, 0]),
        (21, &[2, 32, 0]),
        (30, &[3, 1, 1, 2]), // { u64 @0, u64 @8, u32 @16 }
        (32, &[4, 9, 3]),
        (59, &[4, 5, 9]),
        (72, &[3, 0, 35, 0]),
        (72, &[3, 1, 35, 8]),
        (72, &[3, 2, 35, 16]),
    ]);
    assert_eq!(spirv::reflect_shader_interface(&raw).unwrap(), 20);
    // Missing the last Offset must not silently place that member at byte zero.
    let missing = &raw[..raw.len() - 5 * 4];
    assert!(
        spirv::reflect_shader_interface(missing)
            .unwrap_err()
            .contains("missing Offset")
    );
}

#[test]
fn reflect_resolves_shared_structs_and_strides_but_rejects_by_value_cycles() {
    let module = |elem| {
        spv_module(&[
            (22, &[1, 32]),   // float
            (23, &[2, 1, 3]), // float3
            (24, &[3, 2, 2]), // two columns
            (30, &[4, 3]),
            (72, &[4, 0, 35, 0]),
            (72, &[4, 0, 7, 16]), // MatrixStride 16 = 32 B total
            (21, &[5, 32, 0]),
            (43, &[5, 6, 2]),
            (28, &[7, elem, 6]), // two elements, potentially self-referential
            (71, &[7, 6, 40]),   // ArrayStride 40
            (30, &[8, 4, 7]),
            (72, &[8, 0, 35, 0]),
            (72, &[8, 1, 35, 32]),
            (32, &[9, 9, 8]),
            (59, &[9, 10, 9]),
        ])
    };
    assert_eq!(spirv::reflect_shader_interface(&module(4)).unwrap(), 112);
    let error = spirv::reflect_shader_interface(&module(8)).unwrap_err();
    assert!(error.contains("recursive SPIR-V type id 8"), "{error}");
}

fn spv_module(instructions: &[(u16, &[u32])]) -> Vec<u8> {
    let mut words = vec![0x0723_0203, 0x0001_0600, 0, 32, 0];
    for &(opcode, args) in instructions {
        words.push(((args.len() as u32 + 1) << 16) | u32::from(opcode));
        words.extend_from_slice(args);
    }
    words.into_iter().flat_map(u32::to_le_bytes).collect()
}

#[test]
fn reflect_rejects_overflowing_array_spans() {
    let raw = spv_module(&[
        (21, &[1, 64, 0]),         // %1 = uint64
        (43, &[1, 2, 0, 1 << 30]), // %2 = 2^62
        (28, &[3, 1, 2]),          // %3 = array<uint64, %2>
        (71, &[3, 6, 8]),          // ArrayStride 8
        (30, &[4, 3]),
        (72, &[4, 0, 35, 0]),
        (32, &[5, 9, 4]),
        (59, &[5, 6, 9]),
    ]);
    let err = spirv::reflect_shader_interface(&raw).unwrap_err();
    assert!(err.contains("overflow") && err.contains("3"), "{err}");
}

#[test]
fn reflect_rejects_inconsistent_push_types() {
    for (storage, block) in [(1, 2), (9, 1)] {
        let raw = spv_module(&[
            (21, &[1, 32, 0]),
            (30, &[2, 1]),
            (72, &[2, 0, 35, 0]),
            (32, &[3, storage, block]),
            (59, &[3, 4, 9]), // PushConstant requires a PushConstant pointer to a struct.
        ]);
        let err = spirv::reflect_shader_interface(&raw).unwrap_err();
        assert!(err.contains("pointer") && err.contains("3"), "{err}");
    }
}
