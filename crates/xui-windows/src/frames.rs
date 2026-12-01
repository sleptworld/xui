//! When frames are drawn: once per refresh of the display, every window that
//! owes one.
//!
//! A thread waits for the compositor and posts a message; the loop's thread then
//! draws each window in turn. Frames are not left to `WM_PAINT`: Windows sends
//! that to one window for as long as it has something to paint, so one that
//! animates would keep every other from ever being drawn. Nor is their pace left
//! to presenting, which does not wait while the desktop is locked.
//!
//! While nothing asks for a frame the thread waits for that instead, and nothing
//! runs.

use std::cell::RefCell;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible, PostMessageW, WM_APP};
use xui_shell::{FrameInfo, ShellEvent};

use crate::host::send;
use crate::window::with_state;

/// Posted to the main window, for all of them: the display refreshed, and a
/// window owes a frame.
pub(crate) const WM_XUI_FRAME: u32 = WM_APP + 2;

/// What a display is taken to do that does not say.
const DEFAULT_PERIOD: Duration = Duration::from_nanos(16_666_667);

/// `DwmFlush` fails, or returns at once, when there is no display to wait for:
/// it is asleep, or unplugged.
const SHORTEST_WAIT: Duration = Duration::from_millis(1);

thread_local! {
    static FRAMES: RefCell<Option<Frames>> = const { RefCell::new(None) };
}

struct Frames {
    /// Windows that owe a frame, in the order they said so.
    owing: Vec<isize>,
    pace: Pace,
    signal: Arc<Signal>,
    thread: Option<JoinHandle<()>>,
}

/// What the waiting thread is to do.
#[derive(Default)]
struct Signal {
    state: Mutex<Wanted>,
    changed: Condvar,
}

#[derive(Default)]
struct Wanted {
    frame: bool,
    stop: bool,
}

impl Signal {
    fn set(&self, change: impl FnOnce(&mut Wanted)) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut state);
        self.changed.notify_one();
    }

    /// Returns once a frame is wanted: `false` if the run is over instead.
    fn wait(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = self
            .changed
            .wait_while(state, |wanted| !wanted.frame && !wanted.stop)
            .unwrap_or_else(PoisonError::into_inner);
        !state.stop
    }

    /// Takes the request, so that what is asked for from here on is another.
    /// `false` if the run is over.
    fn take(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.frame = false;
        !state.stop
    }
}

/// Paces the frames of this thread's windows from now on, until [`stop`]. `main`
/// is the one that is there throughout. Without it -- if the thread cannot be
/// made -- windows draw on `WM_PAINT`.
pub(crate) fn start(main: HWND) {
    let signal = Arc::new(Signal::default());
    let thread = {
        let signal = Arc::clone(&signal);
        let main = main.0 as isize;
        std::thread::Builder::new()
            .name("xui-vsync".into())
            .spawn(move || run(&signal, main))
    };
    match thread {
        Ok(thread) => FRAMES.with(|frames| {
            *frames.borrow_mut() = Some(Frames {
                owing: Vec::new(),
                pace: Pace::default(),
                signal,
                thread: Some(thread),
            });
        }),
        Err(error) => log::warn!("frames are not paced to the display: {error}"),
    }
}

/// The run is over.
pub(crate) fn stop() {
    let frames = FRAMES.with(|frames| frames.borrow_mut().take());
    drop(frames);
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.signal.set(|wanted| wanted.stop = true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The waiting thread. One message at a time: the next refresh is waited for
/// only once something has asked for a frame again, which is when the windows
/// were drawn.
fn run(signal: &Signal, main: isize) {
    while signal.wait() {
        wait_for_refresh(|| unsafe { DwmFlush() }.is_ok(), || timing().period);
        if !signal.take() {
            return;
        }
        // SAFETY: the main window outlives the thread, which `stop` joins.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(main as *mut _)),
                WM_XUI_FRAME,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Waits with `flush`, or for a period where that does not wait.
fn wait_for_refresh(flush: impl FnOnce() -> bool, period: impl FnOnce() -> Duration) {
    let start = Instant::now();
    let flushed = flush();
    let waited = start.elapsed();
    if !flushed || waited < SHORTEST_WAIT {
        std::thread::sleep(period().saturating_sub(waited));
    }
}

/// Has `hwnd` drawn at the next refresh. `false` if nothing paces frames here.
pub(crate) fn request(hwnd: HWND) -> bool {
    FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        let Some(frames) = frames.as_mut() else {
            return false;
        };
        let hwnd = hwnd.0 as isize;
        if !frames.owing.contains(&hwnd) {
            frames.owing.push(hwnd);
            frames.signal.set(|wanted| wanted.frame = true);
        }
        true
    })
}

/// Draws every window that owes a frame, each for the same moment.
pub(crate) fn tick() {
    let due = FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        let frames = frames.as_mut()?;
        // Taken: what is asked for while drawing is for the next refresh.
        let owing = std::mem::take(&mut frames.owing);
        Some((owing, frames.pace.next(Instant::now(), timing())))
    });
    let Some((owing, info)) = due else {
        return;
    };
    for hwnd in owing {
        let hwnd = HWND(hwnd as *mut _);
        // Not if something else drew it meanwhile, or it is gone.
        if !with_state(hwnd, |state| state.redraw_pending.take()) {
            continue;
        }
        // Nothing presented to one that is not on the screen is ever seen;
        // coming back, it is drawn anew.
        // SAFETY: any handle may be asked about.
        if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
            continue;
        }
        send(hwnd, ShellEvent::FrameTick(info));
    }
}

/// When the display refreshes: at `refresh`, and every `period` before and
/// after it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Timing {
    refresh: Instant,
    period: Duration,
}

/// What the compositor says. Asked each time: another monitor, or another mode,
/// may be what it goes by now.
fn timing() -> Timing {
    let now = Instant::now();
    let unknown = Timing {
        refresh: now,
        period: DEFAULT_PERIOD,
    };
    let mut info = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    let (mut counter, mut frequency) = (0, 0);
    // SAFETY: valid out-parameters, the size set where one is asked for.
    let known = unsafe {
        DwmGetCompositionTimingInfo(HWND::default(), &mut info).is_ok()
            && QueryPerformanceCounter(&mut counter).is_ok()
            && QueryPerformanceFrequency(&mut frequency).is_ok()
    };
    if !known || frequency <= 0 {
        return unknown;
    }
    // Copied out: the structure is packed.
    let (refresh, period) = (info.qpcVBlank, info.qpcRefreshPeriod);
    let span = |ticks: u64| {
        Duration::from_nanos((u128::from(ticks) * 1_000_000_000 / frequency as u128) as u64)
    };
    let period = span(period);
    if !(Duration::from_millis(1)..Duration::from_millis(200)).contains(&period) {
        return unknown;
    }
    // Of the refresh that was, or of the one to come.
    let ago = counter.wrapping_sub(refresh as i64);
    let refresh = if ago >= 0 {
        now.checked_sub(span(ago as u64))
    } else {
        now.checked_add(span(ago.unsigned_abs()))
    };
    refresh.map_or(unknown, |refresh| Timing { refresh, period })
}

/// Turns the moments ticks arrive at, which are ragged, into the refreshes the
/// frames are for, which are not.
#[derive(Default)]
struct Pace {
    last: Option<Instant>,
}

impl Pace {
    /// The frame drawn at `now`: for the next refresh, and for a later one than
    /// the frame before.
    fn next(&mut self, now: Instant, timing: Timing) -> FrameInfo {
        let snapped = refresh_after(now, timing);
        let target = match self.last {
            // Two ticks within one refresh: one was early, or the one before
            // late. They are still frames of their own. Only so far ahead, or
            // ticks that keep coming too fast would run away with the time.
            Some(last) if snapped <= last => {
                let following = last + timing.period;
                if following <= now + timing.period * 2 {
                    following
                } else {
                    last
                }
            }
            _ => snapped,
        };
        self.last = Some(target);
        FrameInfo {
            target: Some(target),
            interval: Some(timing.period),
        }
    }
}

/// The first refresh after `now`.
fn refresh_after(now: Instant, Timing { refresh, period }: Timing) -> Instant {
    if let Some(ahead) = refresh.checked_duration_since(now)
        && !ahead.is_zero()
    {
        let whole = ahead.as_nanos() / period.as_nanos();
        let exact = ahead.as_nanos().is_multiple_of(period.as_nanos());
        let back = period * (whole - u128::from(exact)) as u32;
        return refresh - back;
    }
    let past = now.duration_since(refresh).as_nanos() % period.as_nanos();
    now + (period - Duration::from_nanos(past as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: Duration = Duration::from_millis(16);

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn at(refresh: Instant) -> Timing {
        Timing {
            refresh,
            period: PERIOD,
        }
    }

    #[test]
    fn the_next_refresh_is_found_from_either_side() {
        let zero = Instant::now() + ms(1000);
        for refresh in [zero, zero - PERIOD * 5, zero + PERIOD, zero + PERIOD * 7] {
            let after = |now| refresh_after(now, at(refresh));
            assert_eq!(after(zero + ms(1)), zero + PERIOD);
            assert_eq!(after(zero + ms(15)), zero + PERIOD);
            assert_eq!(after(zero), zero + PERIOD, "the one it is at is over");
            assert_eq!(after(zero + PERIOD), zero + PERIOD * 2);
        }
    }

    /// The moments of `late`, in milliseconds after their refresh, as targets in
    /// periods.
    fn targets(ticks: &[u64]) -> Vec<f64> {
        let zero = Instant::now();
        let mut pace = Pace::default();
        ticks
            .iter()
            .map(|tick| {
                let info = pace.next(zero + ms(*tick), at(zero));
                assert_eq!(info.interval, Some(PERIOD));
                (info.target.unwrap() - zero).as_secs_f64() / PERIOD.as_secs_f64()
            })
            .collect()
    }

    #[test]
    fn ragged_ticks_are_even_frames() {
        assert_eq!(targets(&[1, 25, 33, 61, 65]), [1.0, 2.0, 3.0, 4.0, 5.0]);
    }

    #[test]
    fn a_missed_refresh_is_a_step_of_two() {
        assert_eq!(targets(&[1, 17, 49, 65]), [1.0, 2.0, 4.0, 5.0]);
    }

    #[test]
    fn two_ticks_in_one_refresh_are_two_frames() {
        // The second came just before its refresh.
        assert_eq!(targets(&[1, 15, 33, 49]), [1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn ticks_that_come_too_fast_do_not_run_ahead() {
        let targets = targets(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(targets.is_sorted());
        assert!(*targets.last().unwrap() <= 2.5, "{targets:?}");
    }

    #[test]
    fn a_wait_that_does_not_wait_is_made_up_for() {
        let took = |flush: fn() -> bool| {
            let start = Instant::now();
            wait_for_refresh(flush, || ms(30));
            start.elapsed()
        };
        assert!(took(|| true) >= ms(28), "returned at once");
        assert!(took(|| false) >= ms(28), "failed");
        let slept = took(|| {
            std::thread::sleep(ms(5));
            true
        });
        assert!(slept < ms(28), "waited: {slept:?}");
    }

    #[test]
    fn the_compositor_s_period_is_a_display_s() {
        let timing = timing();
        assert!((ms(1)..ms(200)).contains(&timing.period), "{timing:?}");
        let off = timing
            .refresh
            .max(Instant::now())
            .duration_since(timing.refresh.min(Instant::now()));
        assert!(off < Duration::from_secs(1), "{timing:?}");
    }

    #[test]
    fn the_thread_waits_until_asked_and_ends_when_told() {
        let signal = Arc::new(Signal::default());
        let thread = {
            let signal = Arc::clone(&signal);
            std::thread::spawn(move || {
                let mut frames = 0;
                while signal.wait() {
                    if !signal.take() {
                        break;
                    }
                    frames += 1;
                }
                frames
            })
        };
        std::thread::sleep(ms(30));
        signal.set(|wanted| wanted.frame = true);
        std::thread::sleep(ms(30));
        signal.set(|wanted| wanted.stop = true);
        assert_eq!(thread.join().unwrap(), 1);
    }
}
