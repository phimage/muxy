use std::cell::RefCell;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;

use muxy_core::capability::Capability;

use super::engine::{self, Context};
use super::{Call, Event};

const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const RETRY: Duration = Duration::from_millis(16);
const MAX_DELAY_MS: f64 = 86_400_000.0;

pub const CAPABILITY: Capability = Capability::Supported;

pub fn probe() -> Capability {
    match engine::load() {
        Ok(()) => Capability::Supported,
        Err(reason) => Capability::Unavailable(reason),
    }
}

#[derive(Debug)]
pub struct Script {
    input: mpsc::Sender<String>,
    cancelled: Arc<AtomicBool>,
}

impl Script {
    pub fn start(source: String) -> std::io::Result<(Self, async_channel::Receiver<Event>)> {
        let (input, scripts) = mpsc::channel::<String>();
        let (events, receiver) = async_channel::bounded(64);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        std::thread::Builder::new()
            .name("extension-script".into())
            .spawn(move || {
                if let Err(error) = engine::load() {
                    let _ = events.try_send(Event::Error(error));
                    return;
                }
                HOST.with(|host| {
                    *host.borrow_mut() = Some(Host {
                        events: events.clone(),
                        cancelled: stop.clone(),
                    });
                });
                let context = Context::new(&stop);
                if let Err(error) = context.evaluate(&source) {
                    let _ = events.try_send(Event::Error(error));
                }
                let mut wait = tick(&context);
                while !stop.load(Ordering::Acquire) {
                    let next = match wait {
                        Some(wait) => scripts.recv_timeout(wait),
                        None => scripts
                            .recv()
                            .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                    };
                    match next {
                        Ok(script) => {
                            if let Err(error) = context.evaluate(&script) {
                                let _ = events.try_send(Event::Error(error));
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    wait = tick(&context);
                }
                HOST.with(|host| host.borrow_mut().take());
            })?;
        Ok((Self { input, cancelled }, receiver))
    }

    pub fn evaluate(&self, source: String) {
        let _ = self.input.send(source);
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub fn is_async_function_body(body: &str) -> bool {
    engine::load().is_ok() && engine::parses(&format!("(async () => {{\n{body}\n}});"))
}

fn tick(context: &Context) -> Option<Duration> {
    let Ok(milliseconds) = context.number("globalThis.__muxyTick?.()") else {
        return Some(RETRY);
    };
    milliseconds
        .filter(|milliseconds| *milliseconds >= 0.0)
        .map(|milliseconds| Duration::from_secs_f64(milliseconds.min(MAX_DELAY_MS) / 1000.0))
}

struct Host {
    events: async_channel::Sender<Event>,
    cancelled: Arc<AtomicBool>,
}

thread_local! { static HOST: RefCell<Option<Host>> = const { RefCell::new(None) }; }

pub(super) fn answer(request: Option<String>) -> String {
    request
        .and_then(ask)
        .unwrap_or_else(|| r#"{"ok":false,"error":"script is no longer active"}"#.into())
}

fn ask(request: String) -> Option<String> {
    HOST.with(|host| {
        let host = host.borrow();
        let host = host.as_ref()?;
        if request.len() > MAX_REQUEST_BYTES || host.cancelled.load(Ordering::Acquire) {
            return None;
        }
        let (reply, result) = mpsc::sync_channel(1);
        host.events
            .try_send(Event::Call(Call { request, reply }))
            .ok()?;
        loop {
            match result.recv_timeout(Duration::from_millis(50)) {
                Ok(response) => return Some(response),
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(mpsc::RecvTimeoutError::Timeout) if host.cancelled.load(Ordering::Acquire) => {
                    return None;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(source: &'static str, stop_after: Option<Duration>) -> Option<bool> {
        let stop = Arc::new(AtomicBool::new(false));
        let (done, finished) = mpsc::channel();
        let flag = stop.clone();
        std::thread::spawn(move || {
            let context = Context::new(&flag);
            let _ = done.send(context.evaluate(source).is_err());
        });
        if let Some(after) = stop_after {
            std::thread::sleep(after);
            stop.store(true, Ordering::Release);
        }
        finished.recv_timeout(Duration::from_secs(10)).ok()
    }

    #[test]
    fn stopping_ends_a_script_that_never_returns() {
        if engine::load().is_err() {
            return;
        }
        assert_eq!(
            run("for (;;) {}", Some(Duration::from_millis(300))),
            Some(true)
        );
    }

    #[test]
    fn stopping_ends_a_chain_of_promises_that_never_settles() {
        if engine::load().is_err() {
            return;
        }
        let source = "const again = () => Promise.resolve().then(again); again();";
        assert!(run(source, Some(Duration::from_millis(300))).is_some());
    }

    #[test]
    fn a_long_script_that_is_not_stopped_runs_to_the_end() {
        if engine::load().is_err() {
            return;
        }
        let source = "const end = Date.now() + 400; while (Date.now() < end) {}";
        assert_eq!(run(source, None), Some(false));
    }

    #[test]
    fn a_script_calls_the_app_runs_its_promises_and_reports_its_errors() {
        if engine::load().is_err() {
            return;
        }
        let (script, events) = Script::start(
            "Promise.resolve('é \u{1f980}').then(text => {
               globalThis.answer = JSON.parse(__muxyNative(JSON.stringify(text)));
             });"
            .into(),
        )
        .expect("a script");
        let next = || {
            let (sender, receiver) = mpsc::channel();
            let events = events.clone();
            std::thread::spawn(move || sender.send(events.recv_blocking()));
            receiver
                .recv_timeout(Duration::from_secs(10))
                .expect("an event in time")
                .expect("a running script")
        };
        let Event::Call(call) = next() else {
            panic!("the script did not call the app");
        };
        assert_eq!(call.request, "\"é \u{1f980}\"");
        call.reply.send(r#"{"ok":true}"#.into()).expect("a waiter");
        script.evaluate("throw new Error('answered ' + globalThis.answer.ok)".into());
        let Event::Error(error) = next() else {
            panic!("the script did not report its error");
        };
        assert_eq!(error, "Error: answered true");
    }

    #[test]
    fn only_a_complete_function_body_is_accepted() {
        if engine::load().is_err() {
            return;
        }
        assert!(is_async_function_body("return await value;"));
        assert!(!is_async_function_body("return ("));
    }

    #[test]
    fn checking_a_function_body_runs_none_of_it() {
        if engine::load().is_err() {
            return;
        }
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || done.send(is_async_function_body("}); for (;;) {} (() => {")));
        assert!(finished.recv_timeout(Duration::from_secs(10)).is_ok());
    }
}
