//! Memory measurements: a process's resident memory from `/proc`, and the heap that this process
//! allocates, counted by its global allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

/// A process's resident memory, in bytes.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize)]
pub struct Resident {
    /// Resident memory now (`VmRSS`).
    pub rss: u64,
    /// The most resident memory since the process started (`VmHWM`).
    pub peak: u64,
}

impl Resident {
    /// The resident memory of `pid`, or of this process for `None`.
    pub fn of(pid: Option<u32>) -> Option<Self> {
        let path = pid.map_or_else(
            || "/proc/self/status".to_owned(),
            |pid| format!("/proc/{pid}/status"),
        );
        let status = std::fs::read_to_string(path).ok()?;
        let field = |name: &str| -> Option<u64> {
            let line = status.lines().find(|line| line.starts_with(name))?;
            let kilobytes: u64 = line[name.len()..]
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse()
                .ok()?;
            Some(kilobytes * 1024)
        };

        Some(Self {
            rss: field("VmRSS:")?,
            peak: field("VmHWM:")?,
        })
    }
}

/// The heap this process allocates now and at most, in bytes.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize)]
pub struct Heap {
    pub live: u64,
    pub peak: u64,
}

impl Heap {
    pub fn now() -> Self {
        Self {
            live: LIVE.load(Ordering::Relaxed) as u64,
            peak: PEAK.load(Ordering::Relaxed) as u64,
        }
    }
}

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

/// The system allocator, counting the bytes it holds for [`Heap`].
pub struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size >= layout.size() {
            let live = LIVE.fetch_add(new_size - layout.size(), Ordering::Relaxed) + new_size
                - layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        } else {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
