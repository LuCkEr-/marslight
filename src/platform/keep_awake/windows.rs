//! Windows keeps one state for each thread.

use std::{cell::Cell, marker::PhantomData};

const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
const ES_CONTINUOUS: u32 = 0x8000_0000;

unsafe extern "system" {
    fn SetThreadExecutionState(execution_state: u32) -> u32;
}

thread_local! {
    static REQUESTS: Cell<u32> = const { Cell::new(0) };
}

pub(super) struct Request {
    accepted: bool,
    /// It counts on the thread that made it, so it has to end there.
    _thread: PhantomData<*const ()>,
}

impl Request {
    pub(super) fn start() -> Self {
        REQUESTS.set(REQUESTS.get() + 1);
        let state = ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED;
        Self {
            accepted: set_state(state) != 0,
            _thread: PhantomData,
        }
    }

    pub(super) fn answer(&self) -> Option<Result<(), String>> {
        Some(if self.accepted {
            Ok(())
        } else {
            Err("Windows did not accept the request.".into())
        })
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        REQUESTS.set(REQUESTS.get() - 1);
        if REQUESTS.get() == 0 {
            set_state(ES_CONTINUOUS);
        }
    }
}

/// Returns the previous state, which is never 0.
fn set_state(state: u32) -> u32 {
    // SAFETY: takes documented flags and no pointers.
    unsafe { SetThreadExecutionState(state) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_display_stays_on_until_the_last_of_several_streams_has_ended() {
        let stays_on = || {
            let state = set_state(ES_CONTINUOUS);
            set_state(state);
            state & (ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) != 0
        };
        assert!(!stays_on());
        let mut streams = [(); 4].map(|()| Some(Request::start()));
        assert!(streams.iter().flatten().all(|stream| stream.accepted));
        for ended in [2, 0, 3, 1] {
            assert!(stays_on());
            streams[ended] = None;
        }
        assert!(!stays_on());
        let again = Request::start();
        assert!(stays_on());
        drop(again);
        assert!(!stays_on());
    }
}
