use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use gpui::{Bounds, Pixels};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC, ICoreWebView2Controller,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, HRGN, MapWindowPoints, NULLREGION,
    RGN_AND, RGN_COMBINE_MODE, RGN_DIFF, RGN_OR, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GW_CHILD, GW_HWNDNEXT,
    GWLP_USERDATA, GetWindow, GetWindowLongPtrW, HWND_TOP, MSG, PM_REMOVE, PeekMessageW,
    PostMessageW, RegisterClassExW, SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WM_APP, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEFIRST, WM_MOUSEHWHEEL,
    WM_MOUSELAST, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOVE, WM_NCCREATE, WM_NCDESTROY, WM_PARENTNOTIFY,
    WM_RBUTTONDOWN, WM_SETCURSOR, WM_SETFOCUS, WM_XBUTTONDOWN, WNDCLASSEXW, WS_CHILD,
    WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_NOREDIRECTIONBITMAP,
};
use windows::core::{PCWSTR, w};

use super::super::Cover;

const PAGE_CLASS: PCWSTR = w!("MuxyUIPage");
const INPUT_CLASS: PCWSTR = w!("MuxyUIPageInput");
const RESTORE_FOCUS: u32 = WM_APP + 1;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Placement {
    pub bounds: Bounds<Pixels>,
    pub clip: Bounds<Pixels>,
    pub radius: f64,
    pub scale: f32,
    pub covers: Vec<Cover>,
    pub grips: Vec<Bounds<Pixels>>,
    pub hit_regions: Option<Vec<Bounds<Pixels>>>,
    pub passthrough: bool,
}

struct Region(HRGN);

impl Region {
    fn empty() -> Self {
        Self::rect(RECT::default())
    }

    fn rect(rect: RECT) -> Self {
        Self(unsafe { CreateRectRgn(rect.left, rect.top, rect.right, rect.bottom) })
    }

    fn rounded(rect: RECT, radius: i32) -> Self {
        if radius <= 0 {
            return Self::rect(rect);
        }
        let side = radius * 2;
        Self(unsafe {
            CreateRoundRectRgn(
                rect.left,
                rect.top,
                rect.right + 1,
                rect.bottom + 1,
                side,
                side,
            )
        })
    }

    fn combine(&self, other: &Self, mode: RGN_COMBINE_MODE) -> bool {
        unsafe { CombineRgn(Some(self.0), Some(self.0), Some(other.0), mode) != NULLREGION }
    }

    fn apply(self, window: HWND) {
        let applied = unsafe { SetWindowRgn(window, Some(self.0), true) };
        if applied != 0 {
            std::mem::forget(self);
        }
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

struct Regions {
    page: Region,
    input: Option<Region>,
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Window coordinates stay within the pixel range"
)]
fn pixels(length: Pixels, scale: f32) -> i32 {
    (f32::from(length) * scale).round() as i32
}

impl Placement {
    fn frame(&self) -> RECT {
        self.window_rect(self.bounds)
    }

    fn window_rect(&self, area: Bounds<Pixels>) -> RECT {
        RECT {
            left: pixels(area.left(), self.scale),
            top: pixels(area.top(), self.scale),
            right: pixels(area.right(), self.scale),
            bottom: pixels(area.bottom(), self.scale),
        }
    }

    fn local_rect(&self, area: Bounds<Pixels>) -> RECT {
        let origin = self.frame();
        let area = self.window_rect(area);
        RECT {
            left: area.left - origin.left,
            top: area.top - origin.top,
            right: area.right - origin.left,
            bottom: area.bottom - origin.top,
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "A corner radius is a few points"
    )]
    fn regions(&self) -> Regions {
        let page = Region::rounded(
            self.local_rect(self.bounds),
            (self.radius * f64::from(self.scale)).round() as i32,
        );
        page.combine(&Region::rect(self.local_rect(self.clip)), RGN_AND);
        for cover in self.covers.iter().filter(|cover| !cover.pointer_only) {
            let hole = Region::rounded(
                self.local_rect(cover.bounds),
                pixels(cover.radius, self.scale),
            );
            page.combine(&hole, RGN_DIFF);
        }
        let input = Region::empty();
        if self.passthrough {
            input.combine(&page, RGN_OR);
        } else {
            if let Some(regions) = &self.hit_regions {
                input.combine(&page, RGN_OR);
                for region in regions {
                    let region = *region + self.bounds.origin;
                    input.combine(&Region::rect(self.local_rect(region)), RGN_DIFF);
                }
            }
            let edges = self.covers.iter().filter(|cover| cover.pointer_only);
            for area in self
                .grips
                .iter()
                .copied()
                .chain(edges.map(|cover| cover.bounds))
            {
                input.combine(&Region::rect(self.local_rect(area)), RGN_OR);
            }
        }
        let takes_input = input.combine(&page, RGN_AND);
        Regions {
            page,
            input: takes_input.then_some(input),
        }
    }
}

#[derive(Debug)]
struct Shared {
    parent: Cell<HWND>,
    page: Cell<HWND>,
    controller: RefCell<Option<ICoreWebView2Controller>>,
    focused: Cell<bool>,
    holds_focus: Cell<bool>,
    visible: Cell<bool>,
    last_click: Cell<Option<Instant>>,
}

impl Shared {
    fn controller(&self) -> Option<ICoreWebView2Controller> {
        self.controller.borrow().clone()
    }

    fn take_focus(&self) {
        if self.visible.get()
            && let Some(controller) = self.controller()
        {
            let _ = unsafe { controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
        }
    }
}

#[derive(Debug)]
pub(super) struct Host {
    shared: Rc<Shared>,
    input: HWND,
    wanted: RefCell<Placement>,
    applied: RefCell<Option<Placement>>,
    input_shown: Cell<bool>,
}

impl Host {
    pub(super) fn new(parent: HWND) -> Result<Self, String> {
        register_classes()?;
        let shared = Rc::new(Shared {
            parent: Cell::new(parent),
            page: Cell::default(),
            controller: RefCell::default(),
            focused: Cell::new(false),
            holds_focus: Cell::new(false),
            visible: Cell::new(false),
            last_click: Cell::new(None),
        });
        let page = create(PAGE_CLASS, parent, &shared)?;
        shared.page.set(page);
        let input = match create(INPUT_CLASS, parent, &shared) {
            Ok(input) => input,
            Err(error) => {
                let _ = unsafe { DestroyWindow(page) };
                return Err(error);
            }
        };
        watch(parent, &shared);
        Ok(Self {
            shared,
            input,
            wanted: RefCell::default(),
            applied: RefCell::default(),
            input_shown: Cell::new(false),
        })
    }

    pub(super) fn window(&self) -> HWND {
        self.shared.page.get()
    }

    pub(super) fn parent(&self) -> HWND {
        self.shared.parent.get()
    }

    pub(super) fn attach(&self, controller: ICoreWebView2Controller) {
        *self.shared.controller.borrow_mut() = Some(controller);
        self.fit();
        if self.shared.focused.get() {
            self.focus();
        }
    }

    pub(super) fn detach(&self) -> Option<ICoreWebView2Controller> {
        self.shared.controller.borrow_mut().take()
    }

    pub(super) fn set_focused(&self, focused: bool) {
        self.shared.focused.set(focused);
    }

    pub(super) fn focus_changed(&self, holds: bool) {
        self.shared.holds_focus.set(holds);
    }

    pub(super) fn last_click(&self) -> &Cell<Option<Instant>> {
        &self.shared.last_click
    }

    pub(super) fn focus(&self) {
        self.shared.take_focus();
    }

    pub(super) fn blur(&self) {
        if self.shared.holds_focus.replace(false) {
            let _ = unsafe { SetFocus(Some(self.parent())) };
        }
    }

    pub(super) fn visible(&self) -> bool {
        self.shared.visible.get()
    }

    pub(super) fn set_visible(&self, visible: bool) {
        if self.shared.visible.get() == visible {
            return;
        }
        if !visible {
            self.blur();
        }
        self.shared.visible.set(visible);
        show(self.window(), visible);
        show(self.input, visible && self.input_shown.get());
    }

    pub(super) fn place(&self, change: impl FnOnce(&mut Placement)) {
        change(&mut self.wanted.borrow_mut());
        let wanted = self.wanted.borrow();
        let previous = self.applied.replace(Some(wanted.clone()));
        if previous.as_ref() == Some(&*wanted) {
            return;
        }
        let frame = wanted.frame();
        if previous.is_none_or(|previous| previous.frame() != frame) {
            for window in [self.window(), self.input] {
                let _ = unsafe {
                    SetWindowPos(
                        window,
                        None,
                        frame.left,
                        frame.top,
                        frame.right - frame.left,
                        frame.bottom - frame.top,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS,
                    )
                };
            }
            self.fit();
        }
        let regions = wanted.regions();
        regions.page.apply(self.window());
        self.input_shown.set(regions.input.is_some());
        if let Some(input) = regions.input {
            input.apply(self.input);
        }
        show(self.input, self.visible() && self.input_shown.get());
    }

    fn fit(&self) {
        let Some(controller) = self.shared.controller() else {
            return;
        };
        let frame = self
            .applied
            .borrow()
            .as_ref()
            .map_or_else(RECT::default, Placement::frame);
        let _ = unsafe {
            controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: frame.right - frame.left,
                bottom: frame.bottom - frame.top,
            })
        };
    }

    pub(super) fn move_to(&self, parent: HWND) -> Result<(), String> {
        let previous = self.parent();
        if previous == parent {
            return Ok(());
        }
        self.set_visible(false);
        for window in [self.window(), self.input] {
            unsafe { SetParent(window, Some(parent)) }.map_err(|error| error.message())?;
        }
        unwatch(previous, &self.shared);
        self.shared.parent.set(parent);
        watch(parent, &self.shared);
        *self.applied.borrow_mut() = None;
        if let Some(controller) = self.shared.controller() {
            let _ = unsafe { controller.NotifyParentWindowPositionChanged() };
        }
        Ok(())
    }

    pub(super) fn order_front(hosts: &[&Self]) {
        for (index, host) in hosts.iter().enumerate() {
            let parent = host.parent();
            if hosts[..index].iter().any(|host| host.parent() == parent) {
                continue;
            }
            let wanted: Vec<HWND> = hosts
                .iter()
                .filter(|host| host.parent() == parent)
                .flat_map(|host| [host.window(), host.input])
                .collect();
            let mut current = children(parent);
            current.truncate(wanted.len());
            current.reverse();
            if current == wanted {
                continue;
            }
            for window in wanted {
                let _ = unsafe {
                    SetWindowPos(
                        window,
                        Some(HWND_TOP),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    )
                };
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.blur();
        unwatch(self.parent(), &self.shared);
        for window in [self.input, self.window()] {
            let _ = unsafe { DestroyWindow(window) };
        }
    }
}

fn children(parent: HWND) -> Vec<HWND> {
    let mut windows = Vec::new();
    let mut next = unsafe { GetWindow(parent, GW_CHILD) };
    while let Ok(window) = next {
        windows.push(window);
        next = unsafe { GetWindow(window, GW_HWNDNEXT) };
    }
    windows
}

fn show(window: HWND, visible: bool) {
    let _ = unsafe { ShowWindow(window, if visible { SW_SHOWNA } else { SW_HIDE }) };
}

fn register_classes() -> Result<(), String> {
    static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
    REGISTERED
        .get_or_init(|| {
            let instance =
                unsafe { GetModuleHandleW(None) }.map_err(|error| error.message().clone())?;
            for (name, procedure) in [
                (PAGE_CLASS, page_message as WindowProcedure),
                (INPUT_CLASS, input_message),
            ] {
                let class = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>()
                        .try_into()
                        .map_err(|_| "window class size".to_owned())?,
                    lpfnWndProc: Some(procedure),
                    hInstance: instance.into(),
                    lpszClassName: name,
                    ..WNDCLASSEXW::default()
                };
                if unsafe { RegisterClassExW(&raw const class) } == 0 {
                    return Err(windows::core::Error::from_thread().message());
                }
            }
            Ok(())
        })
        .clone()
}

fn create(class: PCWSTR, parent: HWND, shared: &Rc<Shared>) -> Result<HWND, String> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(|error| error.message())?;
    unsafe {
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            class,
            PCWSTR::null(),
            WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(instance.into()),
            Some(Rc::as_ptr(shared).cast()),
        )
    }
    .map_err(|error| error.message())
}

fn watch(parent: HWND, shared: &Rc<Shared>) {
    let id = Rc::as_ptr(shared) as usize;
    let _ = unsafe { SetWindowSubclass(parent, Some(parent_message), id, 0) };
}

fn unwatch(parent: HWND, shared: &Rc<Shared>) {
    let id = Rc::as_ptr(shared) as usize;
    let _ = unsafe { RemoveWindowSubclass(parent, Some(parent_message), id) };
}

type WindowProcedure = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

unsafe fn shared(window: HWND, message: u32, lparam: LPARAM) -> Option<Rc<Shared>> {
    unsafe {
        if message == WM_NCCREATE {
            let created = &*(lparam.0 as *const CREATESTRUCTW);
            let shared = created.lpCreateParams.cast::<Shared>().cast_const();
            Rc::increment_strong_count(shared);
            SetWindowLongPtrW(window, GWLP_USERDATA, shared as isize);
        }
        let pointer = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Shared;
        if pointer.is_null() {
            return None;
        }
        if message == WM_NCDESTROY {
            SetWindowLongPtrW(window, GWLP_USERDATA, 0);
            return Some(Rc::from_raw(pointer));
        }
        Rc::increment_strong_count(pointer);
        Some(Rc::from_raw(pointer))
    }
}

unsafe extern "system" fn page_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let shared = shared(window, message, lparam);
        match (message, shared) {
            (WM_PARENTNOTIFY, Some(shared)) => {
                if pressed(wparam) {
                    shared.last_click.set(Some(Instant::now()));
                }
                LRESULT(0)
            }
            (WM_SETFOCUS | RESTORE_FOCUS, Some(shared)) => {
                if message == WM_SETFOCUS || shared.focused.get() {
                    shared.take_focus();
                }
                LRESULT(0)
            }
            (WM_ERASEBKGND, _) => LRESULT(1),
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

fn pressed(wparam: WPARAM) -> bool {
    let event = u32::try_from(wparam.0 & 0xffff).unwrap_or_default();
    matches!(
        event,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
    )
}

unsafe extern "system" fn input_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let Some(shared) = shared(window, message, lparam) else {
            return DefWindowProcW(window, message, wparam, lparam);
        };
        let parent = shared.parent.get();
        match message {
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_MOUSELEAVE => {
                SendMessageW(parent, message, Some(wparam), Some(lparam))
            }
            WM_SETCURSOR => {
                SendMessageW(parent, message, Some(wparam), Some(lparam));
                LRESULT(1)
            }
            WM_MOUSEFIRST..=WM_MOUSELAST => {
                if message == WM_MOUSEMOVE {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>().try_into().unwrap_or_default(),
                        dwFlags: TME_LEAVE,
                        hwndTrack: window,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&raw mut track);
                }
                let mut points = [position(lparam)];
                MapWindowPoints(Some(window), Some(parent), &mut points);
                let result = SendMessageW(parent, message, Some(wparam), Some(packed(points[0])));
                let mut ignored = MSG::default();
                let _ = PeekMessageW(
                    &raw mut ignored,
                    Some(parent),
                    WM_MOUSELEAVE,
                    WM_MOUSELEAVE,
                    PM_REMOVE,
                );
                result
            }
            WM_ERASEBKGND => LRESULT(1),
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Mouse messages pack two signed 16-bit coordinates"
)]
fn position(lparam: LPARAM) -> POINT {
    POINT {
        x: i32::from(lparam.0 as i16),
        y: i32::from((lparam.0 >> 16) as i16),
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Mouse messages pack two signed 16-bit coordinates"
)]
fn packed(point: POINT) -> LPARAM {
    let (x, y) = (point.x as i16 as u16, point.y as i16 as u16);
    LPARAM(isize::try_from(u32::from(x) | (u32::from(y) << 16)).unwrap_or_default())
}

unsafe extern "system" fn parent_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        let pointer = id as *const Shared;
        Rc::increment_strong_count(pointer);
        let shared = Rc::from_raw(pointer);
        match message {
            WM_SETFOCUS if shared.focused.get() && shared.visible.get() => {
                let _ = PostMessageW(Some(shared.page.get()), RESTORE_FOCUS, WPARAM(0), LPARAM(0));
            }
            WM_MOVE => {
                if let Some(controller) = shared.controller() {
                    let _ = controller.NotifyParentWindowPositionChanged();
                }
            }
            WM_NCDESTROY => unwatch(window, &shared),
            _ => {}
        }
        DefSubclassProc(window, message, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};
    use windows::Win32::Graphics::Gdi::PtInRegion;

    fn area(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    fn page(scale: f32) -> Placement {
        Placement {
            bounds: area(10.0, 20.0, 100.0, 80.0),
            clip: area(10.0, 20.0, 100.0, 80.0),
            scale,
            ..Placement::default()
        }
    }

    fn contains(region: &Region, scale: f32, x: f32, y: f32) -> bool {
        let at = |value: f32| pixels(px(value), scale);
        unsafe { PtInRegion(region.0, at(x), at(y)) }.as_bool()
    }

    #[test]
    fn app_content_above_a_page_is_cut_out_at_every_scale() {
        for scale in [1.0, 1.5, 2.0] {
            let placement = Placement {
                covers: vec![
                    Cover {
                        bounds: area(-10.0, 10.0, 90.0, 70.0),
                        radius: px(16.0),
                        ..Cover::default()
                    },
                    area(60.0, 30.0, 60.0, 25.0).into(),
                ],
                ..page(scale)
            };
            let regions = placement.regions();
            let shows = |x, y| contains(&regions.page, scale, x, y);
            assert!(shows(69.0, 59.0), "page at the rounded corner");
            assert!(!shows(64.0, 54.0), "inside the cover's curve");
            assert!(!shows(60.0, 24.0), "where the two covers overlap");
            assert!(!shows(85.0, 22.0), "inside only the second cover");
            assert!(shows(85.0, 50.0), "uncovered page");
            assert!(regions.input.is_none(), "the page takes its own input");
        }
    }

    #[test]
    fn a_page_never_shows_outside_its_clip() {
        let regions = Placement {
            clip: area(10.0, 20.0, 50.0, 80.0),
            ..page(1.0)
        }
        .regions();
        assert!(contains(&regions.page, 1.0, 49.0, 40.0));
        assert!(!contains(&regions.page, 1.0, 51.0, 40.0));
    }

    #[test]
    fn grips_and_edges_reach_the_app_while_the_page_stays_visible() {
        let regions = Placement {
            covers: vec![
                Cover {
                    bounds: area(10.0, 20.0, 8.0, 80.0),
                    pointer_only: true,
                    ..Cover::default()
                },
                area(10.0, 20.0, 100.0, 20.0).into(),
            ],
            grips: vec![area(105.0, 20.0, 10.0, 80.0)],
            ..page(1.0)
        }
        .regions();
        let input = regions.input.as_ref().expect("the app's input areas");
        for x in [2.0, 98.0] {
            assert!(contains(&regions.page, 1.0, x, 50.0));
            assert!(contains(input, 1.0, x, 50.0));
            assert!(!contains(input, 1.0, x, 10.0), "already above the page");
        }
        assert!(!contains(input, 1.0, 50.0, 50.0));
    }

    #[test]
    fn a_click_outside_the_regions_a_panel_asked_for_reaches_the_app() {
        let mut placement = Placement {
            hit_regions: Some(vec![area(20.0, 20.0, 30.0, 30.0)]),
            ..page(1.0)
        };
        let regions = placement.regions();
        let input = regions.input.as_ref().expect("the app's input areas");
        assert!(!contains(input, 1.0, 25.0, 25.0));
        assert!(contains(input, 1.0, 60.0, 60.0));
        placement.passthrough = true;
        let regions = placement.regions();
        let input = regions.input.as_ref().expect("the app's input areas");
        assert!(contains(input, 1.0, 25.0, 25.0));
    }

    #[test]
    fn mouse_positions_survive_packing_on_a_monitor_to_the_left() {
        let point = POINT { x: -300, y: 45 };
        assert_eq!(position(packed(point)), point);
    }
}
