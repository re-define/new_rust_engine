use super::*;
use kira::backend::{Backend, Renderer};
use std::{convert::Infallible, time::Instant};

// Pump Kira's production renderer into a capture buffer. No device or
// sound server is required for mixer checks on CI or on a muted desktop.
#[derive(Default)]
struct Capture(Option<Renderer>);
impl Backend for Capture {
    type Settings = ();
    type Error = Infallible;
    fn setup(_: (), _: usize) -> Result<(Self, u32), Infallible> {
        Ok((Self(None), 48_000))
    }
    fn start(&mut self, renderer: Renderer) -> Result<(), Infallible> {
        self.0 = Some(renderer);
        Ok(())
    }
}

fn render_samples(mixer: &mut Mixer<Capture>) -> [f32; 2048] {
    let renderer = mixer.manager.backend_mut().0.as_mut().unwrap();
    let mut samples = [0.0f32; 2048];
    renderer.on_start_processing();
    renderer.process(&mut samples, 2);
    mixer.prune(|e| panic!("{e:#}"));
    assert!(samples.iter().all(|s| s.is_finite()));
    samples
}

fn render(mixer: &mut Mixer<Capture>) -> f32 {
    render_samples(mixer)[1536..]
        .iter()
        .copied()
        .map(f32::abs)
        .fold(0., f32::max)
}

fn silent(mixer: &mut Mixer<Capture>) -> bool {
    render_samples(mixer).iter().all(|&s| s == 0.)
}

fn fixture() -> Result<(tempfile::TempDir, Mixer<Capture>)> {
    // A short non-musical PCM test signal. The second half is silent
    // to check that a seek changes actual output samples.
    let mut wav = b"RIFF".to_vec();
    let frames = 48000_u32;
    wav.extend((36 + 2 * frames).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(48000_u32.to_le_bytes());
    wav.extend(96000_u32.to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend((2 * frames).to_le_bytes());
    for n in 0..frames {
        let sample = if n < frames / 2 {
            (n.wrapping_mul(37813) & 8191) as i16 - 4096
        } else {
            0
        };
        wav.extend(sample.to_le_bytes());
    }
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("short.wav"), &wav)?;
    let plan = serde_json::from_str(
        r#"{"clips":[
        {"id":"one","file":"short.wav"},
        {"id":"loop","file":"short.wav","looped":true},
        {"id":"stream","file":"short.wav","stream":true,"looped":true}
    ]}"#,
    )?;
    let timeline = crate::AudioTimeline::load(dir.path(), &plan)?;
    let manager = AudioManager::new(Default::default())?;
    let mixer = Mixer::new(manager, timeline.bank(), |e| panic!("{e:#}"));
    Ok((dir, mixer))
}

#[test]
fn decoded_samples_obey_transport_pause_volume_seek_and_retirement() -> Result<()> {
    use AudioEvent::*;
    let (_dir, mut m) = fixture()?;
    let clip = "one".to_owned();
    assert!(m.apply(AudioEvent::play("unregistered")).is_err());
    m.apply(AudioEvent::play(&clip))?;
    let loud = render(&mut m);
    assert!(loud > 0.04);
    m.apply(Volume {
        clip: clip.clone(),
        gain_db: -12.,
    })?;
    let quiet = render(&mut m);
    assert!(quiet > 0. && quiet < loud * 0.4);
    m.begin_batch(true);
    assert_eq!(render(&mut m), 0.);
    m.apply(Pause { clip: clip.clone() })?;
    m.begin_batch(false);
    assert_eq!(render(&mut m), 0.);
    m.apply(Resume { clip: clip.clone() })?;
    assert!(render(&mut m) > 0.);
    m.apply(Seek {
        clip: clip.clone(),
        seconds: 0.7,
    })?;
    assert_eq!(render(&mut m), 0.);
    assert!(
        m.apply(Seek {
            clip: clip.clone(),
            seconds: 2.
        })
        .is_err()
    );
    m.apply(Seek {
        clip,
        seconds: 0.01,
    })?;
    assert!(render(&mut m) > 0.);
    for _ in 0..50 {
        render(&mut m);
    }
    assert_eq!(m.active(), 0);
    m.apply(AudioEvent::play("loop"))?;
    for _ in 0..48 {
        render(&mut m);
    }
    assert!(render(&mut m) > 0.);
    m.apply(Master { gain_db: -60. })?;
    assert_eq!(render(&mut m), 0.);
    m.apply(StopAll)?;
    for _ in 0..3 {
        render(&mut m);
    }
    assert_eq!(m.active(), 0);
    Ok(())
}

#[test]
fn last_pause_or_resume_before_the_callback_controls_each_voice() -> Result<()> {
    use AudioEvent::*;
    let (_dir, mut m) = fixture()?;
    let clip = "loop".to_owned();
    let pause = Pause { clip: clip.clone() };
    let resume = Resume { clip: clip.clone() };
    m.apply(AudioEvent::play(&clip))?;
    let baseline = render(&mut m);
    assert!(baseline > 0.04);
    m.apply(pause.clone())?;
    assert_eq!(render(&mut m), 0.);

    m.apply(resume.clone())?;
    m.apply(pause.clone())?;
    assert_eq!(render(&mut m), 0., "the last command was pause");
    m.apply(resume.clone())?;
    assert!(render(&mut m) > 0.04);
    m.apply(pause.clone())?;
    m.apply(resume.clone())?;
    assert!(render(&mut m) > 0.04, "the last command was resume");

    m.begin_batch(true);
    assert_eq!(render(&mut m), 0.);
    m.begin_batch(false);
    m.apply(pause.clone())?;
    assert_eq!(render(&mut m), 0., "manual pause wins on game resume");
    m.apply(resume)?;
    m.apply(Stop { clip: clip.clone() })?;
    m.apply(AudioEvent::play(&clip))?;
    m.apply(pause)?;
    m.apply(AudioEvent::play(clip))?;
    assert_eq!(
        render(&mut m),
        baseline,
        "only the newest voice should play"
    );
    assert_eq!(m.active(), 2);
    Ok(())
}

#[test]
fn pause_in_the_next_batch_still_wins_before_the_device_callback() -> Result<()> {
    let (_dir, mut m) = fixture()?;
    let (_reference_dir, mut reference) = fixture()?;
    let clip = "loop".to_owned();
    for mixer in [&mut m, &mut reference] {
        mixer.apply(AudioEvent::play(&clip))?;
        assert!(render(mixer) > 0.04);
    }
    let uninterrupted = render_samples(&mut reference);
    m.begin_batch(true);
    assert!(silent(&mut m));

    // No device callback between the two submitted frames in each pair.
    m.begin_batch(false); // resume the game
    m.begin_batch(false); // then manually pause the clip
    m.apply(AudioEvent::Pause { clip: clip.clone() })?;
    assert!(silent(&mut m), "newer manual pause must win");
    m.begin_batch(false);
    m.apply(AudioEvent::Resume { clip })?;
    m.begin_batch(true);
    assert!(silent(&mut m), "newer game pause must win");

    m.begin_batch(false);
    let resumed = render_samples(&mut m);
    // At 48 kHz the 5 ms fade lasts 240 frames. Kira updates the ramp
    // at each 128-frame boundary, with two samples per stereo frame.
    let first_boundary = 2 * 128 - 1;
    let gain = resumed[first_boundary] / uninterrupted[first_boundary];
    let expected = kira::Decibels(kira::Decibels::SILENCE.0 * (1. - 128. / 240.)).as_amplitude();
    assert!((gain - expected).abs() < 1e-5, "fade gain {gain}");
    assert_eq!(
        &resumed[512..],
        &uninterrupted[512..],
        "position changed while paused"
    );

    m.begin_batch(true);
    assert!(silent(&mut m));
    m.apply(AudioEvent::StopAll)?;
    for _ in 0..3 {
        assert!(silent(&mut m));
    }
    assert_eq!(m.active(), 0);
    Ok(())
}

#[test]
fn shared_samples_keep_per_clip_gain_pause_and_stop_for_overlapping_plays() -> Result<()> {
    use AudioEvent::*;
    let (_dir, mut m) = fixture()?;
    let clip = "loop".to_owned();
    m.apply(Volume {
        clip: clip.clone(),
        gain_db: -24.,
    })?;
    m.begin_batch(true);
    for _ in 0..2 {
        m.apply(AudioEvent::play(&clip))?;
    }
    m.apply(AudioEvent::play("one"))?;
    assert_eq!(render(&mut m), 0.);
    m.apply(Pause { clip: clip.clone() })?;
    m.begin_batch(false);
    let loud = render(&mut m);
    assert!(loud > 0.04);
    m.apply(Stop { clip: "one".into() })?;
    for _ in 0..3 {
        render(&mut m);
    }
    assert_eq!(m.active(), 2);
    assert_eq!(render(&mut m), 0.);
    m.apply(Resume { clip: clip.clone() })?;
    let quiet = render(&mut m);
    assert!(quiet > 0. && quiet < loud * 0.2);
    m.apply(Stop { clip: clip.clone() })?;
    m.apply(Resume { clip })?;
    for _ in 0..3 {
        render(&mut m);
    }
    assert_eq!(m.active(), 0);
    Ok(())
}

#[test]
fn stream_decodes_off_thread_and_stops_while_game_is_paused() -> Result<()> {
    let (_dir, mut m) = fixture()?;
    let clip = "stream".to_owned();
    m.apply(AudioEvent::play(&clip))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let wait_for_samples = |mixer: &mut Mixer<Capture>| -> Result<()> {
        while render(mixer) <= 0.01 {
            ensure!(Instant::now() < deadline, "stream produced no samples");
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    };
    wait_for_samples(&mut m)?;
    m.begin_batch(true);
    assert!(silent(&mut m));
    m.begin_batch(false); // game resume queued before the next device callback
    m.begin_batch(false);
    m.apply(AudioEvent::Pause { clip: clip.clone() })?;
    assert!(silent(&mut m));
    m.apply(AudioEvent::Resume { clip: clip.clone() })?;
    wait_for_samples(&mut m)?;
    m.begin_batch(true);
    assert!(silent(&mut m));
    m.apply(AudioEvent::Stop { clip })?;
    for _ in 0..4 {
        assert!(silent(&mut m));
    }
    assert_eq!(m.active(), 0);
    Ok(())
}

#[test]
fn polyphony_is_bounded_and_recovers_after_stop() -> Result<()> {
    let (_dir, mut m) = fixture()?;
    for _ in 0..64 {
        m.apply(AudioEvent::play("loop"))?;
    }
    assert!(m.apply(AudioEvent::play("one")).is_err());
    render(&mut m);
    m.apply(AudioEvent::StopAll)?;
    for _ in 0..4 {
        render(&mut m);
    }
    assert_eq!(m.active(), 0);
    m.apply(AudioEvent::play("one"))?;
    assert!(render(&mut m) > 0.);
    Ok(())
}
