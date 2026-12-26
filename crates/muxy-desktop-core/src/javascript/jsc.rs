#![cfg_attr(
    target_os = "macos",
    allow(
        deprecated,
        reason = "Use the C API without Objective-C JSContext wrappers"
    )
)]

use std::ptr;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) use super::api::load;
use super::api::{
    self, JSCheckScriptSyntax, JSContextGetGlobalObject, JSContextRef, JSEvaluateScript,
    JSGlobalContextCreate, JSGlobalContextRef, JSGlobalContextRelease,
    JSObjectMakeFunctionWithCallback, JSObjectRef, JSObjectSetProperty,
    JSStringCreateWithCharacters, JSStringGetCharactersPtr, JSStringGetLength, JSStringRef,
    JSStringRelease, JSValueIsNumber, JSValueMakeString, JSValueRef, JSValueToNumber,
    JSValueToStringCopy, kJSPropertyAttributeDontDelete, kJSPropertyAttributeReadOnly,
};

const WATCHDOG_PERIOD: f64 = 0.1;

pub(super) fn parses(program: &str) -> bool {
    let program = JsString::new(program);
    unsafe {
        let context = JSGlobalContextCreate(ptr::null_mut());
        let parses = JSCheckScriptSyntax(context, program.0, ptr::null_mut(), 1, ptr::null_mut());
        JSGlobalContextRelease(context);
        parses
    }
}

struct JsString(JSStringRef);

impl JsString {
    fn new(text: &str) -> Self {
        let text: Vec<u16> = text.encode_utf16().collect();
        Self(unsafe { JSStringCreateWithCharacters(text.as_ptr(), text.len()) })
    }

    fn text(&self) -> String {
        unsafe {
            let length = JSStringGetLength(self.0);
            if length == 0 {
                return String::new();
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(
                JSStringGetCharactersPtr(self.0),
                length,
            ))
        }
    }
}

impl Drop for JsString {
    fn drop(&mut self) {
        unsafe {
            JSStringRelease(self.0);
        }
    }
}

pub(super) struct Context(JSGlobalContextRef);

impl Context {
    pub(super) fn new(stop: &Arc<AtomicBool>) -> Self {
        unsafe {
            let context = Self(JSGlobalContextCreate(ptr::null_mut()));
            api::set_execution_time_limit(
                context.0,
                WATCHDOG_PERIOD,
                Some(should_terminate),
                Arc::as_ptr(stop).cast_mut().cast(),
            );
            let name = JsString::new("__muxyNative");
            let callback = JSObjectMakeFunctionWithCallback(context.0, name.0, Some(dispatch));
            JSObjectSetProperty(
                context.0,
                JSContextGetGlobalObject(context.0),
                name.0,
                callback,
                kJSPropertyAttributeReadOnly | kJSPropertyAttributeDontDelete,
                ptr::null_mut(),
            );
            context
        }
    }

    pub(super) fn evaluate(&self, source: &str) -> Result<(), String> {
        self.value(source).map(|_| ())
    }

    fn value(&self, source: &str) -> Result<JSValueRef, String> {
        let source = JsString::new(source);
        let mut exception = ptr::null();
        unsafe {
            let value = JSEvaluateScript(
                self.0,
                source.0,
                ptr::null_mut(),
                ptr::null_mut(),
                1,
                &raw mut exception,
            );
            if exception.is_null() {
                Ok(value)
            } else {
                Err(value_text(self.0, exception))
            }
        }
    }

    pub(super) fn number(&self, source: &str) -> Result<Option<f64>, String> {
        let value = self.value(source)?;
        Ok(unsafe {
            (!value.is_null() && JSValueIsNumber(self.0, value))
                .then(|| JSValueToNumber(self.0, value, ptr::null_mut()))
        })
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        unsafe {
            JSGlobalContextRelease(self.0);
        }
    }
}

unsafe extern "C" fn should_terminate(context: JSContextRef, stop: *mut std::ffi::c_void) -> bool {
    if unsafe { &*stop.cast::<AtomicBool>() }.load(Ordering::Acquire) {
        return true;
    }
    unsafe {
        api::set_execution_time_limit(context, WATCHDOG_PERIOD, Some(should_terminate), stop);
    }
    false
}

unsafe fn value_text(context: JSContextRef, value: JSValueRef) -> String {
    let string = unsafe { JSValueToStringCopy(context, value, ptr::null_mut()) };
    if string.is_null() {
        String::new()
    } else {
        JsString(string).text()
    }
}

unsafe extern "C-unwind" fn dispatch(
    context: JSContextRef,
    _: JSObjectRef,
    _: JSObjectRef,
    count: usize,
    arguments: *mut JSValueRef,
    _: *mut JSValueRef,
) -> JSValueRef {
    let request = (count == 1).then(|| unsafe { value_text(context, *arguments) });
    let response = JsString::new(&super::script::answer(request));
    unsafe { JSValueMakeString(context, response.0) }
}
