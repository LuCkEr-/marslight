use super::*;
use crate::fullscreen::FullscreenState;
use marslight::backend::MoonlightApp;

#[test]
fn capture_releases_once_when_the_visible_player_leaves_fullscreen() {
    let mut state = FullscreenState::default();
    assert!(!state.exited(false));
    assert!(!state.exited(true));
    assert!(!state.exited(true));
    assert!(state.exited(false));
    assert!(!state.exited(false));
    // The board, not the native compositor, determines a tile's chrome.
    let fullscreen = tiles(2, Layout::Auto, 3840., 2160., true);
    let windowed = tiles(2, Layout::Auto, 3840., 2160., false);
    assert!(!state.exited(fullscreen[1].fullscreen));
    assert!(state.exited(windowed[1].fullscreen));
}

#[cfg(feature = "audio-output")]
mod spatial_audio {
    use super::super::sound::{grid_routes, window_routes, windows_center};
    use super::*;
    use marslight::{audio::AudioPosition::*, protocol::SoundMix};

    #[test]
    fn speaker_status_follows_mode_mute_and_device_changes() {
        use super::super::sound::SoundMode::*;
        assert_eq!(Single.label(false, false, false, Some(2)), None);
        assert_eq!(Standard.label(true, false, false, Some(2)), None);
        assert_eq!(
            Standard.label(false, false, false, Some(2)),
            Some("Standard")
        );
        let stacked = Spatial(Rear);
        assert_eq!(stacked.label(true, false, false, Some(2)), Some("Stereo"));
        assert_eq!(stacked.label(true, false, false, Some(6)), Some("Surround"));
        assert_eq!(stacked.label(true, false, false, Some(8)), Some("Rear"));
        assert_eq!(stacked.label(true, true, false, Some(6)), Some("Muted"));
        assert_eq!(
            stacked.label(false, false, true, Some(6)),
            Some("Unavailable")
        );
        assert_eq!(stacked.label(false, false, false, None), Some("Connecting"));
        assert_eq!(
            Spatial(Direct).label(false, false, false, Some(6)),
            Some("Full mix")
        );
        assert_eq!(Single.position(), Direct);
        assert_eq!(Standard.position(), Direct);
        assert_eq!(stacked.position(), Rear);
        for (heard, text) in [(true, "Selected"), (false, "Not selected")] {
            let mode = Selected(heard);
            assert_eq!((mode.heard(), mode.position()), (heard, Direct));
            // The board shows by itself which stream is selected.
            assert_eq!(mode.label(true, false, false, Some(2)), None);
            assert_eq!(mode.label(false, false, false, Some(2)), Some(text));
            assert_eq!(mode.label(false, true, false, Some(2)), Some("Muted"));
        }
        assert!([Single, Standard, stacked].iter().all(|mode| mode.heard()));
    }

    /// What each open stream plays, in the order of the board.
    fn modes(group: &mut Players, mix: SoundMix) -> Vec<SoundMode> {
        group.follow_selection();
        let slots = group.items.iter();
        slots
            .map(|slot| group.sound_mode(slot, mix, Rear))
            .collect()
    }

    #[test]
    fn only_the_selected_stream_is_heard_if_the_user_wants_that() {
        use SoundMode::*;
        let mut group = Players::default();
        let open = |group: &mut Players, id| {
            group.reserve(&target(id)).unwrap();
            group.live(HostId(id));
        };
        open(&mut group, 1);
        for mix in [SoundMix::All, SoundMix::Placed, SoundMix::Selected] {
            assert_eq!(modes(&mut group, mix), [Single]);
        }
        open(&mut group, 2);
        open(&mut group, 3);
        assert_eq!(modes(&mut group, SoundMix::All), [Standard; 3]);
        assert_eq!(modes(&mut group, SoundMix::Placed), [Spatial(Rear); 3]);
        for id in [3, 1, 2] {
            group.focused = Some(HostId(id));
            let heard = [1, 2, 3].map(|n| Selected(n == id));
            assert_eq!(modes(&mut group, SoundMix::Selected), heard);
        }
        // Moving a tile takes its sound along.
        group.swap_hosts(HostId(2), HostId(1));
        let heard = [true, false, false].map(Selected);
        assert_eq!(modes(&mut group, SoundMix::Selected), heard);
        // The selection moves on when its stream ends.
        group.remove(HostId(2));
        assert_eq!(
            modes(&mut group, SoundMix::Selected),
            [true, false].map(Selected)
        );
        group.remove(HostId(1));
        assert_eq!(modes(&mut group, SoundMix::Selected), [Single]);
        group.remove(HostId(3));
        assert_eq!(modes(&mut group, SoundMix::Selected), []);
        assert_eq!(group.heard, None);
    }

    #[test]
    fn a_stream_that_still_connects_does_not_silence_the_one_before() {
        use SoundMode::Selected;
        let mut group = Players::default();
        group.reserve(&target(1)).unwrap();
        group.live(HostId(1));
        assert_eq!(modes(&mut group, SoundMix::Selected).len(), 1);
        group.reserve(&target(2)).unwrap();
        let selected = |group: &mut Players| modes(group, SoundMix::Selected);
        assert_eq!(selected(&mut group), [true, false].map(Selected));
        group.live(HostId(2));
        assert_eq!(selected(&mut group), [false, true].map(Selected));

        // Stopping can take seconds, and the other stream still plays.
        group.close(HostId(2));
        assert_eq!(selected(&mut group), [true, false].map(Selected));
        // Nothing plays now, so it is up to the selection alone.
        group.close(HostId(1));
        assert_eq!(selected(&mut group), [false, true].map(Selected));
    }

    #[test]
    fn a_preview_that_is_selected_leaves_the_sound_with_the_stream_before() {
        use SoundMode::Selected;
        let mut group = Players::default();
        for id in 1..=3 {
            group.reserve(&target(id)).unwrap();
            group.live(HostId(id));
        }
        group.plays_nothing(HostId(3));
        let selected = |group: &mut Players| modes(group, SoundMix::Selected);
        // Nobody was heard before, so any stream with sound will do.
        assert_eq!(selected(&mut group), [false, true, false].map(Selected));
        for (id, heard) in [(1, 1), (3, 1), (2, 2), (3, 2)] {
            group.focused = Some(HostId(id));
            let expected = [1, 2, 3].map(|n| Selected(n == heard));
            assert_eq!(selected(&mut group), expected, "{id}");
        }
    }

    #[test]
    fn a_stream_is_heard_even_if_another_one_was_selected_before_it_was_live() {
        use SoundMode::Selected;
        let mut group = Players::default();
        for id in 1..=3 {
            group.reserve(&target(id)).unwrap();
        }
        let selected = |group: &mut Players| modes(group, SoundMix::Selected);
        assert_eq!(selected(&mut group), [false, false, true].map(Selected));
        group.live(HostId(1));
        assert_eq!(selected(&mut group), [true, false, false].map(Selected));
        // It stays with the first one until the selected stream is there.
        group.live(HostId(2));
        assert_eq!(selected(&mut group), [true, false, false].map(Selected));
        group.live(HostId(3));
        assert_eq!(selected(&mut group), [false, false, true].map(Selected));
    }

    #[test]
    fn indicator_reports_the_active_output_and_distinguishes_stereo_fallback() {
        use super::super::sound::assignment;
        assert_eq!(assignment(Front, Some(2)), "Stereo");
        assert_eq!(assignment(Rear, Some(2)), "Stereo");
        assert_eq!(assignment(RearLeft, Some(2)), "Left");
        assert_eq!(assignment(RearRight, Some(6)), "Surround right");
        assert_eq!(assignment(FrontLeft, Some(4)), "Front left");
        assert_eq!(assignment(Front, Some(8)), "Front");
        assert_eq!(assignment(Right, Some(1)), "Mono");
        assert_eq!(assignment(Left, None), "Connecting");
        assert_eq!(assignment(Direct, Some(6)), "Full mix");
    }

    #[test]
    fn speaker_labels_distinguish_51_surround_from_71_rear() {
        use super::super::sound::SoundMode::Spatial;
        for (position, surround, rear) in [
            (Rear, "Surround", "Rear"),
            (RearLeft, "Surround left", "Rear left"),
            (RearRight, "Surround right", "Rear right"),
        ] {
            for inline in [false, true] {
                let label =
                    |channels| Spatial(position).label(inline, false, false, Some(channels));
                assert_eq!(label(6), Some(surround));
                assert_eq!(label(8), Some(rear));
                assert_eq!(label(4), Some(rear));
            }
        }
    }

    #[test]
    fn follows_grid_order_and_the_actual_auto_split() {
        assert_eq!(grid_routes(1, Layout::Rows, 1200., 700.), [Direct; 4]);
        assert_eq!(
            grid_routes(2, Layout::Auto, 1920., 800.),
            [Left, Right, Direct, Direct]
        );
        assert_eq!(
            grid_routes(2, Layout::Rows, 1920., 800.),
            [Front, Rear, Direct, Direct]
        );
        assert_eq!(
            grid_routes(2, Layout::Auto, 900., 1300.),
            [Front, Rear, Direct, Direct]
        );
        assert_eq!(
            grid_routes(2, Layout::Columns, 900., 1300.),
            [Left, Right, Direct, Direct]
        );
        assert_eq!(
            grid_routes(3, Layout::Auto, 1200., 700.),
            [FrontLeft, FrontRight, Rear, Direct]
        );
        assert_eq!(
            grid_routes(4, Layout::Auto, 1200., 700.),
            [FrontLeft, FrontRight, RearLeft, RearRight]
        );
    }

    #[test]
    fn mixed_dpi_windows_use_one_physical_coordinate_space() {
        // The first window is on a 100% display, the second is on a 200%
        // display. Their GPUI logical centers (1800, 400) and (1200, 200)
        // would swap left and right when compared directly.
        let left = windows_center((0., 0.), false, || Some([1500, 200, 600, 400]));
        let right = windows_center((0., 0.), false, || Some([1800, 0, 1200, 800]));
        assert_eq!(left, (1800., 400.));
        assert_eq!(right, (2400., 400.));
        assert_eq!(window_routes(&[left, right]), [Left, Right, Direct, Direct]);
        let moved = windows_center(right, false, || Some([-1900, -20, 1201, 801]));
        assert_eq!(moved, (-1299.5, 380.5));
        assert_eq!(window_routes(&[left, moved]), [Right, Left, Direct, Direct]);
    }

    #[test]
    fn minimize_and_failed_bounds_keep_last_window_center() {
        let last = (1300., 360.);
        assert_eq!(windows_center(last, true, || panic!("minimized")), last);
        for sample in [None, Some([20, 30, 0, 10]), Some([10, 5, 200, 0])] {
            assert_eq!(windows_center(last, false, || sample), last);
        }
        assert_eq!(
            windows_center(last, false, || Some([0, 0, 800, 600])),
            (400., 300.)
        );
    }

    #[test]
    fn separate_windows_use_screen_centers_even_when_moved_across_the_origin() {
        assert_eq!(
            window_routes(&[(852., 54.), (-412., 72.)]),
            [Right, Left, Direct, Direct]
        );
        assert_eq!(
            window_routes(&[(-48., 1100.), (-10., 110.)]),
            [Rear, Front, Direct, Direct]
        );
        assert_eq!(
            window_routes(&[(600., 390.), (-600., 390.), (600., -390.), (-600., -390.)]),
            [RearRight, RearLeft, FrontRight, FrontLeft]
        );
        assert_eq!(
            window_routes(&[(123., 400.), (655., 400.), (370., 830.)]),
            [FrontLeft, FrontRight, Rear, Direct]
        );
        assert_eq!(window_routes(&[(0., 0.); 2]), [Left, Right, Direct, Direct]);
    }
}
use marslight::discovery::{HostAvailability, HostPlatform};

/// A stream from the computer with this number.
pub(crate) fn target(n: u64) -> StreamTarget {
    StreamTarget {
        host: Host {
            id: HostId(n),
            name: format!("PC {n}"),
            uuid: Some(format!("pc-{n}")),
            address: format!("192.0.2.{n}"),
            https_port: None,
            platform: HostPlatform::Linux,
            availability: HostAvailability::Online,
            current_game: None,
            latency_ms: None,
            paired: true,
            mac_address: None,
            nvidia_server_software: false,
            sunshine: true,
        },
        app: MoonlightApp {
            id: 42,
            name: "Desktop".into(),
            hdr_supported: false,
            is_app_collector_game: false,
            hidden: false,
            direct_launch: false,
        },
        settings: StreamSettings::default(),
    }
}

#[test]
fn one_pc_can_fill_the_board_or_share_it_with_another_pc() {
    for assignments in [[1, 1, 1, 1], [1, 1, 2, 2], [1, 1, 1, 2], [1, 2, 3, 4]] {
        let mut group = Players::default();
        for (index, pc) in assignments.into_iter().enumerate() {
            let mut session = target(index as u64 + 1);
            session.host.address = format!("192.0.2.{pc}:{}", 47989 + index * 100);
            group.reserve(&session).unwrap();
        }
        assert_eq!(group.reserve(&target(9)), Err(Refused::Full));
    }
}

#[test]
fn starting_and_live_windows_are_controllable_while_closing_windows_are_not() {
    for (phase, text, controls) in [
        (Phase::Starting, "Connecting", true),
        (Phase::Live, "Live", true),
        (Phase::Closing, "Disconnecting", false),
    ] {
        assert_eq!(phase.label(), text);
        assert_eq!(phase.has_controls(), controls);
        assert_eq!(phase.subtitle("Desktop"), format!("{text} · Desktop"));
    }
}

#[test]
fn closing_streams_keep_their_slot_until_native_stop_completes() {
    let mut group = Players::default();
    for i in 1..=4 {
        group.reserve(&target(i)).unwrap();
    }
    assert_eq!(group.reserve(&target(3)), Err(Refused::Duplicate));
    group.close(HostId(3));
    group.live(HostId(3));
    assert_eq!(group.get(HostId(3)).unwrap().phase, Phase::Closing);
    assert_eq!(group.reserve(&target(5)), Err(Refused::Full));
    group.remove(HostId(3));
    group.reserve(&target(5)).unwrap();
    let mut hosts = vec![target(4).host];
    group.retain_hosts(&mut hosts);
    assert_eq!(hosts.len(), 4);
}

fn fail(group: &mut Players, target: StreamTarget, reason: &str) {
    group.fail(target, Adjustments::default(), reason.into());
}

#[test]
fn every_failed_stream_keeps_its_own_reason_until_it_is_handled() {
    let start = Instant::now();
    let later = start + BRIEF;
    let mut group = Players::default();
    for i in 1..=3 {
        group.reserve(&target(i)).unwrap();
    }
    for (i, reason) in [(1, "No video"), (2, "Host asleep")] {
        let slot = group.remove(HostId(i)).unwrap();
        fail(&mut group, slot.target, reason);
    }
    let shown = |group: &Players, fullscreen, now| {
        group
            .failures(fullscreen, now)
            .map(Failure::message)
            .collect::<Vec<_>>()
    };
    let both = ["PC 1 · No video", "PC 2 · Host asleep"];
    // Whoever was away still has the full time to read them.
    assert_eq!(shown(&group, true, start), both);
    assert!(group.failures_seen(start));
    assert!(!group.failures_seen(start + BRIEF / 2));
    // Full screen returns to the pictures, and F11 still finds the reasons.
    assert!(shown(&group, true, later).is_empty());
    assert_eq!(shown(&group, false, later), both);

    // A later failure of the same host replaces the first one.
    fail(&mut group, target(1), "Refused");
    assert!(group.failures_seen(later));
    assert_eq!(shown(&group, true, later), ["PC 1 · Refused"],);
    // Opening the stream again settles its failure.
    group.reserve(&target(1)).unwrap();
    assert_eq!(shown(&group, false, later), ["PC 2 · Host asleep"]);
    let failure = group.take_failure(HostId(2)).unwrap();
    assert_eq!(
        (failure.target.app.id, failure.target.host.id),
        (42, HostId(2))
    );
    assert!(shown(&group, false, later).is_empty());
    assert!(group.take_failure(HostId(2)).is_none());

    // The library takes over whatever the board still had to say.
    fail(&mut group, target(3), "No video");
    fail(&mut group, target(2), "Host asleep");
    let mut notice = Some("PC 4 is awake.".into());
    group.hand_over(&mut notice);
    let both = "PC 3 · No video\nPC 2 · Host asleep";
    assert_eq!(notice.as_deref(), Some(both));
    assert!(group.failures.is_empty() && group.tells(&notice));

    // One more does not hide those that nobody dismissed.
    fail(&mut group, target(4), "Refused");
    group.hand_over(&mut notice);
    let all = format!("{both}\nPC 4 · Refused");
    assert_eq!(notice.as_ref(), Some(&all));
    assert!(group.tells(&Some(format!("{all}. PC 1 is awake."))));
    assert!(!group.tells(&None));
    fail(&mut group, target(1), "Refused");
    notice = None;
    group.hand_over(&mut notice);
    assert_eq!(notice.as_deref(), Some("PC 1 · Refused"));
}

#[test]
fn a_launch_that_was_left_is_told_from_a_stream_that_ran() {
    use StreamEnd::*;
    let failed = Failed("No answer".into());
    for (end, before) in [
        (Disconnect, Abandoned),
        (HostEnded, HostEnded),
        (failed.clone(), failed),
    ] {
        assert_eq!(end.before_the_stream(), before);
    }
}

/// Streams that end one after the other, each with an ID, its own choice to
/// quit and whether it failed. Returns what the library does after each.
fn endings(library: Situation, streams: &[(u64, bool, bool)]) -> Vec<Next> {
    let mut group = Players::default();
    for (id, exit_after_stream, _) in streams {
        let mut target = target(*id);
        target.settings.exit_after_stream = *exit_after_stream;
        group.reserve(&target).unwrap();
    }
    streams
        .iter()
        .map(|(id, _, failed)| {
            let slot = group.remove(HostId(*id)).unwrap();
            let next = group.after(&slot.target.settings, *failed, library);
            if *failed {
                fail(&mut group, slot.target, "No video");
            }
            next
        })
        .collect()
}

const BOARD: Situation = Situation {
    closing: false,
    busy: false,
    page: Page::Streams,
    selected: true,
    unread: false,
};

#[test]
fn marslight_exits_with_its_last_stream_unless_that_one_failed() {
    use Next::*;
    for (streams, expected) in [
        (&[(1, true, false)][..], &[Exit][..]),
        (&[(1, true, true)], &[Refresh]),
        (&[(1, false, false)], &[Refresh]),
        (
            &[(1, true, false), (2, true, false), (3, true, false)],
            &[Stay, Stay, Exit],
        ),
        (&[(1, true, false), (2, true, true)], &[Stay, Refresh]),
        // Nobody could read why the first one failed.
        (&[(1, true, true), (2, true, false)], &[Stay, Refresh]),
        // Each stream keeps the choice it was opened with.
        (&[(1, true, false), (2, false, false)], &[Stay, Refresh]),
        (&[(1, false, false), (2, true, false)], &[Stay, Exit]),
    ] {
        assert_eq!(endings(BOARD, streams), expected, "{streams:?}");
    }
}

#[test]
fn work_in_the_library_goes_on_when_the_last_stream_ends() {
    use Next::*;
    let quits = [(1, true, false)];
    for page in [Page::Monitors, Page::Preferences, Page::Add, Page::Pairing] {
        assert_eq!(endings(Situation { page, ..BOARD }, &quits), [Stay]);
    }
    let page = Page::Library;
    for (busy, selected, exit_after_stream, expected) in [
        (false, true, true, Exit),
        (false, false, true, Exit),
        (false, true, false, Refresh),
        // Another computer is on screen.
        (false, false, false, Stay),
        (true, true, true, Stay),
    ] {
        let library = Situation {
            closing: false,
            busy,
            page,
            selected,
            unread: false,
        };
        let streams = [(1, exit_after_stream, false)];
        assert_eq!(endings(library, &streams), [expected]);
    }
}

#[test]
fn a_stream_that_ends_behind_the_library_leaves_the_others_running() {
    use Next::*;
    let streams = [(1, true, false), (2, true, false), (3, true, false)];
    for (selected, unread, expected) in [
        (true, false, [Refresh, Refresh, Exit]),
        (false, false, [Stay, Stay, Exit]),
        // The notice says why one before them failed.
        (true, true, [Refresh, Refresh, Refresh]),
        (false, true, [Stay, Stay, Stay]),
    ] {
        let library = Situation {
            page: Page::Library,
            selected,
            unread,
            ..BOARD
        };
        assert_eq!(endings(library, &streams), expected);
    }
}

#[test]
fn a_failure_keeps_the_app_open_until_it_is_dismissed_or_settled() {
    let mut group = Players::default();
    let mut chosen = target(2);
    chosen.settings.exit_after_stream = true;
    let end = |group: &mut Players| {
        group.reserve(&chosen).unwrap();
        group.remove(HostId(2)).unwrap();
        group.after(&chosen.settings, false, BOARD)
    };
    fail(&mut group, target(1), "No video");
    assert_eq!(end(&mut group), Next::Refresh);
    group.take_failure(HostId(1));
    assert_eq!(end(&mut group), Next::Exit);
    // A new stream of the computer that failed settles it as well.
    fail(&mut group, chosen.clone(), "No video");
    assert_eq!(end(&mut group), Next::Exit);
}

#[test]
fn a_closed_window_waits_for_every_stream_and_then_leaves() {
    use Next::*;
    for page in [Page::Streams, Page::Library, Page::Preferences] {
        // Closing clears the notice. What it says since then is that an app
        // did not quit.
        for (unread, last) in [(false, Exit), (true, KeepOpen)] {
            let library = Situation {
                closing: true,
                busy: true,
                page,
                selected: false,
                unread,
            };
            for quit in [false, true] {
                let streams = [(1, quit, true), (2, quit, false), (3, quit, true)];
                let next = endings(library, &streams);
                assert_eq!(next[..2], [Stay, Stay]);
                assert_eq!(next[2], last);
            }
        }
    }
}

#[test]
fn a_reconnect_without_a_free_slot_keeps_the_reason_and_its_button() {
    let mut group = Players::default();
    let mut lost = target(1);
    lost.host.current_game = Some(7);
    fail(&mut group, lost, "No video");
    for i in 2..=5 {
        group.reserve(&target(i)).unwrap();
    }
    let (again, _) = group.retry(HostId(1)).unwrap();
    // The host decides whether the app still runs.
    assert_eq!((again.app.id, again.host.current_game), (42, None));
    assert_eq!(group.reserve(&again), Err(Refused::Full));
    let shown = group.failures(false, Instant::now()).map(Failure::message);
    assert_eq!(shown.collect::<Vec<_>>(), ["PC 1 · No video"]);

    group.remove(HostId(5));
    let (again, _) = group.retry(HostId(1)).unwrap();
    group.reserve(&again).unwrap();
    assert!(group.retry(HostId(1)).is_none());
    assert_eq!(group.failures(false, Instant::now()).count(), 0);
}

#[test]
fn a_reconnect_brings_back_what_the_user_changed_on_the_stream() {
    let mut group = Players::default();
    let changed = Adjustments {
        #[cfg(feature = "audio-output")]
        muted: true,
        statistics: true,
        pointer_hidden: true,
    };
    group.fail(target(1), changed, "No video".into());
    group.fail(target(2), Adjustments::default(), "No video".into());
    assert_eq!(group.retry(HostId(1)).unwrap().1, changed);
    assert_eq!(group.retry(HostId(2)).unwrap().1, Adjustments::default());
}

#[test]
fn a_stream_opens_in_the_window_mode_that_the_library_has_now() {
    for separate_windows in [false, true] {
        let mut requested = target(1);
        requested.settings.separate_windows = !separate_windows;
        requested.settings.fps = 75;
        let library = StreamSettings {
            separate_windows,
            ..Default::default()
        };
        follow_window_mode(&mut requested, &library);
        assert_eq!(requested.settings.separate_windows, separate_windows);
        // Every other option still comes from the request.
        assert_eq!(requested.settings.fps, 75);
    }
}

#[test]
fn drag_to_swap_follows_source_and_tolerates_a_disconnect_during_drag() {
    let mut p = Players::default();
    for i in 1..=4 {
        p.reserve(&target(i)).unwrap();
    }
    p.swap_hosts(HostId(1), HostId(4));
    assert_eq!(p.focused, Some(HostId(1)));
    assert_eq!(p.items[3].host.id, HostId(1));
    assert_eq!(p.items[0].host.id, HostId(4));
    p.remove(HostId(3));
    p.swap_hosts(HostId(2), HostId(3));
    assert_eq!(p.focused, Some(HostId(1)));
    assert_eq!(p.items[1].host.id, HostId(2));
}

#[test]
fn rearrange_and_zoom_preserve_connection_and_selection_by_id() {
    let mut p = Players::default();
    for i in 1..=4 {
        p.reserve(&target(i)).unwrap();
    }
    p.shift(-1);
    assert_eq!(p.focused, Some(HostId(4)));
    assert_eq!(p.items[2].host.id, HostId(4));
    p.toggle_zoom();
    p.remove(HostId(2));
    assert_eq!(p.zoom, Some(HostId(4)));
    p.remove(HostId(4));
    assert_eq!(p.zoom, None);
    assert_eq!(p.focused, Some(HostId(3)));
    p.reserve(&target(5)).unwrap();
    assert_eq!(p.focused, Some(HostId(5)));
    assert_eq!(p.zoom, None);
}

#[test]
fn tiles_are_disjoint_and_inside_viewport_in_every_layout() {
    for layout in [Layout::Auto, Layout::Rows, Layout::Columns] {
        for (w, h) in [(920., 600.), (1181., 761.), (900., 1430.), (3840., 2160.)] {
            for n in 1..=4 {
                let tiles = tiles(n, layout, w, h, false);
                assert_eq!(tiles.len(), n);
                for (i, t) in tiles.iter().enumerate() {
                    assert!(t.x >= 0. && t.y >= HEADER && t.x + t.w <= w && t.y + t.h <= h);
                    assert!(t.w >= 420. && t.h >= 245.);
                    for u in &tiles[..i] {
                        assert!(
                            t.x + t.w <= u.x
                                || u.x + u.w <= t.x
                                || t.y + t.h <= u.y
                                || u.y + u.h <= t.y
                        );
                    }
                    assert_eq!(t.local((t.x + 17., t.y + 39.)), (17., 39.));
                }
            }
        }
    }
}

#[cfg(video_player)]
#[test]
fn capture_follows_the_actual_letterboxed_image_on_the_bottom_right() {
    let tile = tiles(4, Layout::Auto, 1286., 874., false)[3];
    let area = tile.video_region((640, 360));
    assert_eq!(area.origin, gpui::point(px(646.), px(514.)));
    assert_eq!(area.size, size(px(640.), px(360.)));
    let square = tile.video_region((800, 800));
    assert_eq!(square.origin, gpui::point(px(786.), px(514.)));
    assert_eq!(square.size, size(px(360.), px(360.)));
}

#[test]
fn split_follows_available_screen_space_and_can_be_overridden() {
    assert_eq!(tiles(2, Layout::Auto, 1920., 800., false)[1].y, HEADER);
    assert_eq!(tiles(2, Layout::Auto, 920., 1200., false)[1].x, 0.);
    assert_eq!(tiles(2, Layout::Columns, 920., 1200., false)[1].y, HEADER);
    assert_eq!(tiles(2, Layout::Rows, 1920., 800., false)[1].x, 0.);
    assert_eq!(tiles(2, Layout::Auto, 1200., 760., false)[1].y, HEADER);
    assert_eq!(tiles(2, Layout::Auto, 1200., 760., true)[1].x, 0.);
}

#[test]
fn fullscreen_tiles_use_every_pixel_except_the_empty_half_of_a_three_way_split() {
    for (w, h) in [(3840., 2160.), (1181., 761.)] {
        for layout in [Layout::Auto, Layout::Rows, Layout::Columns] {
            for n in 1..=4 {
                let grid = tiles(n, layout, w, h, true);
                assert_eq!(grid.len(), n);
                assert_eq!(grid[0].local((0., 0.)), (0., 0.));
                let last = grid.last().unwrap();
                assert_eq!(last.y + last.h, h);
                if n == 3 {
                    assert_eq!(last.x, ((w - last.w) / 2.).floor());
                } else {
                    assert_eq!(last.x + last.w, w);
                }
                if n >= 3 || (n == 2 && layout == Layout::Columns) {
                    assert_eq!(grid[0].w, grid[1].x);
                    assert_eq!(grid[1].x + grid[1].w, w);
                }
                if n >= 3 || (n == 2 && layout == Layout::Rows) {
                    assert_eq!(grid[0].h, last.y);
                }
            }
        }
    }
}

#[cfg(video_player)]
#[test]
fn fullscreen_capture_matches_4k_quadrants_and_preserves_letterboxing() {
    for (i, tile) in tiles(4, Layout::Auto, 3840., 2160., true)
        .iter()
        .enumerate()
    {
        let x = (i % 2) as f32 * 1920.;
        let y = (i / 2) as f32 * 1080.;
        let area = tile.video_region((640, 360));
        assert_eq!(area.origin, gpui::point(px(x), px(y)));
        assert_eq!(area.size, size(px(1920.), px(1080.)));
        let square = tile.video_region((800, 800));
        assert_eq!(square.origin, gpui::point(px(x + 420.), px(y)));
        assert_eq!(square.size, size(px(1080.), px(1080.)));
    }
}
