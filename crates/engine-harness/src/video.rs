//! Native H.264 MP4 Video Recorder (`openh264` encoder + pure-Rust `mp4` ISO-BMFF muxer).
//! Streams encoded RGBA8 frames directly to disk on every `push_rgba8_frame` call in O(1) RAM
//! with zero external CLI (`ffmpeg`) or `libclang` dependencies.

use anyhow::{Context, Result, ensure};
use mp4::{AvcConfig, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig, TrackType};
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode};
use openh264::formats::YUVBuffer;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

const SAMPLE_DURATION: u32 = 1000;

struct EncodedFrame {
    avcc_bytes: Vec<u8>,
    is_sync: bool,
}

pub struct Mp4VideoRecorder {
    output_path: PathBuf,
    width: usize,
    height: usize,
    fps: u32,
    encoder: Encoder,
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// Lazily opened on the first frame that yields SPS + PPS so every sample streams directly to disk.
    mp4_writer: Option<Mp4Writer<BufWriter<File>>>,
    /// Temporary buffer only if a sample ever arrives prior to SPS/PPS discovery (normally 0 frames).
    pending_pre_header: Vec<EncodedFrame>,
    frame_count: u32,
}

impl Mp4VideoRecorder {
    pub fn new(
        output_path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self> {
        validate_format(width, height, fps)?;
        crate::ensure_parent_dir(output_path)?;
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_bps.max(16_000_000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .rate_control_mode(RateControlMode::Quality)
            .skip_frames(false);
        let encoder = Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)
            .map_err(|e| anyhow::anyhow!("OpenH264 encoder init failed: {e:?}"))?;

        Ok(Self {
            output_path: output_path.to_path_buf(),
            width: width as usize,
            height: height as usize,
            fps,
            encoder,
            sps: Vec::new(),
            pps: Vec::new(),
            mp4_writer: None,
            pending_pre_header: Vec::new(),
            frame_count: 0,
        })
    }

    fn ensure_writer_started(&mut self) -> Result<()> {
        if self.mp4_writer.is_some() || self.sps.is_empty() || self.pps.is_empty() {
            return Ok(());
        }
        let file = File::create(&self.output_path)
            .with_context(|| format!("create MP4 video {}", self.output_path.display()))?;
        let writer = BufWriter::new(file);

        let mp4_cfg = Mp4Config {
            major_brand: "isom".parse().unwrap(),
            minor_version: 512,
            compatible_brands: vec![
                "isom".parse().unwrap(),
                "iso2".parse().unwrap(),
                "avc1".parse().unwrap(),
                "mp41".parse().unwrap(),
            ],
            timescale: 1000,
        };
        let mut mp4_writer =
            Mp4Writer::write_start(writer, &mp4_cfg).context("mp4 write_start failed")?;

        let track_cfg = TrackConfig {
            track_type: TrackType::Video,
            timescale: self.fps * SAMPLE_DURATION,
            language: String::from("und"),
            media_conf: MediaConfig::AvcConfig(AvcConfig {
                width: self.width as u16,
                height: self.height as u16,
                seq_param_set: self.sps.clone(),
                pic_param_set: self.pps.clone(),
            }),
        };
        mp4_writer
            .add_track(&track_cfg)
            .context("mp4 add_track failed")?;

        for pending in self.pending_pre_header.drain(..) {
            let idx = self.frame_count;
            let sample = Mp4Sample {
                start_time: u64::from(idx) * u64::from(SAMPLE_DURATION),
                duration: SAMPLE_DURATION,
                rendering_offset: 0,
                is_sync: pending.is_sync,
                bytes: pending.avcc_bytes.into(),
            };
            mp4_writer
                .write_sample(1, &sample)
                .with_context(|| format!("mp4 write_sample frame {idx} failed"))?;
            self.frame_count += 1;
        }
        self.mp4_writer = Some(mp4_writer);
        Ok(())
    }

    /// Encode one RGBA8 frame (`width * height * 4` bytes) and stream it directly to the MP4 file.
    pub fn push_rgba8_frame(&mut self, rgba: &[u8]) -> Result<()> {
        ensure!(
            rgba.len() == self.width * self.height * 4,
            "frame buffer size mismatch"
        );
        let rgb_slice = openh264::formats::RgbaSliceU8::new(rgba, (self.width, self.height));
        let yuv = YUVBuffer::from_rgb_source(rgb_slice);
        let bitstream = self.encoder.encode(&yuv).map_err(|e| {
            anyhow::anyhow!("OpenH264 encode frame {} failed: {e:?}", self.frame_count)
        })?;

        let mut annex_b = Vec::new();
        bitstream.write_vec(&mut annex_b);

        let mut avcc_bytes = Vec::with_capacity(annex_b.len() + 16);
        let mut is_sync = false;
        for nal in split_annex_b_nals(&annex_b) {
            if nal.is_empty() {
                continue;
            }
            let nal_type = nal[0] & 0x1F;
            match nal_type {
                7 => {
                    if self.sps.is_empty() {
                        self.sps = nal.to_vec();
                    }
                }
                8 => {
                    if self.pps.is_empty() {
                        self.pps = nal.to_vec();
                    }
                }
                9 => {} // Access Unit Delimiter omitted in AVCC sample payload
                _ => {
                    if nal_type == 5 {
                        is_sync = true;
                    }
                    let len = nal.len() as u32;
                    avcc_bytes.extend_from_slice(&len.to_be_bytes());
                    avcc_bytes.extend_from_slice(nal);
                }
            }
        }

        self.ensure_writer_started()?;

        if !avcc_bytes.is_empty() {
            if let Some(mp4_writer) = &mut self.mp4_writer {
                let idx = self.frame_count;
                let sample = Mp4Sample {
                    start_time: u64::from(idx) * u64::from(SAMPLE_DURATION),
                    duration: SAMPLE_DURATION,
                    rendering_offset: 0,
                    is_sync,
                    bytes: avcc_bytes.into(),
                };
                mp4_writer
                    .write_sample(1, &sample)
                    .with_context(|| format!("mp4 write_sample frame {idx} failed"))?;
                self.frame_count += 1;
            } else {
                self.pending_pre_header.push(EncodedFrame {
                    avcc_bytes,
                    is_sync,
                });
            }
        }
        Ok(())
    }

    /// Finalize the MP4 container (`moov` atom) and return `(encoded_frames, file_bytes)`.
    pub fn finish(mut self) -> Result<(u32, usize)> {
        self.ensure_writer_started()?;
        ensure!(self.frame_count > 0, "no video frames encoded");
        ensure!(
            !self.sps.is_empty() && !self.pps.is_empty(),
            "H.264 stream missing SPS/PPS parameter sets"
        );
        let mut mp4_writer = self
            .mp4_writer
            .take()
            .ok_or_else(|| anyhow::anyhow!("MP4 writer not initialized"))?;
        mp4_writer.write_end().context("mp4 write_end failed")?;
        drop(mp4_writer);

        let bytes = std::fs::metadata(&self.output_path)?.len() as usize;
        Ok((self.frame_count, bytes))
    }
}

/// Split an H.264 Annex-B byte stream (`00 00 01` or `00 00 00 01` start codes) into raw NAL units.
fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0usize;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            } else if data[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            }
        }
        i += 1;
    }

    let mut out = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let payload_start = starts[idx].1;
        let payload_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if payload_end > payload_start {
            out.push(&data[payload_start..payload_end]);
        }
    }
    out
}

pub fn validate_format(width: u32, height: u32, fps: u32) -> Result<()> {
    ensure!(
        [width, height]
            .into_iter()
            .all(|v| v > 0 && v.is_multiple_of(2) && u16::try_from(v).is_ok()),
        "MP4 requires positive even 16-bit dimensions ({width}x{height})"
    );
    ensure!(
        fps > 0 && fps.checked_mul(1000).is_some(),
        "invalid MP4 frame rate {fps}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_frames_directly_to_disk_in_constant_memory() -> Result<()> {
        let out_path = std::env::temp_dir().join(format!(
            "engine_harness_streaming_mp4_{}.mp4",
            std::process::id()
        ));
        let mut rec = Mp4VideoRecorder::new(&out_path, 64, 64, 30, 16_000_000)?;
        let mut rgba = vec![0u8; 64 * 64 * 4];
        for f in 0..4u8 {
            rgba.fill(f.wrapping_mul(40));
            rec.push_rgba8_frame(&rgba)?;
            assert!(
                rec.mp4_writer.is_some(),
                "writer should initialize immediately once SPS/PPS arrive on frame 0"
            );
            assert!(
                rec.pending_pre_header.is_empty(),
                "frames must stream straight to disk without accumulating in RAM"
            );
        }
        let (frames, bytes) = rec.finish()?;
        assert_eq!(frames, 4);
        assert!(bytes > 100);
        let _ = std::fs::remove_file(&out_path);
        Ok(())
    }
}
