//! hands a frame to the display and gets the next swapchain image on a thread
//! of their own, so the thread drawing never waits in vkQueuePresentKHR or
//! vkAcquireNextImageKHR. Presenting can take most of a millisecond in the
//! driver (on Wayland it hands the image to the compositor there), which at
//! hundreds of frames a second was most of the time a frame took to show.
//!
//! The drawing thread records and submits; this thread only presents what was
//! submitted and acquires the image after it, so it touches nothing but the
//! swapchain, the queue (under the queue lock) and semaphores it is given.
//! The drawing thread no longer touches the swapchain while this thread is in
//! use: every acquire and present happens here.
//!
//! The semaphores the acquires signal come from a pool the presenter owns and
//! hands out round-robin. A semaphore is acquired with again only after the
//! submission that waited on it has finished: acquisition `k + POOL` follows
//! the present of acquisition `k + POOL - 1`, whose submission came after the
//! presenter waited for the fence of the submission `FRAMES_IN_FLIGHT` before
//! it, at or after acquisition `k`'s, as long as `POOL >= FRAMES_IN_FLIGHT + 2`.

use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use ash::vk;

/// how long an acquire waits at a time, so a stop is seen while the display
/// holds every image (an occluded window on some compositors).
const ACQUIRE_SLICE_NS: u64 = 250_000_000;

/// an image the thread acquired, and the semaphore its acquire signals.
#[derive(Clone, Copy)]
pub(super) struct Acquired {
    pub index: u32,
    pub semaphore: vk::Semaphore,
    pub suboptimal: bool,
}

enum Command {
    /// acquire an image, signalling the semaphore.
    Acquire { swapchain: vk::SwapchainKHR, semaphore: vk::Semaphore },
    /// present an image once the semaphore is signalled, then acquire the
    /// next image with `next`.
    Present { swapchain: vk::SwapchainKHR, index: u32, wait: vk::Semaphore, next: vk::Semaphore },
}

#[derive(Default)]
struct State {
    /// commands sent and not yet done.
    pending: u32,
    /// the last image acquired, not yet taken.
    acquired: Option<Result<Acquired, vk::Result>>,
    /// a present found the swapchain out of date or suboptimal.
    stale: bool,
    /// a present failed otherwise.
    error: Option<vk::Result>,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub(super) struct AsyncPresenter {
    sender: Option<mpsc::Sender<Command>>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl AsyncPresenter {
    /// whether the thread is used: on unless ZAKURO_ASYNC_PRESENT=0.
    pub(super) fn wanted() -> bool {
        static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *WANTED.get_or_init(|| std::env::var("ZAKURO_ASYNC_PRESENT").map_or(true, |v| v != "0"))
    }

    pub(super) fn new(
        swapchain_device: ash::khr::swapchain::Device,
        queue: vk::Queue,
        queue_lock: Arc<Mutex<()>>,
    ) -> Result<AsyncPresenter, String> {
        let shared = Arc::new(Shared { state: Mutex::new(State::default()), changed: Condvar::new() });
        let (sender, receiver) = mpsc::channel::<Command>();
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("zakuro-present".into())
            .spawn(move || run(receiver, thread_shared, swapchain_device, queue, queue_lock))
            .map_err(|error| format!("could not start the present thread: {error}"))?;
        Ok(AsyncPresenter { sender: Some(sender), shared, thread: Some(thread) })
    }

    fn send(&self, command: Command) {
        self.shared.lock().pending += 1;
        if let Some(sender) = &self.sender {
            if sender.send(command).is_err() {
                // the thread is gone, nothing will come of it
                let mut state = self.shared.lock();
                state.pending -= 1;
                state.error.get_or_insert(vk::Result::ERROR_DEVICE_LOST);
            }
        }
    }

    /// acquires the first image of a swapchain, after it is made.
    pub(super) fn start(&self, swapchain: vk::SwapchainKHR, semaphore: vk::Semaphore) {
        self.send(Command::Acquire { swapchain, semaphore });
    }

    /// presents an image after its semaphore, and acquires the next with `next`.
    pub(super) fn present(&self, swapchain: vk::SwapchainKHR, index: u32, wait: vk::Semaphore, next: vk::Semaphore) {
        self.send(Command::Present { swapchain, index, wait, next });
    }

    /// the image acquired, waiting up to `timeout` for it. NOT_READY when
    /// nothing is being acquired, OUT_OF_DATE when a present found the
    /// swapchain stale, TIMEOUT when the wait ran out.
    pub(super) fn take_acquired(&self, timeout: Duration) -> Result<Acquired, vk::Result> {
        let mut state = self.shared.lock();
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(acquired) = state.acquired.take() {
                return acquired;
            }
            if state.pending == 0 {
                return Err(if state.stale { vk::Result::ERROR_OUT_OF_DATE_KHR } else { vk::Result::NOT_READY });
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(vk::Result::TIMEOUT);
            }
            state = self.shared.changed.wait_timeout(state, deadline - now).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
    }

    /// whether a present found the swapchain stale since the last call.
    pub(super) fn take_stale(&self) -> bool {
        std::mem::take(&mut self.shared.lock().stale)
    }

    /// a present's failure since the last call.
    pub(super) fn take_error(&self) -> Option<vk::Result> {
        self.shared.lock().error.take()
    }

    /// waits until the thread is done with everything sent, giving back an
    /// image it acquired that was not taken, whose semaphore is signalled
    /// with nothing waiting on it yet. after this the swapchain and queue are
    /// the caller's alone until the next command.
    pub(super) fn drain(&self) -> Option<Acquired> {
        let mut state = self.shared.lock();
        while state.pending > 0 {
            state = self.shared.changed.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        state.stale = false;
        match state.acquired.take() {
            Some(Ok(acquired)) => Some(acquired),
            _ => None,
        }
    }
}

impl Drop for AsyncPresenter {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.changed.notify_all();
        // closing the channel ends the thread's loop
        self.sender = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    receiver: mpsc::Receiver<Command>,
    shared: Arc<Shared>,
    swapchain_device: ash::khr::swapchain::Device,
    queue: vk::Queue,
    queue_lock: Arc<Mutex<()>>,
) {
    let acquire = |swapchain: vk::SwapchainKHR, semaphore: vk::Semaphore| -> Option<Result<Acquired, vk::Result>> {
        loop {
            // SAFETY: the swapchain is this thread's alone while commands are
            // pending, the semaphore is unsignalled with nothing pending on it
            let result = unsafe { swapchain_device.acquire_next_image(swapchain, ACQUIRE_SLICE_NS, semaphore, vk::Fence::null()) };
            match result {
                Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
                    if shared.lock().stop {
                        return None;
                    }
                }
                Ok((index, suboptimal)) => return Some(Ok(Acquired { index, semaphore, suboptimal })),
                Err(error) => return Some(Err(error)),
            }
        }
    };
    for command in receiver {
        let acquired = match command {
            Command::Acquire { swapchain, semaphore } => acquire(swapchain, semaphore),
            Command::Present { swapchain, index, wait, next } => {
                let waits = [wait];
                let swapchains = [swapchain];
                let indices = [index];
                let info = vk::PresentInfoKHR::default().wait_semaphores(&waits).swapchains(&swapchains).image_indices(&indices);
                let result = {
                    let _queue = queue_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    // SAFETY: the queue is held, the image was acquired and its
                    // rendering submitted to signal `wait`
                    unsafe { swapchain_device.queue_present(queue, &info) }
                };
                let stale = {
                    let mut state = shared.lock();
                    match result {
                        Ok(false) => {}
                        Ok(true) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => state.stale = true,
                        Err(error) => {
                            state.error.get_or_insert(error);
                        }
                    }
                    state.stale || state.error.is_some()
                };
                // the swapchain is remade before the next frame when stale
                if stale { None } else { acquire(swapchain, next) }
            }
        };
        let mut state = shared.lock();
        if let Some(acquired) = acquired {
            state.acquired = Some(acquired);
        }
        state.pending -= 1;
        drop(state);
        shared.changed.notify_all();
    }
}
