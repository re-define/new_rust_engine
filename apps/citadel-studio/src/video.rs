//! Native H.264 MP4 Video Recorder (`openh264` encoder + pure-Rust `mp4` ISO-BMFF muxer).
//! Encodes RGBA8 frames directly from GPU readback into a standard playable `.mp4` file
//! with zero external CLI (`ffmpeg`) or `libclang` dependencies.

use anyhow::{Context, Result, ensure};
use mp4::{AvcConfig, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig, TrackType};
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode};
use openh264::formats::YUVBuffer;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

struct EncodedFrame {
    avcc_bytes: Vec<u8>,
    is_sync: bool,
}

pub struct Mp4VideoRecorder {
    width: usize,
    height: usize,
    fps: u32,
    encoder: Encoder,
    sps: Vec<u8>,
    pps: Vec<u8>,
    frames: Vec<EncodedFrame>,
}

impl Mp4VideoRecorder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self> {
        validate_format(width, height, fps)?;
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_bps.max(16_000_000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .rate_control_mode(RateControlMode::Quality)
            .skip_frames(false);
        let encoder = Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)
            .map_err(|e| anyhow::anyhow!("OpenH264 encoder init failed: {e:?}"))?;

        Ok(Self {
            width: width as usize,
            height: height as usize,
            fps,
            encoder,
            sps: Vec::new(),
            pps: Vec::new(),
            frames: Vec::with_capacity(1024),
        })
    }

    /// Encode one RGBA8 frame (`width * height * 4` bytes) into AVCC length-prefixed H.264 NALUs.
    pub fn push_rgba8_frame(&mut self, rgba: &[u8]) -> Result<()> {
        ensure!(
            rgba.len() == self.width * self.height * 4,
            "frame buffer size mismatch"
        );
        let rgb_slice = openh264::formats::RgbaSliceU8::new(rgba, (self.width, self.height));
        let yuv = YUVBuffer::from_rgb_source(rgb_slice);
        let bitstream = self.encoder.encode(&yuv).map_err(|e| {
            anyhow::anyhow!("OpenH264 encode frame {} failed: {e:?}", self.frames.len())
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

        if !avcc_bytes.is_empty() {
            self.frames.push(EncodedFrame {
                avcc_bytes,
                is_sync,
            });
        }
        Ok(())
    }

    /// Mux all encoded H.264 frames into a standard `.mp4` (`isom`/`avc1`) file on disk.
    pub fn finish(self, output_path: &Path) -> Result<(u32, usize)> {
        ensure!(!self.frames.is_empty(), "no video frames encoded");
        ensure!(
            !self.sps.is_empty() && !self.pps.is_empty(),
            "H.264 stream missing SPS/PPS parameter sets"
        );
        if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }

        let file = File::create(output_path)
            .with_context(|| format!("create MP4 video {}", output_path.display()))?;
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

        let track_timescale = self.fps * 1000;
        let sample_dur = 1000u32;
        let track_cfg = TrackConfig {
            track_type: TrackType::Video,
            timescale: track_timescale,
            language: String::from("und"),
            media_conf: MediaConfig::AvcConfig(AvcConfig {
                width: self.width as u16,
                height: self.height as u16,
                seq_param_set: self.sps,
                pic_param_set: self.pps,
            }),
        };
        mp4_writer
            .add_track(&track_cfg)
            .context("mp4 add_track failed")?;

        let frame_count = self.frames.len() as u32;
        for (i, frame) in self.frames.into_iter().enumerate() {
            let sample = Mp4Sample {
                start_time: i as u64 * sample_dur as u64,
                duration: sample_dur,
                rendering_offset: 0,
                is_sync: frame.is_sync,
                bytes: frame.avcc_bytes.into(),
            };
            mp4_writer
                .write_sample(1, &sample)
                .with_context(|| format!("mp4 write_sample frame {i} failed"))?;
        }
        mp4_writer.write_end().context("mp4 write_end failed")?;

        let bytes = std::fs::metadata(output_path)?.len() as usize;
        Ok((frame_count, bytes))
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

pub(super) fn validate_format(width: u32, height: u32, fps: u32) -> Result<()> {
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
