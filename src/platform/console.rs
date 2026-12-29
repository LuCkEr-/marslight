//! Whether anybody reads what the program prints.

#[cfg(target_os = "windows")]
unsafe extern "system" {
    fn GetConsoleProcessList(processes: *mut u32, capacity: u32) -> u32;
    fn FreeConsole() -> i32;
}

#[cfg(target_os = "windows")]
fn is_private_console(count: u32, first_process: u32) -> bool {
    count == 1 && first_process == std::process::id()
}

#[cfg(target_os = "windows")]
fn has_private_console() -> bool {
    let mut processes = [0; 2];
    // SAFETY: the buffer is writable for exactly the reported capacity.
    let count = unsafe { GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) };
    is_private_console(count, processes[0])
}

/// The manifest stops Windows 11 24H2 and later from creating a console for
/// the CLI-capable executable. Earlier versions still do when Explorer
/// starts it. Detach before the first window opens and leave shared terminal
/// sessions untouched.
#[cfg(target_os = "windows")]
pub fn detach_private_console() {
    if has_private_console() {
        // SAFETY: this only detaches the calling process from its console.
        unsafe { FreeConsole() };
    }
}

/// Windows leaves the handle empty or invalid without a console or a pipe.
#[cfg(target_os = "windows")]
fn has_reader(handle: isize, console: bool, private_console: bool) -> bool {
    !matches!(handle, 0 | -1) && !(console && private_console)
}

/// Whether a desktop shortcut started this process, so that nobody sees what
/// it prints. A script that reads the errors counts as a terminal.
pub fn started_from_shortcut() -> bool {
    use std::io::IsTerminal;
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::io::AsRawHandle;
        let stderr = std::io::stderr();
        !has_reader(
            stderr.as_raw_handle() as isize,
            stderr.is_terminal(),
            has_private_console(),
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        use std::os::unix::fs::FileTypeExt;
        let read_by_script = std::fs::metadata("/dev/fd/2")
            .is_ok_and(|output| output.file_type().is_fifo() || output.is_file());
        !read_by_script
            && !std::io::stdin().is_terminal()
            && !std::io::stdout().is_terminal()
            && !std::io::stderr().is_terminal()
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    #[test]
    fn gui_keeps_the_callers_console() {
        let me = std::process::id();
        assert!(super::is_private_console(1, me));
        assert!(!super::is_private_console(0, me));
        assert!(!super::is_private_console(2, me));
        assert!(!super::is_private_console(1, me.wrapping_add(1)));
    }

    #[test]
    fn a_shortcut_has_nobody_to_read_its_error() {
        for (handle, console, private, read) in [
            (0, false, false, false),
            (-1, false, false, false),
            (84, true, true, false),
            (84, true, false, true),
            (84, false, false, true),
            (84, false, true, true),
        ] {
            assert_eq!(super::has_reader(handle, console, private), read);
        }
    }
}
