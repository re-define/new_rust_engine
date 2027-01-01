//! Execute independent actors in graph/rig batches without moving the host's
//! pose jobs. Publish in input order, then solve only the elected leaders.
use super::{JointPlan, PoseJob, PoseWorker, WORKER};
use crate::{AbstractSkeletonSetBinding, MotionBank};
use engine_assets::SkeletonAsset;
use engine_jobs::{JobPriority, WorkerPool};
use std::{cell::Cell, collections::HashMap, sync::Arc};

const INLINE: usize = 4;
// Bound the worker's index queue and the distance between touches of the
// same actor, independently of how much work a pool task receives.
const WINDOW: usize = 128;

// A bank owns a graph. These identities are valid only during this dispatch,
// never ordered by address and never substituted for validating a live job.
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct Group {
    bank: *const MotionBank,
    rig: *const SkeletonAsset,
    plan: Option<*const JointPlan>,
}

impl Group {
    fn new(job: &PoseJob<'_>, plan: Option<&Arc<JointPlan>>) -> Self {
        Self {
            bank: job.ctx.bank,
            rig: job.skeleton,
            plan: plan.map(Arc::as_ptr),
        }
    }
}

/// FIFO chains of indices for additional groups, in first-seen order. The
/// common case of a single group uses no queue, sorting or allocation.
#[derive(Default)]
pub(super) struct Pending {
    second: Option<(Group, usize)>,
    heads: Vec<usize>,
    tails: HashMap<Group, usize>,
    links: Vec<(usize, usize)>,
}

impl Pending {
    fn defer(&mut self, key: Group, index: usize) {
        let next = self.links.len();
        // The common alternating pair needs no hashing.
        let previous = match &mut self.second {
            None => {
                self.second = Some((key, next));
                None
            }
            Some((other, last)) if key == *other => Some(std::mem::replace(last, next)),
            Some(_) => self.tails.insert(key, next),
        };
        if let Some(last) = previous {
            self.links[last].1 = next;
        } else {
            self.heads.push(next);
        }
        self.links.push((index, usize::MAX));
    }

    fn reset(&mut self) {
        self.second = None;
        self.tails.clear();
        self.heads.clear();
        self.links.clear();
    }
}

impl PoseWorker {
    fn batch(
        &mut self,
        jobs: &mut [PoseJob<'_>],
        mut indices: impl ExactSizeIterator<Item = usize>,
        run: impl Fn(&mut Self, &mut PoseJob<'_>) -> usize,
    ) -> usize {
        if indices.len() <= INLINE {
            return indices.map(|i| run(self, &mut jobs[i])).sum();
        }
        let mut count = 0;
        while let Some(start) = indices.next() {
            self.pending.reset();
            let job = &mut jobs[start];
            let first = Group::new(job, job.requested_plan());
            count += run(self, job);
            for index in indices.by_ref().take(WINDOW - 1) {
                let job = &mut jobs[index];
                let key = Group::new(job, job.requested_plan());
                if key == first {
                    count += run(self, job);
                } else {
                    self.pending.defer(key, index);
                }
            }
            for group in 0..self.pending.heads.len() {
                let mut link = self.pending.heads[group];
                while link != usize::MAX {
                    let (index, next) = self.pending.links[link];
                    count += run(self, &mut jobs[index]);
                    link = next;
                }
            }
        }
        count
    }
}

fn grain(pool: &WorkerPool, len: usize) -> usize {
    len.div_ceil(pool.total_slots() * 2).max(INLINE)
}

fn dispatch(
    pool: &WorkerPool,
    jobs: &mut [PoseJob<'_>],
    run: impl Fn(&mut PoseWorker, &mut PoseJob<'_>) -> usize + Sync,
) -> usize {
    if jobs.is_empty() {
        return 0;
    }
    let process = |chunk: &mut [PoseJob<'_>]| {
        let indices = 0..chunk.len();
        WORKER.with_borrow_mut(|worker| worker.batch(chunk, indices, &run))
    };
    if jobs.len() <= INLINE {
        return process(jobs);
    }
    pool.count_chunks_mut_with_priority(JobPriority::Normal, jobs, grain(pool, jobs.len()), process)
}

/// Run disjoint pose jobs with reusable scratch per worker. Returns graph
/// evaluations, excluding fixed-step work completed by the movement pass.
pub fn evaluate_pose_jobs(pool: &WorkerPool, jobs: &mut [PoseJob<'_>]) -> usize {
    dispatch(pool, jobs, PoseWorker::run)
}

type PhaseKey = (
    Group,
    *const AbstractSkeletonSetBinding,
    (usize, usize),
    bool,
);

#[derive(Default)]
struct Crowd {
    leaders: HashMap<PhaseKey, usize>,
    solves: Vec<usize>,
    aliases: Vec<(usize, usize)>,
}

thread_local! {
    // Take the dispatch scratch out before callbacks. A nested dispatch
    // cannot borrow or overwrite the outer call's leader decisions.
    static CROWD: Cell<Option<Crowd>> = const { Cell::new(None) };
}

impl Crowd {
    fn leader(&mut self, job: &PoseJob<'_>, index: usize) -> Option<usize> {
        let phase = job.shared_phase()?;
        let key = (
            Group::new(job, job.instance.cadence.plan.as_ref()),
            Arc::as_ptr(&job.binding.set_binding),
            phase,
            job.instance.mirrored,
        );
        let first = *self.leaders.entry(key).or_insert(index);
        (first != index).then_some(first)
    }

    fn recycle(mut self, count: usize) {
        let limit = count.saturating_mul(4).max(256);
        if self
            .solves
            .capacity()
            .max(self.aliases.capacity())
            .max(self.leaders.capacity())
            <= limit
        {
            self.leaders.clear();
            self.solves.clear();
            self.aliases.clear();
            CROWD.set(Some(self));
        }
    }
}

impl PoseJob<'_> {
    /// Each actor advances independently. Publish previous displays in input
    /// order with the earlier leader (if any), before changing any palette.
    pub fn evaluate_crowd(
        pool: &WorkerPool,
        jobs: &mut [Self],
        mut publish: impl FnMut(usize, &Self, Option<usize>),
    ) -> usize {
        if jobs.len() < 2 {
            // A scene change can remove the entire crowd in one frame.
            CROWD.set(None);
            if let Some(job) = jobs.first() {
                publish(0, job, None);
            }
            return evaluate_pose_jobs(pool, jobs);
        }
        let evaluations = dispatch(pool, jobs, PoseWorker::advance);
        let mut crowd = CROWD.take().unwrap_or_default();
        for (index, job) in jobs.iter().enumerate() {
            let leader = crowd.leader(job, index);
            publish(index, job, leader);
            if let Some(first) = leader {
                crowd.aliases.push((index, first));
            } else {
                crowd.solves.push(index);
            }
        }
        solve_leaders(pool, jobs, &crowd.solves);
        for &(index, first) in &crowd.aliases {
            let (prior, tail) = jobs.split_at_mut(index);
            let source = &*prior[first].instance;
            let dst = &mut *tail[0].instance;
            // A pause, a new socket or a leader despawn can precede the next
            // solve. Never replace the follower's own local pose endpoints.
            dst.palette.clone_from(&source.palette);
            dst.solved_joints = 0;
            dst.contacts = Default::default();
        }
        crowd.recycle(jobs.len());
        evaluations
    }
}

fn solve(worker: &mut PoseWorker, job: &mut PoseJob<'_>) -> usize {
    worker.solve(job);
    0
}

/// Split the original slice at increasing leader indices. Even a sparse
/// selection gets balanced work without sending a job per actor to the pool.
fn solve_leaders(pool: &WorkerPool, jobs: &mut [PoseJob<'_>], leaders: &[usize]) {
    if leaders.len() == jobs.len() {
        dispatch(pool, jobs, solve);
    } else if leaders.len() <= INLINE {
        WORKER.with_borrow_mut(|worker| {
            for &i in leaders {
                worker.solve(&mut jobs[i]);
            }
        });
    } else {
        let mut rest = jobs;
        let mut base = 0;
        let mut groups = leaders.chunks(grain(pool, leaders.len()));
        pool.scope(|scope| {
            scope.spawn_n_with_priority(JobPriority::Normal, groups.len(), |_| {
                let indices = groups.next().expect("one task per group");
                let start = base;
                base = indices[indices.len() - 1] + 1;
                let (chunk, tail) = std::mem::take(&mut rest).split_at_mut(base - start);
                rest = tail;
                move |_| {
                    WORKER.with_borrow_mut(|worker| {
                        worker.batch(chunk, indices.iter().map(|&i| i - start), solve);
                    });
                }
            });
        });
    }
}

#[cfg(test)]
mod tests;
