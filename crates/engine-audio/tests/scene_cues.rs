use anyhow::Result;
use engine_audio::{AudioEvent, AudioPlan, AudioTimeline};

#[test]
fn crossed_cues_are_stable_cancelable_and_isolated_across_reload() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let plan = serde_json::from_str::<AudioPlan>(
        r#"{
        "clips":[{"id":"bell","file":"test.wav"}],
        "cues":[
            {"at_s":1.5,"event":{"op":"play","clip":"bell"}},
            {"at_s":0,"event":{"op":"master","gain_db":-3}},
            {"at_s":1.5,"event":{"op":"pause","clip":"bell"}}
        ]}"#,
    )?;
    assert!(AudioTimeline::load(dir.path(), &plan).is_err());
    std::fs::write(dir.path().join("test.wav"), b"opaque payload")?;
    let mut first = AudioTimeline::load(dir.path(), &plan)?;
    let at = 0.1 + 0.2;
    let old = first.schedule(at, AudioEvent::StopAll)?;
    let mut timeline = AudioTimeline::load(dir.path(), &plan)?;
    let ticket = timeline.schedule(at, AudioEvent::StopAll)?;
    let removed = timeline.schedule(0.2, AudioEvent::play("bell"))?;
    assert!(!timeline.cancel(old));
    assert!(timeline.cancel(removed));
    assert!(!timeline.cancel(removed));
    assert!(timeline.has_due(0.)?);
    assert_eq!(
        timeline.drain_due(0.3)?,
        [AudioEvent::Master { gain_db: -3. }, AudioEvent::StopAll]
    );
    assert!(!timeline.cancel(ticket));
    assert!(!timeline.has_due(1.499999999)?);
    assert!(timeline.has_due(1.5)?);
    timeline.schedule(0., AudioEvent::StopAll)?;
    assert_eq!(
        timeline.drain_due(2.)?,
        [
            AudioEvent::StopAll,
            AudioEvent::play("bell"),
            AudioEvent::Pause {
                clip: "bell".into()
            }
        ]
    );
    assert!(timeline.drain_due(3.)?.is_empty());
    Ok(())
}

#[test]
fn invalid_paths_gains_event_ids_and_overflow_fail_before_play() -> Result<()> {
    for file in [
        "../a.wav",
        "C:/a.wav",
        "/a.mp3",
        "x/../a.ogg",
        "a\\b.wav",
        "a.flac:stream.wav",
        "a.txt",
    ] {
        let plan: AudioPlan =
            serde_json::from_value(serde_json::json!({"clips":[{"id":"s","file":file}]}))?;
        assert!(plan.validate().is_err(), "{file}");
    }
    for json in [
        r#"{"clips":[{"id":"a","file":"a.wav"},{"id":"a","file":"b.wav"}]}"#,
        r#"{"clips":[{"id":"a","file":"a.wav","gain_db":5.0}]}"#,
        r#"{"cues":[{"at_s":0,"event":{"op":"play","clip":"unknown"}}]}"#,
    ] {
        assert!(serde_json::from_str::<AudioPlan>(json)?.validate().is_err());
    }
    let mut t = AudioTimeline::load(std::path::Path::new("."), &AudioPlan::default())?;
    for at in [f64::NAN, f64::INFINITY, -1., f64::MAX] {
        assert!(t.schedule(at, AudioEvent::StopAll).is_err());
    }
    assert!(
        t.schedule(1., AudioEvent::Master { gain_db: f32::NAN })
            .is_err()
    );
    for _ in 0..4096 {
        t.schedule(0., AudioEvent::StopAll)?;
    }
    assert!(t.schedule(1., AudioEvent::StopAll).is_err());
    assert_eq!(t.drain_due(0.)?.len(), 4096);
    t.schedule(1., AudioEvent::StopAll)?;
    Ok(())
}
