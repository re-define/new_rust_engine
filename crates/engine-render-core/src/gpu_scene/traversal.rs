//! Dispatch order and buffer ownership shared by camera and light traversal.
use crate::cluster_args::{self, BVH_LEVELS, BVH_MAIN, BVH_RECOVERY};
use anyhow::{Result, ensure};

#[derive(Clone, Copy)]
pub enum BvhPass {
    Main,
    Recovery,
    Shadow,
}

#[derive(Clone, Copy)]
pub struct BvhLevel<T> {
    pub name: &'static str,
    pub input: T,
    pub output: Option<T>,
    pub in_word: u32,
    pub out_word: u32,
}

// The RHI profiler keeps static labels. Never allocate pass names per frame.
macro_rules! labels {
    ($prefix:literal) => {
        [
            concat!($prefix, "0"),
            concat!($prefix, "1"),
            concat!($prefix, "2"),
            concat!($prefix, "3"),
            concat!($prefix, "4"),
            concat!($prefix, "5"),
            concat!($prefix, "6"),
            concat!($prefix, "7"),
        ]
    };
}

impl BvhPass {
    /// The main and shadow seeds write `queues[0]`. Recovery starts from `deferred`
    /// and can immediately reuse `queues[0]`. No level writes past the last one.
    pub fn levels<T: Copy>(
        self,
        queues: [T; 2],
        deferred: Option<T>,
        depth: u32,
    ) -> Result<impl Iterator<Item = BvhLevel<T>>> {
        let depth = depth as usize;
        ensure!(
            (1..=BVH_LEVELS).contains(&depth),
            "unsupported scene BVH depth {depth}"
        );
        if matches!(self, Self::Recovery) {
            ensure!(
                deferred.is_some(),
                "Recovery BVH pass requires deferred queue"
            );
        }
        let names: [&'static str; BVH_LEVELS] = match self {
            Self::Main => labels!("ClusterBvhLevel"),
            Self::Recovery => labels!("ClusterBvhRecover"),
            Self::Shadow => labels!("ShadowBvhLevel"),
        };
        let word = move |i: usize| match self {
            Self::Main => BVH_MAIN[i],
            Self::Recovery => BVH_RECOVERY[i],
            Self::Shadow => cluster_args::DAG_SHADOW_NODES + i as u32 * 4,
        };
        let input = move |i: usize| -> T {
            match self {
                Self::Recovery if i == 0 => deferred.unwrap(),
                Self::Recovery => queues[(i - 1) % 2],
                _ => queues[i % 2],
            }
        };
        Ok((0..depth).map(move |i| {
            let next = (i + 1 < depth).then_some(i + 1);
            BvhLevel {
                name: names[i],
                input: input(i),
                output: next.map(input),
                in_word: word(i),
                out_word: next.map_or(u32::MAX, word),
            }
        }))
    }
}

#[cfg(test)]
mod tests;
