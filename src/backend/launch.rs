use crate::protocol::{AudioConfiguration, StreamSettings};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RemoteInputSecrets {
    pub key: [u8; 16],
    pub iv: [u8; 16],
}

impl std::fmt::Debug for RemoteInputSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteInputSecrets").finish_non_exhaustive()
    }
}

impl RemoteInputSecrets {
    pub fn random() -> Self {
        let mut key = [0; 16];
        let mut iv = [0; 16];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut key);
        // GameStream sends only the first four IV bytes as `rikeyid`. The
        // remaining bytes stay zero-initialized in Moonlight Qt and common-c.
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut iv[..4]);
        Self { key, iv }
    }

    pub fn key_hex(self) -> String {
        super::hex::encode(&self.key)
    }

    /// The remote-input stream uses the first four IV bytes as a big-endian
    /// key identifier in the HTTPS launch request. Moonlight sends it signed.
    /// Sunshine takes both forms, but only the signed one is known to work with
    /// GeForce Experience.
    pub fn key_id(self) -> i32 {
        i32::from_be_bytes(self.iv[..4].try_into().expect("four-byte IV prefix"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchOptions {
    pub app_id: u32,
    pub settings: StreamSettings,
    pub secrets: RemoteInputSecrets,
    pub play_audio_on_host: bool,
    pub controller_mask: u32,
    pub persist_gamepads: bool,
    pub gfe_server: bool,
}

impl LaunchOptions {
    pub fn mode(self) -> String {
        let fps = if self.gfe_server && self.settings.fps > 60 {
            0
        } else {
            self.settings.fps
        };
        format!("{}x{}x{fps}", self.settings.width, self.settings.height)
    }

    pub fn parameters(self) -> Vec<(String, String)> {
        let mut params = vec![
            ("additionalStates".into(), "1".into()),
            (
                "sops".into(),
                if self.settings.game_optimizations {
                    "1"
                } else {
                    "0"
                }
                .into(),
            ),
            ("rikey".into(), self.secrets.key_hex()),
            ("rikeyid".into(), self.secrets.key_id().to_string()),
            (
                "localAudioPlayMode".into(),
                if self.play_audio_on_host { "1" } else { "0" }.into(),
            ),
            (
                "surroundAudioInfo".into(),
                surround_audio_info(self.settings.audio).to_string(),
            ),
            (
                "remoteControllersBitmap".into(),
                self.controller_mask.to_string(),
            ),
            ("gcmap".into(), self.controller_mask.to_string()),
            (
                "gcpersist".into(),
                if self.persist_gamepads { "1" } else { "0" }.into(),
            ),
            ("corever".into(), "1".into()),
        ];
        if self.settings.hdr {
            params.extend([
                ("hdrMode".into(), "1".into()),
                ("clientHdrCapVersion".into(), "0".into()),
                ("clientHdrCapSupportedFlagsInUint32".into(), "0".into()),
                (
                    "clientHdrCapMetaDataId".into(),
                    "NV_STATIC_METADATA_TYPE_1".into(),
                ),
                (
                    "clientHdrCapDisplayData".into(),
                    "0x0x0x0x0x0x0x0x0x0x0".into(),
                ),
            ]);
        }
        params
    }
}

fn surround_audio_info(audio: AudioConfiguration) -> u32 {
    match audio {
        AudioConfiguration::Stereo => (0x3 << 16) | 2,
        AudioConfiguration::Surround51 => (0x3f << 16) | 6,
        AudioConfiguration::Surround71 => (0x63f << 16) | 8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_contains_the_input_key() {
        let secrets = RemoteInputSecrets {
            key: [173; 16],
            iv: [201; 16],
        };
        let debug = format!("{secrets:?} {secrets:#?}");
        assert!(!debug.contains("173") && !debug.contains("201"), "{debug}");
    }

    #[test]
    fn launch_parameters_include_remote_input_and_audio_settings() {
        let mut iv = [0; 16];
        iv[..4].copy_from_slice(&[0x01, 0x02, 0x03, 0x04]);
        let options = LaunchOptions {
            app_id: 7,
            settings: StreamSettings {
                audio: AudioConfiguration::Surround71,
                ..StreamSettings::default()
            },
            secrets: RemoteInputSecrets {
                key: [0xabu8; 16],
                iv,
            },
            play_audio_on_host: true,
            controller_mask: 3,
            persist_gamepads: true,
            gfe_server: false,
        };
        assert_eq!(options.mode(), "1920x1080x60");
        let params = options.parameters();
        assert!(
            params
                .iter()
                .any(|(key, value)| key == "sops" && value == "1")
        );
        assert!(
            params
                .iter()
                .any(|(key, value)| key == "rikey" && value.len() == 32)
        );
        assert!(
            params
                .iter()
                .any(|(key, value)| key == "rikeyid" && value == "16909060")
        );
        assert!(
            params
                .iter()
                .any(|(key, value)| key == "surroundAudioInfo" && value == "104792072")
        );
    }

    #[test]
    fn the_key_id_is_sent_as_a_signed_number() {
        for (prefix, expected) in [
            ([0x7f, 0xff, 0xff, 0xff], "2147483647"),
            ([0x80, 0x00, 0x00, 0x00], "-2147483648"),
            ([0xfe, 0xdc, 0xba, 0x98], "-19088744"),
        ] {
            let mut iv = [0; 16];
            iv[..4].copy_from_slice(&prefix);
            let options = LaunchOptions {
                app_id: 1,
                settings: StreamSettings::default(),
                secrets: RemoteInputSecrets { key: [0; 16], iv },
                play_audio_on_host: false,
                controller_mask: 0,
                persist_gamepads: false,
                gfe_server: true,
            };
            let parameters = options.parameters();
            let (_, sent) = parameters.iter().find(|(key, _)| key == "rikeyid").unwrap();
            assert_eq!(sent, expected);
            // Hosts turn the number back into the start of the IV.
            assert_eq!(sent.parse::<i32>().unwrap().to_be_bytes(), prefix);
        }
    }

    #[test]
    fn gfe_launch_uses_zero_fps_for_high_refresh_streams() {
        let settings = StreamSettings {
            fps: 120,
            ..StreamSettings::default()
        };
        let options = LaunchOptions {
            app_id: 1,
            settings,
            secrets: RemoteInputSecrets::random(),
            play_audio_on_host: true,
            controller_mask: 0,
            persist_gamepads: false,
            gfe_server: true,
        };
        assert_eq!(options.mode(), "1920x1080x0");
    }

    #[test]
    fn launch_can_disable_host_game_optimizations() {
        let options = LaunchOptions {
            app_id: 1,
            settings: StreamSettings {
                game_optimizations: false,
                ..StreamSettings::default()
            },
            secrets: RemoteInputSecrets::random(),
            play_audio_on_host: false,
            controller_mask: 0,
            persist_gamepads: false,
            gfe_server: false,
        };
        assert!(
            options
                .parameters()
                .iter()
                .any(|(key, value)| key == "sops" && value == "0")
        );
    }
}
