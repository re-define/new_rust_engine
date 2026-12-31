//! Predicates shared by graph branch selection and pose database selection.
use crate::UafEvalContext;
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ActorFilter {
    GameplayTag {
        tag: String,
        #[serde(default)]
        exact: bool,
    },
    SpeedRange {
        min: f32,
        max: f32,
    },
    AngleSector {
        min_deg: f32,
        max_deg: f32,
    },
}

impl ActorFilter {
    pub(crate) fn validate(&self) -> Result<()> {
        match self {
            Self::GameplayTag { tag, .. } => {
                ensure!(!tag.trim().is_empty(), "empty chooser gameplay_tag")
            }
            Self::SpeedRange { min, max } => ensure!(
                min.is_finite() && max.is_finite() && min <= max,
                "invalid chooser speed_range [{min}, {max}]"
            ),
            Self::AngleSector { min_deg, max_deg } => ensure!(
                min_deg.is_finite() && max_deg.is_finite(),
                "invalid chooser angle_sector [{min_deg}, {max_deg}]"
            ),
        }
        Ok(())
    }

    pub(crate) fn matches(&self, ctx: &UafEvalContext, tags: &BTreeSet<String>) -> bool {
        match self {
            Self::GameplayTag { tag, exact } => {
                crate::traits::matches_gameplay_tag(tags, tag, *exact)
            }
            Self::SpeedRange { min, max } => {
                let speed = ctx.physics.velocity.with_y(0.0).length();
                speed >= *min && speed <= *max
            }
            Self::AngleSector { min_deg, max_deg } => {
                let local = (ctx.world_rot.inverse() * ctx.physics.velocity).with_y(0.0);
                let deg = if local.length_squared() > 1e-4 {
                    local.x.atan2(local.z).to_degrees()
                } else {
                    0.0
                };
                super::in_angle_sector(deg, *min_deg, *max_deg)
            }
        }
    }
}
