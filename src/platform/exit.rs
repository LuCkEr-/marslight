//! How the process ends under Linux.

use std::{ffi::c_int, io::Write};

unsafe extern "C" {
    fn _exit(status: c_int) -> !;
}

/// Ends the process without the exit handlers of the libraries in it. A launch
/// that nobody waits for any more can still ask the GPU what it decodes, and
/// NVIDIA's handlers take the driver away under that thread. Windows ends every
/// other thread before a driver learns of the exit.
///
/// Call it last, when everything is saved. Files and pipes close by themselves,
/// and only what is still in the buffer of the standard output has to be written.
pub fn exit_at_once() -> ! {
    let _ = std::io::stdout().flush();
    // SAFETY: takes a number and never returns, so nothing after it can rely on
    // state that the skipped handlers would have cleaned up.
    unsafe { _exit(0) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    unsafe extern "C" {
        fn atexit(handler: extern "C" fn()) -> c_int;
    }

    extern "C" fn fail() {
        // SAFETY: as in `exit_at_once`.
        unsafe { _exit(3) }
    }

    /// The test starts itself again and ends that process.
    #[test]
    fn a_driver_that_fails_in_its_exit_handler_does_no_harm() {
        const ENDS: &str = "MARSLIGHT_TEST_ENDS";
        if std::env::var_os(ENDS).is_some() {
            // SAFETY: the handler is a function of this program without state.
            assert_eq!(unsafe { atexit(fail) }, 0);
            print!("everything is written");
            exit_at_once();
        }
        let name = "platform::exit::tests::a_driver_that_fails_in_its_exit_handler_does_no_harm";
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(ENDS, "1")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        let printed = String::from_utf8_lossy(&output.stdout);
        assert!(printed.ends_with("everything is written"), "{printed}");
    }
}
