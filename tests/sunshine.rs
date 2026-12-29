//! Run with MARSLIGHT_QA_DIR set to a disposable paired profile and a
//! loopback Sunshine instance on port 48000, with Desktop as an app.
#![cfg(feature = "software-video")]
use marslight::{
    backend::{FileIdentityStore, HostManager, MoonlightHttpClient, RemoteInputSecrets},
    config::AppConfig,
    native_runtime::{NativeRuntimeEvent, NativeStreamRuntime},
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires an isolated local Sunshine instance and paired profile"]
fn desktop_decodes_sixty_frames_before_and_after_resume() {
    let dir = PathBuf::from(std::env::var_os("MARSLIGHT_QA_DIR").expect("set MARSLIGHT_QA_DIR"));
    let config = AppConfig::load(dir.join("config.toml")).unwrap();
    let identity = FileIdentityStore::new(dir.join("identity.toml"))
        .load()
        .unwrap()
        .unwrap();
    let host = "127.0.0.1:48000";
    let settings = config.stream;
    let manager = HostManager::new(config).with_identity(identity);
    let id = manager
        .apps(host)
        .unwrap()
        .into_iter()
        .find(|app| app.name == "Desktop")
        .expect("Desktop app")
        .id;
    // Require a fresh launch. Never quit an existing fixture session to set up a test.
    let server = MoonlightHttpClient::new(host.parse().unwrap()).unwrap();
    let idle = || {
        server
            .server_info()
            .unwrap()
            .current_game
            .unwrap_or_default()
            == 0
    };
    assert!(idle(), "start with an idle test instance");
    for resumed in [false, true] {
        let secrets = RemoteInputSecrets::random();
        let launch = if resumed {
            manager.resume_stream(host, id, settings, secrets)
        } else {
            manager.launch_stream(host, id, settings, secrets)
        }
        .unwrap();
        if resumed {
            assert_eq!(
                launch.server_info.current_game,
                Some(id),
                "disconnect must leave the same Desktop session running"
            );
        } else {
            assert_eq!(launch.server_info.current_game.unwrap_or_default(), 0);
        }
        let stream = NativeStreamRuntime::start_from_launch(host, settings, &launch).unwrap();
        assert!(stream.is_loopback());
        let start = Instant::now();
        let mut previous = None;
        let mut presented = 0;
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(25),
                "timeout waiting for a frame"
            );
            match stream.try_recv() {
                Some(NativeRuntimeEvent::DecodedFrame(frame)) => {
                    assert!(frame.width > 0 && frame.height > 0);
                    assert_eq!(
                        frame.pixels.into_rgba().unwrap().len(),
                        frame.width as usize * frame.height as usize * 4
                    );
                    let sequence = (frame.presentation_time_us, frame.frame_number);
                    assert!(previous.is_none_or(|last| sequence > last));
                    previous = Some(sequence);
                    presented += 1;
                    if presented == 60 {
                        break;
                    }
                }
                Some(NativeRuntimeEvent::StartFailed(error)) => panic!("startup failed {error}"),
                Some(NativeRuntimeEvent::MediaFailed(error)) => panic!("decode failed {error}"),
                Some(NativeRuntimeEvent::Core(marslight::session::NativeEvent::StageFailed {
                    stage,
                    error,
                })) => panic!("stage {stage} failed {error}"),
                Some(NativeRuntimeEvent::Core(
                    marslight::session::NativeEvent::ConnectionTerminated(error),
                )) => panic!("stream stopped {error}"),
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        stream.stop();
    }
    manager
        .quit_running(host, id)
        .expect("quit the fixture Desktop");
    assert!(
        idle(),
        "the test must leave the host ready for another launch"
    );
}
