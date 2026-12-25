//! JavaScript callbacks that describe resources (spec G06).
//!
//! A query runs on a native thread, and a callback runs only on the thread of its own
//! environment. [`Bridge::describe`] posts the resource there and waits for the answer,
//! checking the query's deadline and cancellation while it does, so a busy or ended
//! environment cannot hold the query past them. An answer that arrives later is dropped.

use super::{AtomicBool, Cancellation, LazyLock, Mutex, Ordering, Weak};
use napi::bindgen_prelude::{FnArgs, Function};
use napi::threadsafe_function::{
    ThreadsafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use napi_derive::napi;
use sparkles::sparql::QueryOptions;
use sparkles::sparql::describe::CallbackHandler;
use sparkles::sparql::extensions::{ScalarContext, ScalarError};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::Duration;

/// How often a waiting query checks its deadline and cancellation.
const POLL: Duration = Duration::from_millis(20);

/// A resource for the callback, and whether its query has stopped waiting.
pub struct Call {
    resource: String,
    abandoned: Arc<AtomicBool>,
}

type DescribeFn =
    ThreadsafeFunction<Call, String, FnArgs<(Option<String>,)>, napi::Status, false, true, 0>;

pub(crate) struct Bridge(DescribeFn);

/// The registered callbacks by the number that a query's options carry. The cancellation
/// token of the query owns each one.
static BRIDGES: LazyLock<Mutex<HashMap<u32, Weak<Bridge>>>> = LazyLock::new(Default::default);
static NEXT: AtomicU32 = AtomicU32::new(1);

#[napi]
impl Cancellation {
    /// Register the callback of this token's query and return its number for the query's
    /// options. It takes a resource as JSON, or `null` when no query waits for it any
    /// more. It must not throw, and its answer is `q` with a query or `e` with an error
    /// message.
    #[napi]
    pub fn describe(
        &self,
        callback: Function<'_, FnArgs<(Option<String>,)>, String>,
    ) -> napi::Result<u32> {
        let call: DescribeFn = callback
            .build_threadsafe_function::<Call>()
            .callee_handled::<false>()
            .weak::<true>()
            .max_queue_size::<0>()
            .build_callback(|context: ThreadsafeCallContext<Call>| {
                let Call {
                    resource,
                    abandoned,
                } = context.value;
                let resource = (!abandoned.load(Ordering::Relaxed)).then_some(resource);
                Ok(FnArgs::from((resource,)))
            })?;
        let bridge = Arc::new(Bridge(call));
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut bridges = BRIDGES.lock();
        bridges.retain(|_, bridge| bridge.strong_count() > 0);
        bridges.insert(id, Arc::downgrade(&bridge));
        *self.describe.lock() = Some(bridge);
        Ok(id)
    }
}

/// Marks a call abandoned when its query stops waiting, by any path.
struct Waiting(Arc<AtomicBool>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Bridge {
    fn describe(
        &self,
        context: &ScalarContext<'_>,
        resource: &oxrdf::Term,
    ) -> Result<String, ScalarError> {
        let fail = |message: &str| Err(ScalarError::Execution(message.into()));
        let waiting = Waiting(Arc::default());
        let (tx, rx) = sync_channel(1);
        let status = self.0.call_with_return_value(
            Call {
                resource: super::terms::encode(resource).to_string(),
                abandoned: waiting.0.clone(),
            },
            ThreadsafeFunctionCallMode::NonBlocking,
            move |answer, _| {
                let _ = tx.try_send(answer.ok());
                Ok(())
            },
        );
        if status != napi::Status::Ok {
            context.check()?;
            return fail("the environment of the DESCRIBE callback has ended");
        }
        let answer = loop {
            match rx.recv_timeout(POLL) {
                Ok(answer) => break answer,
                Err(RecvTimeoutError::Timeout) => context.check()?,
                Err(RecvTimeoutError::Disconnected) => {
                    context.check()?;
                    return fail("the environment of the DESCRIBE callback has ended");
                }
            }
        };
        let Some(mut answer) = answer else {
            return fail("the DESCRIBE callback gave no answer");
        };
        match answer.as_bytes().first() {
            Some(b'q') => {
                answer.remove(0);
                Ok(answer)
            }
            Some(b'e') => fail(&answer[1..]),
            _ => fail("the DESCRIBE callback gave a malformed answer"),
        }
    }
}

/// Describe the resources of `opts`' query with the callback registered as `id`.
/// The text it returns may use the prefixes of the query's own options.
pub(crate) fn attach(opts: &mut QueryOptions, id: u64) -> sparkles::Result<()> {
    let bridge = u32::try_from(id)
        .ok()
        .and_then(|id| BRIDGES.lock().get(&id).and_then(Weak::upgrade))
        .ok_or_else(|| sparkles::Error::invalid("the DESCRIBE callback is no longer registered"))?;
    let handler = CallbackHandler::new(
        "callback",
        opts.prefixes.clone(),
        move |context: &ScalarContext<'_>, resource: &oxrdf::Term| {
            bridge.describe(context, resource)
        },
    )?;
    opts.describe.mode = handler.mode();
    opts.describe_handler = Some(Arc::new(handler));
    Ok(())
}
