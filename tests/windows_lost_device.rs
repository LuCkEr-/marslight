//! A driver update or a reset takes the graphics device away from every
//! window. The renderer has to go on without a panic. These tests give it a
//! window that cannot be shown, and work without a graphics card too.
#![cfg(all(windows, debug_assertions))]

use gpui::{RendererProbe, SharedPicture};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Where the Graphics Tools of Windows are installed, a debug build lists the
/// objects of a device that goes away. The list crashes the process if another
/// thread creates or frees such objects meanwhile.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// With and without DirectComposition, which GPUI can leave out.
fn each_kind_of_window(test: impl Fn(RendererProbe)) {
    let _turn = one_at_a_time();
    for disable_direct_composition in [false, true] {
        let mut window = RendererProbe::new(disable_direct_composition).unwrap();
        window.resize(320, 200).unwrap();
        window.paint(true).unwrap();
        test(window);
    }
}

#[test]
fn a_window_draws_again_after_a_failed_resize() {
    each_kind_of_window(|mut window| {
        let buffer = window.hold_buffer().unwrap();
        window.resize(640, 400).unwrap_err();
        window.paint(false).unwrap_err();
        window.resize(800, 600).unwrap_err();
        drop(buffer);
        // Nothing else has to happen, because Windows sends a size only once.
        window.paint(false).unwrap();
        assert_eq!(window.target_size(), Some((800, 600)));
    });
}

#[test]
fn a_window_waits_for_a_device_that_does_not_come_back_at_once() {
    each_kind_of_window(|mut window| {
        for _ in 0..5 {
            window.fail_to_recover().unwrap_err();
            window.paint(false).unwrap();
            window.paint(true).unwrap();
        }
        window.resize(640, 400).unwrap();
        window.recover().unwrap();
        assert_eq!(window.target_size(), Some((640, 400)));
        window.paint(false).unwrap();
        assert_eq!(window.presented().unwrap(), 1);
    });
}

/// The other tests only replace a device that still works. This one is gone.
#[test]
fn a_window_goes_on_after_its_device_was_removed() {
    let _turn = one_at_a_time();
    for disable_direct_composition in [false, true] {
        let (mut window, remove) = RendererProbe::removable(disable_direct_composition).unwrap();
        window.resize(320, 200).unwrap();
        window.paint(true).unwrap();
        assert!(!window.has_lost_device());
        remove();
        assert!(window.has_lost_device());
        window.paint(true).unwrap_err();
        // The device cannot take the picture, which says nothing about it.
        let picture = SharedPicture::new().unwrap();
        window.paint_shared(&picture).unwrap_err();
        assert!(!picture.rejected());
        // The desktop often changes its size at the same time.
        window.resize(640, 400).unwrap_err();
        window.paint(false).unwrap_err();
        window.fail_to_recover().unwrap_err();
        window.paint(true).unwrap();
        window.recover().unwrap();
        window.paint(false).unwrap();
        window.paint_shared(&picture).unwrap();
        assert_eq!(window.target_size(), Some((640, 400)));
        assert_eq!(window.presented().unwrap(), 2);
    }
}

#[test]
fn a_window_can_close_while_it_waits_for_a_device() {
    each_kind_of_window(|mut window| {
        window.fail_to_recover().unwrap_err();
    });
}

#[test]
fn a_new_device_never_draws_what_the_old_one_had_painted() {
    each_kind_of_window(|mut window| {
        window.recover().unwrap();
        window.repeat_last_scene().unwrap();
        assert_eq!(window.presented().unwrap(), 0, "the old scene was drawn");
        // Nothing in the window has changed, but the new device has no picture.
        window.paint(false).unwrap();
        window.repeat_last_scene().unwrap();
        assert_eq!(window.presented().unwrap(), 2);
    });
}

#[test]
fn a_video_picture_outlasts_the_device_that_showed_it() {
    each_kind_of_window(|mut window| {
        let picture = SharedPicture::new().unwrap();
        window.paint_shared(&picture).unwrap();
        window.recover().unwrap();
        window.paint_shared(&picture).unwrap();
        assert!(!picture.rejected());
        assert_eq!(window.presented().unwrap(), 1);
    });
}

#[test]
fn a_video_picture_that_cannot_be_opened_is_turned_down() {
    each_kind_of_window(|mut window| {
        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let picture = SharedPicture::from_handle(file.into());
        window.paint_shared(&picture).unwrap_err();
        assert!(picture.rejected());
        window.paint(false).unwrap();
    });
}
