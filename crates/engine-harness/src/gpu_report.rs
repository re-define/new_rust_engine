//! Benchmark-only export. Keep the RHI independent of scene and file formats.
use anyhow::{Context, Result, ensure};
use engine_runtime::{GpuPassKind, GpuProfileMode, GpuProfiler, GpuQueue};
use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

#[derive(Default)]
struct Samples {
    count: usize,
    sum_ms: f64,
    values: Vec<f64>,
}

impl Samples {
    fn add(&mut self, ms: Option<f64>) {
        self.count += 1;
        if let Some(ms) = ms {
            self.sum_ms += ms;
            self.values.push(ms);
        }
    }

    fn mean(&self) -> f64 {
        self.sum_ms / self.values.len().max(1) as f64
    }

    fn summary(&mut self) -> String {
        let n = self.values.len();
        if n == 0 {
            return format!("N/A (0/{})", self.count);
        }
        let (_, p95, greater) = self
            .values
            .select_nth_unstable_by(crate::p95_index(n), f64::total_cmp);
        let p95 = *p95;
        let max = greater.iter().copied().fold(p95, f64::max);
        format!(
            "{:.4} / {:.4} / {:.4} ms ({n}/{})",
            self.mean(),
            p95,
            max,
            self.count
        )
    }
}

type PassKey = (
    GpuQueue,
    u32,
    GpuPassKind,
    std::borrow::Cow<'static, str>,
    usize,
);
pub struct Report<'a> {
    path: &'a Path,
    writer: BufWriter<File>,
    profiler: GpuProfiler,
    mode: GpuProfileMode,
    next: u64,
    captured: u32,
    queues: BTreeMap<(GpuQueue, u32), Samples>,
    passes: BTreeMap<PassKey, Samples>,
}

struct OptMs(Option<f64>);
impl fmt::Display for OptMs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(v) = self.0 {
            write!(f, "{v:.6}")?;
        }
        Ok(())
    }
}

struct BatchId(Option<usize>);
impl fmt::Display for BatchId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(i) => write!(f, "{i}"),
            None => f.write_str("DMA"),
        }
    }
}

struct Waits<'a>(&'a [usize]);
impl fmt::Display for Waits<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (idx, w) in self.0.iter().enumerate() {
            if idx != 0 {
                f.write_str("|")?;
            }
            write!(f, "{w}")?;
        }
        Ok(())
    }
}

struct CsvQuoted<'a>(&'a str);
impl fmt::Display for CsvQuoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (idx, part) in self.0.split('"').enumerate() {
            if idx != 0 {
                f.write_str("\"\"")?;
            }
            f.write_str(part)?;
        }
        Ok(())
    }
}

pub fn csv_writer(path: &Path) -> Result<BufWriter<File>> {
    crate::ensure_parent_dir(path)?;
    Ok(BufWriter::with_capacity(
        256 * 1024,
        File::create(path).with_context(|| format!("create report CSV {}", path.display()))?,
    ))
}

impl<'a> Report<'a> {
    pub fn start(
        path: &'a Path,
        mode: GpuProfileMode,
        profiler: GpuProfiler,
        next: u64,
    ) -> Result<Self> {
        let mut writer = csv_writer(path)?;
        writeln!(
            writer,
            "frame,queue,family,queue_index,batch,wait_batches,pass_index,kind,pass,occurrence,queue_start_ms,gpu_ms,timestamp_valid_bits,mode"
        )?;
        profiler.configure(1, mode);
        Ok(Self {
            path,
            writer,
            mode,
            profiler,
            next,
            captured: 0,
            queues: BTreeMap::new(),
            passes: BTreeMap::new(),
        })
    }

    pub fn collect(&mut self) -> Result<()> {
        for frame in self.profiler.drain() {
            ensure!(
                frame.frame_index == self.next,
                "GPU capture discontinuity, expected frame {}, got {}",
                self.next,
                frame.frame_index
            );
            self.next += 1;
            self.captured += 1;
            let mut occurrences = BTreeMap::new();
            let mut totals = BTreeMap::new();
            for batch in &frame.batches {
                let q = (batch.queue, batch.family);
                let total = totals.entry(q).or_insert(Some(0.0));
                *total = total.zip(batch.duration_ms()).map(|(a, b)| a + b);
                let id = BatchId(batch.index);
                let waits = Waits(&batch.waits);
                for (i, p) in batch.passes.iter().enumerate() {
                    let occurrence = occurrences
                        .entry((q, p.kind, p.name.as_ref()))
                        .or_insert(0usize);
                    *occurrence += 1;
                    self.passes
                        .entry((q.0, q.1, p.kind, p.name.clone(), *occurrence))
                        .or_default()
                        .add(p.gpu_ms);
                    writeln!(
                        self.writer,
                        "{},{:?},{},0,{id},{waits},{i},{},\"{}\",{occurrence},{},{},{},{:?}",
                        frame.frame_index,
                        q.0,
                        q.1,
                        p.kind,
                        CsvQuoted(p.name.as_ref()),
                        OptMs(p.start_ms),
                        OptMs(p.gpu_ms),
                        batch.valid_bits,
                        frame.mode
                    )?;
                }
            }
            for (q, total) in totals {
                self.queues.entry(q).or_default().add(total);
            }
        }
        Ok(())
    }

    pub fn finish(mut self, expected: u32) -> Result<()> {
        self.collect()?;
        self.profiler.set_interval(0);
        self.writer.flush()?;
        ensure!(
            self.captured == expected,
            "expected {expected} GPU frames, received {}",
            self.captured
        );
        println!(
            "\nGPU profile     : {} frames | {:?} | {} | mean / P95 / max (timed/seen)",
            self.captured,
            self.mode,
            self.path.display()
        );
        for ((q, family), s) in &mut self.queues {
            println!("  {q:?} [{family}:0] per active frame  {}", s.summary());
        }
        println!(
            "GPU pass costs  : 15 highest mean completion intervals, grouped by queue and occurrence"
        );
        let mut rows = self.passes.into_iter().collect::<Vec<_>>();
        rows.sort_by(|a, b| b.1.mean().total_cmp(&a.1.mean()));
        for ((q, family, kind, name, occ), mut s) in rows.into_iter().take(15) {
            println!("  {q:?} [{family}:0] {kind} {name} #{occ}  {}", s.summary());
        }
        println!(
            "Intervals include barriers. Queue clocks are independent and queue totals can overlap."
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_queries_are_not_zero_and_percentiles_use_timed_frames() {
        let mut s = Samples::default();
        s.add(None);
        assert_eq!(s.summary(), "N/A (0/1)");
        for i in (1..=20).rev() {
            s.add(Some(i as f64));
        }
        assert_eq!(s.summary(), "10.5000 / 19.0000 / 20.0000 ms (20/21)");
    }
}
