//! Opt-in choreography for a staged copy of the district. All decisions are
//! addressed by simulation tick. Seeking with an actor checkpoint needs no
//! extra scene cursor. No entity transforms or joint rotations are written here.
use anyhow::{Context, Result, ensure};
use engine_sim::authoring::{EvaluationGraph, GraphDrive, MotionBank, MoverInputCmd, UafInstance};
use engine_sim::{AgentBehavior, AgentGraphStep, AgentMotion, AgentUpdate, NpcAgent};
use glam::Vec3;
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Review {
    pub start: f64,
    speeds: [f32; 2],
    pace: Vec<(u64, Pace)>,
    cues: Vec<(u64, Cue)>,
    trace_steps: u64,
}

#[derive(Deserialize, Clone, Copy, Default)]
#[serde(rename_all = "snake_case")]
enum Pace {
    #[default]
    Rest,
    Walk,
    Run,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Cue {
    Push { action: String },
    Transition { action: String, seconds: f32 },
    Stop,
}
impl Cue {
    fn apply(&self, graph: &EvaluationGraph, actor: &mut UafInstance) -> Result<()> {
        match self {
            Self::Push { action } => {
                graph.push_layer(actor, "body", action)?;
            }
            Self::Transition { action, seconds } => {
                graph.transition_to(actor, "body", action, *seconds)?;
            }
            Self::Stop => {
                let top = graph.layers(actor).last().map(|layer| layer.id);
                if let Some(id) = top {
                    graph.stop_layer(actor, id);
                }
            }
        }
        Ok(())
    }
}

impl Review {
    pub fn load(root: &Path) -> Result<Option<Self>> {
        let bytes = match std::fs::read(root.join("dispatch/review.json")) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let script: Self = serde_json::from_slice(&bytes).context("reading Pico review")?;
        let [walk, run] = script.speeds;
        ensure!(
            (0. ..1.).contains(&script.start) && walk > 0. && run >= walk && run.is_finite(),
            "invalid review start or speeds"
        );
        ensure!(
            ordered(&script.pace) && ordered(&script.cues),
            "expected increasing, one-based review step ids"
        );
        Ok(Some(script))
    }

    pub fn install(self, agent: &mut NpcAgent, bank: &MotionBank, direction: Vec3) -> Result<()> {
        // Reject broken graph bindings on load, before any cue can affect a real actor.
        let mut check = agent.uaf.clone();
        for (id, cue) in &self.cues {
            cue.apply(bank.graph.evaluation(), &mut check)
                .with_context(|| format!("validating review cue at step {id}"))?;
        }
        agent.uaf.enable_simulation(GraphDrive::FollowMover);
        agent.behavior = Box::new(Performer {
            script: self,
            direction,
        });
        Ok(())
    }

    fn pace_at(&self, id: u64) -> Pace {
        let cues = &self.pace;
        cues[..cues.partition_point(|&(start, _)| start <= id)]
            .last()
            .map_or(Pace::Rest, |&(_, pace)| pace)
    }
}

fn ordered<T>(items: &[(u64, T)]) -> bool {
    items.first().is_none_or(|cue| cue.0 > 0) && items.windows(2).all(|pair| pair[0].0 < pair[1].0)
}

struct Performer {
    script: Review,
    direction: Vec3,
}
impl AgentBehavior for Performer {
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let steps = agent.time.steps;
        let pace = self
            .script
            .pace_at(steps.last_step - u64::from(steps.count) + 1);
        AgentMotion {
            input: MoverInputCmd {
                move_intent: if matches!(pace, Pace::Rest) {
                    Vec3::ZERO
                } else {
                    self.direction
                },
                sprint_down: matches!(pace, Pace::Run),
                look_dir: self.direction,
                ..Default::default()
            },
            speeds: Some(self.script.speeds.into()),
            // The live pose query chooses a database. Never force a clip family here.
            ..Default::default()
        }
    }
    fn animation_step(&mut self, step: AgentGraphStep<'_>) {
        let graph = step.bank.graph.evaluation();
        if step.id <= self.script.trace_steps {
            trace(&step);
        }
        // A change of intent may fall between the normal periodic queries.
        // Wake the existing search without constraining its candidate set.
        if self
            .script
            .pace
            .binary_search_by_key(&step.id, |&(id, _)| id)
            .is_ok()
        {
            step.actor.search_cooldown_s = 0.;
        }
        if let Ok(i) = self
            .script
            .cues
            .binary_search_by_key(&step.id, |&(id, _)| id)
            && let Err(error) = self.script.cues[i].1.apply(graph, step.actor)
        {
            eprintln!("Pico review cue {} failed: {error}", step.id);
        }
    }
}

// At exactly 60 fps alpha is zero. The state entering this step is also
// the visible endpoint on the capture frame (except for the initial snap).
fn trace(s: &AgentGraphStep<'_>) {
    let actor = &s.actor;
    let pose = actor.current_pose();
    // The recorder requires a complete row in motion-bank order. Never
    // report a sparse display buffer as a complete fixed-step observation.
    let Some(rotations) = pose.full_rotations().filter(|rows| {
        rows.len() == s.bank.bone_names.len()
            && actor
                .graph_generation()
                .is_none_or(|id| id == s.bank.graph.evaluation().generation())
    }) else {
        eprintln!(
            "Pico review step {} lacks a complete fixed-step pose for {:?}",
            s.id, actor.entity
        );
        return;
    };
    let db = actor
        .decision
        .database
        .and_then(|id| s.bank.database_name(id));
    let layers = s
        .bank
        .graph
        .evaluation()
        .layers(actor)
        .map(|l| (l.name, l.weight, l.captured))
        .collect::<Vec<_>>();
    let previous = actor.simulation().and_then(|sim| sim.latest());
    println!(
        "PICO {}",
        serde_json::json!({
            "tick": s.id, "pose": previous.map(|p| p.step_id),
            "position": s.state.position.to_array(), "velocity": s.state.velocity.to_array(),
            "grounded": s.state.grounded, "database": db, "sample": actor.current_sample,
            "layers": layers, "accepted": previous.map(|p|p.accepted.translation.to_array()),
            "hip": pose.hip().to_array(),
            "rotations": rotations.iter().map(|q| q.to_array()).collect::<Vec<_>>()
        })
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pace_seeks_by_step_without_mutable_scene_clocks() {
        let script: Review = serde_json::from_str(
            r#"{"start":0.1,"speeds":[1,2.4],
            "trace_steps":0,"pace":[[43,"walk"],[355,"run"],[469,"walk"]],"cues":[]}"#,
        )
        .unwrap();
        assert!(matches!(script.pace_at(355), Pace::Run));
        assert!(matches!(script.pace_at(42), Pace::Rest));
        assert!(matches!(script.pace_at(43), Pace::Walk));
        assert!(matches!(script.pace_at(469), Pace::Walk));
        assert!(!ordered(&[(12, ()), (12, ())]));
        assert!(!ordered(&[(0, ())]));
    }
}
