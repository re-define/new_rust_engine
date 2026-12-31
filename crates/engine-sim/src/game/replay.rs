//! Versioned, frame-addressed input for repeatable game tests. The tape can
//! submit input only. It has no access to entities, transforms or time scale.
use super::Binding;
use crate::InputEvent;
use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer, de::Error};
use std::collections::VecDeque;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tape {
    version: u32,
    hz: u32,
    frames: u64,
    events: VecDeque<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    tick: u64,
    #[serde(deserialize_with = "input_event")]
    event: InputEvent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Event {
    Down(Binding),
    Up(Binding),
    Stick([f32; 2]),
    Look([f32; 2]),
    Scroll(f32),
    Reset,
}

// Decode directly into playback storage. An additional event list would
// remain allocated while building the queue for a large recording.
fn input_event<'de, D: Deserializer<'de>>(input: D) -> Result<InputEvent, D::Error> {
    let event = Event::deserialize(input)?;
    Ok(match event {
        Event::Down(key) | Event::Up(key) => InputEvent::KeyState {
            code: key
                .key()
                .ok_or_else(|| D::Error::custom("expected a button, not a stick direction"))?,
            pressed: matches!(event, Event::Down(_)),
        },
        Event::Stick(movement) if movement.iter().all(|v| (-1.0..=1.0).contains(v)) => {
            InputEvent::Axes { movement, lift: 0. }
        }
        Event::Look([dx, dy]) if dx.is_finite() && dy.is_finite() => {
            InputEvent::MouseDelta { dx, dy }
        }
        Event::Scroll(delta) if delta.is_finite() => InputEvent::Scroll { delta },
        Event::Reset => InputEvent::Reset,
        Event::Stick(_) => return Err(D::Error::custom("invalid stick axis")),
        Event::Look(_) => return Err(D::Error::custom("non-finite pointer delta")),
        Event::Scroll(_) => return Err(D::Error::custom("non-finite wheel delta")),
    })
}

pub struct Replay {
    pub hz: u32,
    pub frames: u64,
    pending: VecDeque<Entry>,
}

impl Replay {
    pub const MAX_SOURCE_BYTES: usize = 16 * 1024 * 1024;

    pub fn parse(source: &str) -> Result<Self> {
        ensure!(
            source.len() <= Self::MAX_SOURCE_BYTES,
            "input tape too large"
        );
        let tape: Tape = serde_json::from_str(source.trim_start_matches('\u{feff}'))?;
        ensure!(
            tape.version == 1 && (10..=480).contains(&tape.hz) && tape.frames > 0,
            "invalid input tape version or clock"
        );
        let mut previous = 0;
        for &Entry { tick, .. } in &tape.events {
            ensure!(
                tick >= previous && (1..=tape.frames).contains(&tick),
                "input tape uses ordered one-based ticks"
            );
            previous = tick;
        }
        Ok(Self {
            hz: tape.hz,
            frames: tape.frames,
            pending: tape.events,
        })
    }

    pub fn events(&mut self, tick: u64, output: &mut Vec<InputEvent>) -> Result<()> {
        while let Some(&Entry { tick: at, event }) = self.pending.front() {
            ensure!(at >= tick, "missed replay tick {at}");
            if at > tick {
                break;
            }
            self.pending.pop_front();
            output.push(event);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn replay_rejects_invalid_axes_game_commands_and_missed_ticks() -> Result<()> {
        let mut events = Vec::new();
        for event in [
            json!({"down":"stick_up"}),
            json!({"stick":[-2,0]}),
            json!({"position":[1,2,3]}),
        ] {
            let bad = json!({"version":1,"hz":60,"frames":4,"events":[{"tick":1,"event":event}]});
            assert!(Replay::parse(&bad.to_string()).is_err());
        }
        let mut unordered = json!({"version":1,"hz":60,"frames":4,"events":[{"tick":2,"event":"reset"},{"tick":1,"event":"reset"}]});
        assert!(Replay::parse(&unordered.to_string()).is_err());
        unordered["events"][1]["tick"] = json!(4);
        let mut tape = Replay::parse(&unordered.to_string())?;
        assert!(tape.events(3, &mut events).is_err());
        // A failed read does not discard the next event.
        tape.events(2, &mut events)?;
        assert_eq!(events, [InputEvent::Reset]);
        tape.events(4, &mut events)?;
        assert_eq!(events, [InputEvent::Reset, InputEvent::Reset]);
        Ok(())
    }
}
