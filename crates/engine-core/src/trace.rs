//! One bounded trace session per runtime. Frame identity travels with work,
//! never through a process-wide "current frame" or thread-local frame.
use std::{
    borrow::Cow,
    cell::RefCell,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

mod export;
pub use export::TraceSummary;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
const MAX_LANES: usize = 256;
thread_local! {
    // The session owns the lane. Long-lived workers never keep a capture alive.
    static CACHE: RefCell<(u64, Weak<Lane>)> = const { RefCell::new((0, Weak::new())) };
}

#[derive(Clone, Default)]
pub struct Trace(Option<Arc<Session>>);

impl std::fmt::Debug for Trace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Trace")
            .field(&self.0.as_ref().map(|s| s.id))
            .finish()
    }
}

struct Session {
    id: u64,
    start: Instant,
    first: u64,
    stride: u64,
    limit: usize,
    lanes: Mutex<Vec<Arc<Lane>>>,
    dropped: AtomicU64,
}
struct Lane {
    name: String,
    events: Mutex<Vec<Event>>,
}
struct Event {
    frame: u64,
    step: Option<u64>,
    request: Option<u64>,
    category: &'static str,
    name: Cow<'static, str>,
    start: u64,
    duration: Option<u64>,
    fields: Box<[(&'static str, u64)]>,
    gpu: bool,
    calibrated: bool,
}
#[derive(Clone, Copy)]
pub struct TraceFrame<'a> {
    session: Option<&'a Session>,
    frame: u64,
    step: Option<u64>,
    request: Option<u64>,
}

impl Trace {
    /// The first eligible frame and then every `stride` frames. Zero disables capture.
    pub fn capture(first: u64, stride: u32, events_per_lane: usize) -> Self {
        if stride == 0 || events_per_lane == 0 {
            return Self::default();
        }
        Self(Some(Arc::new(Session {
            id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            start: Instant::now(),
            first,
            stride: u64::from(stride),
            limit: events_per_lane,
            lanes: Mutex::default(),
            dropped: AtomicU64::new(0),
        })))
    }
    /// Scene startup happens once, before numbered simulation frames. Keep it
    /// separate from warmup and the stride filter so short runs also show it.
    pub fn startup(&self) -> TraceFrame<'_> {
        TraceFrame {
            session: self.0.as_deref(),
            frame: 0,
            step: None,
            request: None,
        }
    }

    /// Current monotonic elapsed nanoseconds on this trace's host clock, if active.
    #[inline]
    pub fn elapsed_ns(&self) -> Option<u64> {
        self.0.as_deref().map(Session::now)
    }

    #[inline]
    pub fn frame(&self, frame: u64) -> TraceFrame<'_> {
        TraceFrame {
            session: self
                .0
                .as_deref()
                .filter(|s| frame >= s.first && (frame - s.first).is_multiple_of(s.stride)),
            frame,
            step: None,
            request: None,
        }
    }
}

impl Session {
    fn now(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }
    fn push(&self, event: Event) {
        let lane = CACHE.with_borrow_mut(|(id, cached)| {
            if *id == self.id
                && let Some(lane) = cached.upgrade()
            {
                return Some(lane);
            }
            let mut lanes = self.lanes.lock().unwrap();
            let thread = std::thread::current();
            // Alternating runtimes on one host thread must reuse their own lanes.
            let name = format!("{} {:?}", thread.name().unwrap_or("thread"), thread.id());
            let lane = if let Some(found) = lanes.iter().find(|lane| lane.name == name) {
                found.clone()
            } else {
                if lanes.len() >= MAX_LANES {
                    return None;
                }
                let lane = Arc::new(Lane {
                    name,
                    events: Mutex::default(),
                });
                lanes.push(lane.clone());
                lane
            };
            *id = self.id;
            *cached = Arc::downgrade(&lane);
            Some(lane)
        });
        if let Some(lane) = lane {
            let mut events = lane.events.lock().unwrap();
            if events.len() < self.limit {
                events.push(event);
                return;
            }
        }
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

impl<'a> TraceFrame<'a> {
    #[inline]
    pub fn enabled(self) -> bool {
        self.session.is_some()
    }
    pub fn step(mut self, id: u64) -> Self {
        self.step = Some(id);
        self
    }
    pub fn request(mut self, id: u64) -> Self {
        self.request = Some(id);
        self
    }
    #[inline]
    pub fn span(self, category: &'static str, name: &'static str) -> Option<Span<'a>> {
        let session = self.session?;
        Some(Span {
            session,
            frame: self.frame,
            step: self.step,
            request: self.request,
            category,
            name,
            start: session.now(),
        })
    }
    pub fn mark(
        self,
        category: &'static str,
        name: impl Into<Cow<'static, str>>,
        fields: &[(&'static str, u64)],
    ) {
        if let Some(session) = self.session {
            session.push(Event {
                frame: self.frame,
                step: self.step,
                request: self.request,
                category,
                name: name.into(),
                start: session.now(),
                duration: None,
                fields: fields.into(),
                gpu: false,
                calibrated: false,
            });
        }
    }
    fn push_gpu_pass(
        self,
        queue: &'static str,
        name: Cow<'static, str>,
        start: u64,
        duration_ns: u64,
        fields: &[(&'static str, u64)],
        calibrated: bool,
    ) {
        if let Some(session) = self.session {
            session.push(Event {
                frame: self.frame,
                step: None,
                request: None,
                category: queue,
                name,
                start,
                duration: Some(duration_ns),
                fields: fields.into(),
                gpu: true,
                calibrated,
            });
        }
    }
    /// These are offsets on a hardware queue in ONE frame. Never compare
    /// them directly to CPU time or to another queue's first timestamp.
    pub fn gpu_pass(
        self,
        queue: &'static str,
        name: Cow<'static, str>,
        offset_ns: u64,
        duration_ns: u64,
        fields: &[(&'static str, u64)],
    ) {
        self.push_gpu_pass(queue, name, offset_ns, duration_ns, fields, false);
    }
    /// Record a GPU pass whose `start_ns` has been calibrated onto the same monotonic
    /// timeline as CPU trace spans via `VK_KHR_calibrated_timestamps` / `VK_EXT_calibrated_timestamps`.
    pub fn gpu_pass_calibrated(
        self,
        queue: &'static str,
        name: Cow<'static, str>,
        start_ns: u64,
        duration_ns: u64,
        fields: &[(&'static str, u64)],
    ) {
        self.push_gpu_pass(queue, name, start_ns, duration_ns, fields, true);
    }
}

/// A span is recorded on the thread that finishes it.
pub struct Span<'a> {
    session: &'a Session,
    frame: u64,
    step: Option<u64>,
    request: Option<u64>,
    category: &'static str,
    name: &'static str,
    start: u64,
}
impl Drop for Span<'_> {
    fn drop(&mut self) {
        self.session.push(Event {
            frame: self.frame,
            step: self.step,
            request: self.request,
            category: self.category,
            name: Cow::Borrowed(self.name),
            start: self.start,
            duration: Some(self.session.now().saturating_sub(self.start)),
            fields: Box::default(),
            gpu: false,
            calibrated: false,
        });
    }
}
