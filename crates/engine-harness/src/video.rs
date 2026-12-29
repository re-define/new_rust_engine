//! Native H.264 MP4 Video Recorder (`openh264` encoder + pure-Rust `mp4` ISO-BMFF muxer).
//! Streams encoded RGBA8 frames directly to disk on every `push_rgba8_frame` call in O(1) RAM
//! with zero external CLI (`ffmpeg`) or `libclang` dependencies.

use anyhow::{Context, Result, ensure};
use mp4::{AvcConfig, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig, TrackType};
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode};
use openh264::formats::YUVBuffer;
use std::fs::File;
use std::io::{BufWriter, Write};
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

        self.mp4_writer = Some(mp4_writer);
        for pending in std::mem::take(&mut self.pending_pre_header) {
            self.write_frame(pending)?;
        }
        Ok(())
    }

    fn write_frame(&mut self, frame: EncodedFrame) -> Result<()> {
        let Some(writer) = &mut self.mp4_writer else {
            self.pending_pre_header.push(frame);
            return Ok(());
        };
        let idx = self.frame_count;
        let sample = Mp4Sample {
            start_time: u64::from(idx) * u64::from(SAMPLE_DURATION),
            duration: SAMPLE_DURATION,
            rendering_offset: 0,
            is_sync: frame.is_sync,
            bytes: frame.avcc_bytes.into(),
        };
        writer
            .write_sample(1, &sample)
            .with_context(|| format!("mp4 write_sample frame {idx} failed"))?;
        self.frame_count += 1;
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

        // The encoder already exposes NAL boundaries. Consume each slice directly
        // instead of flattening an Annex-B stream and finding the same boundaries again.
        let mut frame = EncodedFrame {
            avcc_bytes: Vec::new(),
            is_sync: false,
        };
        for index in 0..bitstream.num_layers() {
            let layer = bitstream.layer(index).unwrap();
            for i in 0..layer.nal_count() {
                let unit = layer.nal_unit(i).unwrap();
                let nal = unit
                    .strip_prefix(&[0, 0, 0, 1])
                    .or_else(|| unit.strip_prefix(&[0, 0, 1]))
                    .context("OpenH264 NAL missing Annex-B start code")?;
                let kind = nal.first().context("empty OpenH264 NAL")? & 0x1f;
                match kind {
                    7 if self.sps.is_empty() => self.sps.extend_from_slice(nal),
                    8 if self.pps.is_empty() => self.pps.extend_from_slice(nal),
                    7..=9 => {} // Parameter sets live in avcC, delimiters are omitted.
                    _ => {
                        frame.is_sync |= kind == 5;
                        let len = u32::try_from(nal.len()).context("oversized H.264 NAL unit")?;
                        frame.avcc_bytes.extend_from_slice(&len.to_be_bytes());
                        frame.avcc_bytes.extend_from_slice(nal);
                    }
                }
            }
        }
        self.ensure_writer_started()?;
        if !frame.avcc_bytes.is_empty() {
            self.write_frame(frame)?;
        }
        Ok(())
    }

    /// Finalize the MP4 container (`moov` atom) and return `(encoded_frames, file_bytes)`.
    pub fn finish(mut self) -> Result<(u32, usize)> {
        ensure!(
            !self.sps.is_empty() && !self.pps.is_empty(),
            "H.264 stream missing SPS/PPS parameter sets"
        );
        ensure!(self.frame_count > 0, "no video frames encoded");
        let mut mp4_writer = self
            .mp4_writer
            .take()
            .ok_or_else(|| anyhow::anyhow!("MP4 writer not initialized"))?;
        mp4_writer.write_end().context("mp4 write_end failed")?;
        let mut writer = mp4_writer.into_writer();
        writer.flush().context("flush completed MP4")?;
        let bytes = usize::try_from(writer.get_ref().metadata()?.len())?;
        Ok((self.frame_count, bytes))
    }
}

pub fn validate_format(width: u32, height: u32, fps: u32) -> Result<()> {
    ensure!(
        [width, height]
            .into_iter()
            .all(|v| v > 0 && v.is_multiple_of(2) && u16::try_from(v).is_ok()),
        "MP4 requires positive even 16-bit dimensions ({width}x{height})"
    );
    ensure!(
        fps > 0 && fps.checked_mul(SAMPLE_DURATION).is_some(),
        "invalid MP4 frame rate {fps}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_frames_directly_to_disk_in_constant_memory() -> Result<()> {
        let out_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!(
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
        let mut reader = mp4::Mp4Reader::read_header(File::open(&out_path)?, bytes as u64)?;
        assert_eq!(reader.sample_count(1)?, frames);
        for id in 1..=frames {
            let sample = reader.read_sample(1, id)?.expect("missing video frame");
            assert_eq!(sample.duration, SAMPLE_DURATION);
            assert_eq!(
                sample.start_time,
                u64::from(id - 1) * u64::from(SAMPLE_DURATION)
            );
            if id == 1 {
                assert!(sample.is_sync);
            }
            let mut payload = &sample.bytes[..];
            let mut has_slice = false;
            while !payload.is_empty() {
                let len = u32::from_be_bytes(payload[..4].try_into()?) as usize;
                let nal = &payload[4..4 + len];
                has_slice |= matches!(nal[0] & 0x1f, 1 | 5);
                payload = &payload[4 + len..];
            }
            assert!(has_slice);
        }
        drop(reader);
        std::fs::remove_file(&out_path)?;
        Ok(())
    }
}
