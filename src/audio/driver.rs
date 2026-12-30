//! Calls into an audio driver that may never come back
//!
//! A driver that has hung (macOS's `coreaudiod`, an interface's driver) does
//! not fail a call, it never returns from it. Whatever thread made the call is
//! then gone with it. So the calls that can hang are made on threads of their
//! own, and the caller waits for them for a limited time instead of for good.
//!
//! A thread that is still inside a hung call cannot be stopped. It is left to
//! finish or to stay: what it produces if it ever comes back is dropped.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use super::error::AudioError;

/// How long opening a stream may take. Opening one takes a few hundred
/// milliseconds at most; the room above that is for an interface that wakes
/// up slowly.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(8);

/// How long listing the devices may take. It normally takes milliseconds, and
/// the settings window waits for it.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(3);

/// How long closing a stream is waited for. Closing a stream that hung is not
/// waited out: the next open must not sit behind it.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// How often a wait for an open looks whether it is still wanted
const GIVE_UP_CHECK: Duration = Duration::from_millis(10);

thread_local! {
    /// Set by [`give_up_opens_when`]
    static GIVE_UP: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// From now on, streams opened from the calling thread are given up on once
/// `flag` is set: one being waited for is left to be closed when it finishes,
/// and no other is started.
pub(crate) fn give_up_opens_when(flag: Arc<AtomicBool>) {
    GIVE_UP.with(|give_up| *give_up.borrow_mut() = Some(flag));
}

fn opens_given_up() -> bool {
    GIVE_UP.with(|give_up| {
        give_up
            .borrow()
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
    })
}

/// Waits at most `timeout` for an open to say how it went, or until it is no
/// longer wanted
fn wait_for_open(
    what: &str,
    ready: &mpsc::Receiver<Result<(), AudioError>>,
    timeout: Duration,
) -> Result<(), AudioError> {
    let deadline = Instant::now() + timeout;
    loop {
        if opens_given_up() {
            return Err(given_up(what));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match ready.recv_timeout(left.min(GIVE_UP_CHECK)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) if !left.is_zero() => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                warn!("Opening the {} did not finish within {:?}", what, timeout);
                return Err(AudioError::DeviceUnresponsive(what.to_string()));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(AudioError::StreamError(format!(
                    "opening the {} stopped",
                    what
                )))
            }
        }
    }
}

fn given_up(what: &str) -> AudioError {
    AudioError::StreamError(format!(
        "gave up opening the {}: the session is stopping",
        what
    ))
}

/// Runs `work` on a thread of its own and waits at most `timeout` for it.
///
/// `what` names the call in the error and the log.
///
/// # Errors
/// [`AudioError::DeviceUnresponsive`] when `work` had not returned by then.
/// It keeps running, and its result is dropped when it does return.
pub fn bounded<T: Send + 'static>(
    what: &str,
    timeout: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, AudioError> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name(format!("audio-{}", what.replace(' ', "-")))
        .spawn(move || {
            let _ = tx.send(work());
        })
        .map_err(|e| AudioError::DeviceOpenFailed(format!("{}: {}", what, e)))?;
    match rx.recv_timeout(timeout) {
        Ok(result) => Ok(result),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            warn!("{} did not return within {:?}", what, timeout);
            Err(AudioError::DeviceUnresponsive(what.to_string()))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(AudioError::StreamError(format!("{} stopped", what)))
        }
    }
}

/// A resource, alive on the thread that opened it
///
/// A `cpal::Stream` cannot leave the thread that built it; an ASIO session
/// (`audio::asio`) holds a COM apartment with the same restriction. Either
/// way, the thread stays until the resource is to be closed. That is also
/// what lets the caller stop waiting for an open that hangs: the thread is
/// what hangs, not the caller.
pub(crate) struct StreamHost {
    /// Dropping this tells the thread to close the resource
    close: Option<mpsc::Sender<()>>,
    /// Disconnects when the thread has closed the resource and ended
    ended: mpsc::Receiver<()>,
}

impl StreamHost {
    /// Builds a resource with `build`, on a thread of its own, and waits at
    /// most `timeout` for it. The resource stays on that thread for as long
    /// as the returned `StreamHost` lives, and is dropped there when
    /// [`close`](Self::close) is called.
    ///
    /// # Errors
    /// What `build` failed with, or [`AudioError::DeviceUnresponsive`] when it
    /// had not returned in time. A resource that is built after that is
    /// closed again by the thread that built it.
    pub(crate) fn open<T: 'static>(
        what: &str,
        timeout: Duration,
        build: impl FnOnce() -> Result<T, AudioError> + Send + 'static,
    ) -> Result<Self, AudioError> {
        if opens_given_up() {
            return Err(given_up(what));
        }
        let (ready_tx, ready_rx) = mpsc::channel();
        let (close_tx, close_rx) = mpsc::channel::<()>();
        let (ended_tx, ended_rx) = mpsc::channel::<()>();
        thread::Builder::new()
            .name(format!("audio-{}", what.replace(' ', "-")))
            .spawn(move || {
                // Lives until the thread ends, so the receiving side sees the end
                let _ended = ended_tx;
                match build() {
                    Ok(stream) => {
                        if ready_tx.send(Ok(())).is_err() {
                            debug!("A stream that finished opening after it was given up on was closed");
                            return;
                        }
                        // Returns when the host is told to close, or dropped
                        let _ = close_rx.recv();
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })
            .map_err(|e| AudioError::DeviceOpenFailed(format!("{}: {}", what, e)))?;
        wait_for_open(what, &ready_rx, timeout)?;
        Ok(Self {
            close: Some(close_tx),
            ended: ended_rx,
        })
    }

    /// Closes the stream, waiting a while for the driver to let go of it.
    pub(crate) fn close(mut self, what: &str) {
        self.close = None;
        if let Err(mpsc::RecvTimeoutError::Timeout) = self.ended.recv_timeout(CLOSE_WAIT) {
            warn!("The {} did not close within {:?}", what, CLOSE_WAIT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_call_that_returns_in_time_gives_its_result() {
        let result = bounded("test call", Duration::from_secs(5), || 7);

        assert_eq!(result.unwrap(), 7);
    }

    #[test]
    fn a_call_that_never_returns_is_given_up_on_at_the_limit() {
        let started = Instant::now();

        let result = bounded("test call", Duration::from_millis(100), || {
            thread::sleep(Duration::from_secs(30));
        });

        assert!(matches!(result, Err(AudioError::DeviceUnresponsive(_))));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn when_the_open_is_no_longer_wanted_the_wait_for_it_ends_at_once() {
        let flag = Arc::new(AtomicBool::new(false));
        give_up_opens_when(flag.clone());
        let (closed, was_closed) = mpsc::channel::<()>();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            flag.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();

        let opened = StreamHost::open("test stream", Duration::from_secs(30), move || {
            thread::sleep(Duration::from_millis(500));
            Ok(closed)
        });

        assert!(opened.is_err());
        assert!(started.elapsed() < Duration::from_millis(450));
        assert_eq!(
            was_closed.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected),
            "what was opened late is closed"
        );
    }

    #[test]
    fn when_the_open_is_no_longer_wanted_before_it_starts_the_device_is_not_opened() {
        give_up_opens_when(Arc::new(AtomicBool::new(true)));
        let (opening, opened_at_all) = mpsc::channel::<()>();

        let opened = StreamHost::open("test stream", Duration::from_secs(5), move || {
            let _ = opening.send(());
            Ok(())
        });

        assert!(opened.is_err());
        assert_eq!(
            opened_at_all.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
}
