//! Translate a single console line into a panel change, local query or typed command.
//! There is deliberately no shell execution or reparsing the engine's CLI.
use super::super::PanelId;
use engine_telemetry::{DebugViewId, TelemetrySnapshot, UiCommand, commands as cmd, mib};

#[derive(Debug)]
pub(super) enum Action {
    Panel(Option<PanelId>),
    Send(UiCommand),
    Help,
    Panels,
    Clear,
    Stats,
    Ecs,
    Stream,
}

const HUD_USAGE: &str = "Use hud on|off or hud stats|ecs|stream|crosshair on|off";
pub(super) const HELP: [&str; 3] = [
    "ui <panel>  ·  ui list  ·  ui hide  ·  hud on|off  ·  hud stats|ecs|stream|crosshair on|off",
    "stats  ·  ecs.stats  ·  stream.stats  ·  tour  ·  pause  ·  step  ·  rumble  ·  view <name>  ·  reload",
    "Up / Down  History     Ctrl+U  Erase line     clear  Clear output     Esc  Return to viewport",
];

pub(super) fn parse(
    line: &str,
    mut plugins: impl Iterator<Item = PanelId>,
) -> Result<Action, &'static str> {
    use Action::*;
    let lower = line.to_ascii_lowercase();
    let words: Vec<_> = lower.split_whitespace().collect();
    let command = match words.as_slice() {
        ["help"] => return Ok(Help),
        ["clear"] => return Ok(Clear),
        ["stats"] => return Ok(Stats),
        ["ecs.stats"] => return Ok(Ecs),
        ["stream.stats"] => return Ok(Stream),
        ["ui"] | ["ui", "list"] => return Ok(Panels),
        ["ui", "hide"] => return Ok(Panel(None)),
        ["ui", name] => {
            return PanelId::parse(name)
                .or_else(|| plugins.find(|id| id.0.eq_ignore_ascii_case(name)))
                .map(|id| Panel(Some(id)))
                .ok_or("Unknown panel. Type ui list to see available names.");
        }
        ["ui", ..] => return Err("Use ui <panel>, ui list or ui hide"),
        ["hud", state @ ("on" | "off")] => UiCommand::new(cmd::SetHud {
            visible: Some(*state == "on"),
            ..Default::default()
        }),
        ["hud", field, state @ ("on" | "off")] => {
            let enabled = *state == "on";
            // Enable the overlay along with a requested element, but preserve other toggles.
            let mut patch = cmd::SetHud {
                visible: enabled.then_some(true),
                ..Default::default()
            };
            match *field {
                "stats" => patch.stats = Some(enabled),
                "ecs" => patch.ecs = Some(enabled),
                "stream" => patch.streaming = Some(enabled),
                "crosshair" => patch.crosshair = Some(enabled),
                _ => return Err(HUD_USAGE),
            }
            UiCommand::new(patch)
        }
        ["hud", ..] => return Err(HUD_USAGE),
        ["view", mode] => UiCommand::set_debug_view(
            DebugViewId::parse_cli(mode).ok_or("Unknown view. Try view lit or ui environment.")?,
        ),
        ["reload"] => UiCommand::reload_shaders(),
        ["pause"] => UiCommand::new(cmd::TogglePause),
        ["step"] => UiCommand::new(cmd::Step),
        ["tour"] => UiCommand::new(cmd::ToggleTour),
        ["rumble"] => UiCommand::new(cmd::TestRumble),
        _ => return Err("Unknown command or arguments. Type help for the command list."),
    };
    Ok(Send(command))
}

pub(super) fn stats(t: &TelemetrySnapshot) -> String {
    format!(
        "Frame {}  ·  {:.1} FPS  ·  GT {:.2}  RT {:.2}  RHI {:.2}  Phys {:.2} ms  ·  {} passes  ·  {}",
        t.time.frame_id,
        t.fps,
        t.gt_ms,
        t.rt_ms,
        t.rhi_ms,
        t.phys_ms,
        t.rdg_executed_passes,
        t.gpu_name,
    )
}

pub(super) fn ecs(t: &TelemetrySnapshot) -> String {
    format!(
        "Entities {}  ·  Persistent {}  ·  Active agents {}/{}  ·  Blocks {}/{}  ·  Migrations {}",
        t.total_entities,
        t.persistent_entities,
        t.active_agents,
        t.total_agents,
        t.cpu_blocks_used,
        t.cpu_blocks_total,
        t.migrations_this_frame,
    )
}

pub(super) fn streaming(t: &TelemetrySnapshot) -> [String; 2] {
    [
        format!(
            "Cells   {} activated   {} loaded   {} unloaded  ·  HLOD {:.0} m  ·  FastGeo {} pages / {} clusters / {} instances",
            t.activated_chunks,
            t.loaded_chunks,
            t.unloaded_chunks,
            t.hlod_horizon_m,
            t.fast_geo_pages,
            t.fast_geo_clusters,
            t.fast_geo_instances,
        ),
        format!(
            "Pending {} reads ({:.2} MiB)  ·  Ready {:.2} MiB  ·  Deferred {} transitions",
            t.pending_reads,
            mib(t.pending_bytes),
            mib(t.ready_bytes),
            t.deferred_transitions,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_resolves_builtin_and_plugin_ids_without_accepting_extra_tokens() {
        let request = |line: &str| parse(line, [PanelId("PhysicsTools")].into_iter());
        assert!(matches!(
            request(" UI  gPu "),
            Ok(Action::Panel(Some(PanelId::GPU)))
        ));
        assert!(matches!(
            request("ui physicstools"),
            Ok(Action::Panel(Some(PanelId("PhysicsTools"))))
        ));
        assert!(matches!(request("ui hide"), Ok(Action::Panel(None))));
        assert!(request("ui unregistered").is_err());
        assert!(request("ui assets more").is_err());
    }

    #[test]
    fn hud_toggles_patch_only_the_requested_fields() {
        let hud = |line: &str| {
            let Action::Send(command) = parse(line, std::iter::empty()).unwrap() else {
                panic!("expected HUD command");
            };
            command.downcast::<cmd::SetHud>().unwrap()
        };
        let patch = hud("hud stream on");
        assert_eq!(patch.streaming, Some(true));
        assert_eq!(patch.visible, Some(true));
        assert!(patch.ecs.is_none() && patch.stats.is_none() && patch.crosshair.is_none());
        let patch = hud("hud crosshair off");
        assert_eq!(patch.crosshair, Some(false));
        assert!(patch.visible.is_none());
        let patch = hud("hud off");
        assert_eq!(patch.visible, Some(false));
        assert!(patch.streaming.is_none());
        for invalid in ["hud", "hud ecs invalid", "hud off later", "hud bad on"] {
            assert!(parse(invalid, std::iter::empty()).is_err());
        }
    }
}
