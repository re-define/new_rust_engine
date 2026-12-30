use super::{AudioClip, AudioEvent, AudioPlan, plan::MAX_PENDING, timestamp};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

/// Shared read-only index. No samples or device resources in the world.
#[derive(Clone)]
pub struct AudioBank(Arc<BTreeMap<String, (AudioClip, PathBuf)>>);
impl AudioBank {
    pub fn ids(&self) -> impl ExactSizeIterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    pub fn validate(&self, event: &AudioEvent) -> Result<()> {
        event.validate(|id| self.0.contains_key(id))
    }

    #[cfg(feature = "native")]
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&AudioClip, &Path)> {
        self.0.values().map(|(clip, file)| (clip, file.as_path()))
    }
}

type Key = (Duration, u64);

/// Scene-local cancellation token. A ticket from a previous load is inert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioTicket {
    owner: u64,
    key: Key,
}

pub struct AudioTimeline {
    bank: AudioBank,
    owner: u64,
    next: u64,
    pending: BTreeMap<Key, AudioEvent>,
}

impl AudioTimeline {
    pub fn load(scene: &Path, plan: &AudioPlan) -> Result<Self> {
        static OWNER: AtomicU64 = AtomicU64::new(1);
        plan.validate()?;
        let mut clips = BTreeMap::new();
        for clip in &plan.clips {
            clips.insert(clip.id.clone(), (clip.clone(), clip.resolve(scene)?));
        }
        let mut timeline = Self {
            bank: AudioBank(Arc::new(clips)),
            owner: OWNER
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .map_err(|_| anyhow::anyhow!("audio scene id exhausted"))?,
            next: 0,
            pending: BTreeMap::new(),
        };
        for cue in &plan.cues {
            timeline.schedule(cue.at_s, cue.event.clone())?;
        }
        Ok(timeline)
    }

    pub fn bank(&self) -> &AudioBank {
        &self.bank
    }

    /// Absolute scene game time in seconds, rounded to the nearest nanosecond.
    pub fn schedule(&mut self, at_s: f64, event: AudioEvent) -> Result<AudioTicket> {
        ensure!(
            self.pending.len() < MAX_PENDING,
            "audio cue limit {MAX_PENDING} reached"
        );
        self.bank.validate(&event)?;
        let key = (timestamp(at_s)?, self.next);
        self.next = self.next.checked_add(1).context("audio cue id exhausted")?;
        self.pending.insert(key, event);
        Ok(AudioTicket {
            owner: self.owner,
            key,
        })
    }

    pub fn cancel(&mut self, ticket: AudioTicket) -> bool {
        self.owner == ticket.owner && self.pending.remove(&ticket.key).is_some()
    }

    /// Inspect the earliest cue without taking a mutable ECS resource borrow.
    /// Use the same rounding as schedule and drain_due at frame boundaries.
    pub fn has_due(&self, game_end_s: f64) -> Result<bool> {
        let Some(((next, _), _)) = self.pending.first_key_value() else {
            return Ok(false);
        };
        Ok(*next <= timestamp(game_end_s)?)
    }

    /// Call only for frames advancing game time. Drain all crossed instants
    /// once, with stable insertion order for ties, including time zero.
    pub fn drain_due(&mut self, game_end_s: f64) -> Result<Vec<AudioEvent>> {
        let end = timestamp(game_end_s)?;
        let mut due = Vec::new();
        while self
            .pending
            .first_key_value()
            .is_some_and(|((t, _), _)| *t <= end)
        {
            due.push(self.pending.pop_first().expect("checked nonempty queue").1);
        }
        Ok(due)
    }
}
