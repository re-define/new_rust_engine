//! Link compatible clip libraries once into a common sample address space.
//! Graph definitions, traversal tracks and the offline PCA tree belong to
//! the main bank. Imported clips contribute motion data only.
use super::*;
use std::{collections::HashSet, path::PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Library {
    namespace: String,
    path: PathBuf,
}

pub(super) struct Linked {
    pub manifest: BankManifest,
    pub clips: Vec<(Range<usize>, String)>,
    pub features: Vec<Feature24>,
    pub poses: Vec<MotionPose>,
    pub primary_samples: usize,
}

fn manifest(dir: &Path) -> Result<BankManifest> {
    let path = dir.join("bank.json");
    let file = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let data: BankManifest =
        serde_json::from_slice(&file).with_context(|| format!("parse {}", path.display()))?;
    ensure!(
        data.version == 1 && !data.bones.is_empty() && data.fps > 0,
        "invalid motion bank {}",
        path.display()
    );
    Ok(data)
}

impl Linked {
    pub fn load(dir: &Path) -> Result<Self> {
        let mut root = manifest(dir)?;
        let imports = std::mem::take(&mut root.libraries);
        let main = std::mem::take(&mut root.clips);
        let mut data = Self {
            manifest: root,
            clips: Vec::new(),
            features: Vec::new(),
            poses: Vec::new(),
            primary_samples: 0,
        };
        data.append(dir, main, None)?;
        data.primary_samples = data.poses.len();
        let mut namespaces = HashSet::new();
        for import in imports {
            let ns = &import.namespace;
            ensure!(
                !ns.trim().is_empty()
                    && !ns.contains('/')
                    && namespaces.insert(import.namespace.clone()),
                "invalid or duplicate library '{ns}'"
            );
            let path = dir.join(&import.path);
            let other = manifest(&path)?;
            ensure!(
                data.manifest.fps == other.fps && data.manifest.bones == other.bones,
                "incompatible frame rate or skeleton in library '{ns}'"
            );
            ensure!(
                other.libraries.is_empty(),
                "library '{ns}' must contain direct clips only"
            );
            data.append(&path, other.clips, Some(ns))?;
        }
        let mut names = HashSet::new();
        for (_, name) in &data.clips {
            ensure!(names.insert(name), "duplicate motion clip '{name}'");
        }
        Ok(data)
    }

    fn append(
        &mut self,
        dir: &Path,
        entries: Vec<BankClipEntry>,
        namespace: Option<&str>,
    ) -> Result<()> {
        let first = self.poses.len();
        let mut offset = first;
        for mut clip in entries {
            ensure!(
                clip.frames > 0 && !clip.name.trim().is_empty(),
                "empty motion clip {}",
                clip.name
            );
            if let Some(ns) = namespace {
                clip.name = format!("{ns}/{}", clip.name);
            }
            let end = offset
                .checked_add(clip.frames)
                .context("bank length overflow")?;
            self.clips.push((offset..end, clip.name.clone()));
            self.manifest.clips.push(clip);
            offset = end;
        }
        let path = dir.join("poses.bin");
        let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let width = 28 + 4 * self.manifest.bones.len();
        let len = offset - first;
        ensure!(
            len.checked_mul(width * 4) == Some(bytes.len()),
            "{} size mismatch for {len} samples",
            path.display()
        );
        self.features.reserve(len);
        self.poses.reserve(len);
        let mut f = vec![0.; width];
        for chunk in bytes.chunks_exact(width * 4) {
            for (v, w) in f.iter_mut().zip(chunk.chunks_exact(4)) {
                *v = f32::from_le_bytes(w.try_into().unwrap());
            }
            ensure!(
                f.iter().all(|v| v.is_finite()),
                "non-finite pose in {}",
                path.display()
            );
            let feat: Feature24 = f[..24].try_into().unwrap();
            let feet: [f32; 12] = f[12..24].try_into().unwrap();
            let heading = f[24];
            let hip = Vec3::new(f[25], f[26], f[27]);
            let rotations: Vec<Quat> = f[28..]
                .chunks_exact(4)
                .map(|q| Quat::from_xyzw(q[0], q[1], q[2], q[3]).normalize())
                .collect();
            ensure!(
                rotations.iter().all(|q| q.is_finite()),
                "invalid rotation in {}",
                path.display()
            );
            let ground_velocity = Vec2::new(f[0], f[1]) / 0.2;
            let left_planted = feet[1] < 0.085
                && (Vec2::new(feet[6], feet[8]) + ground_velocity).length_squared() < 0.32 * 0.32;
            let right_planted = feet[4] < 0.085
                && (Vec2::new(feet[9], feet[11]) + ground_velocity).length_squared() < 0.32 * 0.32;
            self.features.push(feat);
            self.poses.push(MotionPose {
                features: feat,
                feet,
                planted: [right_planted, left_planted],
                heading,
                hip,
                rotations,
                ground_velocity,
            });
        }
        Ok(())
    }
}
