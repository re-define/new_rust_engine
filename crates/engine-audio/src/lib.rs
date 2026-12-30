//! Scene-owned clips, deterministic game-time cues and optional native output.
//! The simulation never owns a device or an audio thread.

mod plan;
mod timeline;

pub use plan::{AudioClip, AudioCue, AudioPlan};
pub use timeline::{AudioBank, AudioTicket, AudioTimeline};

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::{AudioOutput, AudioStatus};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Transport controls target all current voices of a clip. Volume also
/// sets the gain of subsequent plays. StopAll leaves future cues intact.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum AudioEvent {
    Play { clip: String },
    Pause { clip: String },
    Resume { clip: String },
    Stop { clip: String },
    Seek { clip: String, seconds: f64 },
    Volume { clip: String, gain_db: f32 },
    Master { gain_db: f32 },
    StopAll,
}

impl AudioEvent {
    pub fn play(clip: impl Into<String>) -> Self {
        Self::Play { clip: clip.into() }
    }

    fn clip(&self) -> Option<&str> {
        match self {
            Self::Play { clip }
            | Self::Pause { clip }
            | Self::Resume { clip }
            | Self::Stop { clip }
            | Self::Seek { clip, .. }
            | Self::Volume { clip, .. } => Some(clip),
            Self::StopAll | Self::Master { .. } => None,
        }
    }

    fn validate(&self, known: impl FnOnce(&str) -> bool) -> Result<()> {
        if let Some(id) = self.clip() {
            ensure!(known(id), "undeclared audio clip {id:?}");
        }
        match *self {
            Self::Seek { seconds, .. } => {
                ensure!(
                    (0.0..=86400.0).contains(&seconds),
                    "seek outside 0..=86400 s"
                );
            }
            Self::Volume { gain_db, .. } | Self::Master { gain_db } => check_gain(gain_db)?,
            _ => {}
        }
        Ok(())
    }
}

fn check_gain(db: f32) -> Result<()> {
    ensure!((-60.0..=0.0).contains(&db), "audio gain outside -60..=0 dB");
    Ok(())
}

fn timestamp(seconds: f64) -> Result<Duration> {
    Duration::try_from_secs_f64(seconds)
        .map_err(|_| anyhow::anyhow!("invalid game time {seconds} s"))
}
