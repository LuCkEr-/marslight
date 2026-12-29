//! Stands in for the module `player` in a build that cannot decode video. The
//! type has no values, so the compiler knows that there never is a player to
//! look after.

use crate::{library::Library, players, scene_images};
use gpui::{Context, Render, Window, prelude::*};
use marslight::{backend::HostManager, cli::StreamTarget};

pub(super) enum Player {}

impl Player {
    pub(super) fn new(
        _: StreamTarget,
        _: gpui::WeakEntity<Library>,
        _: HostManager,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Self {
        unreachable!("HAS_PLAYER keeps every stream from opening")
    }

    fn never<T>(&self) -> T {
        match *self {}
    }

    pub(super) fn disconnect(&mut self, _: &mut Context<Self>) {
        self.never()
    }

    pub(super) fn focus(&self, _: &mut Window) {
        self.never()
    }

    pub(super) fn key_beside(
        &mut self,
        _: &gpui::KeyDownEvent,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.never()
    }

    #[cfg(feature = "audio-output")]
    pub(super) fn is_preview(&self) -> bool {
        self.never()
    }

    pub(super) fn adjustments(&self) -> players::Adjustments {
        self.never()
    }

    pub(super) fn adjust(&mut self, _: players::Adjustments) {
        self.never()
    }

    pub(super) fn set_solo(&mut self, _: bool) {
        self.never()
    }

    pub(super) fn set_f11_fullscreen(&mut self, _: bool) {
        self.never()
    }

    pub(super) fn place(&mut self, _: players::Tile, _: bool) {
        self.never()
    }

    pub(super) fn sync_input(&mut self, _: bool, _: bool, _: &mut Window, _: &mut Context<Self>) {
        self.never()
    }

    pub(super) fn take_scene(&mut self) -> scene_images::SceneImages {
        self.never()
    }

    #[cfg(feature = "audio-output")]
    pub(super) fn sound_center(&self) -> (f32, f32) {
        self.never()
    }

    #[cfg(feature = "audio-output")]
    pub(super) fn set_sound_mode(&mut self, _: players::SoundMode, _: &mut Context<Self>) {
        self.never()
    }
}

impl Render for Player {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.never::<gpui::Empty>()
    }
}
