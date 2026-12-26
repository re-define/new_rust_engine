//! Full-lifecycle runtime plugin protocol (`EnginePlugin` + `PluginApp`) and type-erased
//! `UiCommandRegistry`.
//!
//! A single plugin can now register across both threads cleanly:
//! - `build_render(&mut RenderSystemGraph)`: runs before `RenderThread` validates & packs
//!   transient lifetimes, allowing custom `RenderSystem`s and `declare_transient_image` slots.
//! - `build(&mut PluginApp)`: runs on the Game Thread to install ECS systems/relationships,
//!   `WorldSystemGraph` nodes, `WorldExtractor`s, resources, and typed `UiCommand` handlers.

use crate::EngineRuntime;
use crate::studio::StudioState;
use crate::telemetry::{UiCommand, commands as ui_cmd};
use anyhow::Result;
use engine_render_core::RenderSystemGraph;
use engine_sim::{WorldExtractor, WorldSystemGraph};
use engine_world::{Schedule, World};
use std::any::TypeId;
use std::collections::HashMap;

/// Fluent registration handle handed to [`EnginePlugin::build`] on the Game Thread.
pub struct PluginApp<'a> {
    runtime: &'a mut EngineRuntime,
}

impl<'a> PluginApp<'a> {
    pub(crate) fn new(runtime: &'a mut EngineRuntime) -> Self {
        Self { runtime }
    }

    pub fn world_mut(&mut self) -> &mut World {
        &mut self.runtime.sim.world
    }

    pub fn world_graph_mut(&mut self) -> &mut WorldSystemGraph {
        &mut self.runtime.sim.world_graph
    }

    pub fn systems_mut(&mut self) -> &mut Schedule {
        &mut self.runtime.sim.systems
    }

    pub fn studio_mut(&mut self) -> &mut StudioState {
        &mut self.runtime.studio
    }

    pub fn add_extractor(&mut self, extractor: impl WorldExtractor) -> &mut Self {
        self.runtime.sim.add_extractor(extractor);
        self
    }

    pub fn register_ui_command<T: Send + Sync + 'static>(
        &mut self,
        handler: impl FnMut(&mut EngineRuntime, T) + Send + Sync + 'static,
    ) -> &mut Self {
        self.runtime.ui_commands.register::<T>(handler);
        self
    }

    pub fn register_ui_control<T: Send + Sync + 'static>(
        &mut self,
        handler: impl FnMut(&mut EngineRuntime, T) -> bool + Send + Sync + 'static,
    ) -> &mut Self {
        self.runtime.ui_commands.register_control::<T>(handler);
        self
    }

    pub fn runtime_mut(&mut self) -> &mut EngineRuntime {
        self.runtime
    }
}

/// Composable full-lifecycle engine extension installed on [`crate::EngineConfig`] (for both
/// GT + RT hooks) or dynamically on a live [`EngineRuntime`] (for GT/UI hooks).
pub trait EnginePlugin: Send + Sync {
    fn name(&self) -> &'static str;

    /// Game-Thread registration: ECS metadata/systems, `WorldSystemGraph` nodes,
    /// `WorldExtractor`s, resources, and typed `UiCommand` handlers.
    fn build(&self, app: &mut PluginApp<'_>) -> Result<()>;

    /// Optional Render-Thread registration executed on the `RenderSystemGraph` BEFORE
    /// `RenderThread` validates dependencies and packs transient lifetimes.
    fn build_render(&self, _graph: &mut RenderSystemGraph) -> Result<()> {
        Ok(())
    }
}

type UiCommandHandler = Box<dyn FnMut(&mut EngineRuntime, UiCommand) -> bool + Send + Sync>;

/// Open `TypeId`-keyed handler map for [`UiCommand`] envelopes sent from Studio UI / Editor panels.
///
/// Handlers return `true` to keep the runtime running, or `false` to request a clean shutdown.
#[derive(Default)]
pub struct UiCommandRegistry {
    handlers: HashMap<TypeId, UiCommandHandler>,
}

impl UiCommandRegistry {
    /// Construct a registry pre-populated with all built-in Studio and engine control commands.
    pub fn with_builtins() -> Self {
        let mut reg = Self::default();
        reg.register_builtins();
        reg
    }

    /// Register a handler for custom or built-in command type `T` that keeps the runtime alive.
    /// Re-registering the same `T` overrides the previous handler.
    pub fn register<T: Send + Sync + 'static>(
        &mut self,
        mut handler: impl FnMut(&mut EngineRuntime, T) + Send + Sync + 'static,
    ) {
        self.register_control::<T>(move |rt, cmd| {
            handler(rt, cmd);
            true
        });
    }

    /// Register a lifecycle-controlling handler for `T` (`false` requests runtime shutdown).
    pub fn register_control<T: Send + Sync + 'static>(
        &mut self,
        mut handler: impl FnMut(&mut EngineRuntime, T) -> bool + Send + Sync + 'static,
    ) {
        self.handlers.insert(
            TypeId::of::<T>(),
            Box::new(move |rt, cmd| {
                let typed = cmd
                    .downcast::<T>()
                    .expect("UiCommandRegistry TypeId invariant");
                handler(rt, typed)
            }),
        );
    }

    pub fn has_handler<T: Send + Sync + 'static>(&self) -> bool {
        self.handlers.contains_key(&TypeId::of::<T>())
    }

    pub fn len(&self) -> usize {
        self.handlers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }

    /// Dispatch `cmd` to its registered handler, returning `Err(cmd)` if no handler is registered.
    pub fn dispatch(
        &mut self,
        runtime: &mut EngineRuntime,
        cmd: UiCommand,
    ) -> std::result::Result<bool, UiCommand> {
        let Some(handler) = self.handlers.get_mut(&cmd.type_id()) else {
            return Err(cmd);
        };
        Ok(handler(runtime, cmd))
    }

    /// Merge entries from `other` into `self` (used if a command handler registers additional handlers).
    pub(crate) fn merge_from(&mut self, other: Self) {
        self.handlers.extend(other.handlers);
    }

    fn register_builtins(&mut self) {
        self.register_control::<ui_cmd::Shutdown>(|_, _| false);

        self.register::<ui_cmd::SelectEntity>(|rt, c| {
            rt.studio.selected_entity = c.0;
        });

        self.register::<ui_cmd::InspectChunk>(|rt, c| {
            rt.studio.inspected_chunk_target = c.0.map(|[x, z]| Some([x, 0, z]));
        });

        self.register::<ui_cmd::InspectPersistentLayer>(|rt, _| {
            rt.studio.inspected_chunk_target = Some(None);
        });

        self.register::<ui_cmd::SetGpuProfile>(|rt, c| {
            rt.render_thread.gpu_profiler.configure(c.0, c.1);
        });

        self.register::<ui_cmd::SetShadowsEnabled>(|rt, c| {
            rt.render_config.enable_shadows = c.0;
            if c.0 && matches!(rt.render_config.options.shadow, engine_render_core::ShadowMode::Off)
            {
                rt.render_config.options.shadow = engine_render_core::ShadowMode::Auto;
            }
        });

        self.register::<ui_cmd::SetDenoiseEnabled>(|rt, c| {
            rt.render_config.options.denoise = if c.0 {
                engine_render_core::DenoiseMode::RelaxAtrous
            } else {
                engine_render_core::DenoiseMode::Off
            };
        });

        self.register::<ui_cmd::SetTaaEnabled>(|rt, c| {
            rt.render_config.enable_taa = c.0;
        });

        self.register::<ui_cmd::SetDayCycleEnabled>(|rt, c| {
            rt.studio.day_cycle_enabled = c.0;
            if c.0 {
                rt.studio.hour_override = None;
            }
        });

        self.register::<ui_cmd::SetEnvironment>(|rt, c| {
            let env = c.0;
            let prev = rt.studio.environment_controls;
            if (env.hour_of_day - prev.hour_of_day).abs() > 1e-3 {
                rt.studio.day_cycle_enabled = false;
                rt.studio.hour_override = Some(env.hour_of_day.rem_euclid(24.0));
            }
            if (env.exposure_ev - prev.exposure_ev).abs() > 1e-3 {
                rt.render_config.options.exposure = if env.exposure_ev.abs() < 1e-3 {
                    engine_render_core::CameraExposure::Auto
                } else {
                    engine_render_core::CameraExposure::Fixed {
                        gain_ev: env.exposure_ev.clamp(-8.0, 8.0),
                    }
                };
            }
            if (env.cloud_coverage - prev.cloud_coverage).abs() > 1e-3 {
                let cov = env.cloud_coverage.clamp(0.0, 1.0);
                rt.studio.cloud_override = Some(cov);
                rt.render_config.atmosphere.cloud_layer[2] = cov;
                rt.render_config.options.clouds = if cov > 0.01 {
                    engine_render_core::CloudMode::Scene
                } else {
                    engine_render_core::CloudMode::Clear
                };
            }
            if (env.wind_strength - prev.wind_strength).abs() > 1e-3 {
                rt.studio.wind_override = Some(env.wind_strength.clamp(0.0, 3.0));
            }
            if env.debug_view != prev.debug_view {
                rt.render_config.debug_view = env.debug_view;
            }
            let reload_count = prev.shader_reload_count;
            rt.studio.environment_controls = env;
            rt.studio.environment_controls.shader_reload_count = reload_count;
        });

        self.register::<ui_cmd::SetDebugView>(|rt, c| {
            rt.studio.environment_controls.debug_view = c.0;
            rt.render_config.debug_view = c.0;
        });

        self.register::<ui_cmd::ReloadShaders>(|rt, _| {
            rt.studio.environment_controls.shader_reload_count = rt
                .studio
                .environment_controls
                .shader_reload_count
                .saturating_add(1);
            rt.render_thread.request_shader_reload();
        });

        self.register::<ui_cmd::SetViewportExtent>(|rt, c| {
            let ext = c.0;
            if ext[0] > 0 && ext[1] > 0 {
                rt.studio.viewport_extent = ext;
                rt.render_thread.resize_swapchain(ext);
            }
        });
    }
}

/// Built-in plugin installing all standard Studio and engine control `UiCommand` handlers.
pub struct DefaultUiPlugin;

impl EnginePlugin for DefaultUiPlugin {
    fn name(&self) -> &'static str {
        "engine::default_ui"
    }

    fn build(&self, app: &mut PluginApp<'_>) -> Result<()> {
        app.runtime_mut().ui_commands.register_builtins();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_render_core::{
        GpuSystemGraph, GraphProduct, RenderBlackboard, RenderContext, RenderSystem, SystemSpec,
        TransientExtent, TransientImageDesc,
    };
    use engine_rhi::{Format, ImageUsage};

    #[test]
    fn builtin_registry_covers_all_standard_commands_and_custom_types() {
        let mut reg = UiCommandRegistry::with_builtins();
        assert!(reg.has_handler::<ui_cmd::Shutdown>());
        assert!(reg.has_handler::<ui_cmd::SelectEntity>());
        assert!(reg.has_handler::<ui_cmd::InspectChunk>());
        assert!(reg.has_handler::<ui_cmd::InspectPersistentLayer>());
        assert!(reg.has_handler::<ui_cmd::SetGpuProfile>());
        assert!(reg.has_handler::<ui_cmd::SetShadowsEnabled>());
        assert!(reg.has_handler::<ui_cmd::SetDenoiseEnabled>());
        assert!(reg.has_handler::<ui_cmd::SetTaaEnabled>());
        assert!(reg.has_handler::<ui_cmd::SetDayCycleEnabled>());
        assert!(reg.has_handler::<ui_cmd::SetEnvironment>());
        assert!(reg.has_handler::<ui_cmd::SetDebugView>());
        assert!(reg.has_handler::<ui_cmd::ReloadShaders>());
        assert!(reg.has_handler::<ui_cmd::SetViewportExtent>());

        #[derive(Debug)]
        struct CustomToggle(bool);
        assert!(!reg.has_handler::<CustomToggle>());
        reg.register::<CustomToggle>(|_rt, cmd| {
            let _ = cmd.0;
        });
        assert!(reg.has_handler::<CustomToggle>());
    }

    #[test]
    fn plugin_build_render_registers_custom_system_and_transient_image() -> Result<()> {
        struct CustomOverlayPass;
        impl RenderSystem for CustomOverlayPass {
            fn record(
                &self,
                _ctx: &RenderContext<'_>,
                _graph: &mut GpuSystemGraph,
                _bb: &mut RenderBlackboard,
            ) -> Result<()> {
                Ok(())
            }
        }

        struct OverlayPlugin;
        impl EnginePlugin for OverlayPlugin {
            fn name(&self) -> &'static str {
                "test::overlay"
            }
            fn build(&self, _app: &mut PluginApp<'_>) -> Result<()> {
                Ok(())
            }
            fn build_render(&self, graph: &mut RenderSystemGraph) -> Result<()> {
                graph.declare_transient_image(TransientImageDesc::color_2d(
                    "PluginOverlayTex",
                    TransientExtent::FullInput,
                    Format::R16G16B16A16Sfloat,
                    ImageUsage::STORAGE | ImageUsage::SAMPLED,
                    &["PluginOverlayTex"],
                ));
                graph.add(
                    SystemSpec::new("PluginCustomOverlay")
                        .reads(&[engine_render_core::prod::Ldr::NAME])
                        .writes(&["PluginOverlayTex"]),
                    CustomOverlayPass,
                );
                Ok(())
            }
        }

        let mut graph = crate::default_render_systems();
        OverlayPlugin.build_render(&mut graph)?;
        graph.validate()?;
        let lifetimes = graph.transient_lifetimes()?;
        assert!(
            lifetimes
                .custom_images
                .iter()
                .any(|i| i.name == "PluginOverlayTex"),
            "plugin-declared transient image must enter RDG transient lifetime plan"
        );
        Ok(())
    }
}
