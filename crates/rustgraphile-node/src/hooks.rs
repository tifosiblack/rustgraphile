//! Calls of the synchronous hooks, which run while the model is built.

use std::sync::{Mutex, mpsc};

use napi::Status;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use serde::Deserialize;
use serde_json::Value;

/// Takes a hook call as JSON and returns a [`Reply`] as JSON. It does not keep the process alive.
pub type HookFunction = ThreadsafeFunction<String, String, String, Status, false, true>;

/// What JavaScript answers: a hook that throws answers with `error`.
#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    value: Value,
    error: Option<String>,
}

pub struct Hooks {
    function: HookFunction,
    /// The first failure since the last [`Hooks::take_error`]. Model hooks cannot fail in Rust, so the
    /// build reads it once the model is done.
    error: Mutex<Option<String>>,
}

impl Hooks {
    pub fn new(function: HookFunction) -> Self {
        Self {
            function,
            error: Mutex::new(None),
        }
    }

    fn error(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.error.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub fn take_error(&self) -> Option<String> {
        self.error().take()
    }

    /// The result of a hook, or `None` when it returned nothing or failed. After a failure, the
    /// remaining hooks of the build are skipped.
    ///
    /// Blocks until the JavaScript thread has run the hook, so it must not be called on that thread.
    pub fn call(&self, call: &Value) -> Option<Value> {
        if self.error().is_some() {
            return None;
        }
        match self.reply(call.to_string()) {
            Ok(Reply {
                error: Some(error), ..
            })
            | Err(error) => {
                *self.error() = Some(error);
                None
            }
            Ok(Reply { value, .. }) => (!value.is_null()).then_some(value),
        }
    }

    fn reply(&self, call: String) -> Result<Reply, String> {
        let (send, receive) = mpsc::channel();
        let status = self.function.call_with_return_value(
            call,
            ThreadsafeFunctionCallMode::Blocking,
            move |reply, _| {
                let _ = send.send(reply);
                Ok(())
            },
        );
        if status != Status::Ok {
            return Err(format!("could not call the plugin: {status}"));
        }
        let reply = receive
            .recv()
            .map_err(|_| "the JavaScript thread stopped".to_owned())?
            .map_err(|err| err.to_string())?;
        serde_json::from_str(&reply).map_err(|err| err.to_string())
    }
}
