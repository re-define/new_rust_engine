//! Independent disk blocks. Keep fixups directly addressable and strip the
//! unused fourth byte of each local triangle before LZ4. The GPU gets the
//! original byte stream, including alignment, vertex bits and skin weights.
use super::{FixupChunk, GpuGeomPageHeader, STREAMING_PAGE_BYTES};
use lz4_flex::block;
use std::ops::Range;

const HEADER: usize = size_of::<GpuGeomPageHeader>();

/// Offsets always describe the expanded GPU page. Triangle padding is
/// zero-filled by the packer and can be treated as extra zero indices.
fn triangles(bytes: &[u8], size: usize) -> Option<Range<usize>> {
    let h: GpuGeomPageHeader = bytemuck::try_pod_read_unaligned(bytes.get(..HEADER)?).ok()?;
    if h.payload_bytes as usize != size
        || !size.is_multiple_of(16)
        || !(1..=super::MAX_CLUSTERS_PER_PAGE).contains(&h.cluster_count)
        || h.meshlets_off as usize != HEADER
    {
        return None;
    }
    let mut next = size;
    let mut range = 0..0;
    for off in [
        h.bone_inf_off,
        h.cells_off,
        h.bricks_off,
        h.triangles_off,
        h.skin_verts_off,
        h.vertices_off,
        h.meshlets_off,
    ] {
        if off == 0 {
            continue;
        }
        let start = off as usize;
        if !(HEADER..next).contains(&start) || !start.is_multiple_of(16) {
            return None;
        }
        if off == h.triangles_off {
            range = start..next;
        }
        if off == h.meshlets_off
            && start + h.cluster_count as usize * size_of::<crate::dag_bvh::GpuMeshlet>() > next
        {
            return None;
        }
        next = start;
    }
    Some(range)
}

/// Scratch lives only during a bake, shared by all pages of an archive.
#[derive(Default)]
pub(super) struct Encoder {
    compact: Vec<u8>,
    compressed: Vec<u8>,
}

impl Encoder {
    pub(super) fn append(&mut self, out: &mut Vec<u8>, payload: &[u8]) {
        let tri = triangles(payload, payload.len()).expect("invalid geometry page from packer");
        let src = if tri.is_empty() {
            payload
        } else {
            self.compact.clear();
            self.compact.extend_from_slice(&payload[..tri.start]);
            for t in payload[tri.clone()].as_chunks::<4>().0 {
                // A future packed attribute must never be silently discarded.
                if t[3] != 0 {
                    out.extend_from_slice(payload);
                    return;
                }
                self.compact.extend_from_slice(&t[..3]);
            }
            self.compact.extend_from_slice(&payload[tri.end..]);
            &self.compact
        };
        self.compressed
            .resize(block::get_maximum_output_size(src.len()), 0);
        let n = block::compress_into(src, &mut self.compressed).expect("LZ4 bound");
        // Disk length equal to resident length is the raw representation,
        // also used by the in-memory producer. No codec tag or excess bytes.
        out.extend_from_slice(if n < payload.len() {
            &self.compressed[..n]
        } else {
            payload
        });
    }
}

/// Decode only after checking the CRC of the stored range. The caller owns
/// the GPU size limit. No header inside a compressed block can increase it.
pub fn decode_streaming_page_blob(
    raw: &[u8],
    expected_fixup_size: u32,
    expected_page_size: u32,
) -> Option<(FixupChunk, Vec<u8>)> {
    let size = expected_page_size as usize;
    if !(HEADER..=STREAMING_PAGE_BYTES).contains(&size) {
        return None;
    }
    let (fb, src) = raw.split_at_checked(expected_fixup_size as usize)?;
    if src.is_empty() || src.len() > size {
        return None;
    }
    let fixup = FixupChunk::from_bytes(fb)?;
    if src.len() == size {
        triangles(src, size)?;
        return Some((fixup, src.to_vec()));
    }
    // Expand in place from the back, so the job allocates one upload buffer.
    let mut dst = vec![0; size];
    let n = block::decompress_into(src, &mut dst).ok()?;
    let tri = triangles(&dst[..n], size)?;
    let count = tri.len() / 4;
    if n != size - count {
        return None;
    }
    if count != 0 {
        dst.copy_within(tri.end - count..n, tri.end);
        for i in (0..count).rev() {
            let p = tri.start + i * 3;
            let t = [dst[p], dst[p + 1], dst[p + 2], 0];
            let q = tri.start + i * 4;
            dst[q..q + 4].copy_from_slice(&t);
        }
    }
    Some((fixup, dst))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dag_paging::MAX_CLUSTERS_PER_PAGE;

    fn page() -> Vec<u8> {
        let h = GpuGeomPageHeader {
            meshlets_off: HEADER as u32,
            cluster_count: 1,
            triangles_off: 160,
            bricks_off: 176,
            payload_bytes: 256,
            ..Default::default()
        };
        let mut bytes = vec![0; 256];
        bytes[..HEADER].copy_from_slice(bytemuck::bytes_of(&h));
        bytes[160..176].copy_from_slice(&[0, 1, 2, 0, 3, 4, 5, 0, 6, 7, 8, 0, 0, 0, 0, 0]);
        bytes[176..].fill(55);
        bytes
    }

    #[test]
    fn triangles_keep_padding_and_adjacent_streams_even_at_odd_file_offsets() {
        let mut encoder = Encoder::default();
        let mut page = page();
        let fb = FixupChunk::default().to_bytes();
        for reserved_byte in [0, 42] {
            page[163] = reserved_byte;
            let mut file = vec![0xff; 3];
            file.extend_from_slice(&fb);
            encoder.append(&mut file, &page);
            let raw = &file[3..];
            assert_eq!(raw.len() < fb.len() + page.len(), reserved_byte == 0);
            assert_eq!(
                decode_streaming_page_blob(raw, fb.len() as u32, 256)
                    .unwrap()
                    .1,
                page
            );
            for end in 0..raw.len() {
                assert!(decode_streaming_page_blob(&raw[..end], fb.len() as u32, 256).is_none());
            }
        }
    }

    #[test]
    fn reject_malformed_ranges_and_unbounded_decode_before_allocation() {
        let mut bytes = page();
        let fixup = FixupChunk::default().to_bytes();
        let f = fixup.len() as u32;
        let src = [fixup.as_slice(), &bytes].concat();
        for (fb, n) in [
            (f, 0),
            (f, u32::MAX),
            (f, STREAMING_PAGE_BYTES as u32 + 1),
            (u32::MAX, 256),
            (f, 128),
        ] {
            assert!(decode_streaming_page_blob(&src, fb, n).is_none());
        }
        for (word, value) in [
            (0, MAX_CLUSTERS_PER_PAGE + 1),
            (4, 176),
            (5, 257),
            (5, 159),
            (6, 179),
            (8, 4),
        ] {
            bytes = page();
            bytes[word * 4..word * 4 + 4].copy_from_slice(&value.to_le_bytes());
            let mut raw = fixup.clone();
            raw.extend(block::compress(&bytes[..252]));
            assert!(decode_streaming_page_blob(&raw, f, 256).is_none());
        }
    }
}
