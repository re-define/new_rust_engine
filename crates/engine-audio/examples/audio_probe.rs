//! Play a user-supplied local short test clip on the default device,
//! observing natural retirement for both buffered and streaming paths.
use anyhow::{Context, Result, ensure};
use engine_audio::{AudioEvent, AudioOutput, AudioPlan, AudioTimeline};
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

fn main() -> Result<()> {
    let file = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .context("pass a short local audio file")?,
    )
    .canonicalize()?;
    let root = file.parent().context("missing audio directory")?;
    for stream in [false, true] {
        let plan: AudioPlan = serde_json::from_value(serde_json::json!({"clips":[{
            "id":"probe", "file":file.file_name().and_then(|x| x.to_str()),
            "gain_db":-36., "stream":stream
        }]}))?;
        let mut timeline = AudioTimeline::load(root, &plan)?;
        timeline.schedule(0.25, AudioEvent::play("probe"))?;
        let mut output = AudioOutput::open(timeline.bank().clone())?;
        let start = Instant::now();
        loop {
            let time = start.elapsed().as_secs_f64();
            output.submit(false, timeline.drain_due(time)?)?;
            let status = output.status();
            ensure!(
                status.errors == 0 && time < 15.,
                "device probe failed: {status:?}"
            );
            if status.starts == 1 && status.playing_or_paused == 0 {
                println!("native stream={stream} elapsed={time:.3}s {status:?}");
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(())
}
