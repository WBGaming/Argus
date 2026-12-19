//! Speicher-Messung für den Performance-Tab: ein zählender Allokator für den Rust-Heap und der
//! Prozess-Speicher vom Betriebssystem. Was zwischen beiden liegt, gehört nativem Code
//! (ONNX Runtime, OpenGL-Treiber, Kamera-SDKs, DLLs).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicIsize, Ordering};

static HEAP_BYTES: AtomicIsize = AtomicIsize::new(0);

/// Leitet an den System-Allokator weiter und zählt die belegten Bytes mit. Wird nur im
/// Hauptprogramm (`src/main.rs`) als `#[global_allocator]` eingetragen; Kosten: eine atomare
/// Addition pro Allokation.
pub struct CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            HEAP_BYTES.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            HEAP_BYTES.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        HEAP_BYTES.fetch_sub(layout.size() as isize, Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            HEAP_BYTES.fetch_add(new_size as isize - layout.size() as isize, Ordering::Relaxed);
        }
        p
    }
}

/// Aktuell belegter Rust-Heap in Bytes. `None`, wenn der zählende Allokator nicht aktiv ist
/// (Tests, Arena-Programme).
pub fn heap_bytes() -> Option<u64> {
    let v = HEAP_BYTES.load(Ordering::Relaxed);
    (v > 0).then_some(v as u64)
}

/// Nativer Speicher (privat zugesichert minus Rust-Heap), also alles, was C/C++-Bibliotheken,
/// Treiber und das System belegen.
pub fn native_bytes() -> Option<i64> {
    let p = process_memory()?;
    Some(p.private_bytes as i64 - heap_bytes().unwrap_or(0) as i64)
}

/// Messstellen für nativen Speicher, der in bestimmten Schritten entsteht.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Meter {
    /// Anlegen der Stufe-1-Sitzungen (Wert des letzten Ladens)
    Stage1Load,
    /// Zuwachs während Stufe-1-Inferenz seit dem letzten Laden (Rechenpuffer von ONNX Runtime)
    Stage1Infer,
    HiveLoad,
    HiveInfer,
    CorrectorLoad,
    CorrectorInfer,
}

const N_METERS: usize = 6;
static METERS: [AtomicI64; N_METERS] = [const { AtomicI64::new(0) }; N_METERS];
/// Summe aller Messstellen-Bewegungen; das Startprotokoll zieht sie ab, damit nichts doppelt zählt.
static METER_MOVED: AtomicI64 = AtomicI64::new(0);

impl Meter {
    fn idx(self) -> usize {
        self as usize
    }
}

/// Aktueller Wert einer Messstelle in Bytes (kann bei Freigaben negativ werden).
pub fn meter(m: Meter) -> i64 {
    METERS[m.idx()].load(Ordering::Relaxed)
}

pub fn reset_meter(m: Meter) {
    METERS[m.idx()].store(0, Ordering::Relaxed);
}

/// Misst den nativen Speicherzuwachs bis zum Ende des Gültigkeitsbereichs. `add` addiert ihn
/// zur Messstelle, `set` ersetzt deren Wert (für Ladevorgänge). Kostet zwei Systemabfragen.
pub struct Measure {
    meter: Meter,
    set: bool,
    start: Option<i64>,
}

impl Measure {
    pub fn add(meter: Meter) -> Self {
        Self { meter, set: false, start: native_bytes() }
    }

    pub fn set(meter: Meter) -> Self {
        Self { meter, set: true, start: native_bytes() }
    }
}

impl Drop for Measure {
    fn drop(&mut self) {
        let (Some(a), Some(b)) = (self.start, native_bytes()) else {
            return;
        };
        let d = b - a;
        if self.set {
            METERS[self.meter.idx()].store(d, Ordering::Relaxed);
        } else {
            METERS[self.meter.idx()].fetch_add(d, Ordering::Relaxed);
        }
        METER_MOVED.fetch_add(d, Ordering::Relaxed);
    }
}

/// Schritte des Startprotokolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupStep {
    /// Alles vor `main` und bis zum ersten Messpunkt: Laufzeit, geladene DLLs
    ProcessStart,
    /// Fenster, OpenGL-Kontext, egui
    Window,
    /// Schriften, Symbole, Farbschema
    FontsTheme,
    /// ONNX-Runtime-Umgebung und Modellliste
    OnnxRuntime,
    /// Übrige Initialisierung: Hardware-Threads, N.I.N.A.-Brücke, Konfiguration
    AppInit,
    /// Die ersten gezeichneten Bilder (Grafiktreiber-Puffer)
    FirstFrames,
}

static LEDGER: Mutex<Vec<(StartupStep, i64)>> = Mutex::new(Vec::new());
static LEDGER_LAST: Mutex<Option<(i64, i64)>> = Mutex::new(None);

/// Schließt einen Startschritt ab: nativer Zuwachs seit dem vorigen Aufruf, ohne das, was
/// Messstellen in dieser Zeit erfasst haben. Der erste Aufruf erfasst alles bis dahin.
pub fn startup_mark(step: StartupStep) {
    let Some(native) = native_bytes() else {
        return;
    };
    let moved = METER_MOVED.load(Ordering::Relaxed);
    let Ok(mut last) = LEDGER_LAST.lock() else {
        return;
    };
    let delta = match *last {
        None => native,
        Some((n0, m0)) => (native - n0) - (moved - m0),
    };
    *last = Some((native, moved));
    if let Ok(mut l) = LEDGER.lock() {
        l.push((step, delta));
    }
}

/// Startprotokoll: (Schritt, nativer Zuwachs in Bytes).
pub fn startup_ledger() -> Vec<(StartupStep, i64)> {
    LEDGER.lock().map(|l| l.clone()).unwrap_or_default()
}

/// Belegter Heap eines `Vec` (Kapazität, nicht Länge).
pub fn vec_bytes<T>(v: &Vec<T>) -> u64 {
    (v.capacity() * std::mem::size_of::<T>()) as u64
}

/// Belegter Heap einer `VecDeque` (Kapazität, nicht Länge).
pub fn deque_bytes<T>(v: &std::collections::VecDeque<T>) -> u64 {
    (v.capacity() * std::mem::size_of::<T>()) as u64
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessMemory {
    /// Privat zugesicherter Speicher (Windows "Commit", Linux anonymer RSS)
    pub private_bytes: u64,
    /// Tatsächlich im RAM liegender Speicher (Working Set / RSS)
    pub working_set_bytes: u64,
}

#[cfg(windows)]
pub fn process_memory() -> Option<ProcessMemory> {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
    }
    let mut c = Counters {
        cb: std::mem::size_of::<Counters>() as u32,
        ..Default::default()
    };
    // SAFETY: Pseudo-Handle des eigenen Prozesses, Struktur mit korrekter Größe in `cb`.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (ok != 0).then_some(ProcessMemory {
        private_bytes: c.private_usage as u64,
        working_set_bytes: c.working_set_size as u64,
    })
}

#[cfg(target_os = "linux")]
pub fn process_memory() -> Option<ProcessMemory> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let field = |name: &str| -> Option<u64> {
        let line = status.lines().find(|l| l.starts_with(name))?;
        let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb * 1024)
    };
    Some(ProcessMemory {
        private_bytes: field("RssAnon:").or_else(|| field("VmRSS:"))?,
        working_set_bytes: field("VmRSS:")?,
    })
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn process_memory() -> Option<ProcessMemory> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_memory_is_reported() {
        if cfg!(any(windows, target_os = "linux")) {
            let m = process_memory().expect("process memory");
            assert!(m.working_set_bytes > 0);
            assert!(m.private_bytes > 0);
        }
    }
}
