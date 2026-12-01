//! Native event times.
//!
//! Windows stamps a message with the tick count, in milliseconds. The runtime
//! measures in [`Instant`]s, so a message's time is taken to be as long ago as
//! the tick count says: the two clocks need not share an origin.

use std::cell::Cell;
use std::time::{Duration, Instant};

use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::WindowsAndMessaging::{GetMessageTime, InSendMessageEx};

thread_local! {
    static LAST: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// When the message being handled happened.
///
/// The tick count moves in steps of some 15 ms, so ages are off by as much and
/// could put a message before the one it followed; none is.
pub(crate) fn message_instant() -> Instant {
    let now = Instant::now();
    // SAFETY: no preconditions. A message another thread sent was never taken
    // off the queue, and the time read would be some earlier one's.
    let at = unsafe {
        if InSendMessageEx(None) != 0 {
            now
        } else {
            instant_at(GetMessageTime() as u32, GetTickCount(), now)
        }
    };
    let at = LAST.get().map_or(at, |last| at.max(last));
    LAST.set(Some(at));
    at
}

/// When `time` was, given that the tick count is `tick` at `now`. A time that is
/// not a recent one is taken to be now: a wrong time on one event is better than
/// a press that thinks it lasted days.
fn instant_at(time: u32, tick: u32, now: Instant) -> Instant {
    /// Longer than any message waits behind a frame.
    const MAX_AGE: u32 = 60_000;

    // The count wraps every 49 days, and the difference with it.
    let age = tick.wrapping_sub(time);
    if age > MAX_AGE {
        return now;
    }
    now.checked_sub(Duration::from_millis(age.into()))
        .unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_past_time_is_that_long_ago() {
        let now = Instant::now();
        assert_eq!(
            now - instant_at(1000, 1250, now),
            Duration::from_millis(250)
        );
    }

    #[test]
    fn the_count_may_wrap_in_between() {
        let now = Instant::now();
        let at = instant_at(u32::MAX - 9, 10, now);
        assert_eq!(now - at, Duration::from_millis(20));
    }

    #[test]
    fn a_time_that_is_not_recent_is_now() {
        let now = Instant::now();
        assert_eq!(instant_at(0, 10_000_000, now), now);
        assert_eq!(instant_at(1001, 1000, now), now, "a time still to come");
    }
}
