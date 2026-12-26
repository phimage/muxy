use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, GetAvailableCoreWebView2BrowserVersionString,
    ICoreWebView2CustomSchemeRegistration, ICoreWebView2Environment,
    ICoreWebView2EnvironmentOptions,
};
use webview2_com::{
    CoreWebView2CustomSchemeRegistration, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2EnvironmentCompletedHandler, take_pwstr,
};
use windows::Win32::Foundation::E_POINTER;
use windows::core::{Error, HSTRING, PCWSTR, PWSTR};

use super::super::{Failure, rules};
use crate::sync::Unpoison;

static DATA_DIRECTORY: Mutex<Option<PathBuf>> = Mutex::new(None);

pub(super) fn set_data_directory(directory: &Path) {
    *DATA_DIRECTORY.lock().unpoison() = Some(directory.to_owned());
}

pub(super) fn native(error: &Error) -> Failure {
    Failure::Native(error.message())
}

pub(super) fn runtime() -> Result<(), Failure> {
    let mut version = PWSTR::null();
    let found =
        unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &raw mut version) };
    let version = take_pwstr(version);
    match found {
        Ok(()) if !version.is_empty() => Ok(()),
        Ok(()) => Err(Failure::MissingWebView2(String::new())),
        Err(error) => Err(Failure::MissingWebView2(error.message())),
    }
}

type Waiting = Box<dyn FnOnce(Result<ICoreWebView2Environment, Failure>)>;

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Starting(Vec<Waiting>),
    Ready(ICoreWebView2Environment),
}

thread_local! { static STATE: RefCell<State> = RefCell::default(); }

pub(super) fn with(job: impl FnOnce(Result<ICoreWebView2Environment, Failure>) + 'static) {
    let ready = STATE.with_borrow(|state| match state {
        State::Ready(environment) => Some(environment.clone()),
        _ => None,
    });
    if let Some(environment) = ready {
        job(Ok(environment));
        return;
    }
    let starts = STATE.with_borrow_mut(|state| {
        if let State::Starting(waiting) = state {
            waiting.push(Box::new(job));
            false
        } else {
            *state = State::Starting(vec![Box::new(job)]);
            true
        }
    });
    if starts && let Err(failure) = start() {
        finish(&Err(failure));
    }
}

pub(super) fn forget() {
    STATE.with_borrow_mut(|state| {
        if matches!(state, State::Ready(_)) {
            *state = State::Idle;
        }
    });
}

fn finish(result: &Result<ICoreWebView2Environment, Failure>) {
    let next = match result {
        Ok(environment) => State::Ready(environment.clone()),
        Err(_) => State::Idle,
    };
    let previous = STATE.with_borrow_mut(|state| std::mem::replace(state, next));
    if let State::Starting(waiting) = previous {
        for job in waiting {
            job(result.clone());
        }
    }
}

fn start() -> Result<(), Failure> {
    runtime()?;
    let directory = DATA_DIRECTORY.lock().unpoison().clone().unwrap_or_default();
    if !directory.as_os_str().is_empty() {
        std::fs::create_dir_all(&directory).map_err(|error| Failure::Native(error.to_string()))?;
    }
    let scheme = CoreWebView2CustomSchemeRegistration::new(rules::scheme().to_owned());
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        scheme.set_treat_as_secure(true);
        scheme.set_has_authority_component(true);
        scheme.set_allowed_origins(vec![format!("{}://*", rules::scheme())]);
        options.set_enable_tracking_prevention(false);
        options.set_scheme_registrations(vec![Some(ICoreWebView2CustomSchemeRegistration::from(
            scheme,
        ))]);
    }
    let done =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(|result, environment| {
            finish(
                &result
                    .and_then(|()| environment.ok_or_else(|| Error::from(E_POINTER)))
                    .map_err(|error| native(&error)),
            );
            Ok(())
        }));
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(directory.as_path()),
            &ICoreWebView2EnvironmentOptions::from(options),
            &done,
        )
    }
    .map_err(|error| native(&error))
}
