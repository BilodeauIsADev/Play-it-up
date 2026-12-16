//! Load-on-demand cache for things the UI shows (artwork, EPG). Slint asks
//! through a pure callback that also reads an "epoch" property; when results
//! land we bump the epoch, so only bindings that still exist (visible items)
//! ask again. Work runs newest-first on a few threads.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

const QUEUE_CAP: usize = 400;
/// A failed load (network hiccup, overloaded host) is retried after this long.
const RETRY_AFTER: Duration = Duration::from_secs(120);

struct Jobs<I> {
    q: Mutex<VecDeque<(String, I)>>,
    cv: Condvar,
}

struct St<T> {
    cache: HashMap<String, (T, u64)>,
    pending: HashSet<String>,
    failed: HashMap<String, Instant>,
    tick: u64,
}

pub struct Lazy<T, I, R> {
    st: RefCell<St<T>>,
    jobs: Arc<Jobs<I>>,
    rx: mpsc::Receiver<(String, Option<R>)>,
    convert: Box<dyn Fn(R) -> T>,
    on_ready: Box<dyn Fn()>,
    timer: slint::Timer,
    cap: usize,
    me: Weak<Self>,
}

impl<T: Clone + Default + 'static, I: Send + 'static, R: Send + 'static> Lazy<T, I, R> {
    /// `fetch` runs on worker threads; `None` (failure) caches `T::default()` so
    /// it isn't retried every frame, only after RETRY_AFTER. `on_ready` should bump the epoch.
    pub fn new(
        threads: usize,
        cap: usize,
        fetch: impl Fn(I) -> Option<R> + Send + Sync + 'static,
        convert: impl Fn(R) -> T + 'static,
        on_ready: impl Fn() + 'static,
    ) -> Rc<Self> {
        let jobs = Arc::new(Jobs { q: Mutex::default(), cv: Condvar::new() });
        let (tx, rx) = mpsc::channel();
        let fetch = Arc::new(fetch);
        for i in 0..threads {
            let (jobs, tx, fetch) = (jobs.clone(), tx.clone(), fetch.clone());
            std::thread::Builder::new()
                .name(format!("lazy-{i}"))
                .spawn(move || {
                    loop {
                        let (key, input) = {
                            let mut q = jobs.q.lock().unwrap();
                            loop {
                                // Newest first: whatever was scrolled to last is on screen now.
                                if let Some(job) = q.pop_back() {
                                    break job;
                                }
                                q = jobs.cv.wait(q).unwrap();
                            }
                        };
                        if tx.send((key, fetch(input))).is_err() {
                            return;
                        }
                    }
                })
                .expect("spawn loader thread");
        }
        Rc::new_cyclic(|me| Lazy {
            st: RefCell::new(St { cache: HashMap::new(), pending: HashSet::new(), failed: HashMap::new(), tick: 0 }),
            jobs,
            rx,
            convert: Box::new(convert),
            on_ready: Box::new(on_ready),
            timer: slint::Timer::default(),
            cap,
            me: me.clone(),
        })
    }

    /// The cached value, or `None` after queueing `input()` for loading.
    pub fn get(&self, key: &str, input: impl FnOnce() -> Option<I>) -> Option<T> {
        let mut st = self.st.borrow_mut();
        st.tick += 1;
        let tick = st.tick;
        if st.failed.get(key).is_some_and(|at| at.elapsed() > RETRY_AFTER) {
            st.failed.remove(key);
            st.cache.remove(key);
        }
        if let Some((v, used)) = st.cache.get_mut(key) {
            *used = tick;
            return Some(v.clone());
        }
        if st.pending.contains(key) {
            return None;
        }
        let Some(input) = input() else { return Some(T::default()) };
        st.pending.insert(key.to_string());
        let mut q = self.jobs.q.lock().unwrap();
        q.push_back((key.to_string(), input));
        if q.len() > QUEUE_CAP {
            // The oldest requests are for rows long scrolled past; they re-ask if shown again.
            if let Some((old, _)) = q.pop_front() {
                st.pending.remove(&old);
            }
        }
        self.jobs.cv.notify_one();
        drop(q);
        if !self.timer.running() {
            let me = self.me.clone();
            self.timer.start(slint::TimerMode::Repeated, Duration::from_millis(60), move || {
                if let Some(me) = me.upgrade() {
                    me.drain();
                }
            });
        }
        None
    }

    /// Forget everything (e.g. EPG gone stale); visible items re-ask on the next epoch.
    pub fn clear(&self) {
        let mut st = self.st.borrow_mut();
        st.cache.clear();
        st.pending.clear();
        st.failed.clear();
        self.jobs.q.lock().unwrap().clear();
    }

    fn drain(&self) {
        let mut got = false;
        {
            let mut st = self.st.borrow_mut();
            while let Ok((key, r)) = self.rx.try_recv() {
                // Results for keys cleared meanwhile are stale; drop them.
                if st.pending.remove(&key) {
                    if r.is_none() {
                        st.failed.insert(key.clone(), Instant::now());
                    }
                    let v = r.map(&self.convert).unwrap_or_default();
                    let tick = st.tick;
                    st.cache.insert(key, (v, tick));
                    got = true;
                }
            }
            if st.cache.len() > self.cap {
                let mut by_age: Vec<(u64, String)> = st.cache.iter().map(|(k, (_, t))| (*t, k.clone())).collect();
                by_age.sort_unstable();
                let drop_n = st.cache.len() - self.cap * 4 / 5;
                for (_, k) in by_age.into_iter().take(drop_n) {
                    st.cache.remove(&k);
                    st.failed.remove(&k);
                }
            }
            if st.pending.is_empty() {
                self.timer.stop();
            }
        }
        if got {
            (self.on_ready)();
        }
    }
}
