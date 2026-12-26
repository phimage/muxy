use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::{point, px, size};
use serde_json::{Value, json};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
    TranslateMessage, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
};
use windows::core::w;

use super::*;

const PATIENCE: Duration = Duration::from_secs(30);

fn data_directory() -> PathBuf {
    static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
    DIRECTORY
        .get_or_init(|| {
            let directory =
                std::env::temp_dir().join(format!("muxy-ui-webview2-{}", std::process::id()));
            set_data_directory(&directory);
            directory
        })
        .clone()
}

struct Harness {
    view: Option<NativeWebview>,
    events: Receiver<Event>,
    window: HWND,
    files: tempfile::TempDir,
}

impl Harness {
    fn open(page: &str) -> Option<Self> {
        if probe().is_err() {
            return None;
        }
        data_directory();
        let files = tempfile::tempdir().expect("extension folder");
        let root = files.path().join("extension");
        std::fs::create_dir(&root).expect("content root");
        std::fs::write(files.path().join("secret.txt"), "secret").expect("outside file");
        std::fs::write(root.join("inside.txt"), "inside").expect("inside file");
        std::fs::write(
            root.join("index.html"),
            page.replace("HANDLER", rules::handler()),
        )
        .expect("page");
        let window = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("webview test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                400,
                300,
                None,
                None,
                None,
                None,
            )
        }
        .expect("parent window");
        let source = Source {
            owner: "test.owner".into(),
            directory: root,
            entry: "index.html".into(),
        };
        let (view, events) =
            NativeWebview::open(window, source, "", Rgba::default()).expect("a page");
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(100.0)));
        view.sync(bounds, bounds, Rgba::default(), 0.0, 1.0);
        Some(Self {
            view: Some(view),
            events,
            window,
            files,
        })
    }

    fn view(&self) -> &NativeWebview {
        self.view.as_ref().expect("an open page")
    }

    fn until<T>(&self, mut found: impl FnMut(Event) -> Option<T>) -> T {
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            let mut message = MSG::default();
            while unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&raw const message);
                    DispatchMessageW(&raw const message);
                }
            }
            match self.events.try_recv() {
                Ok(Event::Asset { id, result }) => self.view().complete_asset(id, result),
                Ok(event) => {
                    if let Some(value) = found(event) {
                        return value;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        panic!("the page did not answer in time");
    }

    fn message(&self) -> (u64, u64, Value) {
        self.until(|event| match event {
            Event::Message {
                id,
                generation,
                json,
            } => Some((id, generation, serde_json::from_str(&json).expect("JSON"))),
            _ => None,
        })
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.view = None;
        let _ = unsafe { DestroyWindow(self.window) };
        let _ = self.files.path();
    }
}

#[test]
fn a_page_calls_the_app_and_reads_the_answer_or_the_error() {
    let Some(harness) = Harness::open(
        "<!doctype html><script>
        const call = body => webkit.messageHandlers.HANDLER.postMessage(body);
        (async () => {
          const answer = await call({ question: 'first' });
          const failure = await call({ question: 'second' }).catch(error => error.message);
          call({ answer, failure });
        })();
        </script>",
    ) else {
        return;
    };
    let (id, generation, body) = harness.message();
    assert_eq!(body, json!({ "question": "first" }));
    harness.view().reply(id, generation + 1, r#""stale""#);
    harness
        .view()
        .reply(id, generation, r#"{"text":"héllo \u2028"}"#);
    let (id, generation, _) = harness.message();
    harness.view().reply(id, generation, "not json");
    let (_, _, body) = harness.message();
    assert_eq!(
        body,
        json!({
            "answer": { "text": "héllo \u{2028}" },
            "failure": rules::INVALID_RESPONSE,
        })
    );
}

#[test]
fn a_page_reaches_only_its_own_files_and_never_the_network() {
    let Some(harness) = Harness::open(
        "<!doctype html><body><script>
        const read = url => fetch(url).then(
          async reply => reply.ok ? await reply.text() : 'refused', () => 'refused');
        const frame = url => new Promise(done => {
          const element = document.createElement('iframe');
          const seen = () => {
            let text = 'refused';
            try { text = element.contentDocument.body.textContent || 'refused'; } catch (_) {}
            done(text);
          };
          element.onload = seen;
          setTimeout(seen, 1500);
          element.src = url;
          document.body.append(element);
        });
        const root = location.origin === 'null' ? location.href.replace('/index.html', '') : location.origin;
        const other = root.replace('test.owner', 'another.owner');
        const connects = async Peer => {
          if (!Peer) return false;
          try {
            const peer = new Peer({ iceServers: [{ urls: 'stun:127.0.0.1:9' }] });
            peer.createDataChannel('x');
            await peer.setLocalDescription(await peer.createOffer());
            return await new Promise(done => {
              peer.onicecandidate = event => event.candidate && done(true);
              setTimeout(() => done(false), 1000);
            });
          } catch (_) { return false; }
        };
        const blank = () => {
          const element = document.createElement('iframe');
          document.body.append(element);
          return element.contentWindow;
        };
        (async () => webkit.messageHandlers.HANDLER.postMessage({
          inside: await read(root + '/inside.txt'),
          missing: await read(root + '/missing.txt'),
          parent: await read(root + '/%2e%2e/secret.txt'),
          escaped: await read(root + '/%2e%2e%5csecret.txt'),
          drive: await read(root + '/C%3A/Windows/win.ini'),
          stream: await read(root + '/inside.txt::$DATA'),
          other: await read(other + '/inside.txt'),
          network: await read('http://127.0.0.1:9/'),
          file: await frame('file:///C:/Windows/win.ini'),
          remote: await frame('http://127.0.0.1:9/'),
          peer: await connects(window.RTCPeerConnection),
          framedPeer: await connects(blank().RTCPeerConnection),
        }))();
        </script>",
    ) else {
        return;
    };
    let (_, _, body) = harness.message();
    assert_eq!(
        body,
        json!({
            "inside": "inside",
            "missing": "refused",
            "parent": "refused",
            "escaped": "refused",
            "drive": "refused",
            "stream": "refused",
            "other": "refused",
            "network": "refused",
            "file": "refused",
            "remote": "refused",
            "peer": false,
            "framedPeer": false,
        })
    );
}

#[test]
fn a_page_cannot_leave_its_folder_and_a_framed_page_cannot_call_the_app() {
    let Some(harness) = Harness::open(
        "<!doctype html><body><script>
        if (window !== top) {
          const reached = !!(window.webkit && webkit.messageHandlers);
          try { chrome.webview.postMessage({ id: 1, body: 'from a frame' }); } catch (_) {}
          parent.framed = reached;
        } else {
          const element = document.createElement('iframe');
          element.src = location.href;
          element.onload = () => {
            location.href = 'http://127.0.0.1:9/';
            setTimeout(() => webkit.messageHandlers.HANDLER.postMessage(
              { framed: window.framed, here: location.pathname }), 500);
          };
          document.body.append(element);
        }
        </script>",
    ) else {
        return;
    };
    let mut navigations = 0;
    let body = harness.until(|event| match event {
        Event::Navigated => {
            navigations += 1;
            None
        }
        Event::Message { json, .. } => Some(json),
        Event::Failed(error) => panic!("{error}"),
        _ => None,
    });
    let body: Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(body, json!({ "framed": false, "here": "/index.html" }));
    assert_eq!(navigations, 1);
}

#[test]
fn a_hidden_page_still_has_a_picture_and_a_missing_page_reports_a_failure() {
    let Some(harness) =
        Harness::open("<!doctype html><body style='margin:0;background:rgb(10,20,30)'></body>")
    else {
        return;
    };
    harness.until(|event| matches!(event, Event::Loaded).then_some(()));
    harness.view().snapshot();
    let image = harness.until(|event| match event {
        Event::Snapshot { image, .. } => Some(image),
        _ => None,
    });
    assert_eq!((image.width, image.height), (200, 100));
    assert_eq!(image.bgra[..4], [30, 20, 10, 255]);
    harness.view().evaluate("location.href = 'missing.html'");
    harness.until(|event| matches!(event, Event::Failed(_)).then_some(()));
}
