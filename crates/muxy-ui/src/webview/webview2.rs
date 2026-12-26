mod environment;
mod host;
mod keys;
mod page;

use std::path::Path;
use std::rc::Rc;

use async_channel::Receiver;
use gpui::{Bounds, CursorStyle, Keystroke, Pixels, Rgba, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

use self::host::Host;
use self::page::Page;
use super::{AssetResult, Cover, Event, Failure, Pointer, assets::Source, rules};
use crate::{ServiceError, Support};

pub const CAPABILITY: Support<Failure> = Ok(());
pub(super) const DRAWN_BY_APP: bool = false;

pub(super) fn probe() -> Support<Failure> {
    environment::runtime().map_err(ServiceError::Unavailable)
}

pub(super) fn set_data_directory(directory: &Path) {
    environment::set_data_directory(directory);
}

#[derive(Debug)]
pub(super) enum Spare {}

impl Spare {
    pub(super) fn new() -> Result<Self, ServiceError> {
        Err(ServiceError::Unsupported)
    }

    pub(super) fn ready(&self) -> bool {
        match *self {}
    }
}

#[derive(Debug)]
pub(super) struct NativeWebview(Rc<Page>);

impl NativeWebview {
    pub(super) fn new(
        window: &Window,
        _spare: Option<Spare>,
        source: Source,
        script: &str,
        background: Rgba,
    ) -> Result<(Self, Receiver<Event>), ServiceError> {
        Self::open(native_window(window)?, source, script, background)
            .map_err(ServiceError::Unavailable)
    }

    fn open(
        parent: HWND,
        source: Source,
        script: &str,
        background: Rgba,
    ) -> Result<(Self, Receiver<Event>), String> {
        let (page, events) = Page::open(parent, source, script, background)?;
        Ok((Self(page), events))
    }

    pub(super) fn set_shortcuts(&self, modal: bool, shortcuts: Rc<Vec<Keystroke>>) {
        self.0.set_shortcuts(modal, shortcuts);
    }

    pub(super) fn set_focused(&self, focused: bool) {
        self.0.host.set_focused(focused);
    }

    pub(super) fn take_click(&self) -> bool {
        rules::take_click(self.0.host.last_click())
    }

    pub(super) fn set_grips(&self, grips: &[(Bounds<Pixels>, CursorStyle)]) {
        self.0
            .host
            .place(|placement| placement.grips = grips.iter().map(|(grip, _)| *grip).collect());
    }

    pub(super) fn set_mouse_passthrough(&self, enabled: bool) {
        self.0
            .host
            .place(|placement| placement.passthrough = enabled);
    }

    pub(super) fn set_hit_regions(&self, regions: Option<&[Bounds<Pixels>]>) {
        self.0
            .host
            .place(|placement| placement.hit_regions = regions.map(<[_]>::to_vec));
    }

    pub(super) fn move_to_window(&self, window: &Window) -> Result<(), String> {
        self.0.host.move_to(native_window(window)?)
    }

    pub(super) fn order_front(views: &[&Self]) {
        let hosts: Vec<_> = views.iter().map(|view| &view.0.host).collect();
        Host::order_front(&hosts);
    }

    pub(super) fn generation(&self) -> u64 {
        self.0.generation()
    }

    pub(super) fn install_script(&self, script: &str) {
        self.0.install_script(script);
    }

    pub(super) fn evaluate(&self, script: &str) {
        self.0.evaluate(script);
    }

    pub(super) fn reply(&self, id: u64, generation: u64, json: &str) {
        self.0.reply(id, generation, json);
    }

    pub(super) fn complete_asset(&self, id: u64, result: AssetResult) {
        self.0.complete_asset(id, result);
    }

    pub(super) fn sync(
        &self,
        bounds: Bounds<Pixels>,
        clip: Bounds<Pixels>,
        background: Rgba,
        radius: f64,
        scale: f32,
    ) {
        self.0.set_background(background);
        self.0.host.place(|placement| {
            placement.bounds = bounds;
            placement.clip = clip;
            placement.radius = radius;
            placement.scale = scale;
        });
    }

    pub(super) fn occlude(&self, occlusions: &[Cover], _window: &mut Window) {
        self.0
            .host
            .place(|placement| placement.covers = occlusions.to_vec());
    }

    pub(super) fn occlude_also(&self, cover: Cover) {
        self.0.host.place(|placement| {
            if !placement.covers.contains(&cover) {
                placement.covers.push(cover);
            }
        });
    }

    pub(super) fn set_visible(&self, visible: bool) {
        self.0.set_visible(visible);
    }

    pub(super) fn focus(&self) {
        self.0.host.focus();
    }

    pub(super) fn blur(&self) {
        self.0.host.blur();
    }

    pub(super) fn snapshot(&self) {
        self.0.snapshot();
    }

    pub(super) fn accept_snapshot(&self, id: u64, generation: u64) -> bool {
        self.0.accept_snapshot(id, generation)
    }

    #[allow(clippy::unused_self)]
    pub(super) fn pointer(&self, _event: Pointer) {}

    #[allow(clippy::unused_self)]
    pub(super) fn key(
        &self,
        _keystroke: &Keystroke,
        _pressed: bool,
        _clipboard: impl FnOnce() -> Option<String>,
    ) {
    }

    #[allow(clippy::unused_self)]
    pub(super) fn choose(&self, _option: Option<usize>) {}
}

impl Drop for NativeWebview {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn native_window(window: &Window) -> Result<HWND, String> {
    let handle = HasWindowHandle::window_handle(window).map_err(|error| error.to_string())?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut _)),
        _ => Err("the window has no Win32 handle".to_owned()),
    }
}

#[cfg(test)]
mod tests;
