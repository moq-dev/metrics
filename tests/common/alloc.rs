//! The global allocator of every crate suite. It counts what each thread asks for and holds, and refuses on demand.
//!
//! A suite includes this as `#[path = "common/alloc.rs"] mod alloc;`. `sweep` is the usual way in: it refuses each
//! allocation of one call in turn and checks what the call leaves behind.
#![allow(dead_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fmt::Debug;

struct Adversary;

const DISARMED: u64 = u64::MAX;

// Tests run in parallel, so everything is per thread. Constant initializers never allocate.
thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    static LIVE: Cell<i64> = const { Cell::new(0) };
    static PEAK: Cell<i64> = const { Cell::new(0) };
    static MAX_ALLOC: Cell<usize> = const { Cell::new(0) };
    /// How many more allocations succeed before one is refused.
    static LEFT: Cell<u64> = const { Cell::new(DISARMED) };
    static REFUSAL: Cell<Refusal> = const { Cell::new(Refusal::Once) };
    static REFUSED: Cell<u64> = const { Cell::new(0) };
    static STEP: Cell<Option<(&'static str, &'static str, u64)>> = const { Cell::new(None) };
}

/// What happens after the first refusal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refusal {
    /// The heap recovers, so code that ignores the failure goes on with a hole in its state.
    Once,
    /// The heap stays exhausted, so error paths can't allocate either.
    Onward,
}

fn is_refused() -> bool {
    match LEFT.get() {
        DISARMED => false,
        0 => {
            if REFUSAL.get() == Refusal::Once {
                LEFT.set(DISARMED);
            }
            REFUSED.set(REFUSED.get() + 1);
            true
        }
        left => {
            LEFT.set(left - 1);
            false
        }
    }
}

// `realloc` and `alloc_zeroed` keep their default bodies, which call `alloc`. So growing in place counts too.
unsafe impl GlobalAlloc for Adversary {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        MAX_ALLOC.set(MAX_ALLOC.get().max(layout.size()));
        if is_refused() {
            return std::ptr::null_mut();
        }
        let ptr = unsafe { System.alloc(layout) };
        if ptr.is_null() {
            return ptr;
        }
        ALLOCATIONS.set(ALLOCATIONS.get() + 1);
        LIVE.set(LIVE.get() + layout.size() as i64);
        PEAK.set(PEAK.get().max(LIVE.get()));
        ptr
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        LIVE.set(LIVE.get() - layout.size() as i64);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Adversary = Adversary;

/// How often this thread has allocated.
pub fn allocations() -> u64 {
    ALLOCATIONS.get()
}

/// The bytes that this thread has allocated and not freed.
pub fn live() -> i64 {
    LIVE.get()
}

/// Give each measurement its own starting point. An outer call still sees the inner peaks, even on unwind.
fn measure<T>(call: impl FnOnce() -> T) -> (T, i64, usize) {
    struct Outer(i64, usize);
    impl Drop for Outer {
        fn drop(&mut self) {
            PEAK.set(self.0.max(PEAK.get()));
            MAX_ALLOC.set(self.1.max(MAX_ALLOC.get()));
        }
    }
    let before = live();
    let _outer = Outer(PEAK.replace(before), MAX_ALLOC.replace(0));
    let result = call();
    (result, PEAK.get() - before, MAX_ALLOC.get())
}

/// Gives the most bytes that `call` held at once, on top of what this thread held before.
pub fn peak<T>(call: impl FnOnce() -> T) -> (T, i64) {
    let (result, held, _) = measure(call);
    (result, held)
}

/// Check both live memory and individual requests, including those freed on error or refused outright.
#[track_caller]
pub fn bounded<T>(input_len: usize, limit: usize, call: impl FnOnce() -> T) -> T {
    let (result, held, largest) = measure(call);
    assert!(
        held as usize <= limit && largest <= limit,
        "input {input_len} bytes: peak live {held}, largest request {largest}, limit {limit}"
    );
    result
}

#[test]
#[should_panic(expected = "input 2 bytes: peak live 4096, largest request 4096, limit 2")]
fn a_reservation_freed_on_truncation_still_counts() {
    let input = 4096u16.to_le_bytes();
    bounded(input.len(), input.len(), || {
        let len = u16::from_le_bytes(input) as usize;
        let mut data = Vec::<u8>::new();
        data.try_reserve_exact(len).unwrap();
        let payload = input[2..].get(..len).ok_or(())?;
        data.extend_from_slice(payload);
        Ok::<_, ()>(data)
    })
    .unwrap_err();
}

#[test]
#[should_panic(expected = "peak live 384, largest request 256, limit 256")]
fn overlapping_allocations_count_together() {
    bounded(256, 256, || (vec![0u8; 128], vec![0u8; 256]));
}

#[test]
#[should_panic(expected = "peak live 0, largest request 4096")]
fn even_a_refused_request_counts() {
    let _ = bounded(1, 1, || {
        refuse(0, Refusal::Once, || {
            Vec::<u8>::new().try_reserve_exact(4096)
        })
    });
}

#[test]
fn nested_measurements_keep_the_outer_peak_and_start_fresh() {
    let (_, held, largest) = measure(|| {
        let first = vec![0u8; 128];
        assert_eq!(peak(|| drop(vec![0u8; 256])).1, 256);
        bounded(0, 0, || ());
        drop(first);
    });
    assert_eq!((held, largest), (384, 256));
}

/// Runs `call` while the allocation after the next `after` ones fails. Gives how many were refused too.
///
/// `call` should be nothing but the code under test, since Rust's own collections abort without memory.
pub fn refuse<T>(after: u64, refusal: Refusal, call: impl FnOnce() -> T) -> (T, u64) {
    struct Disarm;
    impl Drop for Disarm {
        fn drop(&mut self) {
            LEFT.set(DISARMED);
        }
    }
    REFUSED.set(0);
    REFUSAL.set(refusal);
    let disarm = Disarm;
    LEFT.set(after);
    let result = call();
    drop(disarm);
    (result, REFUSED.get())
}

/// Checks that whatever `run` allocates is freed when it returns.
pub fn leaks_nothing<T>(run: impl FnOnce() -> T) {
    let before = live();
    drop(run());
    assert_eq!(live(), before, "leaked bytes");
}

/// Refuses each allocation of a call in turn, once and from there on, and gives how many there are.
///
/// Each refusal has to give an error that `is_refusal` takes, leave the state as `view` had it, and leak nothing. The
/// same call then has to succeed on that state and come to what it does without any refusal. Before the call, `view` has
/// no result but still has to show the state. Use `sweep_opaque` for a state that can only be read by consuming it.
pub fn sweep<S, A, T, E: Debug, V: PartialEq + Debug>(
    name: &'static str,
    state: impl Fn() -> S,
    args: impl Fn() -> A,
    call: impl Fn(&mut S, A) -> Result<T, E>,
    is_refusal: impl Fn(&E) -> bool,
    view: impl Fn(&mut S, Option<T>) -> V,
) -> u64 {
    let (count, clean) = {
        let (mut state, args) = (state(), args());
        let before = allocations();
        let result = call(&mut state, args);
        let count = allocations() - before;
        let result = result.unwrap_or_else(|error| panic!("{name} without refusals: {error:?}"));
        (count, view(&mut state, Some(result)))
    };
    assert!(count > 0, "{name} doesn't allocate, so nothing was tested");
    for refusal in [Refusal::Once, Refusal::Onward] {
        for after in 0..count {
            let _step = Step::new(name, "refused allocation", after);
            leaks_nothing(|| {
                let (mut state, first) = (state(), args());
                let before = view(&mut state, None);
                let (result, refused) = refuse(after, refusal, || call(&mut state, first));
                assert!(refused > 0, "{refusal:?}: the call took another path");
                match result {
                    Ok(_) => panic!("{refusal:?}: succeeded without memory"),
                    Err(error) => assert!(is_refusal(&error), "{refusal:?}: {error:?}"),
                }
                assert_eq!(view(&mut state, None), before, "{refusal:?}: changed");
                let again = call(&mut state, args());
                let again = again.unwrap_or_else(|error| panic!("{refusal:?}: retry: {error:?}"));
                assert_eq!(view(&mut state, Some(again)), clean, "{refusal:?}: retry");
            });
        }
    }
    count
}

/// `sweep` for a state that only `view` can read, by consuming it.
///
/// So each refusal happens twice, to equal states. One is compared with a state that no call has changed, and the other
/// has to take the same call again.
pub fn sweep_opaque<S, E: Debug, V: PartialEq + Debug>(
    name: &'static str,
    state: impl Fn() -> S,
    call: impl Fn(&mut S) -> Result<(), E>,
    is_refusal: impl Fn(&E) -> bool,
    view: impl Fn(S) -> V,
) -> u64 {
    let untouched = view(state());
    let (count, clean) = {
        let mut state = state();
        let before = allocations();
        let result = call(&mut state);
        let count = allocations() - before;
        result.unwrap_or_else(|error| panic!("{name} without refusals: {error:?}"));
        (count, view(state))
    };
    assert!(count > 0, "{name} doesn't allocate, so nothing was tested");
    assert_ne!(untouched, clean, "{name}: the view doesn't show the change");
    for refusal in [Refusal::Once, Refusal::Onward] {
        for after in 0..count {
            let _step = Step::new(name, "refused allocation", after);
            leaks_nothing(|| {
                let refused = || {
                    let mut state = state();
                    let (result, refused) = refuse(after, refusal, || call(&mut state));
                    assert!(refused > 0, "{refusal:?}: the call took another path");
                    match result {
                        Ok(()) => panic!("{refusal:?}: succeeded without memory"),
                        Err(error) => assert!(is_refusal(&error), "{refusal:?}: {error:?}"),
                    }
                    state
                };
                assert_eq!(view(refused()), untouched, "{refusal:?}: changed");
                let mut again = refused();
                call(&mut again).unwrap_or_else(|error| panic!("{refusal:?}: retry: {error:?}"));
                assert_eq!(view(again), clean, "{refusal:?}: retry");
            });
        }
    }
    count
}

/// Checks that `call` refuses its input without asking for memory, so that an exhausted heap can't hide what is wrong.
pub fn needs_no_memory<T>(call: impl FnOnce() -> T) -> T {
    let (result, refused) = refuse(0, Refusal::Onward, call);
    assert_eq!(refused, 0, "allocated");
    result
}

/// Names the step that a test is at, if it ends there. Generated code aborts instead of unwinding, so that is seen too.
pub struct Step {
    outer: Option<(&'static str, &'static str, u64)>,
}

impl Step {
    pub fn new(name: &'static str, what: &'static str, value: u64) -> Self {
        unsafe extern "C" {
            fn signal(number: i32, handler: extern "C" fn(i32)) -> usize;
        }
        const SIGABRT: i32 = 6;
        static HANDLER: std::sync::Once = std::sync::Once::new();
        HANDLER.call_once(|| {
            unsafe { signal(SIGABRT, on_abort) };
        });
        Step {
            outer: STEP.replace(Some((name, what, value))),
        }
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        if let (Some((name, what, value)), true) = (STEP.get(), std::thread::panicking()) {
            eprintln!("{name} failed at {what}={value}");
        }
        STEP.set(self.outer);
    }
}

/// Runs on the thread that aborted. The heap may be what broke, so this only writes from the stack.
extern "C" fn on_abort(_: i32) {
    unsafe extern "C" {
        fn write(file: i32, bytes: *const std::ffi::c_void, len: usize) -> isize;
    }
    let print = |bytes: &[u8]| unsafe { write(2, bytes.as_ptr().cast(), bytes.len()) };
    let Some((name, what, mut value)) = STEP.get() else {
        return;
    };
    let mut digits = [b'0'; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for part in [
        b"\n",
        name.as_bytes(),
        b" aborted at ",
        what.as_bytes(),
        b"=",
        &digits[at..],
        b"\n",
    ] {
        print(part);
    }
}
