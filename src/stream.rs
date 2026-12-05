//! Streams blocks' fills and lines in as the view needs them and drops the
//! least recently drawn ones when over a memory budget, so a large chart
//! never has to fit in memory at once.
//!
//! Each frame that draws the chart passes the blocks it is missing
//! (`want`); worker threads build the most wanted one not yet started, and
//! the main thread uploads finished ones (`receive`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

use crate::render::{GpuBlock, Renderer};
use crate::scene::{BlockGeo, Portrayal, Scene, TileSource};

type Id = (usize, usize);
pub type Waker = Arc<dyn Fn() + Send + Sync>;

struct Queue {
    /// Most wanted first; replaced each time the chart is drawn.
    want: Vec<Id>,
    busy: HashSet<Id>,
}

impl Queue {
    /// Replaces the wanted list with `ids` (in their order), leaving out
    /// blocks already resident.
    fn set_want(&mut self, ids: &[Id], resident: impl Fn(&Id) -> bool) {
        self.want.clear();
        self.want.extend(ids.iter().filter(|id| !resident(id)));
    }

    /// Takes the most wanted block no worker is building yet and marks it
    /// busy.
    fn take_next(&mut self) -> Option<Id> {
        let busy = &self.busy;
        let i = self.want.iter().position(|id| !busy.contains(id))?;
        let id = self.want.remove(i);
        self.busy.insert(id);
        Some(id)
    }
}

/// The blocks to drop, in order, to get `bytes` within `budget`: least
/// recently drawn first, never one drawn in frame `frame` (the latest).
/// `resident` gives each block's id, the frame it was last drawn in and its
/// size.
fn victims(resident: impl Iterator<Item = (Id, u64, usize)>, frame: u64, mut bytes: usize, budget: usize) -> Vec<Id> {
    let mut out = Vec::new();
    if bytes <= budget {
        return out;
    }
    let mut old: Vec<(u64, Id, usize)> = resident.filter(|r| r.1 < frame).map(|(id, f, b)| (f, id, b)).collect();
    old.sort();
    for (_, id, b) in old {
        if bytes <= budget {
            break;
        }
        bytes -= b;
        out.push(id);
    }
    out
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    stop: AtomicBool,
}

pub struct Streamer {
    shared: Arc<Shared>,
    done: Receiver<(Id, BlockGeo)>,
    resident: HashMap<Id, (GpuBlock, u64)>,
    frame: u64,
    bytes: usize,
    budget: usize,
}

/// GPU memory for streamed blocks before old ones are dropped.
pub fn default_budget() -> usize {
    if cfg!(target_os = "ios") { 384 << 20 } else { 1536 << 20 }
}

impl Streamer {
    pub fn new(source: Arc<TileSource>, portrayal: Arc<Portrayal>, waker: Option<Waker>, budget: usize) -> Streamer {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue { want: Vec::new(), busy: HashSet::new() }),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let (tx, done) = channel();
        // Each block is built in parallel over its tiles already; two at a
        // time keeps the cores busy between blocks.
        for _ in 0..2 {
            let (shared, source, portrayal, tx, waker) = (shared.clone(), source.clone(), portrayal.clone(), tx.clone(), waker.clone());
            std::thread::spawn(move || worker(&shared, &source, &portrayal, &tx, waker.as_deref()));
        }
        Streamer { shared, done, resident: HashMap::new(), frame: 0, bytes: 0, budget }
    }

    /// The blocks a frame is missing, most wanted first.
    pub fn want(&self, ids: &[Id]) {
        let mut q = self.shared.queue.lock().unwrap();
        q.set_want(ids, |id| self.resident.contains_key(id));
        drop(q);
        self.shared.wake.notify_all();
    }

    /// Marks blocks as drawn this frame (kept over others when evicting).
    pub fn touch(&mut self, ids: &[Id]) {
        self.frame += 1;
        for id in ids {
            if let Some(r) = self.resident.get_mut(id) {
                r.1 = self.frame;
            }
        }
    }

    /// Uploads the blocks built since last time. True if any arrived.
    pub fn receive(&mut self, scene: &mut Scene, r: &mut Renderer) -> bool {
        let mut any = false;
        while let Ok((id, geo)) = self.done.try_recv() {
            self.shared.queue.lock().unwrap().busy.remove(&id);
            self.add(scene, r, id, &geo);
            any = true;
        }
        if any {
            self.evict(scene, r);
        }
        any
    }

    /// Builds and uploads `ids` now, on this thread (headless screenshots).
    pub fn load_now(&mut self, scene: &mut Scene, r: &mut Renderer, portrayal: &Portrayal, ids: &[Id]) {
        let source = scene.source.clone();
        for &id in ids {
            if !self.resident.contains_key(&id) {
                let geo = source.build_block(portrayal.view(), id.0, id.1);
                self.add(scene, r, id, &geo);
            }
        }
    }

    fn add(&mut self, scene: &mut Scene, r: &mut Renderer, id: Id, geo: &BlockGeo) {
        if self.resident.contains_key(&id) {
            return;
        }
        let g = r.upload_block(geo);
        let b = &mut scene.levels[id.0].blocks[id.1];
        b.fills = g.fills.clone();
        b.pat_fills = g.pat_fills.clone();
        b.pat_lines = g.pat_lines.clone();
        b.lines = g.lines.clone();
        b.resident = true;
        self.bytes += g.bytes;
        self.resident.insert(id, (g, self.frame));
    }

    /// Drops the least recently drawn blocks while over budget; never ones
    /// drawn in the latest frame.
    fn evict(&mut self, scene: &mut Scene, r: &mut Renderer) {
        let drop = victims(self.resident.iter().map(|(k, v)| (*k, v.1, v.0.bytes)), self.frame, self.bytes, self.budget);
        for id in drop {
            let (g, _) = self.resident.remove(&id).unwrap();
            r.free_block(&g);
            self.bytes -= g.bytes;
            let b = &mut scene.levels[id.0].blocks[id.1];
            b.fills.clear();
            b.pat_fills.clear();
            b.pat_lines.clear();
            b.lines.clear();
            b.resident = false;
        }
    }

    /// Blocks on the GPU and their size in bytes.
    pub fn stats(&self) -> (usize, usize) {
        (self.resident.len(), self.bytes)
    }
}

impl Drop for Streamer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }
}

fn worker(
    shared: &Shared,
    source: &TileSource,
    portrayal: &Portrayal,
    tx: &Sender<(Id, BlockGeo)>,
    waker: Option<&(dyn Fn() + Send + Sync)>,
) {
    loop {
        let id = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(id) = q.take_next() {
                    break id;
                }
                q = shared.wake.wait(q).unwrap();
            }
        };
        let geo = source.build_block(portrayal.view(), id.0, id.1);
        if tx.send((id, geo)).is_err() {
            return;
        }
        if let Some(w) = waker {
            w();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(want: &[Id]) -> Queue {
        Queue { want: want.to_vec(), busy: HashSet::new() }
    }

    #[test]
    fn set_want_keeps_caller_order_and_skips_resident() {
        // The frame plan lists blocks most wanted first (in view, then
        // nearby); the queue must not reorder them.
        let mut q = queue(&[(9, 9)]);
        let resident: HashSet<Id> = [(0, 2)].into();
        q.set_want(&[(0, 3), (0, 2), (1, 0), (0, 1)], |id| resident.contains(id));
        assert_eq!(q.want, vec![(0, 3), (1, 0), (0, 1)]);
    }

    #[test]
    fn set_want_replaces_previous_list() {
        let mut q = queue(&[(5, 5), (6, 6)]);
        q.set_want(&[], |_| false);
        assert!(q.want.is_empty());
    }

    #[test]
    fn take_next_hands_out_most_wanted_first() {
        let mut q = queue(&[(0, 1), (0, 2), (0, 3)]);
        assert_eq!(q.take_next(), Some((0, 1)));
        assert_eq!(q.take_next(), Some((0, 2)));
        assert_eq!(q.want, vec![(0, 3)]);
        assert!(q.busy.contains(&(0, 1)) && q.busy.contains(&(0, 2)));
    }

    #[test]
    fn take_next_skips_blocks_already_being_built() {
        // A block a worker is building stays wanted by later frames until it
        // arrives; a second worker must not build it again.
        let mut q = queue(&[(0, 1), (0, 2)]);
        q.busy.insert((0, 1));
        assert_eq!(q.take_next(), Some((0, 2)));
        assert_eq!(q.want, vec![(0, 1)]);
        assert_eq!(q.take_next(), None);
    }

    #[test]
    fn take_next_on_empty_queue() {
        assert_eq!(queue(&[]).take_next(), None);
    }

    #[test]
    fn no_victims_within_budget() {
        let r = [((0, 0), 1, 100), ((0, 1), 2, 100)];
        assert!(victims(r.into_iter(), 5, 200, 200).is_empty());
    }

    #[test]
    fn victims_are_least_recently_drawn_first_until_within_budget() {
        // 400 bytes resident, budget 250: dropping the two oldest (frames 1
        // and 2) frees 200 and gets to 200.
        let r = [((0, 0), 3, 100), ((0, 1), 1, 100), ((0, 2), 4, 100), ((0, 3), 2, 100)];
        assert_eq!(victims(r.into_iter(), 5, 400, 250), vec![(0, 1), (0, 3)]);
    }

    #[test]
    fn victims_stop_as_soon_as_within_budget() {
        // One large old block is enough.
        let r = [((0, 0), 1, 500), ((0, 1), 2, 100), ((0, 2), 3, 100)];
        assert_eq!(victims(r.into_iter(), 9, 700, 300), vec![(0, 0)]);
    }

    #[test]
    fn victims_never_include_blocks_drawn_in_latest_frame() {
        // Even when that leaves the total over budget.
        let r = [((0, 0), 7, 300), ((0, 1), 7, 300), ((0, 2), 6, 100)];
        assert_eq!(victims(r.into_iter(), 7, 700, 100), vec![(0, 2)]);
    }

    #[test]
    fn victims_tie_break_is_deterministic() {
        let r = [((1, 0), 1, 10), ((0, 5), 1, 10), ((0, 2), 1, 10)];
        assert_eq!(victims(r.into_iter(), 2, 30, 0), vec![(0, 2), (0, 5), (1, 0)]);
    }
}
