use super::{Event, Trace};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    io::Write,
    sync::atomic::Ordering,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct TraceSummary {
    pub events: usize,
    pub gpu_passes: usize,
    pub dropped: u64,
}

fn micros(ns: u64) -> f64 {
    ns as f64 / 1_000.
}
fn metadata(pid: u32, tid: usize, name: &str) -> Value {
    json!({"ph":"M","name":if tid==0 {"process_name"}else{"thread_name"},
        "pid":pid,"tid":tid,"args":{"name":name}})
}
fn encode(ev: &Event, tid: usize, epoch: u64) -> Value {
    let mut args = json!({"frame":ev.frame});
    if let Some(step) = ev.step {
        args["step"] = step.into();
    }
    if let Some(request) = ev.request {
        args["request"] = request.into();
    }
    for &(key, value) in &ev.fields {
        args[key] = value.into();
    }
    if ev.gpu && !ev.calibrated {
        args["queue_offset_ns"] = ev.start.into();
    }
    let mut value = json!({"name":ev.name,"cat":ev.category,"pid":if ev.gpu {2}else{1},
        "tid":tid,"ts":micros(epoch.saturating_add(ev.start)),"args":args});
    if let Some(dur) = ev.duration {
        value["ph"] = "X".into();
        value["dur"] = micros(dur).into();
    } else {
        value["ph"] = "i".into();
        value["s"] = "t".into();
    }
    value
}

impl Trace {
    /// Drain at a synchronization boundary after flushing all producers.
    /// Stream JSON one event at a time. Offsets of GPU passes are valid only
    /// within a (frame, queue) pair. Lay each pair out in a separate interval
    /// after CPU work so the file never suggests a measured CPU/GPU overlap.
    pub fn export(&self, mut output: impl Write) -> anyhow::Result<TraceSummary> {
        let mut stats = TraceSummary::default();
        let session = self.0.as_deref();
        let lanes = session
            .map(|s| s.lanes.lock().unwrap().clone())
            .unwrap_or_default();
        let mut gpu: BTreeMap<(u64, &'static str), Vec<Event>> = BTreeMap::new();
        let mut all_gpu_calibrated = true;
        let mut epoch = 0;
        write!(output, "{{\"traceEvents\":[")?;
        {
            let mut first = true;
            let mut emit = |v: Value| -> anyhow::Result<()> {
                if !first {
                    write!(output, ",")?;
                }
                first = false;
                serde_json::to_writer(&mut output, &v)?;
                Ok(())
            };
            emit(metadata(1, 0, "Engine CPU"))?;
            for (index, lane) in lanes.iter().enumerate() {
                let tid = index + 1;
                let mut events = std::mem::take(&mut *lane.events.lock().unwrap());
                stats.events += events.len();
                // Outer scopes close last. Put them first on a timestamp tie.
                events.sort_by_key(|e| (e.start, std::cmp::Reverse(e.duration)));
                emit(metadata(1, tid, &lane.name))?;
                for e in events {
                    if e.gpu {
                        stats.gpu_passes += 1;
                        all_gpu_calibrated &= e.calibrated;
                        gpu.entry((e.frame, e.category)).or_default().push(e);
                    } else {
                        epoch = epoch.max(e.start.saturating_add(e.duration.unwrap_or(0)));
                        emit(encode(&e, tid, 0))?;
                    }
                }
            }
            if !gpu.is_empty() {
                let proc_name = if all_gpu_calibrated {
                    "GPU Queues (calibrated to Engine CPU clock)"
                } else {
                    "GPU queue intervals (independent origins, packed after CPU)"
                };
                emit(metadata(2, 0, proc_name))?;
                let mut ids = BTreeMap::new();
                for ((_, queue), mut events) in gpu {
                    let next_tid = ids.len() + 1;
                    let tid = match ids.entry(queue) {
                        Entry::Occupied(entry) => *entry.get(),
                        Entry::Vacant(entry) => {
                            emit(metadata(2, next_tid, queue))?;
                            *entry.insert(next_tid)
                        }
                    };
                    let base = if all_gpu_calibrated {
                        0
                    } else {
                        epoch.saturating_add(100_000)
                    };
                    events.sort_by_key(|e| e.start);
                    for e in events {
                        emit(encode(&e, tid, base))?;
                        if !all_gpu_calibrated {
                            epoch = epoch.max(
                                base.saturating_add(e.start)
                                    .saturating_add(e.duration.unwrap_or(0)),
                            );
                        }
                    }
                }
            }
        }
        stats.dropped = session.map_or(0, |s| s.dropped.swap(0, Ordering::Relaxed));
        let gpu_clock = if stats.gpu_passes > 0 && all_gpu_calibrated {
            "calibrated"
        } else {
            "frame_queue_relative"
        };
        let meta = json!({"session":session.map(|s|s.id),"first_frame":session.map(|s|s.first),
            "stride":session.map(|s|s.stride),"events":stats.events,"dropped":stats.dropped,
            "gpu_passes":stats.gpu_passes,"gpu_clock":gpu_clock});
        write!(output, "],\"metadata\":{meta}}}")?;
        output.flush()?;
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_survives_benchmark_warmup_without_tracing_frame_zero() -> anyhow::Result<()> {
        let t = Trace::capture(11, 4, 4);
        assert!(!Trace::default().startup().enabled());
        drop(t.startup().span("Startup", "CreateRuntime"));
        assert!(!t.frame(0).enabled());
        let mut buf = Vec::new();
        assert_eq!(t.export(&mut buf)?.events, 1);
        let data: Value = serde_json::from_slice(&buf)?;
        let events = data["traceEvents"].as_array().unwrap();
        let event = events
            .iter()
            .find(|e| e["name"] == "CreateRuntime")
            .unwrap();
        assert_eq!(event["args"]["frame"], 0);
        Ok(())
    }

    #[test]
    fn sampling_limits_and_independent_sessions() -> anyhow::Result<()> {
        let t = Trace::capture(11, 3, 2);
        let other = Trace::capture(1, 1, 3);
        assert!(!Trace::default().frame(1).enabled());
        assert!(!t.frame(10).enabled() && !t.frame(12).enabled());
        let _scope = t.frame(11).step(5).span("World", "query");
        other.frame(11).mark("other", "foreign", &[]);
        drop(_scope);
        t.frame(14).request(8).mark("IO", "ready", &[("bytes", 64)]);
        t.frame(14).mark("IO", "full", &[]);
        std::thread::scope(|s| {
            s.spawn(|| {
                t.frame(11)
                    .gpu_pass("transfer", "copy".into(), 12000, 5000, &[]);
                t.frame(11)
                    .gpu_pass("graphics", "draw".into(), 0, 8000, &[]);
            });
        });
        let mut bytes = Vec::new();
        let stats = t.export(&mut bytes)?;
        assert_eq!(
            stats,
            TraceSummary {
                events: 4,
                dropped: 1,
                gpu_passes: 2
            }
        );
        let data: Value = serde_json::from_slice(&bytes)?;
        let rows = data["traceEvents"].as_array().unwrap();
        let event = |name: &str| rows.iter().find(|e| e["name"] == name).unwrap();
        assert_eq!(
            event("ready")["args"],
            json!({"frame":14,"request":8,"bytes":64})
        );
        assert_eq!(event("query")["args"]["step"], 5);
        assert_eq!(event("copy")["args"]["queue_offset_ns"], 12000);
        assert_eq!(event("copy")["dur"], 5.0);
        assert!(event("copy")["ts"].as_f64() > event("draw")["ts"].as_f64());
        assert_eq!(t.export(Vec::new())?, TraceSummary::default());
        assert_eq!(other.export(Vec::new())?.events, 1);
        Ok(())
    }

    #[test]
    fn calibrated_gpu_passes_preserve_cpu_aligned_timestamps() -> anyhow::Result<()> {
        let t = Trace::capture(1, 1, 16);
        t.frame(1)
            .gpu_pass_calibrated("GPU Graphics", "draw".into(), 25_000, 4_000, &[]);
        t.frame(1)
            .gpu_pass_calibrated("GPU Compute", "cull".into(), 20_000, 3_000, &[]);
        let mut bytes = Vec::new();
        let stats = t.export(&mut bytes)?;
        assert_eq!(stats.gpu_passes, 2);
        let data: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(data["metadata"]["gpu_clock"], "calibrated");
        let rows = data["traceEvents"].as_array().unwrap();
        let find = |name: &str| rows.iter().find(|e| e["name"] == name).unwrap();
        assert_eq!(find("cull")["ts"], 20.0);
        assert_eq!(find("draw")["ts"], 25.0);
        assert!(find("draw")["args"].get("queue_offset_ns").is_none());
        Ok(())
    }
}
