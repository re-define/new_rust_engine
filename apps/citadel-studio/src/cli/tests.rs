use super::{Mode, Options};
use anyhow::Result;
use engine_harness::benchmark::QueueCheck;
use engine_render_api::{
    CloudMode, DirectMode, IndirectMode, LightSamples, ParticleMode, PcgMode, RadianceMode,
    RayAccelBackend, ReflectionCache, RenderOptions, SecondaryRays, ShadowMode, SurfaceMode,
};
use engine_runtime::{GpuProfileMode, telemetry::DebugViewId};
use std::path::PathBuf;

fn parse(line: &str) -> Result<Options> {
    Options::parse(line.split_whitespace().map(String::from))
}

#[test]
fn rejects_invalid_arguments_before_loading_a_scene() {
    for line in [
        "--scene",
        "--benchmark --width 1",
        "--benchmark 0",
        "--check-queues standard",
        "--benchmark 3 --check-queues unknown",
        "--benchmark 40 --check-queues vsm",
        "--check-queues vsm --shadows off --benchmark 40",
        "--camera",
        "--camera route.json --bake-dags",
        "--camera route.json --list-scenes",
        "--dag-flat",
        "--benchmark 3 --sw-triangle-px 65",
        "--benchmark 3 --sw-brick-px NaN",
        "--benchmark 3 --dag-expand 32769",
        "--benchmark 3 --dag-hiz maybe",
        "--system-graphs",
        "--system-graphs out --graph-frame 0",
        "--system-graphs out --benchmark 3",
        "--graph-frame 2",
        "--height 0",
        "--width 15",
        "--width 4294967295",
        "--unknown",
        "--particles dust",
        "--shadows mega --benchmark 1 --shadow-job-limit 1",
        "--gi invalid",
        "--aa unknown",
        "--aa taa --denoise rr",
        "--dlss-quality quality --aa taa",
        "--aa dlaa --dlss-quality quality",
        "--dlss-quality native",
        "--denoise unknown",
        "--exposure fixed NaN",
        "--exposure fixed 1000",
        "--exposure physical 2 0 200",
        "--exposure physical 2 0.05 -1",
        "--exposure physical 2",
        "--exposure brightness",
        "--clouds fog",
        "--transmission full",
        "--pcg invalid",
        "--direct invalid",
        "--ray-backend invalid",
        "--list-scenes --bake-dags",
        "--gpu-overlap",
        "--gpu-profile out.csv",
        "--gpu-memory-report out.csv",
        "--gpu-budget-mib 128",
        "--benchmark 3 --gpu-budget-mib 0",
        "--benchmark 3 --gpu-budget-mib 18446744073709551615",
        "--benchmark 3 --gpu-profile out.csv --gpu-memory-report ./out.csv",
        "--stream-report view.csv",
        "--record-video out.mp4 --stream-report ./out.mp4",
        "--record-video out.mp4 --stream-report data.csv --gpu-profile gpu.csv",
        "--shots out --stream-report data.csv",
        "--benchmark 3 --stream-report ./a.csv --trace a.csv",
        "--record-video a --fps 0",
        "--record-video a --seconds NaN",
        "--record-video a --width 319",
        "--keyframes-dir test",
    ] {
        assert!(parse(line).is_err(), "{line}");
    }
}

#[test]
fn reference_tours_reject_overrides_in_either_order() -> Result<()> {
    for line in [
        "--quality-gate",
        "--scene combat --quality-gate out",
        "--quality-gate out --scene ./meadow",
        "--quality-gate out --benchmark 60",
        "--camera path.json --quality-gate out",
        "--quality-gate out --width 640",
        "--hud --quality-gate out",
        "--quality-gate out --hour 13.5",
        "--aa dlss --quality-gate out",
        "--npcs 0 --quality-gate out",
        "--quality-gate out --resource-report out/quality.json",
    ] {
        assert!(parse(line).is_err(), "{line}");
    }
    let gate = parse("--scene meadow --quality-gate out --validate-resources")?;
    assert!(matches!(gate.mode, Mode::QualityGate(_)));
    assert!(parse("--quality-gate out")?.validation);
    let diagnostic = parse("--hour 13.5 --flicker-audit out --width 640")?;
    assert!(matches!(diagnostic.mode, Mode::Audit(_)));
    Ok(())
}

#[test]
fn trace_is_optional_and_paths_are_distinct() -> Result<()> {
    let opts = parse("--trace t.json --trace-stride 4 --benchmark 16 --gpu-profile cpu.csv")?;
    assert_eq!(opts.trace_stride, Some(4));
    let video = parse("--record-video a.mp4 --hour 13 --stream-report frames.csv")?;
    assert_eq!(video.hour, Some(13.));
    assert_eq!(video.stream_report, Some(PathBuf::from("frames.csv")));
    assert_eq!(parse("--benchmark 120 --hour 0")?.hour, Some(0.));
    assert!(
        parse("--check-queues vsm --shadows vsm --benchmark 40")?
            .benchmark
            .check_queues
            == Some(QueueCheck::Vsm)
    );
    assert!(parse("--benchmark 120 --at 0.5").is_err());
    assert!(parse("--list-scenes --hour 12").is_err());
    assert!(parse("--hour NaN").is_err());
    assert!(parse("--hour 24.01").is_err());
    assert!(parse("--resource-report gpu.json")?.validation);
    assert!(parse("--resource-report log --trace ./log").is_err());
    assert!(parse("--validate-resources --list-scenes").is_err());
    for args in [
        "--trace-stride 2",
        "--trace t --trace-stride 0",
        "--trace t --benchmark 1 --gpu-memory-report ./t",
        "--trace t --bake-dags",
        "--trace t --record-video t",
    ] {
        assert!(parse(args).is_err(), "{args}");
    }
    Ok(())
}

#[test]
fn studio_outputs_cannot_replace_inputs_or_generated_graphs() -> Result<()> {
    for line in [
        "--camera camera.json --trace ./camera.json",
        "--camera camera.json --record-video camera.json",
        "--scene ./custom.json --benchmark 2 --gpu-profile custom.json",
        "--scene ../../scenes/meadow --resource-report ../../scenes/meadow/scene.json",
        "--scene combat --trace ../../scenes/afterlight/combat.json",
        "--system-graphs out --trace out/world.json",
        "--system-graphs out --resource-report out/./render.json",
        "--system-graphs out --trace out/systems.html",
        "--system-graphs out --trace out",
        "--record-video a.mp4 --keyframes-dir ./a.mp4",
        "--record-video out/shot_0000.png --keyframes-dir out",
        "--record-video a.mp4 --keyframes-dir out --trace out/shot_0899.png",
        "--shots out --at 0.8 --at 1 --resource-report out/shot_01.png",
        "--trace future/report --resource-report future/report/report.json",
    ] {
        assert!(parse(line).is_err(), "{line}");
    }
    #[cfg(windows)]
    assert!(parse("--system-graphs out --trace OUT/Render.JSON").is_err());
    parse("--system-graphs out --trace out/trace.json --resource-report out/memory.json")?;
    parse("--camera camera.json --record-video data/camera.json")?;
    parse("--shots out --at 0.8 --trace out/shot_01.png")?;
    parse("--record-video a.mp4 --keyframes-dir out --trace out/shot_0001.png")?;
    Ok(())
}

#[test]
fn studio_scene_authored_capture_names_are_checked_before_diagnostics() -> Result<()> {
    let shots = [("ridge", 0.25, false), ("return", 0.75, true)];
    for line in [
        "--shots out --trace out/shot_01.png",
        "--flicker-audit out --trace out/frame8_ridge.png",
        "--flicker-audit out --resource-report out/visibility_return.csv",
        "--flicker-audit out --trace out/heatmap_held_jitter.png",
    ] {
        let options = parse(line)?;
        assert!(
            options.validate_distinct_outputs(Some(&shots)).is_err(),
            "{line}"
        );
    }
    let options =
        parse("--flicker-audit out --trace out/debug.json --resource-report out/resources.json")?;
    options.validate_distinct_outputs(Some(&shots))?;
    let error = options.unverified_reports(anyhow::anyhow!("scene loading failed"));
    let detail = format!("{error:#}");
    for field in [
        "--trace",
        "debug.json",
        "--resource-report",
        "resources.json",
        "scene loading failed",
    ] {
        assert!(detail.contains(field), "{detail}");
    }
    Ok(())
}

#[test]
fn studio_scene_default_stills_require_an_authored_route_or_explicit_positions() -> Result<()> {
    let defaults = parse("--shots out")?;
    assert!(defaults.validate_distinct_outputs(Some(&[])).is_err());
    defaults.validate_distinct_outputs(Some(&[("start", 0., false)]))?;
    parse("--shots out --at 0.5")?.validate_distinct_outputs(Some(&[]))?;
    Ok(())
}

#[test]
fn studio_scene_preflight_protects_package_files_and_resolved_asset_aliases() -> Result<()> {
    use engine_runtime::scene::create_new_project;
    use std::{fs, path::Path};

    let temp = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
    fs::create_dir_all(&temp)?;
    let root = temp.join(format!("studio-scene-inputs-{}", std::process::id()));
    fs::create_dir(&root)?;
    let zone = root.join("project");
    let library = root.join("library");
    let graphs = root.join("graphs");
    fs::create_dir(&library)?;
    fs::create_dir(&graphs)?;
    let manifest = create_new_project(&zone, "Input aliases")?;
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&manifest)?)?;
    doc["chunks"] = serde_json::json!([{"coord":[0,0],"file":"tile.wcell"}]);
    doc["audio"] = serde_json::json!({"clips":[{"id":"cue","file":"cue.wav"}]});
    doc["assets"] = serde_json::json!([
        {"id":"local","path":"wall.png"},
        {"id":"external","path":"model.gltf"},
    ]);
    fs::write(&manifest, serde_json::to_vec(&doc)?)?;
    let inputs = [
        zone.join("tile.wcell"),
        zone.join("cue.wav"),
        zone.join("assets/wall.png"),
        library.join("model.gltf"),
        library.join("mesh data.bin"),
        library.join("map.png"),
    ];
    for path in &inputs {
        fs::write(path, b"source")?;
    }
    let model = br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"mesh%20data.bin","byteLength":6}],"images":[{"uri":"map.png"}]}"#;
    fs::write(&inputs[3], model)?;
    let shadowed = library.join("wall.png");
    fs::write(&shadowed, b"unused")?;
    fs::hard_link(&inputs[3], graphs.join("world.json"))?;
    let buffer_alias = root.join("diagnostics.json");
    fs::hard_link(&inputs[4], &buffer_alias)?;
    let registry = crate::catalog()?;
    let open = |flag: &str, output: &Path| -> Result<()> {
        let args = Options::parse(
            [
                "--scene".into(),
                manifest.display().to_string(),
                "--assets".into(),
                library.display().to_string(),
                flag.into(),
                output.display().to_string(),
            ]
            .into_iter(),
        )?;
        crate::open_scene(&registry, &root, &library, &args)?;
        Ok(())
    };
    let conflicts = inputs.each_ref().map(|path| {
        open("--trace", path)
            .is_err_and(|e| format!("{e:#}").contains("conflicts with scene input"))
    });
    let alias = open("--system-graphs", &graphs);
    let indirect = open("--trace", &buffer_alias);
    let unrelated = open("--resource-report", &shadowed);
    let intact = inputs.iter().enumerate().all(|(i, p)| {
        let expected: &[u8] = if i == 3 { model } else { b"source" };
        fs::read(p).is_ok_and(|bytes| bytes == expected)
    });
    // An unrelated existing output and a completely new output must not
    // force the preflight to parse model contents for a different directory.
    fs::write(&inputs[3], b"invalid model")?;
    let outside = root.join("separate.json");
    fs::write(&outside, b"previous")?;
    let separate = open("--trace", &outside);
    let new_path = root.join("future/report.json");
    let fresh = open("--trace", &new_path);
    let untouched = !root.join("future").exists();
    fs::remove_dir_all(&root)?;
    unrelated?;
    separate?;
    fresh?;
    assert_eq!(conflicts, [true; 6]);
    assert!(alias.is_err());
    assert!(indirect.is_err());
    assert!(intact && untouched);
    Ok(())
}

#[test]
fn studio_outputs_detect_hard_links_and_do_not_create_paths_during_validation() -> Result<()> {
    use std::fs;
    let temp = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
    fs::create_dir_all(&temp)?;
    let root = temp.join(format!("studio-paths-{}", std::process::id()));
    fs::create_dir(&root)?;
    let camera = root.join("camera.json");
    let alias = root.join("alias.json");
    fs::write(&camera, b"untouched")?;
    fs::hard_link(&camera, &alias)?;
    let conflicts = ["--camera", "--resource-report"].map(|flag| {
        Options::parse(
            [
                flag.into(),
                camera.display().to_string(),
                "--trace".into(),
                alias.display().to_string(),
            ]
            .into_iter(),
        )
        .is_err()
    });
    let nested = root.join("future").join("diagnostics.json");
    let valid = Options::parse(
        [
            "--camera".into(),
            camera.display().to_string(),
            "--trace".into(),
            nested.display().to_string(),
        ]
        .into_iter(),
    );
    let unchanged = fs::read(&camera)? == b"untouched" && !root.join("future").exists();
    fs::remove_dir_all(&root)?;
    assert_eq!(conflicts, [true, true]);
    valid?;
    assert!(unchanged);
    Ok(())
}

#[test]
fn reconstruction_options_are_order_independent() -> Result<()> {
    use engine_render_api::reconstruction::{
        ReconstructionMode::*, ReconstructionQuality as Q, ReconstructionRequest,
    };
    for (flags, mode, quality) in [
        ("", Native, Q::Native),
        ("--aa taa", Native, Q::Native),
        ("--aa dlaa", SuperResolution, Q::Native),
        ("--aa dlss", SuperResolution, Q::Quality),
        ("--dlss-quality balanced", SuperResolution, Q::Balanced),
        (
            "--aa dlss --dlss-quality performance",
            SuperResolution,
            Q::Performance,
        ),
        ("--denoise rr", RayReconstruction, Q::Native),
        ("--denoise rr --aa dlaa", RayReconstruction, Q::Native),
        ("--aa dlss --denoise rr", RayReconstruction, Q::Quality),
        (
            "--denoise rr --dlss-quality ultra-performance --aa dlss",
            RayReconstruction,
            Q::UltraPerformance,
        ),
        (
            "--denoise rr --denoise temporal --aa dlss",
            SuperResolution,
            Q::Quality,
        ),
    ] {
        let opts = parse(flags)?;
        assert_eq!(
            opts.render.reconstruction,
            ReconstructionRequest { mode, quality },
            "{flags}"
        );
    }
    Ok(())
}

#[test]
fn render_provider_backends_reuse_and_debug_views() -> Result<()> {
    let defaults = parse("")?.render;
    let backends = super::HELP
        .split_once("--ray-backend ")
        .unwrap()
        .1
        .split_once(']')
        .unwrap()
        .0;
    for (key, expected) in [
        ("auto", RayAccelBackend::Auto),
        ("khr-tlas", RayAccelBackend::KhrTlas),
        ("khr", RayAccelBackend::StandardKhr),
    ] {
        assert!(backends.split('|').any(|name| name == key), "{key}");
        assert_eq!(
            parse(&format!("--ray-backend {key}"))?.render.ray_backend,
            expected,
            "{key}"
        );
    }
    assert!(!defaults.reflection_resampling);
    let specular = parse("--reflection-resampling on")?.render;
    assert!(specular.reflection_resampling);
    assert_eq!(
        specular,
        RenderOptions {
            reflection_resampling: true,
            ..defaults
        }
    );
    assert_eq!(parse("--reflection-resampling off")?.render, defaults);
    for removed in [
        "--restir di",
        "--restir gi",
        "--restir all",
        "--light-guide off",
        "--reflection-resampling gi",
    ] {
        assert!(parse(removed).is_err(), "{removed}");
    }

    assert_eq!(defaults.direct, DirectMode::Mega);
    assert_eq!(
        parse("--direct mega-full")?.render.direct,
        DirectMode::MegaFull
    );
    assert_eq!(defaults.indirect, IndirectMode::Gi12);
    assert_eq!(
        parse("--gi irradiance")?.render.indirect,
        IndirectMode::Irradiance
    );
    assert_eq!(
        parse("--rays hardware")?.render.rays,
        SecondaryRays::Hardware
    );
    assert_eq!(defaults.reflections, SurfaceMode::Hybrid);
    assert_eq!(defaults.transmission, SurfaceMode::Hybrid);
    assert_eq!(defaults.clouds, CloudMode::Clear);
    assert_eq!(defaults.radiance_cache, RadianceMode::Auto);
    assert_eq!(defaults.light_samples, LightSamples::Four);
    assert_eq!(
        parse("--light-samples 1")?.render.light_samples,
        LightSamples::One
    );
    assert_eq!(
        parse("--light-samples 2")?.render.light_samples,
        LightSamples::Two
    );
    assert!(parse("--light-samples 3").is_err());
    assert_eq!(
        parse("--radiance-cache world")?.render.radiance_cache,
        RadianceMode::World
    );
    assert_eq!(
        parse("--radiance-cache off")?.render.radiance_cache,
        RadianceMode::Off
    );
    let separated = parse("--radiance-cache directional --reflection-cache request")?.render;
    assert_eq!(separated.radiance_cache, RadianceMode::Directional);
    assert_eq!(separated.reflection_cache, ReflectionCache::Request);
    assert_eq!(defaults.reflection_cache, ReflectionCache::Shared);
    assert!(parse("--reflection-cache auto").is_err());
    assert!(parse("--radiance-cache local").is_err());
    assert_eq!(
        parse("--reflections off")?.render.reflections,
        SurfaceMode::Off
    );
    let opts = parse(
        "--direct clustered --gi ibl --particles snow --pcg off --shadows vsm --reflections screen --transmission off --clouds scene",
    )?;
    assert_eq!(
        opts.render,
        RenderOptions {
            shadow: ShadowMode::Vsm,
            direct: DirectMode::Clustered,
            indirect: IndirectMode::Ibl,
            pcg: PcgMode::Off,
            particles: ParticleMode::Snow,
            reflections: SurfaceMode::Screen,
            transmission: SurfaceMode::Off,
            clouds: CloudMode::Scene,
            ..Default::default()
        }
    );

    assert_eq!(parse("")?.debug_view, DebugViewId::LIT);
    assert_eq!(
        parse("--debug-view clod --shots out")?.debug_view,
        DebugViewId::CLOD
    );
    assert_eq!(
        parse("--debug-view voxels")?.debug_view,
        DebugViewId::VOXELS
    );
    assert_eq!(
        parse("--debug-view clusters")?.debug_view,
        DebugViewId::CLUSTERS
    );
    assert_eq!(
        parse("--debug-view normals")?.debug_view,
        DebugViewId::NORMALS
    );
    assert!(parse("--debug-view invalid").is_err());
    Ok(())
}

#[test]
fn benchmark_geometry_memory_and_profile_flags_parse_independently() -> Result<()> {
    let opt = parse(
        "--shadows mega --benchmark 2 --dag-hiz cluster --dag-flat --dag-expand 0 --sw-triangle-px 0 --sw-brick-px 9 --raster-audit",
    )?;
    let g = opt.benchmark.geometry;
    assert!(g.raster_audit);
    assert!(g.cluster_hiz && !g.node_hiz && !g.instance_hiz && !g.instance_hierarchy);
    assert_eq!(
        (
            g.expansion_groups,
            g.software_triangle_px,
            g.software_brick_px
        ),
        (0, 0., 9.)
    );

    let opts = parse("--gpu-budget-mib 512 --gpu-memory-report memory.csv --benchmark 1")?;
    assert_eq!(opts.benchmark.gpu_budget_bytes, 512 * 1024 * 1024);
    assert!(opts.benchmark.profile.is_none());
    assert_eq!(
        opts.benchmark.memory_report,
        Some(PathBuf::from("memory.csv"))
    );

    let opts = parse("--gpu-overlap --npcs 0 --benchmark 7 --gpu-profile out.csv")?;
    assert!(matches!(opts.mode, Mode::Benchmark(7)));
    assert_eq!(opts.npcs, Some(0));
    assert_eq!(opts.benchmark.profile_mode, GpuProfileMode::Overlap);
    Ok(())
}
