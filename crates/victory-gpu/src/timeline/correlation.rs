//! Only explicit frame tokens, lexical calls and handoffs establish ownership.
use super::record;
use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct Context {
    pub logical: u64,
    pub present: u64,
    pub request: u64,
}

thread_local! {
    static CURRENT: Cell<Option<(u64, Context)>> = const { Cell::new(None) };
}

pub fn active() -> bool { record::on() }
pub fn current() -> Context {
    if active() { scoped(record::window()) } else { Context::default() }
}

pub(super) fn scoped(window: u64) -> Context {
    CURRENT.get().filter(|(epoch, _)| *epoch == window).map_or_else(Context::default, |(_, context)| context)
}
pub fn id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    if active() { NEXT.fetch_add(1, Ordering::Relaxed) } else { 0 }
}

pub struct Scope {
    installed: bool,
    previous: Option<(u64, Context)>,
    _thread_local: PhantomData<Rc<()>>,
}

impl Context {
    pub fn enter(self) -> Scope {
        let installed = active();
        let previous = if installed { CURRENT.replace(Some((record::window(), self))) } else { None };
        Scope { installed, previous, _thread_local: PhantomData }
    }
    pub(crate) fn common(self, rhs: Self) -> Self {
        let shared = |a, b| if a == b { a } else { 0 };
        Self {
            logical: shared(self.logical, rhs.logical),
            present: shared(self.present, rhs.present),
            request: shared(self.request, rhs.request),
        }
    }
    pub fn request() -> Self {
        Self { request: id(), ..current() }
    }
    pub(crate) fn token(token: u64) -> Self {
        Self { logical: if token <= crate::frame::current() { token } else { 0 }, ..Self::default() }
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        if self.installed { CURRENT.set(self.previous); }
    }
}
pub fn mark(name: &'static str, a: u64, b: u64) {
    if active() {
        let t = record::ticks();
        record::put(record::Kind::Point, name, (t, t), a, b);
    }
}

/// Begin/end share a unique operation ID. MAX denotes an unspecified outcome.
pub struct Interval {
    end: &'static str,
    id: u64,
    result: u64,
    window: u64,
}
impl Interval {
    pub fn begin(begin: &'static str, end: &'static str, detail: u64) -> Self {
        let mut id = id();
        let window = if id == 0 { 0 } else { record::window() };
        if id != 0 && !record::point_in(window, begin, record::ticks(), id, detail) {
            id = 0;
        }
        Self { end, id, result: u64::MAX, window }
    }
    pub fn finish(mut self, result: u64) { self.result = result; }
}
impl Drop for Interval {
    fn drop(&mut self) {
        if self.id != 0 && active() {
            record::point_in(self.window, self.end, record::ticks(), self.id, self.result);
        }
    }
}
