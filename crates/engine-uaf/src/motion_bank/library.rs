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
    /// Enable UE6 AbstractSkeleton label-based bone remapping when bone names or order differ.
    #[serde(default)]
    retarget: bool,
}

pub(super) struct Linked {
    pub manifest: BankManifest,
    pub clips: Vec<(Range<usize>, String)>,
    pub features: Vec<Feature24>,
    pub poses: Vec<MotionPose>,
    pub pose_rotations: Vec<Quat>,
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
    ensure!(
        data.bones.len() <= usize::from(u16::MAX),
        "too many bones for u16 attribute indices in {}",
        path.display()
    );
    if let Some(parents) = &data.bone_parents {
        ensure!(
            parents.len() == data.bones.len(),
            "bone_parents count must match bones in {}",
            path.display()
        );
        for (child, &parent) in parents.iter().enumerate() {
            ensure!(
                parent.is_none_or(|p| usize::from(p) < child),
                "bone_parents[{child}] for '{}' must be null or an earlier bone in {}",
                data.bones[child],
                path.display()
            );
        }
    }
    ensure!(
        data.bind_translations.is_empty()
            || (data.bind_translations.len() == data.bones.len()
                && data.bind_translations.iter().flatten().all(|v| v.is_finite())),
        "bind_translations must be empty or one finite local translation per bone in {}",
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
            pose_rotations: Vec::new(),
            primary_samples: 0,
        };
        data.append(dir, main, None, None)?;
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
                data.manifest.fps == other.fps,
                "incompatible frame rate in library '{ns}'"
            );
            ensure!(
                other.libraries.is_empty(),
                "library '{ns}' must contain direct clips only"
            );
            let primary_abs_path = dir.join("abstract-skeleton.json");
            let import_abs_path = path.join("abstract-skeleton.json");
            let allow_retarget =
                import.retarget || primary_abs_path.exists() || import_abs_path.exists();
            let remap = if data.manifest.bones == other.bones {
                None
            } else {
                ensure!(
                    allow_retarget,
                    "incompatible skeleton in library '{ns}' (enable retarget or provide abstract-skeleton.json)"
                );
                let p_cfg: Option<crate::AbstractSkeletonConfig> =
                    load_optional_json(&primary_abs_path)?;
                let i_cfg: Option<crate::AbstractSkeletonConfig> =
                    load_optional_json(&import_abs_path)?;
                let primary_abs =
                    crate::create_default_bindings(&data.manifest.bones, p_cfg.as_ref())?;
                let import_abs = crate::create_default_bindings(&other.bones, i_cfg.as_ref())?;
                let map = primary_abs.label_binding.map_bones_from(
                    &other.bones,
                    &import_abs.label_binding,
                    &data.manifest.bones,
                );
                ensure!(
                    map.iter().any(Option::is_some),
                    "incompatible skeleton in library '{ns}': no bones match by name or abstract label"
                );
                Some((other.bones.len(), map))
            };
            data.append(&path, other.clips, Some(ns), remap.as_ref())?;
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
        remap: Option<&(usize, Vec<Option<usize>>)>,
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
        let source_bones = remap.map_or(self.manifest.bones.len(), |(n, _)| *n);
        let width = 28 + 4 * source_bones;
        let len = offset - first;
        ensure!(
            len.checked_mul(width * 4) == Some(bytes.len()),
            "{} size mismatch for {len} samples",
            path.display()
        );
        self.features.reserve(len);
        self.poses.reserve(len);
        let dst_bones = self.manifest.bones.len();
        self.pose_rotations.reserve(len * dst_bones);
        let mut f = vec![0.; width];
        for chunk in bytes.chunks_exact(width * 4) {
            for (v, &word) in f.iter_mut().zip(chunk.as_chunks::<4>().0) {
                *v = f32::from_le_bytes(word);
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
            let rot_start = self.pose_rotations.len();
            if let Some((_, map)) = remap {
                self.pose_rotations
                    .resize(rot_start + dst_bones, Quat::IDENTITY);
                for (src_idx, dst_opt) in map.iter().enumerate() {
                    let b = 28 + src_idx * 4;
                    let q = Quat::from_xyzw(f[b], f[b + 1], f[b + 2], f[b + 3]).normalize();
                    ensure!(q.is_finite(), "invalid rotation in {}", path.display());
                    if let Some(dst) = *dst_opt {
                        self.pose_rotations[rot_start + dst] = q;
                    }
                }
            } else {
                for &q in f[28..].as_chunks::<4>().0 {
                    let rot = Quat::from_array(q).normalize();
                    ensure!(rot.is_finite(), "invalid rotation in {}", path.display());
                    self.pose_rotations.push(rot);
                }
            }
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
                ground_velocity,
            });
        }
        Ok(())
    }
}
