//! Only the audio worker opens streams and submits Kira commands. The
//! device callback never takes an engine lock or accesses the ECS.
use super::voice::{Handle, Voice};
use crate::{AudioBank, AudioClip, AudioEvent};
use anyhow::{Context, Result, ensure};
use kira::{
    AudioManager, Decibels, Panning, Tween,
    backend::Backend,
    sound::{static_sound::StaticSoundData, streaming::StreamingSoundData},
};
use std::sync::Arc;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

const MAX_VOICES: usize = 64;
const MAX_STREAMS: usize = 8;
const MAX_BUFFER_BYTES: usize = 128 << 20;
const MAX_CLIP_BYTES: usize = 16 << 20;

enum Source {
    Stream(PathBuf),
    Buffered(Arc<StaticSoundData>),
}

struct Clip {
    settings: AudioClip,
    source: Source,
}

impl Clip {
    fn start<B: Backend>(&self, manager: &mut AudioManager<B>, paused: bool) -> Result<Voice> {
        let AudioClip {
            id,
            looped,
            gain_db,
            pan,
            rate,
            ..
        } = &self.settings;
        let (handle, duration) = match &self.source {
            Source::Stream(file) => {
                let mut data = StreamingSoundData::from_file(file)?
                    .volume(Decibels(*gain_db))
                    .panning(Panning(*pan))
                    .playback_rate(*rate);
                ensure!(data.num_frames() > 0, "empty audio stream");
                if *looped {
                    data = data.loop_region(..);
                }
                let len = data.duration();
                (Handle::Stream(manager.play(data)?), len)
            }
            Source::Buffered(data) => {
                let mut data = data
                    .volume(Decibels(*gain_db))
                    .panning(Panning(*pan))
                    .playback_rate(*rate);
                if *looped {
                    data = data.loop_region(..);
                }
                let len = data.duration();
                (Handle::Buffered(manager.play(data)?), len)
            }
        };
        Ok(Voice::new(id, handle, duration, paused))
    }
}

#[derive(Default)]
struct Buffers {
    bytes: usize,
    files: HashMap<PathBuf, Arc<StaticSoundData>>,
}

impl Buffers {
    fn load(&mut self, path: &Path) -> Result<Source> {
        if let Some(buffer) = self.files.get(path) {
            return Ok(Source::Buffered(buffer.clone()));
        }
        // Inspect declared sample count before full decode. Cross-check the
        // actual output too because packet padding can change the length.
        let available = (MAX_BUFFER_BYTES - self.bytes).min(MAX_CLIP_BYTES);
        let fit = |frames: usize| frames > 0 && frames <= available / size_of::<kira::Frame>();
        let declared = StreamingSoundData::from_file(path)?.num_frames();
        ensure!(
            fit(declared),
            "empty clip or decoded buffer limit exceeded, use stream=true for long audio"
        );
        let data = Arc::new(StaticSoundData::from_file(path)?);
        ensure!(
            fit(data.frames.len()) && data.sample_rate > 0,
            "invalid or oversized decoded clip"
        );
        self.bytes += size_of_val(data.frames.as_ref());
        self.files.insert(path.to_owned(), data.clone());
        Ok(Source::Buffered(data))
    }
}

pub(super) struct Mixer<B: Backend> {
    pub manager: AudioManager<B>,
    clips: HashMap<String, Clip>,
    voices: Vec<Voice>,
    paused: bool,
}

impl<B: Backend> Mixer<B> {
    pub fn new(
        manager: AudioManager<B>,
        bank: &AudioBank,
        mut report: impl FnMut(anyhow::Error),
    ) -> Self {
        let mut buffers = Buffers::default();
        let mut clips = HashMap::new();
        for (def, file) in bank.entries() {
            let source = if def.stream {
                Source::Stream(file.to_owned())
            } else {
                match buffers.load(file) {
                    Ok(source) => source,
                    Err(err) => {
                        report(err.context(format!("preload {:?} at {}", def.id, file.display())));
                        continue;
                    }
                }
            };
            clips.insert(
                def.id.clone(),
                Clip {
                    settings: def.clone(),
                    source,
                },
            );
        }
        Self {
            manager,
            clips,
            voices: Vec::with_capacity(MAX_VOICES),
            paused: false,
        }
    }

    pub fn active(&self) -> usize {
        self.voices.len()
    }

    pub fn prune(&mut self, mut report: impl FnMut(anyhow::Error)) {
        self.voices.retain_mut(|v| match v.finished() {
            Ok(finished) => !finished,
            Err(err) => {
                report(err.context(format!("decode stream {:?}", v.clip)));
                false
            }
        });
    }

    pub fn sync_game(&mut self, paused: bool) {
        if self.paused != paused {
            self.paused = paused;
            for voice in &mut self.voices {
                voice.sync_game(paused);
            }
        }
    }

    pub fn apply(&mut self, event: &AudioEvent) -> Result<()> {
        event.validate(|id| self.clips.contains_key(id))?;
        match event {
            AudioEvent::Play { clip } => {
                ensure!(
                    self.voices.len() < MAX_VOICES,
                    "all {MAX_VOICES} audio voices occupied"
                );
                let source = &self.clips[clip];
                if source.settings.stream {
                    ensure!(
                        self.voices.iter().filter(|v| v.is_stream()).count() < MAX_STREAMS,
                        "all {MAX_STREAMS} streams occupied"
                    );
                }
                let voice = source
                    .start(&mut self.manager, self.paused)
                    .with_context(|| format!("play clip {clip:?}"))?;
                self.voices.push(voice);
            }
            AudioEvent::Master { gain_db } => {
                self.manager
                    .main_track()
                    .set_volume(Decibels(*gain_db), Tween::default());
            }
            AudioEvent::StopAll => {
                for voice in &mut self.voices {
                    voice.stop();
                }
            }
            _ => {
                let id = event.clip().expect("clip control");
                if let AudioEvent::Volume { gain_db, .. } = event {
                    self.clips.get_mut(id).expect("validated").settings.gain_db = *gain_db;
                }
                for voice in self.voices.iter_mut().filter(|v| v.clip == id) {
                    match *event {
                        AudioEvent::Pause { .. } => voice.pause(true, self.paused),
                        AudioEvent::Resume { .. } => voice.pause(false, self.paused),
                        AudioEvent::Stop { .. } => voice.stop(),
                        AudioEvent::Seek { seconds, .. } => voice.seek(seconds)?,
                        AudioEvent::Volume { gain_db, .. } => voice.volume(gain_db),
                        _ => unreachable!(),
                    }
                }
            }
        }
        Ok(())
    }
}
