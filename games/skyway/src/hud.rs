use crate::{
    course::{LAST, TILE},
    systems::Run,
};
use engine_sim::{
    ExtractContext, HudFrame, WorldExtractor,
    authoring::{MoverComponent, World},
};
use std::sync::Arc;

pub struct RelayHud;

const INK: [u8; 4] = [10, 26, 41, 228];
const MINT: [u8; 4] = [101, 244, 224, 255];
const BLUE: [u8; 4] = [80, 173, 255, 255];
const TRACK: [u8; 4] = [49, 73, 90, 255];
const AMBER: [u8; 4] = [255, 185, 86, 255];
const WHITE: [u8; 4] = [240, 249, 251, 255];

impl WorldExtractor for RelayHud {
    fn name(&self) -> &'static str {
        "RelayHud"
    }

    fn extract(&mut self, world: &mut World, ctx: &mut ExtractContext<'_>) -> anyhow::Result<()> {
        let run = world.resource::<Run>().expect("relay session installed");
        let mut packet = ctx.extensions.remove::<HudFrame>().unwrap_or_default();
        let hud = Arc::make_mut(&mut packet);
        let (w, h) = (ctx.camera.width, ctx.camera.height);
        if w < 320 || h < 160 {
            ctx.extensions.insert_arc(packet);
            return Ok(());
        }
        let s = (w / 600).clamp(1, 3).min((h / 320).max(1));
        let color = if run.returning { AMBER } else { MINT };
        let goal = if run.returning { "RETURN" } else { "OUTBOUND" };
        hud.rect([10 * s, 10 * s], [147 * s, 35 * s], INK);
        hud.rect([10 * s, 10 * s], [2 * s, 35 * s], color);
        hud.text([18 * s, 16 * s], "SKYWAY", s, WHITE);
        hud.text([64 * s, 16 * s], goal, s, color);
        hud.text(
            [119 * s, 16 * s],
            &format!("{:03}M", run.meters as u32),
            s,
            WHITE,
        );
        hud.bar(
            [18 * s, 28 * s],
            [131 * s, 3 * s],
            run.meters / (2. * TILE * f64::from(LAST)) as f32,
            TRACK,
            color,
        );
        hud.text(
            [18 * s, 34 * s],
            &format!("GATE {}   FALLS {}", run.checkpoint / 2, run.falls),
            s,
            WHITE,
        );

        let message = if run.finished {
            Some(("RELAY COMPLETE", "R / B   RESTART"))
        } else if run.paused {
            Some(("PAUSED", "P / START  RESUME"))
        } else if run.waiting {
            Some(("ARRIVING", "LOADING PLATFORM"))
        } else {
            None
        };
        if run.paused && !run.finished && h >= 206 * s {
            guide(hud, w, h, s);
        } else if let Some((title, hint)) = message {
            let (x, y) = (w / 2, h / 2);
            hud.rect([x - 107 * s, y - 30 * s], [214 * s, 60 * s], INK);
            hud.rect([x - 107 * s, y - 30 * s], [214 * s, 2 * s], color);
            hud.text(
                [x - 6 * s * title.len() as u32, y - 19 * s],
                title,
                2 * s,
                color,
            );
            hud.text([x - 3 * s * hint.len() as u32, y + 2 * s], hint, s, WHITE);
            if run.paused || run.finished {
                hud.text([x - 3 * s * 12, y + 15 * s], "E / Y   QUIT", s, WHITE);
            }
        } else {
            let mover = world
                .component::<MoverComponent>(run.actor)
                .expect("relay mover");
            movement(hud, mover, w, h, s);
            if run.elapsed < 8. && w >= 435 * s {
                hud.rect([w - 211 * s, 10 * s], [201 * s, 35 * s], INK);
                hud.text([w - 204 * s, 16 * s], "WASD MOVE     SPACE JUMP", s, WHITE);
                hud.text(
                    [w - 204 * s, 28 * s],
                    "SHIFT DASH  CTRL SLIDE  P HELP",
                    s,
                    MINT,
                );
            }
        }
        ctx.extensions.insert_arc(packet);
        Ok(())
    }
}

fn movement(hud: &mut HudFrame, mover: &MoverComponent, w: u32, h: u32, s: u32) {
    let moves = mover.policy::<crate::movement::Traversal>().unwrap();
    let (x, y) = (w / 2 - 76 * s, h - 46 * s);
    let ready = moves.window();
    let bars = moves.bars();
    let fill = if ready {
        BLUE
    } else if bars < 1. {
        AMBER
    } else {
        MINT
    };
    hud.rect([x, y], [152 * s, 30 * s], INK);
    let action = moves.action(&mover.state);
    let label = match (ready, action) {
        (true, _) => "JUMP NOW",
        (_, "IDLE" | "RUN") => "STAMINA",
        _ => action,
    };
    let speed = mover.state.velocity.with_y(0.).length();
    hud.text([x + 7 * s, y + 6 * s], label, s, fill);
    hud.text(
        [x + 98 * s, y + 6 * s],
        &format!("{speed:4.1} M/S"),
        s,
        WHITE,
    );
    for i in 0..3 {
        let start = x + (7 + 47 * i) * s;
        hud.bar(
            [start, y + 18 * s],
            [44 * s, 5 * s],
            bars - i as f32,
            TRACK,
            fill,
        );
        hud.rect([start + 22 * s, y + 21 * s], [s, 2 * s], INK);
    }
    // Keep the timing cue close to the runner, clear of the feet.
    if ready {
        let cy = (3 * h / 4).min(y - 16 * s);
        let cx = w / 2;
        hud.rect([cx - 30 * s, cy], [60 * s, 13 * s], BLUE);
        hud.text([cx - 24 * s, cy + 3 * s], "SPACE  A", s, [4, 25, 42, 255]);
    }
}

fn guide(hud: &mut HudFrame, w: u32, h: u32, s: u32) {
    let (x, y) = (w / 2 - 142 * s, h / 2 - 91 * s);
    hud.rect([x, y], [284 * s, 182 * s], [8, 22, 36, 246]);
    hud.rect([x, y], [284 * s, 2 * s], MINT);
    hud.text([x + 10 * s, y + 10 * s], "PAUSED", 2 * s, WHITE);
    hud.text([x + 176 * s, y + 14 * s], "P / START RESUME", s, MINT);
    let rows = [
        ("MOVE / LOOK", "WASD + DRAG / STICKS"),
        ("DASH", "SHIFT / LB"),
        ("JUMP / AIR JUMP", "SPACE / A"),
        ("DASH JUMP", "JUMP ON BLUE"),
        ("WALL JUMP", "JUMP BESIDE WALL"),
        ("MANTLE", "FORWARD + HOLD JUMP"),
        ("DUCK / SLIDE", "CTRL / RB / X"),
        ("DOWN DASH", "DOUBLE DUCK IN AIR"),
        ("MANTLE GLIDE", "HOLD DUCK ON CLIMB"),
    ];
    for (i, (title, hint)) in rows.into_iter().enumerate() {
        let top = y + (34 + 13 * i as u32) * s;
        hud.text([x + 10 * s, top], title, s, WHITE);
        hud.text(
            [x + 136 * s, top],
            hint,
            s,
            if i == 3 { BLUE } else { MINT },
        );
    }
    hud.rect([x + 10 * s, y + 153 * s], [264 * s, s], TRACK);
    hud.text(
        [x + 10 * s, y + 163 * s],
        "Q/BACK RECOVER    R/B RESTART    E/Y QUIT",
        s,
        AMBER,
    );
}
