//! Open runtime plugin protocol (`EnginePlugin`) and type-erased `UiCommandRegistry`.
//!
//! Replaces hardcoded `if-else` command chains and ad-hoc startup wiring so games,
//! Studio panels, and engine extensions can register ECS systems, `WorldSystemGraph`
//! jobs, relationships, resources, and custom `UiCommand` handlers through one protocol.

use crate::EngineRuntime;
use crate::telemetry::{UiCommand, commands as ui_cmd};
use anyhow::{Result, ensure};
use std::any::TypeId;
use std::collections::HashMap;

/// Composable engine extension installed on an [`EngineRuntime`] (or [`crate::scene::SceneBuilder`]).
///
/// Plugins can register ECS components/relationships, schedule systems into [`engine_world::SystemSet`]s,
/// install [`crate::WorldSystemGraph`] nodes, insert resources, and register typed [`UiCommand`] handlers.
pub trait EnginePlugin: Send + Sync {
    fn name(&self) -> &'static str;
    fn build(&self, runtime: &mut EngineRuntime) -> Result<()>;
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
            rt.selected_entity = c.0;
        });

        self.register::<ui_cmd::InspectChunk>(|rt, c| {
            rt.inspected_chunk_target = c.0.map(|[x, z]| Some([x, 0, z]));
        });

        self.register::<ui_cmd::InspectChunk3D>(|rt, c| {
            rt.inspected_chunk_target = c.0.map(Some);
        });

        self.register::<ui_cmd::InspectPersistentLayer>(|rt, _| {
            rt.inspected_chunk_target = Some(None);
        });

        self.register::<ui_cmd::SetGpuProfile>(|rt, c| {
            rt.render_thread.gpu_profiler.configure(c.0, c.1);
        });

        self.register::<ui_cmd::SetShadowsEnabled>(|rt, c| {
            rt.render_config.enable_shadows = c.0;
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
            rt.day_cycle_enabled = c.0;
            if c.0 {
                rt.hour_override = None;
            }
        });

        self.register::<ui_cmd::SetEnvironment>(|rt, c| {
            let env = c.0;
            if (env.hour_of_day - rt.environment_controls.hour_of_day).abs() > 1e-3 {
                rt.day_cycle_enabled = false;
                rt.hour_override = Some(env.hour_of_day.rem_euclid(24.0));
            }
            rt.render_config.options.exposure = if env.exposure_ev.abs() < 1e-3 {
                engine_render_core::CameraExposure::Auto
            } else {
                engine_render_core::CameraExposure::Fixed {
                    gain_ev: env.exposure_ev.clamp(-8.0, 8.0),
                }
            };
            rt.render_config.atmosphere.cloud_layer[2] = env.cloud_coverage.clamp(0.0, 1.0);
            rt.render_config.options.clouds = if env.cloud_coverage > 0.01 {
                engine_render_core::CloudMode::Scene
            } else {
                engine_render_core::CloudMode::Clear
            };
            rt.render_config.debug_view = env.debug_view;
            let reload_count = rt.environment_controls.shader_reload_count;
            rt.environment_controls = env;
            rt.environment_controls.shader_reload_count = reload_count;
        });

        self.register::<ui_cmd::SetDebugView>(|rt, c| {
            rt.environment_controls.debug_view = c.0;
            rt.render_config.debug_view = c.0;
        });

        self.register::<ui_cmd::ReloadShaders>(|rt, _| {
            rt.environment_controls.shader_reload_count = rt
                .environment_controls
                .shader_reload_count
                .saturating_add(1);
            rt.render_config.capture_graph = true;
            rt.render_thread.request_shader_reload();
        });

        self.register::<ui_cmd::SetViewportExtent>(|rt, c| {
            let ext = c.0;
            if ext[0] > 0 && ext[1] > 0 {
                rt.viewport_extent = ext;
                rt.render_thread.resize_swapchain(ext);
            }
        });
    }
}

/// Built-in plugin ensuring default Studio UI command handlers are registered.
pub struct DefaultUiPlugin;

impl EnginePlugin for DefaultUiPlugin {
    fn name(&self) -> &'static str {
        "engine::default_ui"
    }

    fn build(&self, runtime: &mut EngineRuntime) -> Result<()> {
        ensure!(
            !runtime.ui_commands.is_empty(),
            "DefaultUiPlugin expects initialized built-in UI command registry"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_registry_covers_all_standard_commands_and_custom_types() {
        let mut reg = UiCommandRegistry::with_builtins();
        assert!(reg.has_handler::<ui_cmd::Shutdown>());
        assert!(reg.has_handler::<ui_cmd::SelectEntity>());
        assert!(reg.has_handler::<ui_cmd::InspectChunk>());
        assert!(reg.has_handler::<ui_cmd::InspectChunk3D>());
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
}
