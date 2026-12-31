//! Kira provides distinct handles for buffered and streamed sounds. Keep
//! gameplay pause and explicit per-clip pause independent across both paths.
use anyhow::{Result, ensure};
use kira::{
    Decibels, Tween,
    sound::{
        FromFileError, PlaybackState, static_sound::StaticSoundHandle,
        streaming::StreamingSoundHandle,
    },
};
use std::time::Duration;

const FADE: Tween = Tween {
    duration: Duration::from_millis(5),
    easing: kira::Easing::Linear,
    start_time: kira::StartTime::Immediate,
};

pub(super) enum Handle {
    Buffered(StaticSoundHandle),
    Stream(StreamingSoundHandle<FromFileError>),
}

pub(super) struct Voice {
    pub clip: String,
    handle: Handle,
    length_s: f64,
    manual_pause: bool,
    suspended: bool,
    stopping: bool,
}

macro_rules! control {
    ($voice:expr, $method:ident($($arg:expr),*)) => {
        match &mut $voice.handle {
            Handle::Buffered(h) => h.$method($($arg),*),
            Handle::Stream(h) => h.$method($($arg),*),
        }
    };
}

impl Voice {
    pub fn new(clip: String, handle: Handle, length: Duration, paused: bool) -> Self {
        let mut voice = Self {
            clip,
            handle,
            length_s: length.as_secs_f64(),
            manual_pause: false,
            suspended: false,
            stopping: false,
        };
        voice.sync_game(paused);
        voice
    }

    pub fn is_stream(&self) -> bool {
        matches!(self.handle, Handle::Stream(_))
    }

    pub fn finished(&mut self) -> Result<bool> {
        if let Handle::Stream(h) = &mut self.handle
            && let Some(error) = h.pop_error()
        {
            self.stop();
            return Err(error.into());
        }
        Ok(control!(self, state()) == PlaybackState::Stopped)
    }

    pub fn sync_game(&mut self, game_paused: bool) {
        let pause = game_paused || self.manual_pause;
        if self.stopping || pause == self.suspended {
            return;
        }
        self.suspended = pause;
        if pause {
            // Kira 0.12 reads pause before resume, even across batches.
            // Supersede any unread resume in its own slot. WaitingToResume
            // freezes playback until an explicit resume replaces this delay.
            control!(
                self,
                resume_at(kira::StartTime::Delayed(Duration::MAX), FADE)
            );
            control!(
                self,
                pause(Tween {
                    duration: Duration::ZERO,
                    ..FADE
                })
            );
        } else {
            control!(self, resume(FADE));
        }
    }

    pub fn pause(&mut self, manual: bool, game_paused: bool) {
        self.manual_pause = manual;
        self.sync_game(game_paused);
    }

    pub fn seek(&mut self, seconds: f64) -> Result<()> {
        ensure!(
            seconds < self.length_s,
            "seek to {seconds}s beyond end of {:?}",
            self.clip
        );
        if !self.stopping {
            control!(self, seek_to(seconds));
        }
        Ok(())
    }

    pub fn volume(&mut self, db: f32) {
        if !self.stopping {
            control!(self, set_volume(Decibels(db), FADE));
        }
    }

    pub fn stop(&mut self) {
        if !self.stopping {
            self.stopping = true;
            control!(self, stop(FADE));
        }
    }
}
