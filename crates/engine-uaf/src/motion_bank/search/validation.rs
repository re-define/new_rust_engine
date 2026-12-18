//! Reject malformed serialized search data at import, before publishing a bank.
//! Bounds must conservatively contain both child volumes and projected samples.
use super::{Feature24, PcaKdTree, Point6, STACK_DEPTH};
use anyhow::{Context, Result, ensure};

impl PcaKdTree {
    pub(crate) fn validate(&self, features: &[Feature24]) -> Result<()> {
        ensure!(
            !self.nodes.is_empty() && !self.order.is_empty(),
            "empty search index"
        );
        ensure!(
            self.mean
                .iter()
                .chain(&self.gain)
                .chain(self.axes.iter().flatten())
                .all(|x| x.is_finite()),
            "non-finite PCA coefficients"
        );
        // PCA cannot increase distance in the normalized feature space. An
        // invalid projection could otherwise prune the true nearest neighbor.
        for (i, a) in self.axes.iter().enumerate() {
            for (j, b) in self.axes[..=i].iter().enumerate() {
                let dot = a.iter().zip(b).map(|(&x, &y)| x * y).sum::<f32>();
                ensure!(
                    (dot - f32::from(i == j)).abs() < 1e-3,
                    "non-orthonormal PCA axes"
                );
            }
        }
        let mut seen = vec![false; self.nodes.len()];
        let mut entries = vec![false; self.order.len()];
        let mut samples = vec![false; features.len()];
        let mut pending = vec![(0, 1)];
        while let Some((index, depth)) = pending.pop() {
            ensure!(depth <= STACK_DEPTH, "search tree exceeds the query stack");
            ensure!(
                !std::mem::replace(&mut seen[index], true),
                "cycle or shared search node {index}"
            );
            let node = &self.nodes[index];
            ensure!(
                (0..6).all(|i| node.low[i].is_finite()
                    && node.high[i].is_finite()
                    && node.low[i] <= node.high[i]),
                "invalid bounds at node {index}"
            );
            let contains = |point: &Point6| {
                (0..6).all(|i| {
                    point[i].is_finite()
                        && node.low[i] - 1e-4 <= point[i]
                        && point[i] <= node.high[i] + 1e-4
                })
            };
            if node.count == 0 {
                let right = node.first.checked_add(1).context("child index overflow")?;
                ensure!(right < self.nodes.len(), "bad child of node {index}");
                for child in [node.first, right] {
                    let c = &self.nodes[child];
                    ensure!(
                        contains(&c.low) && contains(&c.high),
                        "child outside parent bounds at {child}"
                    );
                    pending.push((child, depth + 1));
                }
            } else {
                let end = node
                    .first
                    .checked_add(node.count)
                    .context("leaf range overflow")?;
                ensure!(end <= self.order.len(), "bad leaf span at {index}");
                for (entry, &sample) in entries[node.first..end]
                    .iter_mut()
                    .zip(&self.order[node.first..end])
                {
                    ensure!(
                        !std::mem::replace(entry, true),
                        "overlapping leaves at {index}"
                    );
                    let f = features.get(sample).context("search sample outside bank")?;
                    ensure!(
                        !std::mem::replace(&mut samples[sample], true),
                        "duplicate indexed sample {sample}"
                    );
                    ensure!(
                        contains(&self.project(f)),
                        "sample {sample} outside leaf bounds"
                    );
                }
            }
        }
        ensure!(
            seen.iter().all(|x| *x) && entries.iter().all(|x| *x),
            "unreachable search data"
        );
        Ok(())
    }
}
