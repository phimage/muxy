use std::ffi::CString;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use rquickjs::context::EvalOptions;
use rquickjs::object::Property;
use rquickjs::{CatchResultExt, CaughtError, Coerced, Ctx, FromJs, Function, Runtime, Value, qjs};

const MAX_STACK_BYTES: usize = 1024 * 1024;

#[allow(
    clippy::unnecessary_wraps,
    reason = "The Linux engine, which shares this signature, can fail"
)]
pub(super) fn load() -> Result<(), String> {
    Ok(())
}

pub(super) fn parses(program: &str) -> bool {
    let Ok(program) = CString::new(program) else {
        return false;
    };
    let flags = qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY;
    Runtime::new()
        .and_then(|runtime| rquickjs::Context::full(&runtime))
        .is_ok_and(|context| {
            context.with(|ctx| unsafe {
                let compiled = qjs::JS_Eval(
                    ctx.as_raw().as_ptr(),
                    program.as_ptr(),
                    program.as_bytes().len() as _,
                    c"script".as_ptr(),
                    flags.cast_signed(),
                );
                let parses = !qjs::JS_IsException(compiled);
                qjs::JS_FreeValue(ctx.as_raw().as_ptr(), compiled);
                parses
            })
        })
}

struct Engine {
    context: rquickjs::Context,
    _runtime: Runtime,
    stop: Arc<AtomicBool>,
}

pub(super) struct Context(Result<Engine, String>);

impl Context {
    pub(super) fn new(stop: &Arc<AtomicBool>) -> Self {
        Self(create(stop.clone()).map_err(|error| error.to_string()))
    }

    pub(super) fn evaluate(&self, source: &str) -> Result<(), String> {
        self.value(source, |_| ())
    }

    pub(super) fn number(&self, source: &str) -> Result<Option<f64>, String> {
        self.value(source, |value| value.as_number())
    }

    fn value<T>(&self, source: &str, read: impl FnOnce(Value<'_>) -> T) -> Result<T, String> {
        let Engine { context, stop, .. } = self.0.as_ref().map_err(Clone::clone)?;
        context.with(|ctx| {
            let result = evaluate(&ctx, source).map(read);
            while ctx.drain_jobs().is_err() && !stop.load(Ordering::Acquire) {}
            result
        })
    }
}

fn create(stop: Arc<AtomicBool>) -> rquickjs::Result<Engine> {
    let runtime = Runtime::new()?;
    runtime.set_max_stack_size(MAX_STACK_BYTES);
    let interrupted = stop.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || interrupted.load(Ordering::Acquire))));
    let context = rquickjs::Context::full(&runtime)?;
    context.with(|ctx| {
        let native = Function::new(ctx.clone(), |request: Coerced<String>| {
            super::script::answer(Some(request.0))
        })?;
        ctx.globals().prop("__muxyNative", Property::from(native))
    })?;
    Ok(Engine {
        context,
        _runtime: runtime,
        stop,
    })
}

fn evaluate<'js>(ctx: &Ctx<'js>, source: &str) -> Result<Value<'js>, String> {
    let mut options = EvalOptions::default();
    options.strict = false;
    ctx.eval_with_options(source, options)
        .catch(ctx)
        .map_err(|error| describe(ctx, error))
}

fn describe<'js>(ctx: &Ctx<'js>, error: CaughtError<'js>) -> String {
    let thrown = match error {
        CaughtError::Exception(exception) => exception.into_value(),
        CaughtError::Value(value) => value,
        CaughtError::Error(error) => return error.to_string(),
    };
    Coerced::<String>::from_js(ctx, thrown).map_or_else(|_| String::new(), |text| text.0)
}
