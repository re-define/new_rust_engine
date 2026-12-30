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

fn render(mixer: &mut Mixer<Capture>) -> f32 {
    let renderer = mixer.manager.backend_mut().0.as_mut().unwrap();
    let mut samples = [0.0f32; 2048];
    renderer.on_start_processing();
    renderer.process(&mut samples, 2);
    mixer.prune(|e| panic!("{e:#}"));
    assert!(samples.iter().all(|s| s.is_finite()));
    samples[1536..]
        .iter()
        .copied()
        .map(f32::abs)
        .fold(0., f32::max)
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
    assert!(m.apply(&AudioEvent::play("unregistered")).is_err());
    m.apply(&AudioEvent::play(&clip))?;
    let loud = render(&mut m);
    assert!(loud > 0.04);
    m.apply(&Volume {
        clip: clip.clone(),
        gain_db: -12.,
    })?;
    let quiet = render(&mut m);
    assert!(quiet > 0. && quiet < loud * 0.4);
    m.sync_game(true);
    assert_eq!(render(&mut m), 0.);
    m.apply(&Pause { clip: clip.clone() })?;
    m.sync_game(false);
    assert_eq!(render(&mut m), 0.);
    m.apply(&Resume { clip: clip.clone() })?;
    assert!(render(&mut m) > 0.);
    m.apply(&Seek {
        clip: clip.clone(),
        seconds: 0.7,
    })?;
    assert_eq!(render(&mut m), 0.);
    assert!(
        m.apply(&Seek {
            clip: clip.clone(),
            seconds: 2.
        })
        .is_err()
    );
    m.apply(&Seek {
        clip,
        seconds: 0.01,
    })?;
    assert!(render(&mut m) > 0.);
    for _ in 0..50 {
        render(&mut m);
    }
    assert_eq!(m.active(), 0);
    m.apply(&AudioEvent::play("loop"))?;
    for _ in 0..48 {
        render(&mut m);
    }
    assert!(render(&mut m) > 0.);
    m.apply(&Master { gain_db: -60. })?;
    assert_eq!(render(&mut m), 0.);
    m.apply(&StopAll)?;
    for _ in 0..3 {
        render(&mut m);
    }
    assert_eq!(m.active(), 0);
    Ok(())
}

#[test]
fn stream_decodes_off_thread_and_stops_while_game_is_paused() -> Result<()> {
    let (_dir, mut m) = fixture()?;
    m.apply(&AudioEvent::play("stream"))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while render(&mut m) <= 0.01 {
        ensure!(Instant::now() < deadline, "stream produced no samples");
        thread::sleep(Duration::from_millis(1));
    }
    m.sync_game(true);
    assert_eq!(render(&mut m), 0.);
    m.apply(&AudioEvent::Stop {
        clip: "stream".into(),
    })?;
    for _ in 0..4 {
        render(&mut m);
    }
    assert_eq!(m.active(), 0);
    Ok(())
}

#[test]
fn polyphony_is_bounded_and_recovers_after_stop() -> Result<()> {
    let (_dir, mut m) = fixture()?;
    for _ in 0..64 {
        m.apply(&AudioEvent::play("loop"))?;
    }
    assert!(m.apply(&AudioEvent::play("one")).is_err());
    render(&mut m);
    m.apply(&AudioEvent::StopAll)?;
    for _ in 0..4 {
        render(&mut m);
    }
    assert_eq!(m.active(), 0);
    m.apply(&AudioEvent::play("one"))?;
    assert!(render(&mut m) > 0.);
    Ok(())
}
