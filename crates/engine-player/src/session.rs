use crate::{
    cli::Args,
    desktop::{self, WindowState},
    project::Project,
    report::{Report, Sample, check_capacity},
};
use anyhow::{Context, Result, ensure};
use engine_audio::{AudioEvent, AudioOutput, AudioTimeline};
use engine_input::InputReceiver;
use engine_runtime::{
    EngineConfig, EngineRuntime, GpuProfileMode, ResourceValidation, load_scene_with_surface,
};
use engine_sim::{
    FrameInput,
    camera::{jitter, make_camera, prime_view, scene_view},
    game::{GameFlow, GameInput, GameProject, Replay},
};
use engine_world::MessageCursor;
use std::{
    fs::File,
    io::Read,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

fn prepare_replay(args: &mut Args) -> Result<Option<Replay>> {
    let Some(path) = &args.replay else {
        return Ok(None);
    };
    // Check and read the same handle. If a writer extends the file after
    // metadata was read, the extra byte makes Replay::parse reject it.
    const LIMIT: u64 = Replay::MAX_SOURCE_BYTES as u64;
    let file = File::open(path).with_context(|| format!("open input tape {}", path.display()))?;
    ensure!(
        file.metadata()?.len() <= LIMIT,
        "input tape too large: {}",
        path.display()
    );
    let mut source = String::new();
    file.take(LIMIT + 1)
        .read_to_string(&mut source)
        .with_context(|| format!("read input tape {}", path.display()))?;
    let tape =
        Replay::parse(&source).with_context(|| format!("parse input tape {}", path.display()))?;
    ensure!(
        args.captures.last().is_none_or(|&n| n <= tape.frames),
        "capture outside input tape"
    );
    args.fixed_hz = Some(tape.hz);
    args.frames = Some(tape.frames);
    Ok(Some(tape))
}

pub(crate) fn run<P: GameProject>(
    project: Project,
    mut args: Args,
    dag_dirs: engine_assets::ArchiveDirs,
) -> Result<()> {
    let mut replay = prepare_replay(&mut args)?;
    let settings = &project.manifest.runtime;
    let profile = args.profile.unwrap_or(settings.profile);
    let extent = [settings.width, settings.height];
    let title = project.manifest.title.clone();
    let validation = if args.validate {
        ResourceValidation::capture()
    } else {
        ResourceValidation::default()
    };
    let writable_cache = dag_dirs.writable.is_some();
    let config = EngineConfig {
        width: extent[0],
        height: extent[1],
        dag_dirs,
        render: profile.options(args.backend),
        validation: validation.clone(),
        ..Default::default()
    };
    let report_dir = args.report.clone();
    let outcome = desktop::launch(
        &title,
        config,
        move |config, surface, mut receiver, state| {
            let (mut engine, mut clock) = load_scene_with_surface(
                &project.scene,
                config,
                surface,
                &project.assets,
                project.scene.default_npcs(),
            )
            .map_err(|e| e.error)
            .context("load game world")?;
            engine.studio.use_scene_camera = true;
            engine.studio.hud.visible = false;
            engine.world.insert_resource(project.input);
            if engine.world.resource::<GameFlow>().is_none() {
                engine.world.insert_resource(GameFlow::default());
            }
            let view = scene_view(&project.scene, &engine, 0.);
            prime_view(&mut engine.world, project.scene.camera(), view, extent)?;
            let mut report = Report::open(&args, profile, &engine, extent, writable_cache)
                .context("open requested game report")?;
            if args.gpu_stride != 0 {
                engine
                    .render_thread
                    .gpu_profiler
                    .configure(args.gpu_stride, GpuProfileMode::Overlap);
            }
            let mut audio = Audio::open(&engine)?;
            let mut previous = Instant::now();
            let mut events = Vec::new();
            let mut tick = 0;
            while running(&state, &mut previous) {
                tick += 1;
                let now = Instant::now();
                let wall = (now - previous).as_secs_f64();
                previous = now;
                let paused = engine.world.resource::<GameFlow>().unwrap().paused;
                let input = match args.fixed_hz {
                    Some(hz) if !paused => FrameInput::offline(hz)?,
                    _ => FrameInput::interactive(wall, if paused { 0. } else { 1. }),
                };
                let count = publish(
                    &mut engine,
                    &mut receiver,
                    input.view_dt(),
                    &mut events,
                    tick,
                    replay.as_mut(),
                )?;
                let sky = clock.publish_daylight(&mut engine.world, None, true, input);
                let view = scene_view(&project.scene, &engine, 0.);
                let offset = jitter(engine.frame_time().frame_id as u32, extent[0], extent[1]);
                let camera =
                    make_camera(project.scene.camera(), view, extent, extent, &sky, offset);
                let capture = args.captures.contains(&tick);
                if capture && args.validate {
                    // The readback returns the new metrics synchronously. Check
                    // the previous asynchronous reply before it can be replaced.
                    engine.flush_gpu()?;
                    check_capacity(engine.render_thread.latest_metrics())?;
                }
                let frame = engine.step_frame(camera, input, capture, None, sky.phase)?;
                let flow = engine.world.resource::<GameFlow>().unwrap();
                audio.publish(&engine, flow.paused)?;
                ensure!(
                    !capture || frame.rgba8.is_some(),
                    "missing capture on tick {tick}"
                );
                if let Some(report) = &mut report {
                    let (input_enabled, controller) = receiver.device_status();
                    report.record::<P>(
                        &engine,
                        &frame,
                        Sample {
                            tick,
                            wall_ms: wall * 1000.,
                            events: count,
                            input_enabled,
                            controller,
                        },
                    )?;
                }
                if args.validate {
                    check_capacity(&frame.metrics)?;
                }
                if flow.exit || args.frames.is_some_and(|limit| tick >= limit) {
                    break;
                }
            }
            receiver.reset()?;
            engine.flush_gpu()?;
            if let Some(report) = &mut report {
                report.gpu(&engine.render_thread.gpu_profiler)?;
            }
            if args.validate {
                check_capacity(engine.render_thread.latest_metrics())?;
            }
            Ok(())
        },
    );
    if validation.enabled() {
        let stats = validation.stats();
        let checked = validation.finish();
        if let Some(dir) = report_dir
            && (outcome.is_ok() || dir.is_dir())
        {
            let path = dir.join("validation.json");
            let file =
                File::create_new(&path).with_context(|| format!("create {}", path.display()))?;
            serde_json::to_writer_pretty(file, &stats)
                .with_context(|| format!("write {}", path.display()))?;
        }
        crate::status(format_args!("Resources: {stats:?}"));
        checked?;
    }
    outcome
}

fn running(state: &WindowState, previous: &mut Instant) -> bool {
    while !state.stop.load(Ordering::Acquire) {
        if !state.minimized.load(Ordering::Acquire) {
            return true;
        }
        std::thread::park_timeout(Duration::from_millis(25));
        *previous = Instant::now();
    }
    false
}

fn publish(
    engine: &mut EngineRuntime,
    receiver: &mut InputReceiver,
    dt: f32,
    events: &mut Vec<engine_input::InputEvent>,
    tick: u64,
    replay: Option<&mut Replay>,
) -> Result<usize> {
    if let Some(tape) = replay {
        receiver.drain(dt, |_| {})?;
        tape.events(tick, events)?;
    } else {
        receiver.drain(dt, |event| events.push(event))?;
    }
    let count = events.len();
    engine
        .world
        .resource_mut::<GameInput>()
        .unwrap()
        .update(events.drain(..));
    Ok(count)
}

struct Audio {
    output: Option<AudioOutput>,
    cursor: MessageCursor<AudioEvent>,
}

impl Audio {
    fn open(engine: &EngineRuntime) -> Result<Self> {
        let output = engine
            .world
            .resource::<AudioTimeline>()
            .filter(|t| t.bank().ids().len() != 0)
            .map(|t| AudioOutput::open(t.bank().clone()))
            .transpose()?;
        Ok(Self {
            output,
            cursor: MessageCursor::default(),
        })
    }

    fn publish(&mut self, engine: &EngineRuntime, paused: bool) -> Result<()> {
        if let Some(output) = &mut self.output {
            ensure!(
                !engine.world.messages_missed(&self.cursor),
                "lost audio events"
            );
            output.submit(
                paused,
                engine
                    .world
                    .read_messages(&mut self.cursor)
                    .cloned()
                    .collect(),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_commits_its_clock_only_after_size_and_capture_checks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("input.json");
        let mut args = Args::read(
            [
                "--replay".into(),
                path.clone().into_os_string(),
                "--report".into(),
                dir.path().join("report").into_os_string(),
                "--capture".into(),
                "1,3".into(),
            ]
            .into_iter(),
        )?;
        File::create_new(&path)?.set_len(Replay::MAX_SOURCE_BYTES as u64 + 1)?;
        let err = prepare_replay(&mut args)
            .err()
            .context("accepted an oversized input tape")?;
        assert!(err.to_string().contains("input tape too large"));
        assert_eq!((args.fixed_hz, args.frames), (None, None));
        std::fs::write(&path, r#"{"version":1,"hz":75,"frames":2,"events":[]}"#)?;
        assert!(prepare_replay(&mut args).is_err());
        assert_eq!((args.fixed_hz, args.frames), (None, None));
        std::fs::write(&path, r#"{"version":1,"hz":75,"frames":3,"events":[]}"#)?;
        let tape = prepare_replay(&mut args)?.context("missing replay")?;
        assert_eq!((args.fixed_hz, args.frames), (Some(75), Some(3)));
        assert_eq!((tape.hz, tape.frames), (75, 3));
        assert!(!args.report.unwrap().exists());
        Ok(())
    }
}
