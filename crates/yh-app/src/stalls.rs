//! What held up the window: each time the main thread is kept from its run loop for a tenth of a
//! second, `stalls.log` in the data folder gets when, how long, how much of it the thread ran
//! (the rest it waited), and where it was. Function names only, never anything of yours.
//!
//! Also each choppy stretch: half a second or more made mostly of turns that each missed a frame
//! or two. Starting `git` with `fork` stuck the window for a second that way, no turn of it long.
//!
//! Test runs didn't show the freezes a day's work did, so the app looks for them itself. It costs
//! next to nothing: two clock reads a turn of the run loop, and a thread that looks at the clock
//! 40 times a second while the app is busy and sleeps while it isn't. Stacks are only taken once
//! a turn is already late.
//!
//! `YH_STALLS=0` turns it off, `YH_STALLS=<ms>` changes what counts as long, `YH_STALL_LOG=1`
//! prints each too, `YH_STALL_TEST=<ms>` holds the main thread that long, waiting, then working,
//! then in short pieces, two seconds apart.

use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

/// How often the watcher looks while the app is busy.
const LOOK: Duration = Duration::from_millis(25);
/// A turn this old gets its stack taken at each look, so a long one has several.
const LATE: u64 = 45_000_000;
/// A turn this long missed a frame at 120 Hz, and shows at 60.
const SLOW: u64 = 17_000_000;
/// A stretch is choppy once slow turns take up this much of the last `WINDOW`, until they take up
/// less than `SMOOTH`.
const WINDOW: u64 = 500_000_000;
const CHOPPY: u64 = 350_000_000;
const SMOOTH: u64 = 120_000_000;
/// The log starts over (the last one kept as `stalls.old.log`) once it's this big.
const MOST_BYTES: u64 = 2_000_000;
/// GPUI nests deep: a transcript row is some 300 calls down.
const DEEPEST: usize = 768;

/// When the run loop's current turn began, in nanoseconds; 0 while it waits for something to do.
static SINCE: AtomicU64 = AtomicU64::new(0);
static LONG: AtomicU64 = AtomicU64::new(100_000_000);
/// The last long turn: when it began, how long it took, and whether the app was in front.
static LAST_START: AtomicU64 = AtomicU64::new(0);
static LAST_TOOK: AtomicU64 = AtomicU64::new(0);
/// Every slow turn so far: how long they took together, and how many there were.
static SLOW_TOOK: AtomicU64 = AtomicU64::new(0);
static SLOW_TURNS: AtomicU64 = AtomicU64::new(0);
/// The longest since the watcher last cleared it.
static LONGEST: AtomicU64 = AtomicU64::new(0);
static IN_FRONT: AtomicBool = AtomicBool::new(false);
static PARKED: AtomicBool = AtomicBool::new(false);
static WATCHER: OnceLock<std::thread::Thread> = OnceLock::new();

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopCommonModes: *const c_void;
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopObserverCreate(allocator: *const c_void, activities: usize, repeats: u8, order: isize, callout: extern "C" fn(*mut c_void, usize, *mut c_void), context: *mut c_void) -> *mut c_void;
    fn CFRunLoopAddObserver(run_loop: *mut c_void, observer: *mut c_void, mode: *const c_void);
}

unsafe extern "C" {
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn pthread_mach_thread_np(thread: libc::pthread_t) -> u32;
    fn thread_suspend(thread: u32) -> c_int;
    fn thread_resume(thread: u32) -> c_int;
    fn thread_get_state(thread: u32, flavor: c_int, state: *mut u64, count: *mut u32) -> c_int;
    fn thread_info(thread: u32, flavor: u32, info: *mut i32, count: *mut u32) -> c_int;
}

const BEFORE_WAITING: usize = 1 << 5;
/// Entry, before timers, before sources, after waiting.
const TURNS: usize = 1 | 1 << 1 | 1 << 2 | 1 << 6;
const EXIT: usize = 1 << 7;

/// Nanoseconds the Mac was awake (`CLOCK_UPTIME_RAW`), so sleep is never a stall.
fn now() -> u64 {
    unsafe { clock_gettime_nsec_np(8) }
}

extern "C" fn turn(_: *mut c_void, activity: usize, _: *mut c_void) {
    let now = now();
    let next = if activity == BEFORE_WAITING { 0 } else { now };
    let since = SINCE.swap(next, Ordering::AcqRel);
    let took = if since == 0 { 0 } else { now - since };
    if took >= SLOW {
        IN_FRONT.store(crate::platform::app_is_active(), Ordering::Relaxed);
        LONGEST.fetch_max(took, Ordering::Relaxed);
        SLOW_TURNS.fetch_add(1, Ordering::Relaxed);
        SLOW_TOOK.fetch_add(took, Ordering::Release);
        if took >= LONG.load(Ordering::Relaxed) {
            LAST_TOOK.store(took, Ordering::Relaxed);
            LAST_START.store(since, Ordering::Release);
        }
    }
    if next != 0 && PARKED.swap(false, Ordering::AcqRel) {
        if let Some(w) = WATCHER.get() {
            w.unpark();
        }
    }
}

/// The main thread, as another one looks at it.
#[derive(Clone, Copy)]
struct Main {
    port: u32,
    low: usize,
    high: usize,
}

/// Starts watching. On the main thread, before its run loop runs.
pub fn start(directory: &Path) {
    let set = std::env::var("YH_STALLS").ok().and_then(|v| v.parse::<u64>().ok());
    if set == Some(0) {
        return;
    }
    if let Some(ms) = set {
        LONG.store(ms * 1_000_000, Ordering::Relaxed);
    }
    let main = unsafe {
        let me = libc::pthread_self();
        let high = libc::pthread_get_stackaddr_np(me) as usize;
        Main { port: pthread_mach_thread_np(me), low: high - libc::pthread_get_stacksize_np(me), high }
    };
    let (file, print) = (directory.join("stalls.log"), std::env::var("YH_STALL_LOG").is_ok_and(|v| v == "1"));
    let Ok(watcher) = std::thread::Builder::new().name("yh-stalls".into()).spawn(move || watch(main, &file, print)) else { return };
    let _ = WATCHER.set(watcher.thread().clone());
    unsafe {
        // First at a turn's start, last before it waits: AppKit and Core Animation draw in
        // observers of their own there.
        for (activities, order) in [(TURNS, isize::MIN), (BEFORE_WAITING | EXIT, isize::MAX)] {
            let observer = CFRunLoopObserverCreate(std::ptr::null(), activities, 1, order, turn, std::ptr::null_mut());
            CFRunLoopAddObserver(CFRunLoopGetMain(), observer, kCFRunLoopCommonModes);
        }
    }
}

fn watch(main: Main, file: &Path, print: bool) {
    let launched = now();
    let up = |at: u64| at.saturating_sub(launched) / 1_000_000_000;
    let ran = |a: (u64, u64), b: (u64, u64)| (b.0 > a.0).then(|| (b.1.saturating_sub(a.1) * 100 / (b.0 - a.0)).min(100));
    let mut names = HashMap::new();
    let mut frames = Box::new([0usize; DEEPEST]);
    let write = |text: String| {
        if print {
            eprint!("STALL {text}");
        }
        append(file, &text);
    };
    // The late turn the stacks are of, and the time and the main thread's processor time when it
    // was first and last seen late.
    let mut stacks: Vec<Vec<usize>> = vec![];
    let (mut late, mut first, mut last) = (0u64, (0u64, 0u64), (0u64, 0u64));
    // The last half second of looks, the stacks slow turns had in it, and since when it's choppy.
    let mut looks: VecDeque<Look> = VecDeque::new();
    let mut recent: VecDeque<(u64, Vec<usize>)> = VecDeque::new();
    let mut choppy: Option<Look> = None;
    let mut quiet = 0;
    loop {
        std::thread::sleep(LOOK);
        let since = SINCE.load(Ordering::Acquire);
        let look = Look { at: now(), cpu: processor_time(main.port), took: SLOW_TOOK.load(Ordering::Acquire), turns: SLOW_TURNS.load(Ordering::Relaxed) };
        let at = look.at;
        if late != 0 && since != late {
            if LAST_START.load(Ordering::Acquire) == late && !animated(&stacks, &mut names) {
                let what = format!("{} ms", LAST_TOOK.load(Ordering::Relaxed) / 1_000_000);
                write(report(&what, ran(first, last), IN_FRONT.load(Ordering::Relaxed), up(late), &stacks, &mut names));
            }
            late = 0;
            stacks.clear();
        }

        looks.push_back(look);
        while looks.front().is_some_and(|l| at - l.at > WINDOW) {
            looks.pop_front();
        }
        let oldest = looks[0];
        let slow = look.took - oldest.took;
        match choppy {
            None if slow >= CHOPPY => choppy = Some(oldest),
            None if slow == 0 => LONGEST.store(0, Ordering::Relaxed),
            Some(start) if slow < SMOOTH => {
                let (longest, stuck) = (LONGEST.swap(0, Ordering::Relaxed), look.took - start.took);
                // One long turn and little else is in the log already.
                if longest < LONG.load(Ordering::Relaxed) || stuck > longest * 2 {
                    let what = format!("{} ms choppy, stuck for {} in {} turns, the longest {} ms", (at - start.at) / 1_000_000, stuck / 1_000_000, look.turns - start.turns, longest / 1_000_000);
                    let of: Vec<Vec<usize>> = recent.drain(..).map(|(_, s)| s).collect();
                    write(report(&what, ran((start.at, start.cpu), (at, look.cpu)), IN_FRONT.load(Ordering::Relaxed), up(start.at), &of, &mut names));
                }
                choppy = None;
            }
            _ => {}
        }
        if choppy.is_none() {
            while recent.front().is_some_and(|r| at - r.0 > WINDOW) {
                recent.pop_front();
            }
        }

        if since == 0 {
            quiet += 1;
            // A second with nothing to do: until there is.
            if quiet > 40 {
                PARKED.store(true, Ordering::Release);
                if SINCE.load(Ordering::Acquire) == 0 {
                    std::thread::park_timeout(Duration::from_secs(3600));
                }
                PARKED.store(false, Ordering::Release);
                quiet = 0;
                looks.clear();
            }
            continue;
        }
        quiet = 0;
        let age = at.saturating_sub(since);
        if age < SLOW / 2 {
            continue;
        }
        // Four seconds' worth say enough about something longer.
        let n = if stacks.len().max(recent.len()) < 160 { unsafe { stack(main, &mut frames) } } else { 0 };
        if n > 0 {
            recent.push_back((at, frames[..n].to_vec()));
        }
        if age < LATE {
            continue;
        }
        if late == 0 {
            late = since;
            first = (at, look.cpu);
        }
        last = (at, look.cpu);
        if n > 0 {
            stacks.push(frames[..n].to_vec());
        }
    }
}

/// The main thread's counts as one look found them.
#[derive(Clone, Copy)]
struct Look {
    at: u64,
    cpu: u64,
    took: u64,
    turns: u64,
}

/// How long the thread has run, in nanoseconds.
fn processor_time(port: u32) -> u64 {
    let (mut info, mut count) = ([0i32; 10], 10u32);
    if unsafe { thread_info(port, 3, info.as_mut_ptr(), &mut count) } != 0 {
        return 0;
    }
    (info[0] as u64 + info[2] as u64) * 1_000_000_000 + (info[1] as u64 + info[3] as u64) * 1000
}

/// The main thread's return addresses, innermost first. Nothing here may allocate or lock: the
/// thread is stopped meanwhile, perhaps holding the allocator.
unsafe fn stack(main: Main, out: &mut [usize; DEEPEST]) -> usize {
    const ADDRESS: u64 = 0x7fff_ffff_ffff;
    let (mut state, mut count, mut n) = ([0u64; 34], 68u32, 0);
    unsafe {
        if thread_suspend(main.port) != 0 {
            return 0;
        }
        // ARM_THREAD_STATE64: x0…x28, fp, lr, sp, pc, cpsr.
        if thread_get_state(main.port, 6, state.as_mut_ptr(), &mut count) == 0 {
            out[0] = (state[32] & ADDRESS) as usize;
            out[1] = (state[30] & ADDRESS) as usize;
            n = 2;
            let mut fp = state[29] as usize;
            while n < DEEPEST && fp >= main.low && fp + 16 <= main.high && fp % 8 == 0 {
                let (next, back) = (*(fp as *const usize), *((fp + 8) as *const u64) & ADDRESS);
                if back == 0 {
                    break;
                }
                out[n] = back as usize;
                n += 1;
                if next <= fp {
                    break;
                }
                fp = next;
            }
        }
        thread_resume(main.port);
    }
    n
}

/// A function's name, and whether it's in macOS's kernel calls (which keep no frame of their own,
/// so the link register names their caller; elsewhere it's left over from the last call).
fn name(address: usize, names: &mut HashMap<usize, (String, bool)>) -> (String, bool) {
    names
        .entry(address)
        .or_insert_with(|| unsafe {
            let mut info: libc::Dl_info = std::mem::zeroed();
            // The call, not what it returns to, which may be the next function.
            if libc::dladdr((address - 1) as *const c_void, &mut info) == 0 {
                return (format!("{address:#x}"), false);
            }
            let text = |p: *const c_char| if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() };
            let kernel = text(info.dli_fname).ends_with("libsystem_kernel.dylib");
            let name = text(info.dli_sname);
            (if name.is_empty() { format!("{address:#x}") } else { short(&format!("{:#}", rustc_demangle::demangle(&name))) }, kernel)
        })
        .clone()
}

/// A demangled name without its generic arguments, which can run to pages.
fn short(name: &str) -> String {
    let (mut out, mut depth) = (String::new(), 0usize);
    let mut previous = ' ';
    for (i, c) in name.char_indices() {
        match c {
            // `<A as B>::c` keeps its first bracket's insides.
            '<' if i > 0 && depth == 0 && (previous == ':' || previous.is_alphanumeric() || previous == '_') => depth = 1,
            '<' if depth > 0 => depth += 1,
            '>' if depth > 0 && previous != '-' => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
        previous = c;
    }
    out.replace("::::", "::")
}

/// Whether it was macOS sliding a dialog open or closed, which it does inside the turn that asked,
/// the window moving all the while.
fn animated(stacks: &[Vec<usize>], names: &mut HashMap<usize, (String, bool)>) -> bool {
    let sliding = stacks.iter().filter(|s| s.iter().any(|&a| a > 4096 && name(a, names).0 == "-[NSMoveHelper _doAnimation]")).count();
    sliding * 2 > stacks.len()
}

fn ours(name: &str) -> bool {
    name.contains("YourHarness::") || name.contains("yh_")
}

/// One stall as the log has it: the line, then where the time went, our own functions from the
/// outside in with how many looks found them there, and under each the innermost calls.
fn report(what: &str, ran: Option<u64>, front: bool, up: u64, stacks: &[Vec<usize>], names: &mut HashMap<usize, (String, bool)>) -> String {
    let mut out = format!("{}  {what}", clock());
    if let Some(ran) = ran {
        out += &format!("  ran {ran}%");
    }
    out += &format!("  {}  up {up} s  {} looks\n", if front { "in front" } else { "behind" }, stacks.len());
    let mut places: Vec<(String, usize, Vec<(String, usize)>)> = vec![];
    for s in stacks {
        let mut calls: Vec<String> = vec![];
        for (i, &a) in s.iter().enumerate().filter(|(_, a)| **a > 4096) {
            // The link register counts only in a kernel call.
            if i == 1 && !name(s[0], names).1 {
                continue;
            }
            let n = name(a, names).0;
            if calls.last() != Some(&n) {
                calls.push(n);
            }
        }
        let mut own: Vec<&str> = calls.iter().rev().map(String::as_str).filter(|n| ours(n) && !n.contains("::main")).collect();
        own.dedup();
        let own = own.join(" > ");
        let inner = calls.iter().take(9).map(String::as_str).collect::<Vec<_>>().join(" < ");
        let place = match places.iter().position(|p| p.0 == own) {
            Some(i) => i,
            None => {
                places.push((own, 0, vec![]));
                places.len() - 1
            }
        };
        places[place].1 += 1;
        match places[place].2.iter_mut().find(|l| l.0 == inner) {
            Some(l) => l.1 += 1,
            None => places[place].2.push((inner, 1)),
        }
    }
    places.sort_by_key(|p| std::cmp::Reverse(p.1));
    for (own, n, mut inner) in places.into_iter().take(10) {
        out += &format!("  {n:>3}  {}\n", if own.is_empty() { "(outside our code)" } else { &own });
        inner.sort_by_key(|l| std::cmp::Reverse(l.1));
        for (calls, n) in inner.into_iter().take(3) {
            out += &format!("         {n:>3}  {calls}\n");
        }
    }
    out
}

/// The time where you are, to the second.
fn clock() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

fn append(file: &Path, text: &str) {
    if std::fs::metadata(file).is_ok_and(|m| m.len() > MOST_BYTES) {
        let _ = std::fs::rename(file, file.with_file_name("stalls.old.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// `YH_STALL_TEST`: the main thread held on purpose, asleep.
#[inline(never)]
pub fn hold_asleep(time: Duration) {
    std::thread::sleep(time);
}

/// The same, working.
#[inline(never)]
pub fn hold_working(time: Duration) {
    let t = std::time::Instant::now();
    let mut x = 1u64;
    while t.elapsed() < time {
        x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_lose_their_generics() {
        assert_eq!(short("<yh_app::ui::sidebar::Sidebar as gpui::element::Render>::render"), "<yh_app::ui::sidebar::Sidebar as gpui::element::Render>::render");
        assert_eq!(short("gpui::window::Window::with_id::<gpui::Div, fn(u8) -> u8>::{closure#0}"), "gpui::window::Window::with_id::{closure#0}");
        assert_eq!(short("alloc::vec::Vec<T>::push"), "alloc::vec::Vec::push");
        assert_eq!(short("-[NSApplication run]"), "-[NSApplication run]");
    }

    /// A thread's stack taken from another one names what it's in.
    #[test]
    fn a_held_thread_is_found_where_it_is() {
        let (tx, rx) = std::sync::mpsc::channel();
        // Held until it's been looked at, however slow the machine: a fixed time ran out on GitHub's.
        let looked = std::sync::Arc::new(AtomicBool::new(false));
        let done = looked.clone();
        let held = std::thread::spawn(move || {
            let me = unsafe { libc::pthread_self() };
            let high = unsafe { libc::pthread_get_stackaddr_np(me) } as usize;
            tx.send(Main { port: unsafe { pthread_mach_thread_np(me) }, low: high - unsafe { libc::pthread_get_stacksize_np(me) }, high }).unwrap();
            while !done.load(Ordering::Acquire) {
                hold_working(Duration::from_millis(50));
            }
        });
        let main = rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(60));
        let mut frames = Box::new([0usize; DEEPEST]);
        let before = processor_time(main.port);
        let stacks: Vec<Vec<usize>> = (0..5)
            .map(|_| {
                std::thread::sleep(Duration::from_millis(20));
                let n = unsafe { stack(main, &mut frames) };
                frames[..n].to_vec()
            })
            .collect();
        let ran = (0..1000).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            processor_time(main.port) > before
        });
        looked.store(true, Ordering::Release);
        assert!(ran, "its processor time stood still");
        let text = report("400 ms", Some(99), true, 3, &stacks, &mut HashMap::new());
        held.join().unwrap();
        assert!(text.contains("400 ms  ran 99%  in front  up 3 s  5 looks"), "{text}");
        assert!(text.contains("stalls::hold_working"), "{text}");
    }
}
