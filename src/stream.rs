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
        q.want.clear();
        q.want.extend(ids.iter().filter(|id| !self.resident.contains_key(id)));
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
        if self.bytes <= self.budget {
            return;
        }
        let mut old: Vec<(u64, Id)> = self.resident.iter().filter(|(_, v)| v.1 < self.frame).map(|(k, v)| (v.1, *k)).collect();
        old.sort();
        for (_, id) in old {
            if self.bytes <= self.budget {
                break;
            }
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

fn worker(shared: &Shared, source: &TileSource, portrayal: &Portrayal, tx: &Sender<(Id, BlockGeo)>, waker: Option<&(dyn Fn() + Send + Sync)>) {
    loop {
        let id = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                let busy = &q.busy;
                if let Some(i) = q.want.iter().position(|id| !busy.contains(id)) {
                    let id = q.want.remove(i);
                    q.busy.insert(id);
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
