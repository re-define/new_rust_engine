use super::*;
use engine_sim::{
    AgentPart, FrameInput, HudFrame, InputEvent, RenderSnapshot, SceneControls, SimConfig,
    SimRuntime, SimStepOptions,
    authoring::{MoverComponent, UafInstance},
    game::{ActionMap, GameFlow, GameInput},
    input_keys::*,
};
use glam::DVec3;

fn tap(code: u32) -> [InputEvent; 2] {
    [true, false].map(|pressed| InputEvent::KeyState { code, pressed })
}

struct Game {
    sim: SimRuntime,
    clock: SceneClock,
    scene: engine_sim::ScenePackage<SceneClock>,
    hz: u32,
    _files: tempfile::TempDir,
}

impl Game {
    fn load(hz: u32) -> Result<Self> {
        let files = tempfile::tempdir()?;
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../game.json"))?;
        let actions: ActionMap = serde_json::from_value(manifest["actions"].clone())?;
        let input = GameInput::new::<Skyway>(
            &actions,
            manifest["runtime"]["look_scale"].as_f64().unwrap() as f32,
        )?;
        let mut registry = SceneRegistry::default();
        Skyway::register(&mut registry)?;
        // Detached projects can keep their declared assets with game.json.
        let assets = if root.join("assets").is_dir() {
            root.join("assets")
        } else {
            root.join("../../assets")
        };
        let package = registry.open(root.join(manifest["entry"].as_str().unwrap()))?;
        let cooked = files.path().join("cooked");
        {
            let (scene, _) = package.build_cpu(&assets, 0, None)?;
            let count = package.cook_cells(&scene.world, &scene.assets, &cooked, 0)?;
            assert!(count >= 9 && cooked.join("static.rpack").is_file());
        }
        let package = registry.open(cooked)?;
        let mut sim = SimRuntime::new(SimConfig {
            worker_threads: 3,
            streaming: package.streaming_config(),
            simulation: package.simulation_config(),
            ..Default::default()
        })?;
        let io = sim.io.clone();
        let clock = package.load_into(&mut sim, &io, &assets, 0, None)?;
        sim.world.insert_resource(input);
        Ok(Self {
            sim,
            clock,
            scene: package,
            hz,
            _files: files,
        })
    }

    fn tick(&mut self, events: impl IntoIterator<Item = InputEvent>) -> Result<serde_json::Value> {
        let world = &mut self.sim.world;
        world.resource_mut::<GameInput>().unwrap().update(events);
        let paused = world.resource::<GameFlow>().unwrap().paused;
        let input = if paused {
            FrameInput::interactive(1. / f64::from(self.hz), 0.)
        } else {
            FrameInput::offline(self.hz)?
        };
        let sky = self.clock.publish_daylight(world, None, true, input);
        let view = world.resource::<SceneControls>().unwrap().view;
        let camera = engine_sim::camera::make_camera(
            self.scene.camera(),
            view,
            [960, 540],
            [960, 540],
            &sky,
            [0.; 2],
        );
        let frame = self.sim.step_frame(
            camera,
            input,
            SimStepOptions {
                use_scene_camera: true,
                ..Default::default()
            },
            |_, _| {},
        )?;
        // The rendering snapshot, frame reply and next clock plan must
        // agree on cuts requested from inside LateTransform.
        assert_eq!(frame.time.history_epoch, frame.snapshot.time.history_epoch);
        assert_eq!(
            frame.time.history_epoch,
            self.sim.frame_time().history_epoch
        );
        let world = &mut self.sim.world;
        world.advance_message_epoch();
        assert_eq!(
            frame.snapshot.camera.world_pos,
            world.resource::<SceneControls>().unwrap().view.0
        );
        assert!(
            !frame
                .snapshot
                .extensions
                .get::<HudFrame>()
                .unwrap()
                .is_empty()
        );
        assert!(frame.stream.committed_entities <= world.config().max_spawns_per_frame as u32);
        let state = Skyway::inspect(world);
        let animation = &state["animation"];
        // A restart into a cold cell retains the visible player but suspends
        // animation until the destination is available.
        if frame.time.input.dt() > 0. && state["active"] == true && state["waiting"] == false {
            assert_eq!(animation["published_frame"], frame.time.frame_id, "{state}");
            assert!(animation["module_ticks"].as_u64().is_some_and(|n| n > 0));
        } else if paused {
            assert_ne!(animation["published_frame"], frame.time.frame_id, "{state}");
        }
        if frame.time.resets_history() || state["paused"] == true {
            check_runner_publication(world, &frame.snapshot, &state);
        }
        let cut = &frame.snapshot.scene.static_frame;
        let actual = course::deck_mask(cut.pages.iter().flat_map(|p| cut.sources(p)));
        assert_eq!(
            state["visual_mask"], actual,
            "reported and extracted deck selection differ"
        );
        if let Some(i) = state["support"].as_u64() {
            assert_ne!(
                actual & (1 << i),
                0,
                "missing deck in the render snapshot: {state}"
            );
        }
        Ok(state)
    }

    fn ready(&mut self) -> Result<serde_json::Value> {
        for _ in 0..90 {
            let state = self.tick([])?;
            if state["waiting"] == false {
                assert_eq!(state["support"], 0, "{state}");
                return Ok(state);
            }
        }
        anyhow::bail!("start cell did not activate")
    }

    fn feet(&self) -> DVec3 {
        let world = &self.sim.world;
        let actor = world.resource::<SceneControls>().unwrap().actor;
        world
            .component::<MoverComponent>(actor)
            .unwrap()
            .state
            .position
    }
}

fn check_runner_publication(world: &World, frame: &RenderSnapshot, state: &serde_json::Value) {
    let actor = world.resource::<SceneControls>().unwrap().actor;
    let mover = world.component::<MoverComponent>(actor).unwrap();
    let position = mover
        .display_pose(frame.time.steps.alpha)
        .map_or(mover.state.position, |p| p.0);
    let palette = &world.component::<UafInstance>(actor).unwrap().palette;
    assert!(!palette.is_empty());
    // Read source relationships independently of the inverse index used by inspect.
    let parts = world
        .query_activated::<AgentPart>()
        .filter_map(|(id, part)| (part.0 == actor).then_some(id))
        .collect::<Vec<_>>();
    assert!(!parts.is_empty());
    assert_eq!(state["active_parts"], parts.len(), "{state}");
    for id in std::iter::once(actor).chain(parts) {
        let item = frame
            .scene
            .instances()
            .find(|row| row.entity() == id)
            .unwrap();
        assert!(
            item.transform().position.distance(position) < 1e-5,
            "stale runner transform for {id:?}: {:?}, expected {position} at {state}",
            item.transform().position,
        );
        let skin = item.skin();
        let start = skin.offset as usize;
        let end = start + skin.count as usize;
        assert_eq!(&frame.scene.skin_matrices[start..end], palette.as_slice());
        if frame.time.resets_history() {
            assert!(!item.motion_valid(), "stale motion for {id:?}");
        } else if frame.time.input.dt() == 0. {
            assert_eq!(skin.previous, skin.offset, "paused skin for {id:?}");
        }
    }

    let hud = frame.extensions.get::<HudFrame>().unwrap();
    let distance = format!("{:03}M", state["meters"].as_f64().unwrap() as u32);
    let mut text = HudFrame::default();
    text.text([0, 0], &distance, 1, [255; 4]);
    let expected = text.primitives();
    assert!(
        hud.primitives().windows(expected.len()).any(|glyphs| {
            glyphs
                .iter()
                .zip(expected)
                .all(|(a, b)| a.glyph_scale > 0 && a.mask_lo == b.mask_lo && a.mask_hi == b.mask_hi)
        }),
        "missing HUD distance {distance} at {state}"
    );
}

#[test]
fn cooked_round_trip_keeps_the_same_mover_and_rebinds_colliders_after_eviction() -> Result<()> {
    let mut game = Game::load(30)?;
    let mut state = game.ready()?;
    let player = state["player"].clone();
    let orbit = game.tick([InputEvent::MouseDelta { dx: 392.7, dy: 0. }])?;
    assert_eq!(orbit["blocked"], true, "{orbit}");
    assert!(orbit["arm"].as_f64().unwrap() < 3.);
    game.tick([InputEvent::MouseDelta { dx: -392.7, dy: 0. }])?;
    game.tick(tap(KEY_PAUSE))?;
    let frozen = game.feet();
    let forward = InputEvent::Axes {
        movement: [0., 1.],
        lift: 0.,
    };
    game.tick([forward])?;
    game.tick(tap(KEY_SPACE))?;
    assert_eq!(game.feet(), frozen);
    game.tick(tap(KEY_PAUSE))?;
    let mut evicted = false;
    let mut returned = false;
    let mut recovered = false;
    let mut recalled = false;
    let mut visited = std::collections::BTreeSet::new();
    let mut samples = std::collections::BTreeSet::new();
    let mut strides = [false; 2];
    let mut jump_states = Vec::new();
    let mut tucked = false;
    let mut jump_at = 15.5;
    let mut returning = false;
    for _ in 0..2400 {
        let progress = state["meters"].as_f64().unwrap();
        // Intentionally miss the second gap, respawn on the previous deck,
        // and finish via the same input path with no world mutation.
        let first_miss = jump_at == 39.5 && !recovered;
        let mut events = vec![];
        if progress >= jump_at && !first_miss {
            events.extend(tap(KEY_SPACE));
            jump_at += 24.;
        }
        state = game.tick(events)?;
        assert_eq!(player, state["player"]);
        assert_eq!(state["active"], true, "{state}");
        let cell = state["chunk"][2].as_i64().unwrap();
        visited.insert(cell);
        samples.insert(state["sample"].as_u64().unwrap());
        let anim = &state["animation"];
        if (3.0..14.0).contains(&progress) && !recovered && !returning {
            assert_eq!(anim["state"], "run", "{state}");
            assert_eq!(anim["base_clip"], "run_01", "{state}");
            let feet = anim["feet_dz_m"].as_f64().unwrap();
            let hands = anim["hands_dz_m"].as_f64().unwrap();
            strides[0] |= feet > 0.35 && hands < -0.2;
            strides[1] |= feet < -0.35 && hands > 0.2;
        }
        if state["jumps"] == 1 && progress < 25.0 {
            let phase = anim["state"].as_str().unwrap();
            if jump_states.last().map(String::as_str) != Some(phase) {
                jump_states.push(phase.to_string());
            }
            if matches!(phase, "jump" | "fall") {
                let ankles = &anim["ankles_y_m"];
                tucked |= (0..2).all(|i| ankles[i].as_f64().unwrap() > 0.24);
            }
        }
        if state["grounded"] == true && state["waiting"] == false && state["support"].is_null() {
            // The capsule can touch a lip even when the center ray is over a gap.
            let gap = (game.feet().z + 12.).rem_euclid(24.);
            assert!(!(1.5..22.5).contains(&gap), "missing floor {state}");
        }
        if state["falls"] == 1 && !recovered {
            assert_eq!(state["checkpoint"], 2, "{state}");
            assert_eq!(state["meters"], 24., "{state}");
            assert!(game.feet().distance(course::center(2)) < 0.5, "{state}");
            assert!(game.sim.frame_time().resets_history(), "respawn history");
            recovered = true;
        }
        assert!(state["falls"].as_u64().unwrap() <= 1, "{state}");
        evicted |= state["start_residency"] == 0;
        returned |= evicted && state["start_residency"] == 2 && state["support"] == 0;
        if state["returning"] == true && !returning {
            assert!(game.sim.frame_time().resets_history(), "turn history");
            returning = true;
            jump_at = 99.5;
        }
        if returning
            && !recalled
            && state["checkpoint"] == 6
            && state["meters"].as_f64().unwrap() > 121.
        {
            game.tick(tap(KEY_PAUSE))?;
            let home = game.tick(tap(KEY_Q))?;
            assert!(game.sim.frame_time().resets_history());
            assert_eq!(home["paused"], true);
            assert_eq!(home["returning"], true);
            assert_eq!(home["support"], 6);
            assert_eq!(home["meters"], 120., "{home}");
            assert_eq!(home["falls"], 1);
            assert_eq!(game.feet(), course::center(6));
            state = game.tick(tap(KEY_PAUSE))?;
            recalled = true;
        }
        if state["finished"] == true {
            break;
        }
    }
    assert_eq!(strides, [true; 2], "missing reciprocal strides");
    assert!(
        jump_states
            .windows(4)
            .any(|p| p == ["jump", "fall", "land", "run"]),
        "{jump_states:?}"
    );
    assert!(tucked, "the jump did not lift both feet in model space");
    assert!(recovered && returned && returning && recalled, "{state}");
    assert!(
        visited.len() >= 9 && samples.len() > 5,
        "{visited:?} {samples:?}"
    );
    assert_eq!(state["finished"], true, "{state}");
    assert_eq!(state["jumps"], 8);
    assert!(state["landings"].as_u64().unwrap() >= 8);
    game.tick([InputEvent::Reset])?;
    let reset = game.tick(tap(KEY_R))?;
    assert!(game.sim.frame_time().resets_history(), "restart history");
    assert_eq!(reset["finished"], false);
    assert_eq!(reset["checkpoint"], 0);
    assert_eq!(reset["meters"], 0.);
    assert_eq!(reset["player"], player);
    assert!(game.feet().distance(course::center(0)) < 0.01);
    Ok(())
}

#[test]
fn partial_stick_travel_matches_the_authored_stride_across_display_and_fixed_ticks() -> Result<()> {
    let mut game = Game::load(120)?;
    game.ready()?;
    for (strength, name) in [(0.18, "walk_01"), (0.5, "run_01")] {
        game.tick([InputEvent::Axes {
            movement: [0., strength],
            lift: 0.,
        }])?;
        // Ignore acceleration and the initial crossfade. Compare distances
        // between actual loop wraps with the asset's authored root track.
        for _ in 0..65 {
            game.tick([])?;
        }
        let (bank, _) = game.sim.locomotion_sets.values().next().unwrap();
        let clip = bank.sample_range_by_prefix(name).unwrap();
        let distance = bank
            .remaining_authored_travel(
                clip.start,
                clip.len() as f32 / bank.fps,
                glam::Quat::IDENTITY,
            )
            .length() as f64;
        let mut last = None;
        let mut wraps = Vec::new();
        for _ in 0..330 {
            let frame = game.tick([])?;
            assert_eq!(frame["animation"]["base_clip"], name, "{frame}");
            assert_eq!(frame["grounded"], true);
            let sample = frame["sample"].as_u64().unwrap();
            if last.is_some_and(|n| n > sample) {
                wraps.push(game.feet());
                if wraps.len() == 3 {
                    break;
                }
            }
            last = Some(sample);
        }
        assert_eq!(wraps.len(), 3, "{name} failed to loop");
        for pair in wraps.windows(2) {
            let moved = pair[0].distance(pair[1]);
            // The display can observe the contact one physics tick later.
            assert!(
                (moved - distance).abs() < 0.08,
                "{name} moved {moved} m for {distance} m of stride"
            );
        }
    }
    Ok(())
}

#[test]
fn rapid_reversals_and_restart_to_a_cold_cell_keep_the_player_and_controls_live() -> Result<()> {
    let mut game = Game::load(144)?;
    let mut state = game.ready()?;
    let actor = state["player"].clone();
    // Look down while leaving the first gate. The camera arm crosses its
    // horizontal beam even though the player capsule fits below it.
    game.tick([InputEvent::MouseDelta { dx: 0., dy: 180. }])?;
    let (eye, target) = game.sim.world.resource::<SceneControls>().unwrap().view;
    assert!(eye.y - target.y > 5., "failed to tilt: {eye} to {target}");
    let mut retracted = false;
    let mut direction = 1.;
    let mut crosses = 0;
    let mut previous = 0;
    for _ in 0..1500 {
        if game.feet().z < -0.95 {
            direction = -1.;
        }
        if game.feet().z > 0.95 {
            direction = 1.;
        }
        state = game.tick([InputEvent::Axes {
            movement: [0., direction],
            lift: 0.,
        }])?;
        if crosses == 0 && state["blocked"] == true {
            retracted = true;
            assert!(state["arm"].as_f64().unwrap() < 4.4, "{state}");
        }
        let chunk = state["chunk"][2].as_i64().unwrap();
        if previous != chunk {
            crosses += 1;
            previous = chunk;
        }
        assert_eq!(state["player"], actor);
        assert_eq!(state["active"], true);
        assert_eq!(state["falls"], 0);
        if crosses == 12 {
            break;
        }
    }
    assert_eq!(crosses, 12, "{state}");
    assert!(retracted, "camera clipped the overhead gate");
    assert_eq!(state["blocked"], false);
    assert!(state["arm"].as_f64().unwrap() > 5.);
    // A short tap between simulation ticks must survive to exactly one fixed step.
    game.tick([InputEvent::Reset])?;
    for _ in 0..40 {
        game.tick([])?;
    }
    game.tick(tap(KEY_SPACE))?;
    for _ in 0..145 {
        state = game.tick([])?;
    }
    assert_eq!(state["jumps"], 1, "{state}");
    assert_eq!(state["landings"], 1, "{state}");
    // Go far enough to evict the start. A restart must wait for real
    // collider publication and then accept input without rebuilding the actor.
    let mut gap = 15.5;
    game.tick([InputEvent::KeyState {
        code: KEY_W,
        pressed: true,
    }])?;
    for _ in 0..1600 {
        let jump = state["meters"].as_f64().unwrap() >= gap;
        if jump {
            gap += 24.;
        }
        state = game.tick(jump.then(|| tap(KEY_SPACE)).into_iter().flatten())?;
        if state["start_residency"] == 0 {
            break;
        }
    }
    assert_eq!(state["start_residency"], 0, "{state}");
    assert_eq!(state["falls"], 0);
    state = game.tick([InputEvent::Reset].into_iter().chain(tap(KEY_R)))?;
    assert!(game.sim.frame_time().resets_history());
    assert_eq!(state["meters"], 0.);
    for _ in 0..240 {
        assert_eq!(state["player"], actor);
        assert!(game.feet().distance(course::center(0)) < 0.04, "{state}");
        if state["waiting"] == false && state["support"] == 0 && state["active"] == true {
            break;
        }
        state = game.tick([])?;
    }
    assert_eq!(state["waiting"], false, "{state}");
    assert_eq!(state["support"], 0);
    assert_eq!(state["restarts"], 1);
    game.tick([InputEvent::KeyState {
        code: KEY_W,
        pressed: true,
    }])?;
    for _ in 0..60 {
        state = game.tick([])?;
    }
    assert!(state["meters"].as_f64().unwrap() > 1., "{state}");
    assert_eq!(state["falls"], 0);
    Ok(())
}

#[test]
fn paused_recovery_keeps_checkpoint_progress_and_world_pose_in_sync() -> Result<()> {
    let mut game = Game::load(60)?;
    game.ready()?;
    game.tick([InputEvent::KeyState {
        code: KEY_W,
        pressed: true,
    }])?;
    for _ in 0..72 {
        game.tick([])?;
    }
    let away = game.tick([InputEvent::Reset].into_iter().chain(tap(PAD_START)))?;
    assert_eq!(away["paused"], true);
    assert_eq!(away["checkpoint"], 0);
    assert!(away["meters"].as_f64().unwrap() > 7., "{away}");
    assert_eq!(away["chunk"][2], -1);

    for recovering in [true, false] {
        let state = game.tick(recovering.then(|| tap(PAD_BACK)).into_iter().flatten())?;
        assert_eq!(game.sim.frame_time().resets_history(), recovering);
        let world = &game.sim.world;
        let actor = world.resource::<SceneControls>().unwrap().actor;
        let spawn = course::center(0);
        assert_eq!(state["paused"], true);
        assert_eq!(state["elapsed"], away["elapsed"]);
        assert_eq!(state["player"], away["player"]);
        assert_eq!(game.feet(), spawn);
        assert_eq!(state["support"], 0);
        for id in std::iter::once(actor).chain(world.children(actor)) {
            assert_eq!(world.world_position(id), Some(spawn), "{id:?} {state}");
        }
        assert_eq!(state["chunk"][2], 0);
        assert_eq!(state["meters"], 0.);
    }
    game.tick(tap(KEY_PAUSE))?;
    let jump = game.tick(tap(KEY_SPACE))?;
    assert_eq!(jump["jumps"], 1, "{jump}");
    assert_eq!(jump["grounded"], false);
    Ok(())
}

#[test]
fn project_actions_reach_the_next_fixed_step_unless_cancelled() -> Result<()> {
    let mut game = Game::load(240)?;
    game.ready()?;
    let last = |game: &Game| {
        let world = &game.sim.world;
        let id = world.resource::<SceneControls>().unwrap().actor;
        world
            .component::<MoverComponent>(id)
            .unwrap()
            .last_step_id()
    };
    for cancel in [true, false] {
        let prev = last(&game);
        for _ in 0..6 {
            game.tick([])?;
            if last(&game) != prev {
                break;
            }
        }
        let step = last(&game);
        assert_ne!(prev, step);
        let sampled = game.tick(tap(KEY_SHIFT))?;
        assert_eq!(last(&game), step);
        assert_eq!(sampled["movement"]["action"], "idle");
        if cancel {
            game.tick([InputEvent::Reset])?;
        }
        let mut state = sampled;
        for _ in 0..6 {
            state = game.tick([])?;
            if last(&game) != step {
                break;
            }
        }
        assert_ne!(last(&game), step);
        let moves = &state["movement"];
        if cancel {
            assert_eq!(moves["action"], "idle");
            assert_eq!(game.feet().with_y(0.), course::center(0));
        } else {
            assert_eq!(moves["action"], "dash");
            assert_eq!(moves["bars"], 2.);
            assert!(game.feet().distance(course::center(0)) > 0.2);
        }
    }
    Ok(())
}
