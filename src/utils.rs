use esp_idf_svc::sys::{uxTaskGetStackHighWaterMark2, TaskHandle_t};
use futures::FutureExt;
use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::{future::Future, os::unix::thread::JoinHandleExt, task::Poll, thread::JoinHandle};

#[repr(C)]
#[allow(non_camel_case_types)]
struct esp_pthread_entry {
    list_node: *const (),
    handle: TaskHandle_t,
}

#[cfg(target_vendor = "espressif")]
pub fn get_task_from_join_handle<T>(handle: &JoinHandle<T>) -> TaskHandle_t {
    let pthread_t = handle.as_pthread_t();
    let esp_pthread_entry = pthread_t as *const esp_pthread_entry;
    // SAFETY: on esp pthread_t is a pointer to [esp_pthread_entry]
    unsafe { (*esp_pthread_entry).handle }
}

pub fn get_stack_high_watermark<T>(handle: &JoinHandle<T>) -> u32 {
    let task_handle = get_task_from_join_handle(handle);
    // SAFETY: task_handle is fresh from a JoinHandle<T>
    unsafe { uxTaskGetStackHighWaterMark2(task_handle) }
}

/// The LoggedFuture struct wraps another Future and
/// will log all poll calls.
#[derive(Debug)]
pub struct LoggedFuture<T, F: Future<Output = T> + Unpin> {
    pub future: F,
    pub label: String,
}

impl<T, F> Future for LoggedFuture<T, F>
where
    T: Debug,
    F: Future<Output = T> + Unpin,
{
    type Output = F::Output;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Self::Output> {
        log::info!(target: "futures_log", "Polling future `{}'", self.label);
        let poll = self.future.poll_unpin(cx);
        log::info!(target: "futures_log", "Future `{}' polled: {:?}", self.label, poll);
        poll
    }
}

#[derive(Clone)]
pub struct SyncBool(pub Arc<AtomicBool>);

impl SyncBool {
    pub fn new(value: bool) -> Self {
        SyncBool(Arc::new(AtomicBool::new(value)))
    }

    pub fn load(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub fn store(&self, value: bool) {
        self.0.store(value, Ordering::Relaxed)
    }

    pub fn set(&self) {
        self.store(true)
    }
}
