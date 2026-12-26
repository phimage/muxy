use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use async_channel::{Receiver, Sender};
use gpui::{Keystroke, Rgba};
use serde_json::Value;
#[allow(
    clippy::wildcard_imports,
    reason = "Most of the WebView2 interface is used here"
)]
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    CapturePreviewCompletedHandler, ContentLoadingEventHandler, ContextMenuRequestedEventHandler,
    CreateCoreWebView2ControllerCompletedHandler, DownloadStartingEventHandler,
    FocusChangedEventHandler, LaunchingExternalUriSchemeEventHandler,
    MoveFocusRequestedEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, ProcessFailedEventHandler, ScriptDialogOpeningEventHandler,
    WebMessageReceivedEventHandler, WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{E_POINTER, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, Result as ComResult};

use super::super::queue::{AssetQueue, MAX_READS};
use super::super::{AssetResult, Event, Failure, Snapshot, assets, assets::Source, rules};
use super::environment::{self, native};
use super::host::Host;
use super::keys;
use crate::tr;
use crate::worker::WorkerPool;

struct AssetRequest {
    arguments: ICoreWebView2WebResourceRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

#[derive(Clone, Debug)]
struct Engine {
    environment: ICoreWebView2Environment,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
}

#[derive(Debug, Default)]
struct Script {
    wanted: String,
    installed: Option<String>,
    installing: bool,
}

pub(super) struct Page {
    pub(super) host: Host,
    source: Source,
    sender: Sender<Event>,
    engine: RefCell<Option<Engine>>,
    script: RefCell<Script>,
    opened: Cell<bool>,
    background: Cell<Rgba>,
    modal: Cell<bool>,
    shortcuts: RefCell<Rc<Vec<Keystroke>>>,
    worker: WorkerPool,
    sequence: Cell<u64>,
    generation: Cell<u64>,
    snapshot_id: Cell<u64>,
    captures: Cell<usize>,
    replies: RefCell<HashMap<u64, u64>>,
    assets: RefCell<AssetQueue<AssetRequest>>,
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

macro_rules! handler {
    ($kind:ident, $page:expr, |$target:ident, $sender:pat_param, $arguments:ident| $body:block) => {{
        let page: Weak<Page> = Rc::downgrade($page);
        $kind::create(Box::new(move |$sender, $arguments| {
            if let Some($target) = page.upgrade()
                && let Some($arguments) = $arguments
            {
                $body
            }
            Ok(())
        }))
    }};
}

impl Page {
    pub(super) fn open(
        parent: HWND,
        source: Source,
        script: &str,
        background: Rgba,
    ) -> Result<(Rc<Self>, Receiver<Event>), String> {
        source.entry_url().map_err(|error| error.to_string())?;
        let (sender, receiver) = async_channel::bounded(256);
        let page = Rc::new(Self {
            host: Host::new(parent)?,
            source,
            sender,
            engine: RefCell::default(),
            script: RefCell::new(Script {
                wanted: script.to_owned(),
                ..Script::default()
            }),
            opened: Cell::new(false),
            background: Cell::new(background),
            modal: Cell::new(false),
            shortcuts: RefCell::default(),
            worker: WorkerPool::new("webview-assets", 2, MAX_READS)
                .map_err(|error| error.to_string())?,
            sequence: Cell::new(0),
            generation: Cell::new(0),
            snapshot_id: Cell::new(0),
            captures: Cell::new(0),
            replies: RefCell::default(),
            assets: RefCell::default(),
        });
        let target = Rc::downgrade(&page);
        environment::with(move |environment| {
            let Some(page) = target.upgrade() else {
                return;
            };
            if let Err(failure) =
                environment.and_then(|environment| page.start(&environment).map_err(|e| native(&e)))
            {
                page.unavailable(failure);
            }
        });
        Ok((page, receiver))
    }

    fn start(self: &Rc<Self>, environment: &ICoreWebView2Environment) -> ComResult<()> {
        let target = Rc::downgrade(self);
        let host = environment.clone();
        let created =
            CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, found| {
                let Some(page) = target.upgrade().filter(|page| !page.sender.is_closed()) else {
                    if let Some(controller) = found {
                        unsafe { controller.Close() }?;
                    }
                    return Ok(());
                };
                let ready = result
                    .and_then(|()| found.ok_or_else(|| E_POINTER.into()))
                    .and_then(|controller| page.attach(host, controller));
                if let Err(error) = ready {
                    page.unavailable(native(&error));
                }
                Ok(())
            }));
        unsafe { environment.CreateCoreWebView2Controller(self.host.window(), &created) }
    }

    fn attach(
        self: &Rc<Self>,
        environment: ICoreWebView2Environment,
        controller: ICoreWebView2Controller,
    ) -> ComResult<()> {
        let webview = unsafe { controller.CoreWebView2() }?;
        let engine = Engine {
            environment,
            controller,
            webview,
        };
        *self.engine.borrow_mut() = Some(engine.clone());
        self.host.attach(engine.controller.clone());
        restrict(&engine)?;
        self.listen(&engine)?;
        self.paint_background(&engine)?;
        unsafe { engine.controller.SetIsVisible(self.host.visible()) }?;
        self.sync_script()
    }

    #[allow(
        clippy::too_many_lines,
        reason = "One registration for each native event"
    )]
    fn listen(self: &Rc<Self>, engine: &Engine) -> ComResult<()> {
        let Engine {
            controller,
            webview,
            ..
        } = engine;
        let mut token = 0;
        let token = &raw mut token;
        unsafe {
            webview
                .cast::<ICoreWebView2_22>()?
                .AddWebResourceRequestedFilterWithRequestSourceKinds(
                    windows::core::w!("*"),
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                )?;
            webview.add_WebResourceRequested(
                &handler!(
                    WebResourceRequestedEventHandler,
                    self,
                    |page, _, request| {
                        page.serve(request)?;
                    }
                ),
                token,
            )?;
            webview.add_WebMessageReceived(
                &handler!(WebMessageReceivedEventHandler, self, |page, _, message| {
                    page.receive(&message)?;
                }),
                token,
            )?;
            webview.add_NavigationStarting(
                &handler!(
                    NavigationStartingEventHandler,
                    self,
                    |page, _, navigation| {
                        page.judge(&navigation)?;
                    }
                ),
                token,
            )?;
            webview.add_FrameNavigationStarting(
                &handler!(
                    NavigationStartingEventHandler,
                    self,
                    |page, _, navigation| {
                        page.judge(&navigation)?;
                    }
                ),
                token,
            )?;
            webview.add_ContentLoading(
                &handler!(ContentLoadingEventHandler, self, |page, _, _loading| {
                    if page.opened.get() {
                        page.replies.borrow_mut().clear();
                        page.generation.set(page.generation.get() + 1);
                        page.send(Event::Navigated);
                    }
                }),
                token,
            )?;
            webview.add_NavigationCompleted(
                &handler!(
                    NavigationCompletedEventHandler,
                    self,
                    |page, _, navigation| {
                        page.completed(&navigation)?;
                    }
                ),
                token,
            )?;
            webview.add_ProcessFailed(
                &handler!(ProcessFailedEventHandler, self, |page, _, failure| {
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                    failure.ProcessFailedKind(&raw mut kind)?;
                    page.process_failed(kind);
                }),
                token,
            )?;
            webview.add_PermissionRequested(
                &handler!(
                    PermissionRequestedEventHandler,
                    self,
                    |_page, _, request| {
                        request.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                    }
                ),
                token,
            )?;
            webview.add_NewWindowRequested(
                &handler!(NewWindowRequestedEventHandler, self, |_page, _, request| {
                    request.SetHandled(true)?;
                }),
                token,
            )?;
            webview.add_ScriptDialogOpening(
                &handler!(ScriptDialogOpeningEventHandler, self, |_page, _, dialog| {
                    let mut kind = COREWEBVIEW2_SCRIPT_DIALOG_KIND::default();
                    dialog.Kind(&raw mut kind)?;
                    if kind == COREWEBVIEW2_SCRIPT_DIALOG_KIND_BEFOREUNLOAD {
                        dialog.Accept()?;
                    }
                }),
                token,
            )?;
            webview.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
                &handler!(DownloadStartingEventHandler, self, |_page, _, download| {
                    download.SetCancel(true)?;
                    download.SetHandled(true)?;
                }),
                token,
            )?;
            webview
                .cast::<ICoreWebView2_11>()?
                .add_ContextMenuRequested(
                    &handler!(ContextMenuRequestedEventHandler, self, |_page, _, menu| {
                        only_editing(&menu)?;
                    }),
                    token,
                )?;
            webview
                .cast::<ICoreWebView2_18>()?
                .add_LaunchingExternalUriScheme(
                    &handler!(
                        LaunchingExternalUriSchemeEventHandler,
                        self,
                        |_page, _, launch| {
                            launch.SetCancel(true)?;
                        }
                    ),
                    token,
                )?;
            controller.add_AcceleratorKeyPressed(
                &handler!(AcceleratorKeyPressedEventHandler, self, |page, _, key| {
                    page.key(&key)?;
                }),
                token,
            )?;
            controller.add_MoveFocusRequested(
                &handler!(MoveFocusRequestedEventHandler, self, |_page, _, request| {
                    request.SetHandled(true)?;
                }),
                token,
            )?;
            for holds in [true, false] {
                let page = Rc::downgrade(self);
                let changed = FocusChangedEventHandler::create(Box::new(move |_, _| {
                    if let Some(page) = page.upgrade() {
                        page.host.focus_changed(holds);
                    }
                    Ok(())
                }));
                if holds {
                    controller.add_GotFocus(&changed, token)?;
                } else {
                    controller.add_LostFocus(&changed, token)?;
                }
            }
        }
        Ok(())
    }

    fn engine(&self) -> Option<Engine> {
        self.engine.borrow().clone()
    }

    fn send(&self, event: Event) -> bool {
        self.sender.try_send(event).is_ok()
    }

    fn next(&self) -> u64 {
        let id = self.sequence.get() + 1;
        self.sequence.set(id);
        id
    }

    fn unavailable(&self, failure: Failure) {
        self.send(Event::Unavailable(failure));
    }

    fn reachable(&self, url: &str) -> bool {
        rules::origin(url).is_some_and(|(scheme, host)| {
            rules::may_navigate(rules::scheme(), scheme, host, Some(&self.source.owner))
        })
    }

    fn owns(&self, url: &str) -> bool {
        rules::origin(url).is_some_and(|(scheme, host)| {
            rules::owns(rules::scheme(), scheme, host, &self.source.owner)
        })
    }

    fn judge(&self, navigation: &ICoreWebView2NavigationStartingEventArgs) -> ComResult<()> {
        let url = text(|url| unsafe { navigation.Uri(url) })?;
        if !self.reachable(&url) {
            unsafe { navigation.SetCancel(true) }?;
        }
        Ok(())
    }

    fn completed(&self, navigation: &ICoreWebView2NavigationCompletedEventArgs) -> ComResult<()> {
        if !self.opened.get() {
            return Ok(());
        }
        let mut succeeded = BOOL::default();
        let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
        unsafe {
            navigation.IsSuccess(&raw mut succeeded)?;
            navigation.WebErrorStatus(&raw mut status)?;
        }
        if succeeded.as_bool() {
            self.send(Event::Loaded);
        } else if status != COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
            self.send(Event::Failed(
                tr!("The extension's page could not be loaded.").to_string(),
            ));
        }
        Ok(())
    }

    fn process_failed(&self, kind: COREWEBVIEW2_PROCESS_FAILED_KIND) {
        let browser = kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
        if browser {
            environment::forget();
        }
        if browser || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
            self.replies.borrow_mut().clear();
            self.send(Event::Failed(
                tr!("Web content process terminated").to_string(),
            ));
        }
    }

    fn receive(&self, message: &ICoreWebView2WebMessageReceivedEventArgs) -> ComResult<()> {
        let source = text(|url| unsafe { message.Source(url) })?;
        let json = text(|json| unsafe { message.WebMessageAsJson(json) })?;
        let Ok(mut message) = serde_json::from_str::<Value>(&json) else {
            return Ok(());
        };
        let Some(call) = message["id"].as_u64() else {
            return Ok(());
        };
        if !self.owns(&source) {
            self.reject(call, rules::NOT_MAIN_DOCUMENT);
            return Ok(());
        }
        let Some(body) = message.get_mut("body").map(Value::take) else {
            self.reject(call, rules::INVALID_MESSAGE);
            return Ok(());
        };
        let json = body.to_string();
        if !rules::admits_message(json.len(), self.replies.borrow().len()) {
            self.reject(call, rules::REQUEST_LIMIT);
            return Ok(());
        }
        let id = self.next();
        self.replies.borrow_mut().insert(id, call);
        if !self.send(Event::Message {
            id,
            generation: self.generation.get(),
            json,
        }) {
            self.replies.borrow_mut().remove(&id);
            self.reject(call, rules::QUEUE_FULL);
        }
        Ok(())
    }

    fn answer(&self, response: &Value) {
        if let Some(engine) = self.engine() {
            let _ = unsafe {
                engine
                    .webview
                    .PostWebMessageAsJson(&HSTRING::from(response.to_string()))
            };
        }
    }

    fn reject(&self, call: u64, error: &str) {
        self.answer(&serde_json::json!({ "id": call, "error": error }));
    }

    pub(super) fn reply(&self, id: u64, generation: u64, json: &str) {
        if self.generation.get() != generation {
            return;
        }
        let Some(call) = self.replies.borrow_mut().remove(&id) else {
            return;
        };
        match serde_json::from_str::<Value>(json) {
            Ok(value) => self.answer(&serde_json::json!({ "id": call, "value": value })),
            Err(_) => self.reject(call, rules::INVALID_RESPONSE),
        }
    }

    fn serve(&self, arguments: ICoreWebView2WebResourceRequestedEventArgs) -> ComResult<()> {
        let request = unsafe { arguments.Request() }?;
        let url = text(|url| unsafe { request.Uri(url) })?;
        let path = Some(&url)
            .filter(|url| self.owns(url))
            .and_then(|url| rules::path(url));
        let Some(path) = path else {
            return self.refuse(&arguments);
        };
        let deferral = unsafe { arguments.GetDeferral() }?;
        let request = AssetRequest {
            arguments,
            deferral,
        };
        let pushed = self.assets.borrow_mut().push(self.next(), request, path);
        match pushed {
            Ok(()) => self.read_assets(),
            Err(request) => self.fail_asset(&request),
        }
        Ok(())
    }

    fn refuse(&self, arguments: &ICoreWebView2WebResourceRequestedEventArgs) -> ComResult<()> {
        let Some(engine) = self.engine() else {
            return Ok(());
        };
        unsafe {
            let response = engine.environment.CreateWebResourceResponse(
                None::<&IStream>,
                404,
                windows::core::w!("Not Found"),
                PCWSTR::null(),
            )?;
            arguments.SetResponse(&response)
        }
    }

    fn fail_asset(&self, request: &AssetRequest) {
        let _ = self.refuse(&request.arguments);
        let _ = unsafe { request.deferral.Complete() };
    }

    fn read_assets(&self) {
        loop {
            let Some((id, path)) = self.assets.borrow_mut().start_next() else {
                return;
            };
            let root = self.source.directory.clone();
            let sender = self.sender.clone();
            let spawned = self.worker.try_spawn(move || {
                let result = assets::read(&root, &path).map_err(|error| error.to_string());
                let _ = sender.send_blocking(Event::Asset { id, result });
            });
            if spawned.is_err() {
                let request = self.assets.borrow_mut().finish(id);
                if let Some(request) = request {
                    self.fail_asset(&request);
                }
            }
        }
    }

    pub(super) fn complete_asset(&self, id: u64, result: AssetResult) {
        let request = self.assets.borrow_mut().finish(id);
        self.read_assets();
        let Some(request) = request else {
            return;
        };
        let served = result.is_ok_and(|(bytes, mime)| {
            self.engine()
                .is_some_and(|engine| respond(&engine, &request, &bytes, mime).is_ok())
        });
        if served {
            let _ = unsafe { request.deferral.Complete() };
        } else {
            self.fail_asset(&request);
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation.get()
    }

    pub(super) fn install_script(self: &Rc<Self>, script: &str) {
        script.clone_into(&mut self.script.borrow_mut().wanted);
        if let Err(error) = self.sync_script() {
            self.unavailable(native(&error));
        }
    }

    fn sync_script(self: &Rc<Self>) -> ComResult<()> {
        let Some(engine) = self.engine() else {
            return Ok(());
        };
        let source = {
            let mut script = self.script.borrow_mut();
            if script.installing {
                return Ok(());
            }
            script.installing = true;
            script.wanted.clone()
        };
        let page = Rc::downgrade(self);
        let webview = engine.webview.clone();
        let program = HSTRING::from(document_script(&source));
        let installed = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
            move |result, id| {
                let Some(page) = page.upgrade() else {
                    return Ok(());
                };
                if let Err(error) = result {
                    page.script.borrow_mut().installing = false;
                    page.unavailable(native(&error));
                    return Ok(());
                }
                let (previous, current) = {
                    let mut script = page.script.borrow_mut();
                    script.installing = false;
                    (script.installed.replace(id), script.wanted == source)
                };
                if let Some(previous) = previous {
                    unsafe {
                        webview.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(previous))
                    }?;
                }
                if !current {
                    return page.sync_script();
                }
                if !page.opened.replace(true)
                    && let Ok(url) = page.source.entry_url()
                {
                    unsafe { webview.Navigate(&HSTRING::from(url)) }?;
                }
                Ok(())
            },
        ));
        unsafe {
            engine
                .webview
                .AddScriptToExecuteOnDocumentCreated(&program, &installed)
        }
    }

    pub(super) fn evaluate(&self, script: &str) {
        if let Some(engine) = self.engine() {
            let _ = unsafe {
                engine.webview.ExecuteScript(
                    &HSTRING::from(script),
                    None::<&ICoreWebView2ExecuteScriptCompletedHandler>,
                )
            };
        }
    }

    pub(super) fn set_background(&self, background: Rgba) {
        if self.background.replace(background) != background
            && let Some(engine) = self.engine()
        {
            let _ = self.paint_background(&engine);
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Channels are clamped to a byte"
    )]
    fn paint_background(&self, engine: &Engine) -> ComResult<()> {
        let color = self.background.get();
        let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        unsafe {
            engine
                .controller
                .cast::<ICoreWebView2Controller2>()?
                .SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                    A: if color.a <= 0.0 { 0 } else { 255 },
                    R: channel(color.r),
                    G: channel(color.g),
                    B: channel(color.b),
                })
        }
    }

    pub(super) fn set_visible(&self, visible: bool) {
        if self.host.visible() == visible {
            return;
        }
        self.host.set_visible(visible);
        self.sync_rendering();
    }

    fn sync_rendering(&self) {
        if let Some(engine) = self.engine() {
            let renders = self.host.visible() || self.captures.get() > 0;
            let _ = unsafe { engine.controller.SetIsVisible(renders) };
        }
    }

    pub(super) fn snapshot(self: &Rc<Self>) {
        let Some(engine) = self.engine() else {
            return;
        };
        let id = self.next();
        let generation = self.generation.get();
        self.snapshot_id.set(id);
        let Some(stream) = (unsafe { SHCreateMemStream(None) }) else {
            return;
        };
        self.captures.set(self.captures.get() + 1);
        self.sync_rendering();
        let page = Rc::downgrade(self);
        let picture = stream.clone();
        let captured = CapturePreviewCompletedHandler::create(Box::new(move |result| {
            let Some(page) = page.upgrade() else {
                return Ok(());
            };
            page.captures.set(page.captures.get().saturating_sub(1));
            page.sync_rendering();
            if result.is_ok()
                && page.accept_snapshot(id, generation)
                && let Some(image) = read_stream(&picture).ok().and_then(|png| decode(&png))
            {
                page.send(Event::Snapshot {
                    id,
                    generation,
                    image,
                });
            }
            Ok(())
        }));
        let started = unsafe {
            engine.webview.CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &captured,
            )
        };
        if started.is_err() {
            self.captures.set(self.captures.get().saturating_sub(1));
            self.sync_rendering();
        }
    }

    pub(super) fn accept_snapshot(&self, id: u64, generation: u64) -> bool {
        self.snapshot_id.get() == id && self.generation.get() == generation
    }

    pub(super) fn set_shortcuts(&self, modal: bool, shortcuts: Rc<Vec<Keystroke>>) {
        self.modal.set(modal);
        *self.shortcuts.borrow_mut() = shortcuts;
    }

    fn key(&self, arguments: &ICoreWebView2AcceleratorKeyPressedEventArgs) -> ComResult<()> {
        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
        let mut key = 0;
        let mut details = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
        unsafe {
            arguments.KeyEventKind(&raw mut kind)?;
            arguments.VirtualKey(&raw mut key)?;
            arguments.PhysicalKeyStatus(&raw mut details)?;
        }
        if keys::is_modifier(key) {
            self.report_modifier(kind, key);
            return Ok(());
        }
        if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
            && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
        {
            return Ok(());
        }
        let Some(keystroke) = keys::keystroke(key, details.ScanCode, keys::modifiers()) else {
            return Ok(());
        };
        if self.keep(keystroke) {
            unsafe { arguments.SetHandled(true) }?;
        }
        Ok(())
    }

    fn keep(&self, keystroke: Keystroke) -> bool {
        if self.modal.get() && keystroke.key == "escape" && !keystroke.modifiers.modified() {
            self.send(Event::Escape);
            return true;
        }
        let shortcuts = self.shortcuts.borrow().clone();
        shortcuts
            .iter()
            .any(|kept| kept.key == keystroke.key && kept.modifiers == keystroke.modifiers)
            && self.send(Event::Shortcut(keystroke))
    }

    fn report_modifier(&self, kind: COREWEBVIEW2_KEY_EVENT_KIND, key: u32) {
        let message = match kind {
            COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN => WM_KEYDOWN,
            COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN => WM_SYSKEYDOWN,
            COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP => WM_KEYUP,
            _ => WM_SYSKEYUP,
        };
        let key = usize::try_from(key).unwrap_or_default();
        let _ = unsafe { PostMessageW(Some(self.host.parent()), message, WPARAM(key), LPARAM(0)) };
    }

    pub(super) fn close(&self) {
        self.sender.close();
        self.host.blur();
        self.replies.borrow_mut().clear();
        let requests = self.assets.borrow_mut().drain();
        for request in requests {
            self.fail_asset(&request);
        }
        self.host.detach();
        let engine = self.engine.borrow_mut().take();
        if let Some(engine) = engine {
            let _ = unsafe { engine.controller.Close() };
        }
    }
}

fn restrict(engine: &Engine) -> ComResult<()> {
    unsafe {
        let settings = engine
            .webview
            .Settings()?
            .cast::<ICoreWebView2Settings8>()?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetAreBrowserAcceleratorKeysEnabled(false)?;
        settings.SetIsBuiltInErrorPageEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        settings.SetIsZoomControlEnabled(false)?;
        settings.SetIsPinchZoomEnabled(false)?;
        settings.SetIsSwipeNavigationEnabled(false)?;
        settings.SetIsPasswordAutosaveEnabled(false)?;
        settings.SetIsGeneralAutofillEnabled(false)?;
        settings.SetIsReputationCheckingRequired(false)
    }
}

fn only_editing(arguments: &ICoreWebView2ContextMenuRequestedEventArgs) -> ComResult<()> {
    const EDITING: [&str; 7] = [
        "undo",
        "redo",
        "cut",
        "copy",
        "paste",
        "pasteAndMatchStyle",
        "selectAll",
    ];
    unsafe {
        let items = arguments.MenuItems()?;
        let mut count = 0;
        items.Count(&raw mut count)?;
        let mut kept = 0;
        for index in (0..count).rev() {
            let item = items.GetValueAtIndex(index)?;
            let name = text(|name| item.Name(name))?;
            if EDITING.contains(&name.as_str()) {
                kept += 1;
            } else {
                items.RemoveValueAtIndex(index)?;
            }
        }
        if kept == 0 {
            arguments.SetHandled(true)?;
        }
    }
    Ok(())
}

fn respond(engine: &Engine, request: &AssetRequest, bytes: &[u8], mime: &str) -> ComResult<()> {
    let headers = format!(
        "Content-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Content-Security-Policy: {}",
        bytes.len(),
        rules::content_security_policy(rules::scheme()),
    );
    unsafe {
        let content = SHCreateMemStream(Some(bytes)).ok_or(E_POINTER)?;
        let response = engine.environment.CreateWebResourceResponse(
            &content,
            200,
            windows::core::w!("OK"),
            &HSTRING::from(headers),
        )?;
        request.arguments.SetResponse(&response)
    }
}

fn text(read: impl FnOnce(*mut PWSTR) -> ComResult<()>) -> ComResult<String> {
    let mut value = PWSTR::null();
    read(&raw mut value)?;
    Ok(take_pwstr(value))
}

fn read_stream(stream: &IStream) -> ComResult<Vec<u8>> {
    let mut bytes = Vec::new();
    unsafe {
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut chunk = [0_u8; 8 * 1024];
        loop {
            let mut read = 0;
            stream
                .Read(
                    chunk.as_mut_ptr().cast(),
                    u32::try_from(chunk.len()).unwrap_or(u32::MAX),
                    Some(&raw mut read),
                )
                .ok()?;
            if read == 0 {
                return Ok(bytes);
            }
            bytes.extend_from_slice(&chunk[..usize::try_from(read).unwrap_or_default()]);
        }
    }
}

fn decode(png: &[u8]) -> Option<Snapshot> {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    let (width, height) = image.dimensions();
    let mut bgra = image.into_raw();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = u8::try_from((u16::from(*channel) * alpha + 127) / 255).unwrap_or(u8::MAX);
        }
        pixel.swap(0, 2);
    }
    Some(Snapshot {
        width,
        height,
        bgra,
    })
}

fn document_script(script: &str) -> String {
    format!(
        "for(const name of ['RTCPeerConnection','webkitRTCPeerConnection'])\
         Object.defineProperty(window,name,{{value:undefined}});\n\
         if(window===window.top){{(()=>{{const web=window.chrome&&window.chrome.webview;\
         if(!web)return;const post=web.postMessage.bind(web);const waiting=new Map();let last=0;\
         web.addEventListener('message',({{data}})=>{{const call=data&&waiting.get(data.id);\
         if(!call)return;waiting.delete(data.id);\
         if('error' in data)call.reject(new Error(data.error));else call.resolve(data.value)}});\
         const postMessage=body=>new Promise((resolve,reject)=>{{const id=++last;\
         waiting.set(id,{{resolve,reject}});\
         try{{post({{id,body}})}}catch(error){{waiting.delete(id);reject(error)}}}});\
         Object.defineProperty(window,'webkit',{{value:Object.freeze({{messageHandlers:\
         Object.freeze({{{}:Object.freeze({{postMessage}})}})}})}})}})();\n{script}\n}}",
        rules::handler(),
    )
}
