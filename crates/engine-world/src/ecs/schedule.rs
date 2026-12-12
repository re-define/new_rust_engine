//! Access is derived from typed callbacks. A whole-World callback is a barrier.
use super::{
    archetype::{Column, values, values_mut},
    *,
};
use engine_jobs::WorkerPool;

type Exclusive = Box<dyn FnMut(&mut World, SystemContext, &mut Commands) + Send + Sync>;
type Kernel = Box<dyn Fn(Batch<'_>, SystemContext, &mut Commands) + Send + Sync>;
struct Batch<'a> {
    ids: &'a [EntityId],
    read: Option<&'a dyn Column>,
    write: Option<&'a mut dyn Column>,
}
#[derive(Clone, Copy)]
struct Access {
    read: Option<TypeId>,
    write: Option<TypeId>,
}
impl Access {
    fn conflicts(self, b: Self) -> bool {
        self.write.is_some() && (self.write == b.write || self.write == b.read)
            || b.write.is_some() && b.write == self.read
    }
}
struct Job<'a> {
    access: Access,
    kernel: &'a Kernel,
    batches: Vec<Batch<'a>>,
    commands: &'a mut Commands,
}
struct Typed {
    access: Access,
    kernel: Kernel,
    commands: Commands,
}
enum Stage {
    Exclusive(Exclusive),
    Wave(Vec<Typed>),
}
#[derive(Default)]
pub struct Schedule {
    stages: Vec<Stage>,
    commands: Commands,
}
impl Schedule {
    pub fn stage_count(&self) -> usize {
        self.stages.len()
    }
    pub fn add(
        &mut self,
        system: impl FnMut(&mut World, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) {
        self.stages.push(Stage::Exclusive(Box::new(system)));
    }
    fn typed(&mut self, access: Access, kernel: Kernel) {
        let system = Typed {
            access,
            kernel,
            commands: Commands::default(),
        };
        if let Some(Stage::Wave(wave)) = self.stages.last_mut()
            && wave.iter().all(|s| !s.access.conflicts(access))
        {
            wave.push(system);
        } else {
            self.stages.push(Stage::Wave(vec![system]));
        }
    }
    pub fn add_write<A: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) {
        self.typed(
            Access {
                read: None,
                write: Some(TypeId::of::<A>()),
            },
            Box::new(move |b, ctx, cmd| {
                for (&id, a) in b.ids.iter().zip(values_mut(b.write.unwrap())) {
                    f(id, a, ctx, cmd);
                }
            }),
        );
    }
    pub fn add_read<B: Component>(
        &mut self,
        f: impl Fn(EntityId, &B, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) {
        self.typed(
            Access {
                read: Some(TypeId::of::<B>()),
                write: None,
            },
            Box::new(move |b, ctx, cmd| {
                for (&id, v) in b.ids.iter().zip(values(b.read.unwrap())) {
                    f(id, v, ctx, cmd);
                }
            }),
        );
    }
    pub fn add_with<A: Component, B: Component>(
        &mut self,
        f: impl Fn(EntityId, &mut A, &B, SystemContext, &mut Commands) + Send + Sync + 'static,
    ) {
        assert_ne!(TypeId::of::<A>(), TypeId::of::<B>());
        self.typed(
            Access {
                read: Some(TypeId::of::<B>()),
                write: Some(TypeId::of::<A>()),
            },
            Box::new(move |b, ctx, cmd| {
                for ((&id, a), v) in b
                    .ids
                    .iter()
                    .zip(values_mut(b.write.unwrap()))
                    .zip(values(b.read.unwrap()))
                {
                    f(id, a, v, ctx, cmd);
                }
            }),
        );
    }
    pub fn run(&mut self, w: &mut World, ctx: SystemContext) -> anyhow::Result<()> {
        self.execute(w, ctx, None)
    }
    pub fn run_parallel(
        &mut self,
        w: &mut World,
        ctx: SystemContext,
        pool: &WorkerPool,
    ) -> anyhow::Result<()> {
        self.execute(w, ctx, Some(pool))
    }
    fn execute(
        &mut self,
        w: &mut World,
        ctx: SystemContext,
        pool: Option<&WorkerPool>,
    ) -> anyhow::Result<()> {
        for stage in &mut self.stages {
            let wave = match stage {
                Stage::Exclusive(f) => {
                    f(w, ctx, &mut self.commands);
                    continue;
                }
                Stage::Wave(wave) => wave,
            };
            let mut jobs: Vec<_> = wave
                .iter_mut()
                .map(|s| Job {
                    access: s.access,
                    kernel: &s.kernel,
                    commands: &mut s.commands,
                    batches: vec![],
                })
                .collect();
            let mut matching = vec![false; jobs.len()];
            for table in &mut w.components.tables {
                if table.ids.is_empty() {
                    continue;
                }
                for (job, hit) in jobs.iter_mut().zip(&mut matching) {
                    *hit = [job.access.write, job.access.read]
                        .into_iter()
                        .flatten()
                        .all(|k| table.cols.contains_key(&k));
                    if *hit {
                        job.batches.push(Batch {
                            ids: &table.ids,
                            read: None,
                            write: None,
                        });
                    }
                }
                // Each column has a unique writer or any number of readers.
                for (&ty, col) in &mut table.cols {
                    if let Some(i) = jobs.iter().position(|j| j.access.write == Some(ty)) {
                        if matching[i] {
                            jobs[i].batches.last_mut().unwrap().write = Some(col.as_mut());
                        }
                    } else {
                        for (job, &hit) in jobs.iter_mut().zip(&matching) {
                            if hit && job.access.read == Some(ty) {
                                job.batches.last_mut().unwrap().read = Some(&**col);
                            }
                        }
                    }
                }
            }
            let run = |slice: &mut [Job<'_>]| {
                for job in slice {
                    for batch in job.batches.drain(..) {
                        (job.kernel)(batch, ctx, job.commands);
                    }
                }
                0
            };
            if let Some(pool) = pool
                && jobs.iter().filter(|j| !j.batches.is_empty()).count() > 1
            {
                pool.count_chunks_mut(&mut jobs, 1, run);
            } else {
                run(&mut jobs);
            }
            for job in jobs {
                self.commands.0.append(&mut job.commands.0);
            }
        }
        self.commands.apply(w)
    }
}
