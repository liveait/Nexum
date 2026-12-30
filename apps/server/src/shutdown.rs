//! Process shutdown coordination for SIGTERM/SIGINT (persistence-robustness
//! wave, D#12).
//!
//! Termination signals are blocked on every thread spawned after
//! [`block_and_spawn_watcher`] and consumed by a single watcher thread. The
//! watcher runs the registered hook — persisting sampled progress and
//! flushing the repository — before setting the flag the serving loops poll,
//! so no loop can observe the flag before the flush completed. This mirrors
//! the managed control-channel stop policy: workers are never cancelled or
//! joined, and their persisted partials are recovered on restart.
//!
//! Non-unix platforms keep the default termination behavior; the registry
//! stays available so call sites compile unchanged. The registry holds the
//! hook for the process lifetime, which also pins whatever the hook captures
//! — for the server that is the shared state, and with it the data-directory
//! lock. Harmless for a one-shot server binary; never register long-lived
//! captures from a library context.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

static SHUTDOWN_RECEIVED: AtomicBool = AtomicBool::new(false);
static HOOK: Mutex<Option<Arc<dyn Fn() + Send + Sync + 'static>>> = Mutex::new(None);

/// True once a termination signal was consumed and the hook ran.
pub fn received() -> bool {
    SHUTDOWN_RECEIVED.load(Ordering::Acquire)
}

/// Runs one hook, containing panics: a hook failure must not kill the watcher
/// (which would leave termination signals blocked with no consumer) nor the
/// caller of [`register_shutdown_hook`] during the startup race. The process
/// is already shutting down either way, and the callers still raise or observe
/// the flag afterwards.
fn run_hook(hook: &Arc<dyn Fn() + Send + Sync>) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook()));
    if result.is_err() {
        eprintln!("shutdown hook panicked; continuing with shutdown anyway");
    }
}

/// Registers the process shutdown hook. A signal consumed before registration
/// (the tiny startup window) runs the hook here. Store, check and the
/// possible immediate run share the registry lock with the watcher's
/// read-run-raise step, so the hook can never be missed: whichever side holds
/// the lock last observes the other side's state. The hook itself must not
/// re-enter the registry — persisting progress does not.
pub fn register_shutdown_hook(hook: impl Fn() + Send + Sync + 'static) {
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(hook);
    let mut registry = HOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *registry = Some(Arc::clone(&hook));
    if received() {
        run_hook(&hook);
    }
}

/// The watcher's post-signal step: run the registered hook, then raise the
/// flag. Holding the registry lock across read, run and raise keeps the flag
/// from ever being observed before the hook completed, and lets a repeated
/// signal skip a second run.
#[cfg(any(unix, test))]
fn hook_for_signal() {
    let registry = HOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if received() {
        return;
    }
    if let Some(hook) = registry.as_ref() {
        run_hook(hook);
    }
    SHUTDOWN_RECEIVED.store(true, Ordering::Release);
}

#[cfg(unix)]
mod unix_impl {
    use super::hook_for_signal;
    use std::sync::OnceLock;

    fn termination_set() -> libc::sigset_t {
        // SAFETY: a zeroed sigset_t of the platform's size is the documented
        // starting point for sigemptyset.
        let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
        // SAFETY: `set` is a live, zeroed sigset_t.
        unsafe {
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGTERM);
            libc::sigaddset(&mut set, libc::SIGINT);
        }
        set
    }

    /// Blocks SIGTERM/SIGINT on the calling thread — threads spawned afterwards
    /// inherit the mask — and starts the watcher that consumes them. Only the
    /// first call has an effect. A second Ctrl-C cannot force an immediate
    /// exit; SIGQUIT or SIGKILL remain the escape hatches.
    pub fn block_and_spawn_watcher() {
        static STARTED: OnceLock<()> = OnceLock::new();
        if STARTED.set(()).is_err() {
            return;
        }
        let set = termination_set();
        // SAFETY: SIG_BLOCK with a valid signal set and no output for the
        // previous mask.
        unsafe {
            libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        }
        std::thread::Builder::new()
            .name("nexum-shutdown".to_owned())
            .spawn(|| {
                let set = termination_set();
                loop {
                    let mut signal = 0;
                    // SAFETY: `set` stays valid for the call and `signal` is a
                    // live int; sigwait only consumes blocked signals, which
                    // every thread in this process blocks by inheritance.
                    let status = unsafe { libc::sigwait(&set, &mut signal) };
                    if status == libc::EINTR {
                        continue;
                    }
                    if status != 0 {
                        break;
                    }
                    hook_for_signal();
                }
            })
            .expect("could not start the shutdown watcher thread");
    }
}

#[cfg(unix)]
pub use unix_impl::block_and_spawn_watcher;

/// Default termination behavior on non-unix platforms.
#[cfg(not(unix))]
pub fn block_and_spawn_watcher() {}

#[cfg(test)]
mod tests {
    // One test on purpose: the received flag and the hook registry are
    // process-global, so independent tests would interfere depending on order.
    // The watcher is never started here — in-process signals could be delivered
    // to unblocked harness threads — so the test drives the post-signal seam
    // directly. Real signals are covered by the server integration test. The
    // test leaves the flag raised for the rest of this test binary, which is
    // harmless today (no other test starts the watcher or observes
    // `received()`); any future in-process serving test must account for it.
    use super::{hook_for_signal, received, register_shutdown_hook};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn the_hook_completes_before_the_flag_and_late_registrations_still_run() {
        let first = Arc::new(AtomicBool::new(false));
        let first_writer = Arc::clone(&first);
        register_shutdown_hook(move || first_writer.store(true, Ordering::SeqCst));
        assert!(
            !received(),
            "the flag must stay clear until a signal arrives"
        );
        hook_for_signal();
        assert!(
            first.load(Ordering::SeqCst),
            "the hook must run when the signal is consumed"
        );
        assert!(
            received(),
            "the flag must be raised only after the hook completed"
        );
        let late = Arc::new(AtomicBool::new(false));
        let late_writer = Arc::clone(&late);
        register_shutdown_hook(move || late_writer.store(true, Ordering::SeqCst));
        assert!(
            late.load(Ordering::SeqCst),
            "a hook registered after the signal must still run"
        );
    }
}
