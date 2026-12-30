//! Each loaded scene owns one independent audio cursor and playback worker.
//! The UI sends typed requests. Simulation events never depend on GPUI.
use anyhow::{Context, Result};
use engine_audio::{AudioEvent, AudioOutput, AudioTimeline};
use engine_runtime::{EngineRuntime, telemetry::commands::Audio};
use engine_world::{MessageCursor, World};

pub(super) struct SceneAudio {
    output: Result<AudioOutput, String>,
    cursor: MessageCursor<AudioEvent>,
}

impl SceneAudio {
    pub fn open(world: &World) -> Self {
        let output = match world.resource::<AudioTimeline>() {
            Some(t) if t.bank().ids().len() > 0 => {
                AudioOutput::open(t.bank().clone()).map_err(|err| {
                    eprintln!("[Audio] Scene continues silently: {err:#}");
                    format!("Audio unavailable: {err:#}")
                })
            }
            _ => Err("No clips declared in this scene".into()),
        };
        Self {
            output,
            cursor: MessageCursor::default(),
        }
    }

    pub fn command(&self, engine: &mut EngineRuntime, cmd: Audio) {
        let time = engine.frame_time().game_end_s;
        let response = match self.handle(&mut engine.world, time, cmd) {
            Ok(message) => message,
            Err(error) => format!("Audio: {error:#}"),
        };
        engine.studio.reply(response);
    }

    fn handle(&self, world: &mut World, now: f64, cmd: Audio) -> Result<String> {
        let t = world
            .resource::<AudioTimeline>()
            .context("no scene timeline")?;
        if cmd == Audio::List {
            let ids = t.bank().ids().collect::<Vec<_>>();
            return Ok(if ids.is_empty() {
                "No clips declared in this scene".into()
            } else {
                format!("Audio clips: {}", ids.join(", "))
            });
        }
        let output = self
            .output
            .as_ref()
            .map_err(|why| anyhow::anyhow!("{why}"))?;
        if cmd == Audio::Status {
            let s = output.status();
            return Ok(format!(
                "Game {now:.3}s · {} · voices {} · starts {} · errors {}{}",
                if s.game_paused { "paused" } else { "running" },
                s.playing_or_paused,
                s.starts,
                s.errors,
                s.last_error.map_or_else(String::new, |e| format!(" · {e}"))
            ));
        }
        enqueue(world, cmd)
    }

    pub fn publish(&mut self, world: &World, paused: bool) {
        let Ok(output) = &mut self.output else { return };
        let mut events = Vec::new();
        if world.messages_missed(&self.cursor) {
            eprintln!("[Audio] Missed audio messages, resetting playback");
            events.push(AudioEvent::StopAll);
        }
        events.extend(world.read_messages(&mut self.cursor).cloned());
        if let Err(err) = output.submit(paused, events) {
            eprintln!("[Audio] Stopping scene playback: {err:#}");
            self.output = Err(format!("Audio disabled for this scene: {err:#}"));
        }
    }
}

fn enqueue(world: &mut World, cmd: Audio) -> Result<String> {
    let event = match cmd {
        Audio::At { seconds, clip } => {
            world
                .resource_mut::<AudioTimeline>()
                .context("no scene timeline")?
                .schedule(seconds, AudioEvent::play(&clip))?;
            return Ok(format!("Scheduled {clip} at game time {seconds:.3}s"));
        }
        Audio::Play(clip) => AudioEvent::play(clip),
        Audio::Pause(clip) => AudioEvent::Pause { clip },
        Audio::Resume(clip) => AudioEvent::Resume { clip },
        Audio::Stop(clip) => AudioEvent::Stop { clip },
        Audio::StopAll => AudioEvent::StopAll,
        Audio::Seek { clip, seconds } => AudioEvent::Seek { clip, seconds },
        Audio::Volume { clip, gain_db } => AudioEvent::Volume { clip, gain_db },
        Audio::Master(gain_db) => AudioEvent::Master { gain_db },
        Audio::List | Audio::Status => anyhow::bail!("expected playback command"),
    };
    world
        .resource::<AudioTimeline>()
        .context("no scene timeline")?
        .bank()
        .validate(&event)?;
    world.send_message(event);
    Ok("Audio command queued".into())
}

impl Drop for SceneAudio {
    fn drop(&mut self) {
        if let Ok(output) = &self.output {
            let status = output.status();
            println!(
                "[Audio] scene closed | starts={} active={} errors={}",
                status.starts, status.playing_or_paused, status.errors
            );
        }
    }
}
