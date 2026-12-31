//! Only the reduction depends on vertex data. Leave the placement tree,
//! materials, eligibility, transforms and screen error selection live.
//! A valid negative entry avoids repeating a rejected high-poly reduction.
use super::{MAX_MERGED_TRIANGLES, MeshAsset, simplify_static_mesh};
use engine_assets::{BakeSurface, crc32};
use std::{
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const REVISION: u32 = u32::from_le_bytes(*b"HC03");
const TARGET: usize = 1400;
const MIN_TARGET: usize = 64;
const DISPLACEMENT: f32 = 0.08;
type Reduction = (Vec<[u32; 3]>, f32);

/// Optional, process-independent cache of content-addressed cuts. Only
/// authoring builds use this. Cooked catalogs carry the actual proxy meshes.
#[derive(Default)]
pub struct ReductionCache {
    directory: Option<PathBuf>,
    pub hits: usize,
    pub misses: usize,
    pub rejected: usize,
    pub write_errors: usize,
}
impl ReductionCache {
    /// Relative to the writable DAG cache. Checked before starting worker threads.
    pub const DIRECTORY: &str = "hlod";

    pub fn new(path: &Path) -> Self {
        Self {
            directory: Some(path.join(Self::DIRECTORY)),
            ..Self::default()
        }
    }

    pub(super) fn reduce(
        &mut self,
        source: &MeshAsset,
        surface: Option<&BakeSurface>,
        world_uv: bool,
    ) -> Option<Reduction> {
        let tris = source.indices.len() / 3;
        let limit = MAX_MERGED_TRIANGLES.min((tris * 2 / 3).max(MIN_TARGET));
        let base_target = (tris / 3).clamp(MIN_TARGET, TARGET);
        let cook = || {
            simplify_static_mesh(
                source,
                world_uv,
                surface,
                (base_target as f32 * (1. + surface.map_or(0., BakeSurface::sensitivity) * 0.30))
                    as usize,
                limit,
                source.bounds_radius * DISPLACEMENT,
            )
        };
        let Some(root) = &self.directory else {
            return cook();
        };
        let id = fingerprint(source, surface, world_uv);
        let path = root.join(format!("{id:016x}.hcut"));
        let result = match read(&path, id, limit, source.positions.len()) {
            Some(cut) => {
                self.hits += 1;
                cut
            }
            None => {
                self.misses += 1;
                let cut = cook();
                if let Err(err) = save(root, &path, id, cut.as_ref()) {
                    if self.write_errors == 0 {
                        eprintln!("HLOD cache unavailable at {}: {err}", path.display());
                    }
                    self.write_errors += 1;
                }
                cut
            }
        };
        self.rejected += usize::from(result.is_none());
        result
    }
}

fn fingerprint(source: &MeshAsset, surface: Option<&BakeSurface>, world_uv: bool) -> u64 {
    let mut h = DefaultHasher::new();
    (
        REVISION,
        engine_assets::dag_bvh::SIMPLIFICATION_REVISION,
        surface.map_or(0, BakeSurface::key),
        TARGET,
        MAX_MERGED_TRIANGLES,
        DISPLACEMENT.to_bits(),
        world_uv,
        source.flags.0,
        source.bounds_radius.to_bits(),
    )
        .hash(&mut h);
    for bytes in [
        bytemuck::cast_slice::<_, u8>(&source.positions),
        bytemuck::cast_slice(&source.normals),
        bytemuck::cast_slice(&source.uvs),
        bytemuck::cast_slice(&source.indices),
    ] {
        bytes.len().hash(&mut h);
        h.write(bytes);
    }
    h.finish()
}

// CRC32, content key, displacement bound and zero or more original triangles.
// Cap bytes before allocation and revalidate all vertex references. The file
// can never supply new attributes or exceed the current visibility ID limit.
fn read(path: &Path, id: u64, limit: usize, vertices: usize) -> Option<Option<Reduction>> {
    let mut bytes = Vec::new();
    let n = File::open(path)
        .ok()?
        .take((17 + limit * 12) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if n < 16
        || !(n - 16).is_multiple_of(12)
        || bytes[4..12] != id.to_le_bytes()
        || bytes[..4] != crc32(&bytes[4..]).to_le_bytes()
    {
        return None;
    }
    let error = f32::from_le_bytes(bytes[12..16].try_into().ok()?);
    if !error.is_finite() || error < 0. {
        return None;
    }
    if n == 16 {
        return (error == 0.).then_some(None);
    }
    let mut tris = vec![[0u32; 3]; (n - 16) / 12];
    bytemuck::cast_slice_mut(&mut tris).copy_from_slice(&bytes[16..]);
    tris.iter()
        .flatten()
        .all(|&i| (i as usize) < vertices)
        .then_some(Some((tris, error)))
}

fn save(root: &Path, path: &Path, id: u64, cut: Option<&Reduction>) -> std::io::Result<()> {
    let mut data = id.to_le_bytes().to_vec();
    data.extend_from_slice(&cut.map_or(0., |r| r.1).to_le_bytes());
    if let Some((triangles, _)) = cut {
        data.extend_from_slice(bytemuck::cast_slice(triangles));
    }
    fs::create_dir_all(root)?;
    let mut temp = tempfile::NamedTempFile::new_in(root)?;
    temp.write_all(&crc32(&data).to_le_bytes())?;
    temp.write_all(&data)?;
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_are_bounded_cached_and_fingerprinted_by_geometry() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let file = root.join("test.hcut");
        let cut = (vec![[0, 1, 2], [0, 2, 3]], 0.015);
        save(root, &file, 4, Some(&cut))?;
        assert_eq!(read(&file, 4, 2, 4), Some(Some(cut)));
        assert!(read(&file, 5, 2, 4).is_none());
        assert!(read(&file, 4, 2, 3).is_none());
        assert!(read(&file, 4, 1, 4).is_none());
        let mut data = fs::read(&file)?;
        data[12] ^= 1;
        fs::write(&file, data)?;
        assert!(read(&file, 4, 2, 4).is_none());
        save(root, &file, 4, None)?;
        assert_eq!(read(&file, 4, 2, 4), Some(None));

        let mut model = engine_assets::primitives::unit_cube();
        let key = fingerprint(&model, None, false);
        assert_ne!(fingerprint(&model, None, true), key);
        model.positions[0][0] += 0.1;
        assert_ne!(fingerprint(&model, None, false), key);
        Ok(())
    }
}
