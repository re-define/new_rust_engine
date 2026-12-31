//! Evaluate the same source-rig FK for indexed poses and live queries.
use super::{Context, Frame, MotionBank, Result, Vec3, ensure, sample_bone_rot};

#[cfg(test)]
mod tests;

struct Link {
    parent: u16,
    child: u16,
    translation: Vec3,
}

/// Paths run from the requested joint and the reference joint to a common
/// root. The root's translation cancels, but its rotation still matters.
#[derive(Default)]
pub(super) struct Binding {
    joint: Box<[Link]>,
    reference: Box<[Link]>,
}

impl Binding {
    pub(super) fn compile(bank: &MotionBank, joint: usize) -> Result<Self> {
        let names = &bank.bone_names;
        let resolve = |name| {
            bank.abstract_skeleton
                .label_binding
                .resolve_bone_index(name, names)
        };
        let parents = bank.bone_parents.as_deref();
        let reference = resolve("Pelvis")
            .or_else(|| resolve("Root"))
            .or_else(|| {
                let mut roots = parents?.iter().enumerate().filter(|(_, p)| p.is_none());
                let (root, _) = roots.next()?;
                roots.next().is_none().then_some(root)
            })
            .context("need a Pelvis or Root label or one root in bone_parents")?;
        // The origin is known even on legacy banks without bind translations.
        if joint == reference {
            return Ok(Self::default());
        }
        let parents = parents.context("missing bone_parents")?;
        ensure!(
            parents.len() == names.len(),
            "bone_parents count must match bones"
        );
        ensure!(
            bank.bind_translations.len() == names.len(),
            "need one local bind_translations entry per bone"
        );
        let path = |mut child: usize| -> Result<_> {
            let mut links = Vec::new();
            while let Some(parent) = parents[child] {
                ensure!(
                    usize::from(parent) < child,
                    "invalid bone_parents[{child}] for '{}'",
                    names[child]
                );
                let translation = bank.bind_translations[child];
                ensure!(
                    translation.is_finite(),
                    "invalid bind_translations[{child}] for '{}'",
                    names[child]
                );
                links.push(Link {
                    parent,
                    child: u16::try_from(child)?,
                    translation,
                });
                child = usize::from(parent);
            }
            Ok((links.into_boxed_slice(), child))
        };
        let (joint, root) = path(joint)?;
        let (reference, reference_root) = path(reference)?;
        ensure!(
            root == reference_root,
            "disconnected bone_parents roots '{}' and '{}'",
            names[root],
            names[reference_root]
        );
        Ok(Self { joint, reference })
    }

    pub(super) fn rotation_inputs(&self) -> impl Iterator<Item = usize> + '_ {
        self.joint
            .iter()
            .chain(&self.reference)
            .map(|link| usize::from(link.parent))
    }

    pub(super) fn sample(&self, frame: &Frame, bank: &MotionBank) -> Vec3 {
        let values = frame
            .actor
            .filter(|a| a.last_evaluation.revision != 0)
            .map(|a| &a.current_pose.values);
        let origin = self.reference.first().map(|link| link.child);
        let position = |links: &[Link]| {
            let mut p = Vec3::ZERO;
            for link in links {
                let parent = usize::from(link.parent);
                p += link.translation;
                if Some(link.child) == origin {
                    p += frame.hip;
                }
                if let Some(values) = values {
                    let source = |joint| bank.mirror_table.source_bone(joint, frame.mirrored);
                    if let Some((delta, _)) = values.transform(source(usize::from(link.child))) {
                        p += crate::MirrorBoneTable::mirror_hip(delta, frame.mirrored);
                    }
                    if let Some((_, scale)) = values.transform(source(parent)) {
                        p *= scale;
                    }
                }
                // A joint rotates its children, never its own offset.
                p = sample_bone_rot(frame, bank, parent) * p;
            }
            p
        };
        position(&self.joint) - position(&self.reference)
    }
}
