//! Plain words for a stream that could not start or ended by itself: what
//! happened, which ports matter and what to try. The raw code comes last,
//! where it helps support without getting in the way.
use super::*;

const DEFAULT_HTTP_PORT: i32 = 47_989;
const DEFAULT_RTSP_PORT: i32 = 48_010;

/// The stages of LiStartConnection that depend on the host or the network.
/// Every other stage only prepares this computer.
const STAGE_NAME_RESOLUTION: i32 = 2;
const STAGE_RTSP_HANDSHAKE: i32 = 4;
const STAGE_CONTROL_STREAM_START: i32 = 8;

/// Returns None when the host ended the stream normally. `http_port` is the
/// one in the host's address, which locates its streaming ports.
pub fn termination_message(error: i32, http_port: u16) -> Option<String> {
    // SAFETY: This lookup reads no connection state.
    let flags = unsafe { (ffi::CORES[0].LiGetPortFlagsFromTerminationErrorCode)(error) };
    let reason = match error {
        0 => return None,
        -100 => "The host connected but sent no video.",
        -101 => {
            "The network lost too much of the video to show a picture. Lower the bitrate or use a wired connection, then reconnect."
        }
        -102 => {
            "The host stopped the stream before the first picture. Check that a display is on and that no protected video is open there, then reconnect."
        }
        -103 => {
            "The host stopped the stream because protected content is on its screen. Close it there, then reconnect."
        }
        -104 => {
            "The host could not convert its picture for streaming. Turn off HDR or stream at the resolution of the host's display."
        }
        _ => {
            "The connection to the host was lost. Check the network and that the host is awake, then reconnect."
        }
    };
    Some(format!(
        "{reason}{} (Error {})",
        port_advice(
            &ffi::CORES[0],
            flags,
            i32::from(http_port) - DEFAULT_HTTP_PORT
        ),
        support_code(error)
    ))
}

pub(super) fn stage_message(
    api: &ffi::CoreApi,
    stage: i32,
    error: i32,
    port_offset: i32,
) -> Option<String> {
    // LiGetStageName directly indexes a static array of STAGE_MAX entries.
    if !(1..12).contains(&stage) {
        return None;
    }
    // SAFETY: The stage was checked above, and C returns a static string.
    let name = unsafe { CStr::from_ptr((api.LiGetStageName)(stage)) }.to_string_lossy();
    // SAFETY: This lookup reads no connection state.
    let mut flags = unsafe { (api.LiGetPortFlagsFromStage)(stage) };
    let reason = match stage {
        STAGE_NAME_RESOLUTION => {
            "The host's address could not be reached. Check that the host is on and that its name or address is right."
        }
        // The handshake reports an HTTP-style status once the host answers,
        // so its ports are open. Socket errors never use this range.
        STAGE_RTSP_HANDSHAKE if (400..500).contains(&error) => {
            flags = 0;
            "The host refused these stream settings. Try another codec or turn off HDR in Preferences."
        }
        STAGE_RTSP_HANDSHAKE if (500..600).contains(&error) => {
            flags = 0;
            "The host could not start the stream. Restart Sunshine there, then try again."
        }
        STAGE_RTSP_HANDSHAKE => "The host did not answer the stream request.",
        STAGE_CONTROL_STREAM_START => "The host did not open the control connection.",
        _ => "This computer could not prepare the stream. Restart Marslight, then try again.",
    };
    Some(format!(
        "{reason}{} ({name}, error {})",
        port_advice(api, flags, port_offset),
        support_code(error)
    ))
}

/// How far this host's ports are from the defaults. Sunshine derives all of
/// them from one base, and common-c reads this same port from the URL.
pub(super) fn port_offset(session_url: &CStr) -> i32 {
    session_url
        .to_str()
        .ok()
        .and_then(|url| url.rsplit_once(':'))
        .and_then(|(_, port)| {
            let digits = port.trim_end_matches(|character: char| !character.is_ascii_digit());
            digits.parse::<u16>().ok()
        })
        .filter(|port| *port != 0)
        .map_or(0, |port| i32::from(port) - DEFAULT_RTSP_PORT)
}

fn port_advice(api: &ffi::CoreApi, flags: u32, port_offset: i32) -> String {
    match join_words(&port_names(api, flags, port_offset)) {
        ports if ports.is_empty() => ports,
        ports => format!(
            " Check that the firewall and router let {ports} through to the host, then try again."
        ),
    }
}

/// common-c only names the default ports, so move each one to this host's.
fn port_names(api: &ffi::CoreApi, flags: u32, port_offset: i32) -> Vec<String> {
    let mut buffer = [0 as c_char; 256];
    // SAFETY: C writes a terminated string within the given buffer length.
    let names = unsafe {
        (api.LiStringifyPortFlags)(
            flags,
            c"|".as_ptr(),
            buffer.as_mut_ptr(),
            buffer.len() as c_int,
        );
        CStr::from_ptr(buffer.as_ptr())
    };
    names
        .to_string_lossy()
        .split('|')
        .filter_map(|name| {
            let (protocol, port) = name.split_once(' ')?;
            let port = port.parse::<i32>().ok()? + port_offset;
            (1..=65_535)
                .contains(&port)
                .then(|| format!("{protocol} {port}"))
        })
        .collect()
}

fn join_words(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// Hosts also report Windows and NVIDIA status values, which are only
/// recognizable in hexadecimal.
fn support_code(error: i32) -> String {
    if (-9_999..=99_999).contains(&error) {
        error.to_string()
    } else {
        format!("{:#010x}", error as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_end_has_no_message() {
        assert_eq!(termination_message(0, 47_989), None);
    }

    #[test]
    fn every_unexpected_end_says_what_happened_and_what_to_do() {
        for (error, reason, remedy, code) in [
            (-100, "sent no video", "UDP 47998 and UDP 48000", "-100"),
            (-101, "lost too much", "Lower the bitrate", "-101"),
            (-102, "before the first picture", "display is on", "-102"),
            (-103, "protected content", "Close it there", "-103"),
            (-104, "could not convert", "Turn off HDR", "-104"),
            (-1, "connection to the host was lost", "reconnect", "-1"),
            (10_054, "connection to the host was lost", "awake", "10054"),
            (
                0x8003_0023_u32 as i32,
                "connection to the host was lost",
                "Check the network",
                "0x80030023",
            ),
        ] {
            let message = termination_message(error, 47_989).unwrap();
            assert!(message.contains(reason), "{message}");
            assert!(message.contains(remedy), "{message}");
            assert!(message.ends_with(&format!("(Error {code})")), "{message}");
        }
    }

    #[test]
    fn failed_stages_name_their_ports_and_keep_the_code_for_support() {
        let api = &ffi::CORES[0];
        for (stage, error, expected) in [
            (
                4,
                10_060,
                "The host did not answer the stream request. Check that the firewall and router let TCP 48010, UDP 48000 and UDP 48010 through to the host, then try again. (RTSP handshake, error 10060)",
            ),
            (
                4,
                400,
                "The host refused these stream settings. Try another codec or turn off HDR in Preferences. (RTSP handshake, error 400)",
            ),
            (
                4,
                500,
                "The host could not start the stream. Restart Sunshine there, then try again. (RTSP handshake, error 500)",
            ),
            (
                8,
                -1,
                "The host did not open the control connection. Check that the firewall and router let UDP 47999 through to the host, then try again. (control stream establishment, error -1)",
            ),
            (
                2,
                11_001,
                "The host's address could not be reached. Check that the host is on and that its name or address is right. (name resolution, error 11001)",
            ),
            (
                1,
                -1,
                "This computer could not prepare the stream. Restart Marslight, then try again. (platform initialization, error -1)",
            ),
        ] {
            assert_eq!(
                stage_message(api, stage, error, 0).as_deref(),
                Some(expected)
            );
        }
        for stage in [i32::MIN, -1, 0, 12, i32::MAX] {
            assert_eq!(stage_message(api, stage, -1, 0), None);
        }
    }

    #[test]
    fn port_advice_follows_a_host_with_its_own_base_port() {
        for api in &ffi::CORES {
            assert_eq!(
                port_names(api, ffi::ML_PORT_FLAG_VALID_MASK, 11),
                [
                    "TCP 47995",
                    "TCP 48000",
                    "TCP 48021",
                    "UDP 48009",
                    "UDP 48010",
                    "UDP 48011",
                    "UDP 48021",
                ]
            );
            assert!(port_names(api, 0, 11).is_empty());
        }
        let message = termination_message(-100, 48_000).unwrap();
        assert!(message.contains("UDP 48009 and UDP 48011"), "{message}");
    }

    #[test]
    fn the_session_url_locates_the_ports_of_this_host() {
        for (url, offset) in [
            (c"rtsp://10.0.0.5:48021", 11),
            (c"rtspenc://10.0.0.5:48010/", 0),
            (c"rtsp://[fe80::1]:47010", -1_000),
            (c"rtsp://studio", 0),
            (c"rtsp://studio:0", 0),
            (c"rtsp://studio:99999", 0),
            (c"", 0),
        ] {
            assert_eq!(port_offset(url), offset, "{url:?}");
        }
    }
}
