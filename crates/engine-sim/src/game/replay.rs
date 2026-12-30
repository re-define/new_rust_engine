//! Versioned, frame-addressed input for repeatable game tests. The tape can
//! submit input only. It has no access to entities, transforms or time scale.
use super::Binding;
use crate::InputEvent;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::VecDeque;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tape {
    version: u32,
    hz: u32,
    frames: u64,
    events: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    tick: u64,
    event: Event,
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

pub struct Replay {
    pub hz: u32,
    pub frames: u64,
    pending: VecDeque<(u64, InputEvent)>,
}

impl Replay {
    pub fn parse(source: &str) -> Result<Self> {
        ensure!(source.len() <= 16 * 1024 * 1024, "input tape too large");
        let tape: Tape = serde_json::from_str(source.trim_start_matches('\u{feff}'))?;
        ensure!(
            tape.version == 1 && (10..=480).contains(&tape.hz) && tape.frames > 0,
            "invalid input tape version or clock"
        );
        let mut pending = VecDeque::new();
        let mut previous = 0;
        for Entry { tick, event } in tape.events {
            ensure!(
                tick >= previous && (1..=tape.frames).contains(&tick),
                "input tape uses ordered one-based ticks"
            );
            previous = tick;
            let sample = match event {
                Event::Down(key) | Event::Up(key) => InputEvent::KeyState {
                    code: key
                        .key()
                        .context("expected a button, not a stick direction")?,
                    pressed: matches!(event, Event::Down(_)),
                },
                Event::Stick(movement) => {
                    ensure!(
                        movement.iter().all(|v| (-1.0..=1.0).contains(v)),
                        "invalid stick axis"
                    );
                    InputEvent::Axes { movement, lift: 0. }
                }
                Event::Look([dx, dy]) => {
                    ensure!(dx.is_finite() && dy.is_finite(), "non-finite pointer delta");
                    InputEvent::MouseDelta { dx, dy }
                }
                Event::Scroll(delta) => {
                    ensure!(delta.is_finite(), "non-finite wheel delta");
                    InputEvent::Scroll { delta }
                }
                Event::Reset => InputEvent::Reset,
            };
            pending.push_back((tick, sample));
        }
        Ok(Self {
            hz: tape.hz,
            frames: tape.frames,
            pending,
        })
    }

    pub fn events(&mut self, tick: u64, output: &mut Vec<InputEvent>) -> Result<()> {
        while let Some(&(at, event)) = self.pending.front() {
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
