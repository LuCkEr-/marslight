//! Which sound device plays the streams, in words for the interface.

use std::sync::LazyLock;

pub(super) static SOUND_OUTPUT: LazyLock<SoundOutput> = LazyLock::new(|| {
    SoundOutput::for_platform(
        cfg!(windows),
        std::env::var_os("MARSLIGHT_WASAPI_ENDPOINT").as_deref(),
    )
});

pub(super) enum SoundOutput {
    Default,
    WasapiOverride,
}

impl SoundOutput {
    fn for_platform(windows: bool, endpoint: Option<&std::ffi::OsStr>) -> Self {
        // Even an empty ID overrides the default and fails device selection.
        // Keep only the routing mode, never the ID, in the UI.
        if windows && endpoint.is_some() {
            Self::WasapiOverride
        } else {
            Self::Default
        }
    }

    pub(super) fn help(&self) -> &'static str {
        match self {
            Self::Default => {
                "Marslight uses your default sound device. A preview of this computer mutes the stream to prevent feedback."
            }
            Self::WasapiOverride => {
                "Marslight uses the sound device specified by MARSLIGHT_WASAPI_ENDPOINT. A preview of this computer mutes the stream to prevent feedback."
            }
        }
    }

    #[cfg(any(test, all(video_player, feature = "audio-output")))]
    fn unavailable(&self) -> &'static str {
        match self {
            Self::Default => "Audio unavailable. Check your output device.",
            Self::WasapiOverride => "Audio unavailable. Check MARSLIGHT_WASAPI_ENDPOINT.",
        }
    }

    #[cfg(all(video_player, feature = "audio-output"))]
    pub(super) fn failed(&self, fault: marslight::audio::AudioFault) -> &'static str {
        use marslight::audio::AudioFault::*;
        match fault {
            NoDevice => self.unavailable(),
            Device => "Your sound device could not be used. Marslight keeps trying.",
            Format => "The host sent an unsupported sound format. Choose Stereo and reconnect.",
            Decoder => "The sound from this host cannot be decoded. Reconnect to try again.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wasapi_override_explains_the_selected_device_without_exposing_its_id() {
        for id in ["private-device-id", ""] {
            let output = SoundOutput::for_platform(true, Some(id.as_ref()));
            assert!(output.help().contains("MARSLIGHT_WASAPI_ENDPOINT"));
            assert!(output.help().contains("prevent feedback"));
            assert!(!output.help().contains("private-device-id"));
            assert_eq!(
                output.unavailable(),
                "Audio unavailable. Check MARSLIGHT_WASAPI_ENDPOINT."
            );
        }
    }

    #[test]
    fn wasapi_override_does_not_change_default_or_linux_messages() {
        for output in [
            SoundOutput::for_platform(true, None),
            SoundOutput::for_platform(false, Some("ignored".as_ref())),
        ] {
            assert_eq!(
                output.help(),
                "Marslight uses your default sound device. A preview of this computer mutes the stream to prevent feedback."
            );
            assert_eq!(
                output.unavailable(),
                "Audio unavailable. Check your output device."
            );
        }
    }

    #[test]
    #[cfg(all(video_player, feature = "audio-output"))]
    fn only_a_missing_device_asks_to_check_the_output() {
        use marslight::audio::AudioFault::*;
        let output = SoundOutput::for_platform(true, None);
        assert_eq!(output.failed(NoDevice), output.unavailable());
        for (fault, advice) in [
            (Device, "keeps trying"),
            (Format, "Choose Stereo"),
            (Decoder, "Reconnect"),
        ] {
            assert!(output.failed(fault).contains(advice));
            assert!(!output.failed(fault).contains("Check your output"));
        }
    }
}
