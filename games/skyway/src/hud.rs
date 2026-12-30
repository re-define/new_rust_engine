use crate::{
    course::{LAST, TILE},
    systems::Run,
};
use engine_sim::{ExtractContext, HudFrame, WorldExtractor, authoring::World};
use std::sync::Arc;

pub struct RelayHud;

const INK: [u8; 4] = [10, 26, 41, 228];
const MINT: [u8; 4] = [101, 244, 224, 255];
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
            [49, 73, 90, 255],
            color,
        );
        hud.text(
            [18 * s, 34 * s],
            &format!("GATE {}   FALLS {}", run.checkpoint / 2, run.falls),
            s,
            WHITE,
        );

        let message = if run.finished {
            Some(("RELAY COMPLETE", "CTRL / B  RESTART"))
        } else if run.paused {
            Some(("PAUSED", "P / START  RESUME"))
        } else if run.waiting {
            Some(("ARRIVING", "LOADING PLATFORM"))
        } else {
            None
        };
        if let Some((title, hint)) = message {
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
        } else if run.elapsed < 7. {
            hud.rect([10 * s, h - 42 * s], [295 * s, 32 * s], INK);
            hud.text(
                [16 * s, h - 36 * s],
                "WASD / STICK MOVE    SPACE / A JUMP    P PAUSE",
                s,
                WHITE,
            );
            hud.text(
                [16 * s, h - 23 * s],
                "DRAG TO LOOK    Q RECOVER    CTRL / B RESTART",
                s,
                MINT,
            );
        }
        ctx.extensions.insert_arc(packet);
        Ok(())
    }
}
