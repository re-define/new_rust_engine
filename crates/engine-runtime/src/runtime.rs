use crate::render_thread::{RenderThread, RenderThreadMetrics};
use crate::telemetry::{EngineBridgeEnd, TelemetrySnapshot, UiCommand};
use anyhow::Result;
use engine_assets::{AssetRegistry, SkeletonAsset, evaluate_foliage_wind_palettes_dual};
use engine_core::{AssetHandle, EntityId, EntityTags};
use engine_jobs::WorkerPool;
use engine_mover::{MoverComponent, MoverInputCmd, TrajectoryPrediction};
use engine_physics::{
    BodyKind, ContactEvent, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer,
    PhysicsThread, RapierBackend,
};
use engine_render_core::{CameraSnapshot, RenderConfig, extract_snapshot};
use engine_rhi_vulkan::{VulkanDevice, VulkanSwapchain};
use engine_uaf::{
    MotionBank, MotionWarpingTrait, PhysicsAnimFeedback, TraitStack, UafInstance, WarpMode,
    WarpTarget, WarpWindow, evaluate_uaf_batch,
};
use engine_world::{StreamingConfig, World};
use glam::{DVec3, Mat4, Quat, Vec3};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub width: u32,
    pub height: u32,
    pub worker_threads: usize,
    pub world_arena_mib: u32,
    pub streaming: StreamingConfig,
    /// Optional offline `.ndag` disk cache directory for instant zero-bake SGGX Cluster DAG loading.
    pub dag_cache_dir: Option<PathBuf>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            worker_threads: std::thread::available_parallelism()
                .map(|n| n.get().clamp(2, 8))
                .unwrap_or(4),
            world_arena_mib: 128,
            streaming: StreamingConfig::default(),
            dag_cache_dir: None,
        }
    }
}

/// Interactive NPC agent driven by Mover 2.0 + UAF (Motion Matching + Motion Warping + Inertialization),
/// with optional full Rapier3D dynamic rigid-body physics coupling (`is_dynamic_physics = true`).
pub struct NpcAgent {
    pub entity: EntityId,
    pub mover: MoverComponent,
    pub uaf: UafInstance,
    pub mesh_root_rot: Quat,
    /// 0=Parkour Hurdler, 1=Gap Leaper, 2=Walk/Jog Promenade, 3=Tactical Strafe,
    /// 4=Clockwork Gear Orbiter, 5=Ceremonial Stroller, 6=Dynamic Physics Daredevil
    pub role_kind: u8,
    pub lane_origin: DVec3,
    pub lane_dir: Vec3,
    pub reach: f32,
    pub phase: f32,
    pub warp_targets: Vec<WarpTarget>,
    /// When `true`, Rapier3D owns this NPC's dynamic capsule (`BodyKind::DynamicCharacter`):
    /// real gravity, spring-catapult bounces, bowling-ball knockback & domino collisions!
    pub is_dynamic_physics: bool,
}

/// Kinematic rotating platform / gear / gyroscope record.
pub struct TurntableRecord {
    pub entity: EntityId,
    pub center: DVec3,
    pub axis: Vec3,
    pub base_rot: Quat,
    pub omega: f32,
    pub angle: f32,
    pub is_kinematic_physics: bool,
}

pub struct FrameOutcome {
    pub metrics: RenderThreadMetrics,
    pub gt_ms: f32,
    pub rgba8: Option<Vec<u8>>,
    pub contacts_this_frame: usize,
}

/// Top-level 3-Thread + Aux-Thread Engine Orchestrator.
pub struct EngineRuntime {
    pub world: World,
    pub assets: Arc<AssetRegistry>,
    pub workers: Arc<WorkerPool>,
    pub render_workers: Arc<WorkerPool>,
    pub physics_thread: PhysicsThread,
    pub render_thread: RenderThread,
    pub render_config: RenderConfig,
    pub frame_index: u64,
    pub elapsed_s: f32,
    pub npcs: Vec<NpcAgent>,
    pub turntables: Vec<TurntableRecord>,
    pub motion_bank: Option<Arc<MotionBank>>,
    pub shared_skeleton: Option<AssetHandle<SkeletonAsset>>,
    pub uaf_stack: TraitStack,
    pub pending_physics_spawns: Vec<PhysicsBodySpawn>,
    registered_physics: HashSet<EntityId>,
    last_physics_output: PhysicsOutputBuffer,
    prev_world_models: HashMap<EntityId, (DVec3, Mat4)>,
    prev_view_proj: Mat4,
    prev_camera_world_pos: DVec3,
    npc_sim_active: HashMap<EntityId, bool>,
    npc_cached_skins: HashMap<EntityId, Vec<Mat4>>,
    npc_prev_skins: HashMap<EntityId, Vec<Mat4>>,
    prev_elapsed_s: f32,
    pub registered_virtual_units: Vec<u32>,
    pub selected_entity: Option<EntityId>,
    pub day_cycle_enabled: bool,
    pub tour_enabled: bool,
    pub hour_override: Option<f32>,
    pub viewport_extent: [u32; 2],
    pub camera_fly_speed: f32,
    pub console_log: Vec<String>,
    last_frame_instant: Option<Instant>,
    smoothed_wall_ms: f32,
}

impl EngineRuntime {
    pub fn new(cfg: EngineConfig, swapchain: Option<VulkanSwapchain>) -> Result<Self> {
        let enable_surface = swapchain.is_some();
        let device = VulkanDevice::new(enable_surface)?;
        Self::new_with_device(cfg, device, swapchain)
    }

    /// Create an interactive `EngineRuntime` bound to a live native `ViewportSurface` (`VulkanSwapchain`).
    pub fn new_with_surface(
        cfg: EngineConfig,
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
    ) -> Result<Self> {
        let device = VulkanDevice::new(true)?;
        let swapchain = VulkanSwapchain::new(
            Arc::clone(&device),
            window_handle,
            display_handle,
            [cfg.width, cfg.height],
        )?;
        Self::new_with_device(cfg, device, Some(swapchain))
    }

    fn new_with_device(
        cfg: EngineConfig,
        device: Arc<VulkanDevice>,
        swapchain: Option<VulkanSwapchain>,
    ) -> Result<Self> {
        let assets = AssetRegistry::new();
        // Dedicated Game WorkerPool & Render WorkerPool eliminate cross-stealing onto Vulkan CommandPools
        // when GT(N+1) UAF evaluation overlaps concurrently with RT(N) Secondary Command Buffer recording!
        let workers = Arc::new(WorkerPool::new("engine-game-worker", cfg.worker_threads));
        let render_workers = Arc::new(WorkerPool::new(
            "engine-render-worker",
            cfg.worker_threads.clamp(2, 6),
        ));
        let world = World::new(cfg.streaming, cfg.world_arena_mib)?;
        let physics_thread = PhysicsThread::spawn(RapierBackend::new())?;
        let render_thread = RenderThread::spawn(
            Arc::clone(&device),
            Arc::clone(&assets),
            Arc::clone(&render_workers),
            cfg.width,
            cfg.height,
            swapchain,
            cfg.dag_cache_dir.clone(),
        )?;

        let mut warper = MotionWarpingTrait::default();
        warper.windows.push(WarpWindow::new(
            "VaultApex",
            0.28,
            0.78,
            WarpMode::SkewWarp,
        ));
        let uaf_stack = TraitStack::default_locomotion(warper);

        let gpu_name = render_thread.device_name.clone();
        Ok(Self {
            world,
            assets,
            workers,
            render_workers,
            physics_thread,
            render_thread,
            render_config: RenderConfig::default(),
            frame_index: 0,
            elapsed_s: 0.0,
            npcs: Vec::new(),
            turntables: Vec::new(),
            motion_bank: None,
            shared_skeleton: None,
            uaf_stack,
            pending_physics_spawns: Vec::new(),
            registered_physics: HashSet::new(),
            last_physics_output: PhysicsOutputBuffer::default(),
            prev_world_models: HashMap::new(),
            prev_view_proj: Mat4::IDENTITY,
            prev_camera_world_pos: DVec3::ZERO,
            npc_sim_active: HashMap::new(),
            npc_cached_skins: HashMap::new(),
            npc_prev_skins: HashMap::new(),
            prev_elapsed_s: 0.0,
            registered_virtual_units: Vec::new(),
            selected_entity: None,
            day_cycle_enabled: true,
            tour_enabled: true,
            hour_override: None,
            viewport_extent: [cfg.width, cfg.height],
            camera_fly_speed: 24.0,
            console_log: vec![format!("Engine initialized on {gpu_name}")],
            last_frame_instant: None,
            smoothed_wall_ms: 16.6,
        })
    }

    /// Wait until all pipelined RenderThread + RhiThread + GPU frames have completed.
    pub fn flush_gpu(&mut self) -> Result<()> {
        self.render_thread.flush()
    }

    pub fn register_physics_body(&mut self, spawn: PhysicsBodySpawn) {
        self.registered_physics.insert(spawn.entity);
        self.pending_physics_spawns.push(spawn);
    }

    pub fn drain_ui_commands(&mut self, bridge: &mut EngineBridgeEnd) -> bool {
        while let Ok(cmd) = bridge.cmd_rx.try_recv() {
            match cmd {
                UiCommand::Shutdown => return false,
                UiCommand::SelectEntity(e) => self.selected_entity = e,
                UiCommand::SetShadowsEnabled(v) => self.render_config.enable_shadows = v,
                UiCommand::SetDenoiseMode(m) => self.render_config.denoise_mode = m,
                UiCommand::SetTaaEnabled(v) => self.render_config.enable_taa = v,
                UiCommand::SetOutlinesEnabled(v) => self.render_config.enable_outlines = v,
                UiCommand::SetDayCycleEnabled(v) => self.day_cycle_enabled = v,
                UiCommand::SetHourOfDay(h) => self.hour_override = Some(h.rem_euclid(24.0)),
                UiCommand::ToggleTour(v) => self.tour_enabled = v,
                UiCommand::ExecuteConsole(line) => {
                    self.execute_console(&line);
                }
                UiCommand::SetViewportExtent(ext) => {
                    if ext[0] > 0 && ext[1] > 0 {
                        self.viewport_extent = ext;
                        self.render_thread.resize_swapchain(ext);
                    }
                }
                UiCommand::ToggleRenderTag { .. } => {}
            }
        }
        true
    }

    fn execute_console(&mut self, line: &str) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["denoise", "off"] => {
                self.render_config.denoise_mode = engine_render_core::DenoiseMode::Off;
                self.console_log.push("denoise -> off".into());
            }
            ["denoise", "relax"] => {
                self.render_config.denoise_mode = engine_render_core::DenoiseMode::RelaxAtrous;
                self.console_log.push("denoise -> relax".into());
            }
            ["shadows", "off"] => {
                self.render_config.enable_shadows = false;
                self.console_log.push("shadows -> off".into());
            }
            ["shadows", "on"] => {
                self.render_config.enable_shadows = true;
                self.console_log.push("shadows -> on".into());
            }
            ["time", h] => {
                if let Ok(val) = h.parse::<f32>() {
                    self.hour_override = Some(val.rem_euclid(24.0));
                    self.console_log.push(format!("citadel hour -> {:.2}", val));
                }
            }
            _ => {
                self.console_log.push(format!("cmd: {line}"));
            }
        }
        if self.console_log.len() > 24 {
            self.console_log.remove(0);
        }
    }

    /// Execute one full end-to-end engine tick across GT -> Physics -> Workers -> RT -> RHI!
    pub fn step_frame(
        &mut self,
        camera: CameraSnapshot,
        dt: f32,
        readback_rgba: bool,
        mut bridge: Option<&mut EngineBridgeEnd>,
        celestial_phase: &str,
    ) -> Result<FrameOutcome> {
        let gt_start = Instant::now();
        self.frame_index += 1;
        self.elapsed_s += dt;

        // 1. Frame N start: harvest previous frame's asynchronous Rapier3D physics outputs
        if let Some(out) = self.physics_thread.collect_previous_output() {
            self.last_physics_output = out;
        }
        let mut contact_impulses: HashMap<EntityId, f32> = HashMap::new();
        for c in &self.last_physics_output.contacts {
            *contact_impulses.entry(c.entity_a).or_default() += c.impulse;
            *contact_impulses.entry(c.entity_b).or_default() += c.impulse;
        }
        let dynamic_npc_ids: HashSet<EntityId> = self
            .npcs
            .iter()
            .filter(|n| n.is_dynamic_physics)
            .map(|n| n.entity)
            .collect();
        let mut dynamic_npc_states: HashMap<EntityId, (DVec3, Vec3)> =
            HashMap::with_capacity(dynamic_npc_ids.len());
        let mut phys_in = PhysicsInputBuffer::default();
        phys_in.spawn_bodies.append(&mut self.pending_physics_spawns);

        for &(entity, pos, rot, vel) in &self.last_physics_output.dynamic_transforms {
            if dynamic_npc_ids.contains(&entity) {
                dynamic_npc_states.insert(entity, (pos, vel));
                continue;
            }
            // Respawn dynamic props back onto the arena if blasted far off a floating ledge
            if pos.y < -16.0 || pos.x.abs() > 96.0 || pos.z.abs() > 260.0 {
                let rx = ((entity.index % 9) as f64 - 4.0) * 1.6;
                let rz = if pos.z < -20.0 { -62.0 } else { 0.0 };
                let reset_pos = DVec3::new(rx, 5.5, rz);
                phys_in.teleports.push((entity, reset_pos));
                self.world.set_world_transform(entity, reset_pos, rot, None);
            } else {
                self.world.set_world_transform(entity, pos, rot, None);
            }
        }

        // 2. Advance CPU 4-state Streaming Rings around current camera streaming source
        let stream_stats = self.world.update_streaming(camera.world_pos)?;

        // 3. Advance rotating Citadel Astrolabe Turntable Carousels (kinematic physics targets)
        for tt in &mut self.turntables {
            tt.angle += tt.omega * dt;
            let axis = if tt.axis.length_squared() > 1e-4 {
                tt.axis.normalize()
            } else {
                Vec3::Y
            };
            let rot = tt.base_rot * Quat::from_axis_angle(axis, tt.angle);
            self.world.set_world_transform(tt.entity, tt.center, rot, None);
            if tt.is_kinematic_physics {
                phys_in.kinematic_targets.push((tt.entity, tt.center, rot));
            }
        }

        // 4. Parallel Mover 2.0 + UAF (Motion Matching + Inertialization + SkewWarp Motion Warping)
        // Gated by the enlarged `world.config.active_radius_m` (320m + hysteresis): NPCs inside the active
        // simulation ring run full physics + UAF; NPCs beyond it cleanly hold their cached pose at zero CPU cost.
        let active_r = self.world.config.active_radius_m;
        let active_h = self.world.config.ring_hysteresis_m;
        let cam_pos = camera.world_pos;

        let npc_count = self.npcs.len();
        let mut active_npc_indices = Vec::with_capacity(npc_count);
        let mut trajectories = Vec::with_capacity(npc_count);
        let mut positions = Vec::with_capacity(npc_count);
        let mut rotations = Vec::with_capacity(npc_count);
        let mut phys_fb = Vec::with_capacity(npc_count);
        let mut warp_lists = Vec::with_capacity(npc_count);

        let bank_ref = self.motion_bank.as_deref();
        let t_now = self.elapsed_s;
        for (npc_idx, npc) in self.npcs.iter_mut().enumerate() {
            let was_active = self.npc_sim_active.get(&npc.entity).copied().unwrap_or(true);
            let has_cached_pose = self.npc_cached_skins.contains_key(&npc.entity);
            let dx = npc.mover.state.position.x - cam_pos.x;
            let dz = npc.mover.state.position.z - cam_pos.z;
            let dist_xz = (dx * dx + dz * dz).sqrt() as f32;
            let sim_lim = if was_active { active_r + active_h } else { active_r };
            let in_sim_range = !has_cached_pose || dist_xz <= sim_lim;
            self.npc_sim_active.insert(npc.entity, in_sim_range);
            self.world.set_entity_sim_active(npc.entity, in_sim_range);
            if !in_sim_range {
                continue;
            }
            active_npc_indices.push(npc_idx);
            // 7-Role Foot-Locked Mover 2.0 + Rapier3D Physics + UAF Choreography:
            //   0 = Parkour Hurdlers (Start -> Run 2.8m/s -> SkewWarp Vault -> Stop)
            //   1 = Gap Leapers (Jog/Run 2.4m/s -> Jump across stepping stones)
            //   2 = Sidewalk Walkers & Joggers (Natural Walk 1.30m/s & Sprint 2.85m/s)
            //   3 = Tactical Strafe & Retreat Squad (Facing forward: Strafe-Left/Right/Backward/Idle at 1.0m/s)
            //   4 = Circular Clockwork Gear Orbiters (1.95m/s jog matched to gear circumference!)
            //   5 = Ceremonial Plaza Strollers (Calm 0.65m/s Slow-Walk / Idle + UpperBodyOverlay)
            //   6 = Rapier3D Dynamic Physics Characters (Real dynamic capsules colliding with spheres,
            //       dominoes, and bouncing off Sapphire Spring Catapult Pads!)
            let impact_now = contact_impulses.get(&npc.entity).copied().unwrap_or(0.0);

            if npc.is_dynamic_physics {
                // Authoritative Rapier3D DynamicCharacter physics state -> drives NPC transform + UAF!
                let (mut feet_pos, body_vel) = if let Some(&(bpos, bvel)) = dynamic_npc_states.get(&npc.entity) {
                    (bpos - DVec3::new(0.0, 0.85, 0.0), bvel)
                } else {
                    (npc.mover.state.position, npc.mover.state.velocity)
                };
                // Safety respawn onto Kinetic Plaza if knocked off the bridge edge or blasted far away
                if feet_pos.y < -6.0 || (feet_pos - npc.lane_origin).length() > 26.0 {
                    feet_pos = npc.lane_origin + DVec3::new(0.0, 1.2, 0.0);
                    phys_in
                        .teleports
                        .push((npc.entity, feet_pos + DVec3::new(0.0, 0.85, 0.0)));
                }
                let grounded = body_vel.y.abs() < 1.35 && feet_pos.y <= npc.lane_origin.y + 0.55;
                npc.mover.state.position = feet_pos;
                npc.mover.state.velocity = body_vel;
                npc.mover.state.grounded = grounded;

                // Patrol back & forth across the Kinetic Plaza, spring pads & domino lanes!
                let patrol_t = t_now * 0.48 + npc.phase;
                let target_pt = npc.lane_origin
                    + DVec3::new(
                        (patrol_t.cos() * npc.reach) as f64,
                        0.0,
                        (patrol_t.sin() * (npc.reach * 0.75)) as f64,
                    );
                let to_target = (target_pt - feet_pos).as_vec3();
                let dir_xz = Vec3::new(to_target.x, 0.0, to_target.z).normalize_or_zero();
                let desired_speed = if (npc.phase * 10.0) as i32 % 2 == 0 { 2.55 } else { 1.45 };
                let desired_vel = dir_xz * desired_speed;
                phys_in.character_drives.push((npc.entity, desired_vel));

                let horiz_vel = Vec3::new(body_vel.x, 0.0, body_vel.z);
                let actual_spd = horiz_vel.length();
                let face_dir = if actual_spd > 0.35 {
                    horiz_vel / actual_spd
                } else {
                    dir_xz
                };
                if face_dir.length_squared() > 0.01 {
                    let target_q = Quat::from_rotation_y(face_dir.x.atan2(face_dir.z));
                    npc.mover.state.orientation =
                        npc.mover.state.orientation.slerp(target_q, (dt * 8.0).min(1.0));
                }

                // Choose UAF clip dynamically from real physical velocity & airborne/impact state!
                let (style, clip_nat_spd) = if !grounded {
                    ("run", 2.53f32)
                } else if impact_now > 12.0 {
                    ("backward", 0.76)
                } else if actual_spd > 1.95 {
                    ("run", 2.53)
                } else if actual_spd > 0.25 {
                    ("walk", 1.15)
                } else {
                    ("slow-walk", 0.56)
                };
                if let Some(bank) = bank_ref {
                    npc.uaf.desired_clip_range = bank.sample_range_by_prefix(style);
                }
                npc.uaf.playback_speed = if !grounded {
                    1.15
                } else {
                    (actual_spd / clip_nat_spd).clamp(0.70, 1.45)
                };

                let rot = npc.mover.state.orientation;
                let visual_rot = rot * npc.mesh_root_rot;
                self.world.set_world_transform(npc.entity, feet_pos, visual_rot, None);
                let children: Vec<EntityId> = self.world.scene_graph.children(npc.entity).collect();
                for child in children {
                    self.world.set_world_transform(child, feet_pos, visual_rot, None);
                }

                let mut pred = TrajectoryPrediction {
                    desired_speed: actual_spd,
                    ..Default::default()
                };
                for (k, t_off) in [0.2f32, 0.4, 0.6].iter().enumerate() {
                    pred.points[k] = engine_mover::TrajectoryPoint {
                        time_offset_s: *t_off,
                        local_offset: Vec3::new(0.0, 0.0, actual_spd * *t_off),
                        facing_dir: Vec3::Z,
                    };
                }
                trajectories.push(pred);
                positions.push(feet_pos);
                rotations.push(rot);
                phys_fb.push(PhysicsAnimFeedback {
                    grounded,
                    ground_height_offset: 0.0,
                    impact_impulse: impact_now,
                    velocity: body_vel,
                });
                warp_lists.push(Vec::new());
                continue;
            }

            let (move_intent, look_dir, jump_trigger, vault_trigger, sprint_down, action_style, clip_nat_spd) =
                match npc.role_kind {
                    0 => {
                        // Parkour Hurdlers: natural 2.75 m/s sprint matching `run_42/43` (2.53 m/s) + rhythmic jog recovery
                        npc.mover.set_speeds(1.30, 2.75);
                        let cycle = (t_now * 0.22 + npc.phase).sin();
                        let dir_sign = if cycle >= 0.0 { 1.0 } else { -1.0 };
                        let along = npc.lane_dir * dir_sign;
                        let phase_mod = (t_now * 0.72 + npc.phase).rem_euclid(5.2);
                        let vault = phase_mod > 2.4 && phase_mod < 2.48;
                        let sprinting = phase_mod >= 0.65 && phase_mod < 4.55;
                        let (style, nat) = if sprinting {
                            ("run", 2.53f32)
                        } else {
                            ("walk", 1.15)
                        };
                        (along, along, false, vault, sprinting, Some(style), nat)
                    }
                    1 => {
                        // Gap Leapers on Stepping Stones: crisp 2.35 m/s jog/run + rhythmic leaps
                        npc.mover.set_speeds(1.35, 2.35);
                        let cycle = (t_now * 0.24 + npc.phase).sin();
                        let dir_sign = if cycle >= 0.0 { 1.0 } else { -1.0 };
                        let along = npc.lane_dir * dir_sign;
                        let jump = ((t_now * 0.58 + npc.phase) % 3.6) < 0.06;
                        let (style, nat) = if dir_sign > 0.0 {
                            ("run", 2.53f32)
                        } else {
                            ("jog-left", 2.02)
                        };
                        (along, along, jump, false, true, Some(style), nat)
                    }
                    3 => {
                        // Tactical combat strafe & backward retreat facing the Central Spire (1.0 m/s foot-locked!)
                        npc.mover.set_speeds(0.98, 2.40);
                        let fwd = npc.lane_dir.normalize_or_zero();
                        let right = Vec3::Y.cross(fwd).normalize_or_zero();
                        let seg = ((t_now * 0.34 + npc.phase).rem_euclid(4.0)) as u32;
                        match seg {
                            0 => (right, fwd, false, false, false, Some("strafe-right"), 1.00f32),
                            1 => (-right, fwd, false, false, false, Some("strafe-left"), 1.00),
                            2 => (-fwd * 0.80, fwd, false, false, false, Some("backward"), 0.76),
                            _ => (Vec3::ZERO, fwd, false, false, false, Some("idle"), 1.00),
                        }
                    }
                    4 => {
                        // Circular orbit around giant spinning Clockwork Gears at foot-locked 1.95 m/s!
                        let radius = npc.reach.max(2.5);
                        let omega = 1.95 / radius;
                        let ang = t_now * omega + npc.phase;
                        let tangent = Vec3::new(-ang.sin(), 0.0, ang.cos());
                        let target_pos = npc.lane_origin
                            + DVec3::new((ang.cos() * radius) as f64, 0.0, (ang.sin() * radius) as f64);
                        npc.mover.state.position = target_pos;
                        npc.mover.state.velocity = tangent * 1.95;
                        npc.mover.state.grounded = true;
                        let (style, nat) = if (npc.phase * 10.0) as i32 % 2 == 0 {
                            ("jog-left", 2.02f32)
                        } else {
                            ("walk-left", 1.17)
                        };
                        (tangent, tangent, false, false, false, Some(style), nat)
                    }
                    5 => {
                        // Ceremonial plaza strollers smoothly alternating Slow-Walk (0.65 m/s) & Walk (1.20 m/s)
                        npc.mover.set_speeds(0.65, 1.20);
                        let sgn = if (t_now * 0.16 + npc.phase).sin() >= 0.0 { 1.0 } else { -1.0 };
                        let d = npc.lane_dir * sgn;
                        let brisk = ((t_now * 0.20 + npc.phase).rem_euclid(4.0)) > 2.4;
                        if brisk {
                            (d, d, false, false, true, Some("walk"), 1.15f32)
                        } else {
                            (d, d, false, false, false, Some("slow-walk"), 0.56f32)
                        }
                    }
                    _ => {
                        // Role 2: Viaduct Sidewalk Walkers (1.28 m/s) & Runners (2.80 m/s) — zero foot slide!
                        npc.mover.set_speeds(1.28, 2.80);
                        let cycle = (t_now * 0.16 + npc.phase).sin();
                        let dir_sign = if cycle >= 0.0 { 1.0 } else { -1.0 };
                        let along = npc.lane_dir * dir_sign;
                        let is_runner = ((npc.phase * 10.0) as i32) % 3 == 0;
                        if is_runner && ((t_now * 0.35 + npc.phase) % 7.0) < 0.04 {
                            npc.mover.queue_layered_move(Box::new(engine_mover::DashMove {
                                direction: along,
                                speed: 4.2,
                                remaining_s: 0.30,
                            }));
                        }
                        let (style, nat) = if is_runner { ("run", 2.53f32) } else { ("walk", 1.15) };
                        (along, along, false, false, is_runner, Some(style), nat)
                    }
                };

            if let (Some(bank), Some(prefix)) = (bank_ref, action_style) {
                npc.uaf.desired_clip_range = bank.sample_range_by_prefix(prefix);
            }

            let input = MoverInputCmd {
                move_intent,
                look_dir,
                jump_pressed: jump_trigger,
                vault_pressed: vault_trigger,
                sprint_down,
                warped_root_motion: None,
            };
            let pred: TrajectoryPrediction = if npc.role_kind == 4 {
                // Orbiters keep exact circular radius on gear rim while updating facing orientation smoothly
                let yaw = look_dir.x.atan2(look_dir.z);
                npc.mover.state.orientation = Quat::from_rotation_y(yaw);
                TrajectoryPrediction {
                    desired_speed: 1.95,
                    ..Default::default()
                }
            } else {
                npc.mover.simulate_step(&input, None, dt)
            };

            let actual_planar = Vec3::new(npc.mover.state.velocity.x, 0.0, npc.mover.state.velocity.z).length();
            npc.uaf.playback_speed = if action_style == Some("idle") {
                1.0
            } else {
                (actual_planar / clip_nat_spd.max(0.4)).clamp(0.78, 1.38)
            };

            // Keep linear-lane NPCs smoothly patrolling within their assigned deck/lane corridor
            if npc.role_kind != 4 {
                let offset_from_lane = (npc.mover.state.position - npc.lane_origin).as_vec3();
                let along = offset_from_lane.dot(npc.lane_dir);
                if along.abs() > npc.reach {
                    let clamped = along.clamp(-npc.reach, npc.reach);
                    npc.mover.state.position = npc.lane_origin
                        + (npc.lane_dir * clamped).as_dvec3()
                        + DVec3::new(0.0, npc.mover.state.position.y - npc.lane_origin.y, 0.0);
                }
                if npc.mover.state.position.y < npc.lane_origin.y {
                    npc.mover.state.position.y = npc.lane_origin.y;
                    npc.mover.state.grounded = true;
                }
            }

            let pos = npc.mover.state.position;
            let rot = npc.mover.state.orientation;
            let visual_rot = rot * npc.mesh_root_rot;
            self.world.set_world_transform(npc.entity, pos, visual_rot, None);
            let children: Vec<EntityId> = self.world.scene_graph.children(npc.entity).collect();
            for child in children {
                self.world.set_world_transform(child, pos, visual_rot, None);
            }
            phys_in.kinematic_targets.push((
                npc.entity,
                pos + DVec3::new(0.0, 0.85, 0.0),
                rot,
            ));

            trajectories.push(pred);
            positions.push(pos);
            rotations.push(rot);
            phys_fb.push(PhysicsAnimFeedback {
                grounded: npc.mover.state.grounded,
                ground_height_offset: 0.0,
                impact_impulse: impact_now,
                velocity: npc.mover.state.velocity,
            });
            warp_lists.push(npc.warp_targets.clone());
        }

        // Snapshot previous frame NPC poses in-place (zero heap allocs!) BEFORE overwriting `npc_cached_skins`
        // so every character receives exact dual-frame skeletal velocity (`prev_skin_offset`)!
        for (&eid, pose) in &self.npc_cached_skins {
            let dst = self.npc_prev_skins.entry(eid).or_default();
            dst.clear();
            dst.extend_from_slice(pose);
        }

        // Parallel UAF pose & GPU skin matrix evaluation on WorkerPool for all active-range NPCs!
        let active_npc_count = active_npc_indices.len() as u32;
        let (mut skin_matrices, mut entity_skin_slices) = if let (Some(bank), Some(skel_h)) =
            (&self.motion_bank, self.shared_skeleton)
            && let Some(skel) = self.assets.get(skel_h)
            && !active_npc_indices.is_empty()
        {
            let mut uaf_insts: Vec<UafInstance> = active_npc_indices
                .iter()
                .map(|&idx| self.npcs[idx].uaf.clone())
                .collect();
            let res = evaluate_uaf_batch(
                &self.workers,
                &self.uaf_stack,
                bank,
                &skel,
                dt,
                &mut uaf_insts,
                &positions,
                &rotations,
                &trajectories,
                &phys_fb,
                &warp_lists,
            );
            for (&idx, updated) in active_npc_indices.iter().zip(uaf_insts.into_iter()) {
                let eid = self.npcs[idx].entity;
                self.npcs[idx].uaf = updated;
                if let Some(&(off, cnt)) = res.1.get(&eid) {
                    let s = off as usize;
                    let e = s + cnt as usize;
                    if e <= res.0.len() {
                        self.npc_cached_skins.insert(eid, res.0[s..e].to_vec());
                    }
                }
            }
            res
        } else {
            (Vec::new(), HashMap::new())
        };

        // Append cached poses for any dormant out-of-range NPCs so they never snap to T-pose
        for npc in &self.npcs {
            if !entity_skin_slices.contains_key(&npc.entity)
                && let Some(cached) = self.npc_cached_skins.get(&npc.entity)
            {
                let off = skin_matrices.len() as u32;
                let cnt = cached.len() as u32;
                skin_matrices.extend_from_slice(cached);
                entity_skin_slices.insert(npc.entity, (off, cnt));
            }
        }

        // Propagate parent NPC skinning palette slices to attached SceneGraph child submeshes
        let child_skin_links: Vec<(EntityId, (u32, u32))> = self
            .npcs
            .iter()
            .filter_map(|npc| {
                let slice = *entity_skin_slices.get(&npc.entity)?;
                Some(
                    self.world
                        .scene_graph
                        .children(npc.entity)
                        .map(move |child| (child, slice))
                        .collect::<Vec<_>>(),
                )
            })
            .flatten()
            .collect();
        for (child, slice) in child_skin_links {
            entity_skin_slices.insert(child, slice);
        }

        // Append previous-frame NPC bone palettes so `material_resolve` computes exact skeletal motion vectors!
        let mut entity_prev_skin_slices: HashMap<EntityId, (u32, u32)> =
            HashMap::with_capacity(entity_skin_slices.len());
        for npc in &self.npcs {
            if let Some(prev_pose) = self.npc_prev_skins.get(&npc.entity) {
                let off = skin_matrices.len() as u32;
                let cnt = prev_pose.len() as u32;
                skin_matrices.extend_from_slice(prev_pose);
                entity_prev_skin_slices.insert(npc.entity, (off, cnt));
                for child in self.world.scene_graph.children(npc.entity) {
                    entity_prev_skin_slices.insert(child, (off, cnt));
                }
            }
        }

        // 5. Cross-Chunk Entity Migration Sync Point (zero-fragmentation 64 KiB SoA relocation)
        let mig_reqs = self.world.collect_migrations();
        if !mig_reqs.is_empty() {
            let _ = self.world.flush_migrations(&mig_reqs)?;
        }

        // 6. Launch asynchronous Rapier3D physics step for Frame N+1 while RT + RHI render Frame N
        self.physics_thread.submit_step(phys_in, dt)?;

        // 7. Extract completely immutable RenderSnapshot (Camera-Relative + 64B GpuLight + Skin palettes)
        // Store UNJITTERED view_proj AND rebase previous frame's view_proj into CURRENT camera-relative
        // coordinates so TAA motion vectors are 100% exact during camera translation!
        let cur_vp_unjittered = camera.proj_matrix_unjittered() * camera.view_matrix();
        let prev_vp = if self.frame_index == 1 {
            cur_vp_unjittered
        } else {
            let cam_delta = (camera.world_pos - self.prev_camera_world_pos).as_vec3();
            self.prev_view_proj * Mat4::from_translation(cam_delta)
        };
        // Append Dual Current + Previous 32 × 12-Bone Hierarchical Nanite Foliage Wind Palettes
        // (384 curr + 384 prev Mat4s = 48 KiB total -> fits in L2 cache, ZERO WPO, exact skeletal TAA velocity!)
        let foliage_skin_base = Some(skin_matrices.len() as u32);
        let (curr_foliage_mats, prev_foliage_mats) = evaluate_foliage_wind_palettes_dual(
            self.elapsed_s,
            self.prev_elapsed_s,
            camera.wind_strength,
            9.0,
        );
        skin_matrices.extend(curr_foliage_mats);
        let prev_foliage_skin_base = Some(skin_matrices.len() as u32);
        skin_matrices.extend(prev_foliage_mats);

        let snapshot = extract_snapshot(
            self.frame_index,
            &self.world,
            &self.assets,
            camera.clone(),
            prev_vp,
            &mut self.prev_world_models,
            &entity_skin_slices,
            &entity_prev_skin_slices,
            foliage_skin_base,
            prev_foliage_skin_base,
            skin_matrices,
            self.selected_entity,
        );
        self.prev_view_proj = cur_vp_unjittered;
        self.prev_camera_world_pos = camera.world_pos;
        self.prev_elapsed_s = self.elapsed_s;
        let active_lights = snapshot.lights.len() as u32;
        let gt_ms = gt_start.elapsed().as_secs_f32() * 1000.0;

        // 8. Dispatch immutable RenderSnapshot to dedicated Render Thread -> RHI Thread -> GPU
        //    In interactive / benchmark mode (`!readback_rgba`), this returns immediately after
        //    harvesting Frame N-1's RT reply, so GT(N+1) runs in parallel with RT(N) & GPU(N-1)!
        let (metrics, rgba8) = self.render_thread.render_frame(
            snapshot,
            self.render_config,
            self.registered_virtual_units.clone(),
            readback_rgba,
        )?;

        let now = Instant::now();
        if let Some(prev) = self.last_frame_instant.replace(now) {
            let wall_ms = (prev.elapsed().as_secs_f32() * 1000.0).clamp(0.5, 250.0);
            self.smoothed_wall_ms = self.smoothed_wall_ms * 0.85 + wall_ms * 0.15;
        }

        // 9. Publish wait-free TripleBuffer TelemetrySnapshot to gpui UI if attached
        if let Some(ref mut br) = bridge {
            let slot = br.telemetry_tx.write_slot_mut();
            let frame_ms = self.smoothed_wall_ms.max(0.1);
            *slot = TelemetrySnapshot {
                frame_index: self.frame_index,
                fps: 1000.0 / frame_ms,
                gt_ms,
                rt_ms: metrics.rt_ms,
                rhi_ms: metrics.rhi.last_submit_ms,
                phys_ms: self.last_physics_output.step_ms,
                cpu_blocks_used: self.world.arena.used_blocks_count(),
                cpu_blocks_total: self.world.arena.total_blocks(),
                active_chunks: stream_stats.active_chunks,
                dormant_chunks: stream_stats.dormant_chunks,
                proxy_chunks: stream_stats.proxy_chunks,
                total_entities: stream_stats.total_entities,
                migrations_this_frame: self.world.last_streaming_stats.migrations_this_frame,
                gpu_pages_resident: metrics.gpu_stream.pages_resident,
                gpu_pages_uploaded: metrics.gpu_stream.pages_uploaded_this_frame,
                active_lights,
                active_npcs: active_npc_count,
                active_physics_bodies: self.last_physics_output.active_body_count,
                rdg_executed_passes: metrics.rdg.executed_passes as u32,
                rdg_culled_passes: metrics.rdg.culled_dead_passes as u32,
                secondary_cmdbufs: metrics.rhi.secondary_cmdbufs_executed,
                hour_of_day: camera.hour_of_day,
                celestial_phase: celestial_phase.to_owned(),
                gpu_name: self.render_thread.device_name.clone(),
                tour_enabled: self.tour_enabled,
                camera_fly_speed: self.camera_fly_speed,
                selected_details: self.describe_selected_entity(),
                console_log: self.console_log.clone(),
            };
            br.telemetry_tx.publish();
        }

        let _ = EntityTags::MOVABLE;
        let _ = BodyKind::Dynamic;
        let _ = ContactEvent {
            entity_a: EntityId::INVALID,
            entity_b: EntityId::INVALID,
            normal: Vec3::Y,
            point: DVec3::ZERO,
            impulse: 0.0,
        };

        Ok(FrameOutcome {
            metrics,
            gt_ms,
            rgba8,
            contacts_this_frame: self.last_physics_output.contacts.len(),
        })
    }

    fn describe_selected_entity(&self) -> Vec<String> {
        let Some(id) = self.selected_entity else {
            return vec!["No entity selected".into()];
        };
        let mut lines = Vec::new();
        if let Some(name) = self.world.names.get(&id) {
            lines.push(format!("Entity: {name} ({}:{})", id.index, id.generation));
        }
        if let Some(pos) = self.world.world_position(id) {
            lines.push(format!("WorldPos: ({:.2}, {:.2}, {:.2})", pos.x, pos.y, pos.z));
        }
        if let Some(loc) = self.world.locations.get(id.index as usize) {
            lines.push(format!(
                "Chunk: ({},{},{}) Block#{} Row#{}",
                loc.chunk_coord.x, loc.chunk_coord.y, loc.chunk_coord.z, loc.block_id.0, loc.row_index
            ));
        }
        if let Some(row) = self.world.get_row(id) {
            lines.push(format!("Tags: {:#018x}", row.tags.0));
            lines.push(format!("MeshAsset: {:#x} | MatAsset: {:#x}", row.mesh.0, row.material.0));
        }
        lines
    }
}
