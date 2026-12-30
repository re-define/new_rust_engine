use crate::HudFrame;
use std::fmt::{self, Write};

/// Independent readout sections. The master switch applies only to diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HudSettings {
    pub visible: bool,
    pub stats: bool,
    pub ecs: bool,
    pub streaming: bool,
    pub crosshair: bool,
}

impl Default for HudSettings {
    fn default() -> Self {
        Self {
            visible: false,
            stats: true,
            ecs: false,
            streaming: false,
            crosshair: true,
        }
    }
}

/// A value snapshot supplied by the host. The HUD never queries a live world.
#[derive(Clone, Copy, Debug, Default)]
pub struct HudReadout {
    pub fps: f32,
    pub frame_ms: f32,
    pub entities: u32,
    pub active_agents: u32,
    pub total_agents: u32,
    pub activated: u32,
    pub loaded: u32,
    pub unloaded: u32,
    pub pending_reads: u32,
    pub pending_bytes: u64,
    pub ready_bytes: u64,
    pub deferred: u32,
}

const GRAPHITE: [u8; 4] = [10, 19, 27, 212];
const RULE: [u8; 4] = [109, 151, 163, 105];
const MINT: [u8; 4] = [79, 231, 193, 255];
const LABEL: [u8; 4] = [170, 197, 207, 255];
const VALUE: [u8; 4] = [236, 251, 250, 255];
const CROSSHAIR: [u8; 4] = [140, 255, 228, 234];
const WIDTH: u32 = 162;
const PAD: u32 = 8;
const STATS_HEIGHT: u32 = 19;
const ECS_HEIGHT: u32 = 34;
const STREAM_HEIGHT: u32 = 63;

impl HudFrame {
    /// Append diagnostics to existing artwork, in output pixels. A disabled
    /// diagnostic overlay leaves all custom primitives intact.
    pub fn draw_diagnostics(&mut self, [w, h]: [u32; 2], settings: HudSettings, data: HudReadout) {
        if !settings.visible || w == 0 || h == 0 {
            return;
        }
        let scale = match (w, h) {
            (3840.., 2160..) => 4,
            (2560.., 1440..) => 3,
            (960.., 540..) => 2,
            _ => 1,
        };
        let height = u32::from(settings.stats) * STATS_HEIGHT
            + u32::from(settings.ecs) * ECS_HEIGHT
            + u32::from(settings.streaming) * STREAM_HEIGHT;
        if height > 0 {
            // When a thumbnail cannot fit the whole card, keep a single useful
            // reading and reserve the center for the crosshair.
            let fits = w >= (WIDTH + 2 * PAD) * scale && h >= (height + 2 * PAD) * scale;
            let covers_center = settings.crosshair
                && w / 2 < (WIDTH + PAD + 8) * scale
                && h / 2 < (height + PAD + 8) * scale;
            if fits && !covers_center {
                Panel::new(self, scale, height).draw(settings, data);
            } else {
                self.draw_compact([w, h], settings, data);
            }
        }
        if settings.crosshair && w.min(h) >= 15 {
            self.crosshair([w / 2, h / 2], scale, CROSSHAIR);
        }
    }

    fn draw_compact(&mut self, [w, h]: [u32; 2], settings: HudSettings, data: HudReadout) {
        if w < 66 || h < 17 || (settings.crosshair && w < 144 && h < 44) {
            return;
        }
        let (tag, value) = if settings.stats {
            ("FPS", data.fps.round() as u32)
        } else if settings.ecs {
            ("ECS", data.entities)
        } else {
            ("I/O", data.pending_reads)
        };
        let mut text = StackStr::new();
        write!(text, "{tag} {}", Count(value)).expect("compact HUD text fits in stack buffer");
        self.rect([2, 2], [62, 13], GRAPHITE);
        self.rect([2, 2], [1, 13], MINT);
        self.text([7, 5], text.as_str(), 1, VALUE);
    }
}

/// Layout in unscaled pixels. Each section owns its height and advances the cursor.
struct Panel<'a> {
    frame: &'a mut HudFrame,
    scale: u32,
    y: u32,
    value: StackStr,
}

impl<'a> Panel<'a> {
    fn new(frame: &'a mut HudFrame, scale: u32, height: u32) -> Self {
        let margin = [PAD * scale; 2];
        frame.rect(margin, [WIDTH * scale, height * scale], GRAPHITE);
        frame.rect(margin, [scale, height * scale], MINT);
        Self {
            frame,
            scale,
            y: 0,
            value: StackStr::new(),
        }
    }

    fn draw(mut self, settings: HudSettings, data: HudReadout) {
        if settings.stats {
            self.field(
                PAD,
                67,
                6,
                "FPS",
                MINT,
                format_args!("{}", Count(data.fps.round() as u32)),
            );
            self.frame
                .rect(self.point(77, 5), [1, 9 * self.scale], RULE);
            self.field(
                88,
                WIDTH - PAD,
                6,
                "ms",
                MINT,
                format_args!("{:.2}", data.frame_ms),
            );
            self.y += STATS_HEIGHT;
        }
        if settings.ecs {
            self.divider();
            self.row(6, "ENTITIES", format_args!("{}", data.entities));
            self.row(
                17,
                "AGENTS",
                format_args!("{}/{}", Count(data.active_agents), Count(data.total_agents)),
            );
            let ratio = data.active_agents as f32 / data.total_agents.max(1) as f32;
            self.frame.bar(
                self.point(PAD, 28),
                [(WIDTH - 2 * PAD) * self.scale, self.scale],
                ratio,
                RULE,
                MINT,
            );
            self.y += ECS_HEIGHT;
        }
        if settings.streaming {
            self.divider();
            self.row(
                6,
                "A/L/U",
                format_args!(
                    "{}/{}/{}",
                    Count(data.activated),
                    Count(data.loaded),
                    Count(data.unloaded)
                ),
            );
            self.row(17, "READS", format_args!("{}", data.pending_reads));
            self.row(
                28,
                "IN FLIGHT",
                format_args!("{}", Bytes(data.pending_bytes)),
            );
            self.row(39, "READY", format_args!("{}", Bytes(data.ready_bytes)));
            self.row(50, "DEFERRED", format_args!("{}", data.deferred));
        }
    }

    fn point(&self, x: u32, y: u32) -> [u32; 2] {
        [(PAD + x) * self.scale, (PAD + self.y + y) * self.scale]
    }

    fn divider(&mut self) {
        if self.y > 0 {
            self.frame.rect(
                self.point(PAD, 0),
                [(WIDTH - 2 * PAD) * self.scale, 1],
                RULE,
            );
        }
    }

    fn row(&mut self, y: u32, label: &str, value: fmt::Arguments<'_>) {
        self.field(PAD, WIDTH - PAD, y, label, LABEL, value);
    }

    fn field(
        &mut self,
        left: u32,
        right: u32,
        y: u32,
        label: &str,
        color: [u8; 4],
        value: fmt::Arguments<'_>,
    ) {
        self.frame
            .text(self.point(left, y), label, self.scale, color);
        self.value.clear();
        let max_width = right - left - (label.len() as u32 + 1) * 6;
        let text = match self.value.write_fmt(value) {
            Ok(()) if self.value.len as u32 * 6 <= max_width => self.value.as_str(),
            _ => "--",
        };
        let x = right + 1 - text.len() as u32 * 6;
        let origin = self.point(x, y);
        self.frame.text(origin, text, self.scale, VALUE);
    }
}

const STACK_STR_CAP: usize = 32;
const _: () = assert!(WIDTH <= STACK_STR_CAP as u32 * 6);

/// Fixed-capacity UTF-8 scratch buffer for formatting HUD fields without heap allocation.
struct StackStr {
    bytes: [u8; STACK_STR_CAP],
    len: usize,
}

impl StackStr {
    const fn new() -> Self {
        Self {
            bytes: [0; STACK_STR_CAP],
            len: 0,
        }
    }

    fn clear(&mut self) {
        self.len = 0;
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).expect("HUD scratch buffer is valid UTF-8")
    }
}

impl fmt::Write for StackStr {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let next = self.len.checked_add(s.len()).ok_or(fmt::Error)?;
        if next > self.bytes.len() {
            return Err(fmt::Error);
        }
        self.bytes[self.len..next].copy_from_slice(s.as_bytes());
        self.len = next;
        Ok(())
    }
}

/// Up to five cells per counter for grouped readings.
struct Count(u32);

impl fmt::Display for Count {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            n @ 0..100_000 => write!(f, "{n}"),
            n @ 100_000..10_000_000 => write!(f, "{}K", n / 1_000),
            n => write!(f, "{}M", n / 1_000_000),
        }
    }
}

struct Bytes(u64);

impl fmt::Display for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 < 1024 {
            return write!(f, "{} B", self.0);
        }
        let mut bytes = self.0 as f64 / 1024.0;
        let mut unit = "KiB";
        for next in ["MiB", "GiB", "TiB", "PiB", "EiB"] {
            if bytes < 1024.0 {
                break;
            }
            bytes /= 1024.0;
            unit = next;
        }
        write!(f, "{bytes:.1} {unit}")
    }
}
