//! Only the audio worker opens streams and submits Kira commands. The
//! device callback never takes an engine lock or accesses the ECS.
use super::voice::{Handle, Voice};
use crate::{AudioBank, AudioClip, AudioEvent};
use anyhow::{Context, Result, ensure};
use kira::{
    AudioManager, Decibels, Panning, Tween,
    backend::Backend,
    sound::{
        static_sound::StaticSoundData,
        streaming::{StreamingSoundData, StreamingSoundSettings},
    },
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_VOICES: usize = 64;
const MAX_STREAMS: usize = 8;
const MAX_BUFFER_BYTES: usize = 128 << 20;
const MAX_CLIP_BYTES: usize = 16 << 20;

enum Clip {
    Stream {
        file: PathBuf,
        settings: StreamingSoundSettings,
    },
    Buffered(StaticSoundData),
}

impl Clip {
    fn prepare(def: &AudioClip, file: &Path, buffers: &mut Buffers) -> Result<Self> {
        let gain = Decibels(def.gain_db);
        let pan = Panning(def.pan);
        if def.stream {
            let mut settings = StreamingSoundSettings::new()
                .volume(gain)
                .panning(pan)
                .playback_rate(def.rate);
            if def.looped {
                settings = settings.loop_region(..);
            }
            Ok(Self::Stream {
                file: file.to_owned(),
                settings,
            })
        } else {
            // StaticSoundData already shares its samples via Arc. Configure
            // the per-ID template once so each play needs just one clone.
            let mut data = buffers.load(file)?;
            data.settings = data
                .settings
                .volume(gain)
                .panning(pan)
                .playback_rate(def.rate);
            if def.looped {
                data.settings = data.settings.loop_region(..);
            }
            Ok(Self::Buffered(data))
        }
    }

    fn volume(&mut self, db: f32) {
        match self {
            Self::Stream { settings, .. } => settings.volume = Decibels(db).into(),
            Self::Buffered(data) => data.settings.volume = Decibels(db).into(),
        }
    }

    fn start<B: Backend>(&self, manager: &mut AudioManager<B>) -> Result<(Handle, Duration)> {
        match self {
            Self::Stream { file, settings } => {
                let data = StreamingSoundData::from_file(file)?.with_settings(*settings);
                ensure!(data.num_frames() > 0, "empty audio stream");
                let len = data.duration();
                Ok((Handle::Stream(manager.play(data)?), len))
            }
            Self::Buffered(data) => Ok((
                Handle::Buffered(manager.play(data.clone())?),
                data.duration(),
            )),
        }
    }
}

#[derive(Default)]
struct Buffers {
    bytes: usize,
    files: HashMap<PathBuf, StaticSoundData>,
}

impl Buffers {
    fn load(&mut self, path: &Path) -> Result<StaticSoundData> {
        if let Some(buffer) = self.files.get(path) {
            return Ok(buffer.clone());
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
        let data = StaticSoundData::from_file(path)?;
        ensure!(
            fit(data.frames.len()) && data.sample_rate > 0,
            "invalid or oversized decoded clip"
        );
        self.bytes += size_of_val(data.frames.as_ref());
        self.files.insert(path.to_owned(), data.clone());
        Ok(data)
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
        let mut clips = HashMap::with_capacity(bank.ids().len());
        for (def, file) in bank.entries() {
            match Clip::prepare(def, file, &mut buffers) {
                Ok(clip) => {
                    clips.insert(def.id.clone(), clip);
                }
                Err(err) => {
                    report(err.context(format!("preload {:?} at {}", def.id, file.display())))
                }
            }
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

    pub fn begin_batch(&mut self, paused: bool) {
        if self.paused != paused {
            self.paused = paused;
            for voice in &mut self.voices {
                voice.sync_game(paused);
            }
        }
    }

    pub fn apply(&mut self, event: AudioEvent) -> Result<()> {
        event.validate(|id| self.clips.contains_key(id))?;
        match event {
            AudioEvent::Play { clip } => {
                ensure!(
                    self.voices.len() < MAX_VOICES,
                    "all {MAX_VOICES} audio voices occupied"
                );
                let source = &self.clips[&clip];
                if matches!(source, Clip::Stream { .. }) {
                    ensure!(
                        self.voices.iter().filter(|v| v.is_stream()).count() < MAX_STREAMS,
                        "all {MAX_STREAMS} streams occupied"
                    );
                }
                let (handle, duration) = source
                    .start(&mut self.manager)
                    .with_context(|| format!("play clip {clip:?}"))?;
                self.voices
                    .push(Voice::new(clip, handle, duration, self.paused));
            }
            AudioEvent::Master { gain_db } => {
                self.manager
                    .main_track()
                    .set_volume(Decibels(gain_db), Tween::default());
            }
            AudioEvent::StopAll => {
                for voice in &mut self.voices {
                    voice.stop();
                }
            }
            _ => {
                let id = event.clip().expect("clip control");
                if let AudioEvent::Volume { gain_db, .. } = event {
                    self.clips.get_mut(id).expect("validated").volume(gain_db);
                }
                for voice in self.voices.iter_mut().filter(|v| v.clip == id) {
                    match event {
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
