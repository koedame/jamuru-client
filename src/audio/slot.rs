//! One direction of a running session's audio, and the device being switched to
//!
//! Opening a device can take as long as a hung driver likes, and the session
//! thread also carries the network (`session`), so it must not do the
//! opening itself. The engine goes to a thread of its own for the open, and
//! the session thread looks in on it every turn. Asking for another device
//! while one is still being opened gives up on that open: the engine it holds
//! is left behind, and a new one is made at once, so the switch is never
//! queued behind a driver that does not answer.
//!
//! The slot also watches the stream it holds: one that stops calling back
//! without an error (see [`StallGuard`]) is said so by
//! [`watch`](DeviceSlot::watch), and the session thread opens it again with
//! the same [`switch`](DeviceSlot::switch) it uses for a new device.

#[cfg(any(target_os = "windows", test))]
use std::io;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use super::AsioDuplex;
use super::{
    device_name, AudioConfig, AudioDeviceId, AudioEngine, AudioError, DeviceSide, Heartbeat,
    StallGuard, Verdict, XrunStorm, MAX_REOPENS, STALL_AFTER,
};

/// How long a device that could not be opened, and will be, waits before
/// the next try
const REOPEN_AFTER: Duration = Duration::from_secs(2);

/// What an open leaves behind: the engine, back from the thread that used it,
/// the device's name, and how the open went
type Opened<T> = (AudioEngine, Option<String>, Result<T, AudioError>);

/// Looks up the name a device is listed under
type Namer = Arc<dyn Fn(Option<&AudioDeviceId>) -> Option<String> + Send + Sync>;

pub struct DeviceSlot<T> {
    /// "input" or "output", for the log
    what: &'static str,
    config: AudioConfig,
    /// The engine, when no open holds it
    engine: Option<AudioEngine>,
    /// The open in progress
    opening: Option<mpsc::Receiver<Opened<T>>>,
    /// The device last asked for; `None` is the system default
    device: Option<AudioDeviceId>,
    /// Counts the passes of the callback of the stream the engine has open,
    /// and of every stream opened after it
    heartbeat: Heartbeat,
    guard: StallGuard,
    /// `None` until the stream is first asked about: the count of xruns is
    /// the whole process's, and the ones from an earlier room are not held
    /// against this stream
    storm: Option<XrunStorm>,
    /// Whether a stream is open for the guard to watch
    streaming: bool,
    /// An open has just finished: the next [`watch`](Self::watch) starts the
    /// wait over from its own clock
    just_opened: bool,
    /// The device of the last stream that opened; `None` before the first
    ran: Option<Option<AudioDeviceId>>,
    /// The device could not be opened and is to be tried again: it was
    /// running and could not be opened again, or it was busy
    lost: bool,
    /// When [`retry_due`](Self::retry_due) first saw the last failure
    failed_at: Option<Instant>,
    /// What the device is listed under, for telling the person about it
    name: Option<String>,
    namer: Namer,
}

impl<T: Send + 'static> DeviceSlot<T> {
    /// A slot around `engine`, which has `device` open
    pub fn new(
        what: &'static str,
        config: AudioConfig,
        engine: AudioEngine,
        device: Option<AudioDeviceId>,
    ) -> Self {
        Self {
            what,
            ran: Some(device.clone()),
            lost: false,
            failed_at: None,
            name: None,
            namer: Arc::new(move |device| {
                let side = match what {
                    "input" => DeviceSide::Input,
                    _ => DeviceSide::Output,
                };
                device_name(side, device)
            }),
            heartbeat: engine.heartbeat(),
            engine: Some(engine),
            config,
            opening: None,
            device,
            guard: StallGuard::new(STALL_AFTER, MAX_REOPENS, Instant::now()),
            storm: None,
            streaming: true,
            just_opened: false,
        }
    }

    /// The name of the device that is open, or was asked for
    pub fn name(&self) -> Option<String> {
        self.name.clone()
    }

    /// Sets the name of the device the slot was made around
    pub fn set_name(&mut self, name: Option<String>) {
        self.name = name;
    }

    /// For a slot whose engine has just failed to open its device: nothing is
    /// running, so nothing is watched until a switch opens a stream.
    pub fn without_stream(mut self) -> Self {
        self.streaming = false;
        self.ran = None;
        self
    }

    /// For a slot whose engine has just failed to open its device because
    /// another app or stream was using it: nothing is running, so nothing is
    /// watched until a switch opens a stream. The device is to be tried again
    /// (`retry_due`), as one that was running and could not be opened again
    /// is, because whoever holds a busy device lets go of it in the end.
    pub fn opened_busy(mut self) -> Self {
        self.streaming = false;
        self.ran = None;
        self.lost = true;
        self
    }

    /// An engine to open the next stream on, counting on this slot's heartbeat
    fn fresh_engine(&self) -> AudioEngine {
        let mut engine = AudioEngine::new(self.config.clone());
        engine.set_heartbeat(self.heartbeat.clone());
        engine
    }

    /// What the session thread does about the stream this turn: nothing,
    /// unless its callback has been silent for too long (a [`Verdict`]).
    ///
    /// While a stream is being opened it is not watched, and the wait starts
    /// again once the open is done.
    pub fn watch(&mut self, now: Instant) -> Verdict {
        if self.opening.is_some() || std::mem::take(&mut self.just_opened) {
            self.guard.hold(now);
            return Verdict::Flowing;
        }
        if !self.streaming {
            return Verdict::Flowing;
        }
        self.guard.check(self.heartbeat.count(), now)
    }

    pub fn stop_playback_in_xrun_storm(&mut self, now: Instant, total: u64) -> bool {
        if self.opening.is_some() || !self.streaming {
            self.storm = Some(XrunStorm::new(total, now));
            return false;
        }
        if !self
            .storm
            .get_or_insert_with(|| XrunStorm::new(total, now))
            .check(total, now)
        {
            return false;
        }
        if let Some(engine) = self.engine.as_mut() {
            engine.stop_playback();
        }
        self.streaming = false;
        true
    }

    /// Whether it is time to try again to open a device that could not be
    /// opened: one that was running and then could not be opened again, as one
    /// unplugged for a moment, or one that was busy. A device that came back
    /// busy is tried again whichever device ran before, and one that was busy
    /// when the session started from the first turn on
    /// ([`opened_busy`](Self::opened_busy)).
    ///
    /// The wait is counted from the failure (from the first ask, for a busy
    /// start) and starts over after every failed try. Nothing is tried while an
    /// open is out.
    ///
    /// The caller opens [`device`](Self::device), the device last asked for,
    /// with [`switch`](Self::switch), so nothing the person did not choose is
    /// opened.
    pub fn retry_due(&mut self, now: Instant) -> bool {
        if !self.lost || self.opening.is_some() {
            return false;
        }
        now.duration_since(*self.failed_at.get_or_insert(now)) >= REOPEN_AFTER
    }

    /// The device last asked for; `None` is the system default
    pub fn device(&self) -> Option<&AudioDeviceId> {
        self.device.as_ref()
    }

    /// Drops the engine (stopping its stream, if any) and gives up on any
    /// switch in progress, without opening anything in its place: for when
    /// ASIO takes over this direction (`AsioSwitch`), which opens both
    /// directions itself. `device` becomes what `device()` reports and what
    /// the next real [`switch`](Self::switch) sees, the same as if this slot
    /// had opened it.
    #[cfg(target_os = "windows")]
    pub fn park(&mut self, device: Option<AudioDeviceId>) {
        self.opening = None;
        self.engine = None;
        self.device = device;
        self.streaming = false;
        self.ran = None;
        self.lost = false;
        self.name = None;
    }

    /// Starts opening `device`: `open` runs on a thread of its own, on the
    /// engine. Returns at once; [`poll`](Self::poll) says how it went.
    pub fn switch(
        &mut self,
        device: Option<AudioDeviceId>,
        open: impl FnOnce(&mut AudioEngine) -> Result<T, AudioError> + Send + 'static,
    ) {
        // The name is kept while the same device is asked for again: one
        // that has been unplugged is no longer listed under it
        if self.device != device {
            self.name = None;
        }
        self.device = device;
        self.lost = false;
        let engine = match self.engine.take() {
            Some(engine) => engine,
            None if self.opening.is_some() => {
                // An open is still out. It keeps its engine, and hands nothing
                // back that anyone reads.
                tracing::warn!(
                    "Switching the {} device again before the last switch finished",
                    self.what
                );
                self.fresh_engine()
            }
            // Parked (ASIO took over this direction) rather than mid-open:
            // nothing to warn about, just build the engine `park` dropped.
            None => self.fresh_engine(),
        };
        self.opening = None;
        let (tx, rx) = mpsc::channel();
        let (namer, device) = (self.namer.clone(), self.device.clone());
        let spawned = thread::Builder::new()
            .name(format!("audio-switch-{}", self.what))
            .spawn(move || {
                let mut engine = engine;
                // Here, not on the session thread: listing asks the driver too
                let name = namer(device.as_ref());
                let result = open(&mut engine);
                // When the open was given up on, the receiver is gone and
                // the engine is closed here instead.
                let _ = tx.send((engine, name, result));
            });
        match spawned {
            Ok(_) => self.opening = Some(rx),
            Err(e) => {
                tracing::error!("Could not start the {} device switch: {}", self.what, e);
                self.engine = Some(self.fresh_engine());
            }
        }
    }

    /// How the open that was started went, once it has finished
    pub fn poll(&mut self) -> Option<Result<T, AudioError>> {
        let opening = self.opening.as_ref()?;
        match opening.try_recv() {
            Ok((engine, name, result)) => {
                self.name = name.or(self.name.take());
                self.engine = Some(engine);
                self.opening = None;
                self.streaming = result.is_ok();
                self.just_opened = true;
                match &result {
                    Ok(_) => self.ran = Some(self.device.clone()),
                    // A driver that does not answer keeps the thread that
                    // asked it, so it is not asked again and again
                    Err(AudioError::DeviceUnresponsive(_)) => {}
                    // Whoever holds a busy device lets go of it in the end, so
                    // it is tried again even when another device was the one
                    // that ran
                    Err(AudioError::DeviceBusy(_)) => self.lost = true,
                    Err(_) => self.lost = self.ran.as_ref() == Some(&self.device),
                }
                self.failed_at = None;
                Some(result)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.engine = Some(self.fresh_engine());
                self.opening = None;
                self.streaming = false;
                Some(Err(AudioError::StreamError(format!(
                    "the {} switch stopped",
                    self.what
                ))))
            }
        }
    }
}

/// One open running on a thread of its own, whose result can still be given up
/// on. Once it is, what the open returns is dropped on that thread, so a
/// session it has started is closed there.
///
/// The part of [`AsioSwitch`] that needs no ASIO driver, so it is built for the
/// tests on every system.
#[cfg(any(target_os = "windows", test))]
struct PendingOpen<R> {
    opening: Option<mpsc::Receiver<R>>,
}

#[cfg(any(target_os = "windows", test))]
impl<R: Send + 'static> PendingOpen<R> {
    fn idle() -> Self {
        Self { opening: None }
    }

    fn is_running(&self) -> bool {
        self.opening.is_some()
    }

    /// Runs `open` on a thread named `name`, giving up on the one before
    fn start(&mut self, name: &str, open: impl FnOnce() -> R + Send + 'static) -> io::Result<()> {
        self.abandon();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let _ = tx.send(open());
            })?;
        self.opening = Some(rx);
        Ok(())
    }

    fn abandon(&mut self) {
        self.opening = None;
    }

    /// What the open returned, once it has; `Err` when its thread ended
    /// without returning anything
    fn poll(&mut self) -> Option<Result<R, mpsc::RecvError>> {
        let result = match self.opening.as_ref()?.try_recv() {
            Ok(result) => Ok(result),
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err(mpsc::RecvError),
        };
        self.opening = None;
        Some(result)
    }
}

/// A switch to a new ASIO session in progress (Windows only).
///
/// ASIO opens capture and playback together, as a single session
/// ([`AsioDuplex`]), not as two `AudioEngine`s, so this does not reuse an
/// engine across switches the way [`DeviceSlot`] does: each switch tears down
/// whatever session is running (on the same thread that opens the next one -
/// only one ASIO session runs at a time) and builds an entirely new one.
/// Otherwise the shape is the same as `DeviceSlot`: opening happens off the
/// calling thread, since a driver can hang, and asking for another switch
/// before [`poll`](Self::poll) has reported the last one abandons it rather
/// than queuing behind it. The live session itself is the caller's to hold
/// between switches (there is no persistent resource here to hand back, the
/// way `DeviceSlot` hands back its engine).
#[cfg(target_os = "windows")]
pub struct AsioSwitch<T> {
    pending: PendingOpen<Result<(AsioDuplex, T), AudioError>>,
}

#[cfg(target_os = "windows")]
impl<T: Send + 'static> AsioSwitch<T> {
    pub fn idle() -> Self {
        Self {
            pending: PendingOpen::idle(),
        }
    }

    /// Starts closing `previous` (when given) and opening a new session with
    /// `open`, on a thread of its own. Returns at once; [`poll`](Self::poll)
    /// reports how it went.
    pub fn switch(
        &mut self,
        previous: Option<AsioDuplex>,
        open: impl FnOnce() -> Result<(AsioDuplex, T), AudioError> + Send + 'static,
    ) {
        if self.pending.is_running() {
            tracing::warn!("Switching the ASIO driver again before the last switch finished");
        }
        let started = self.pending.start("audio-switch-asio", move || {
            if let Some(previous) = previous {
                previous.stop();
            }
            open()
        });
        if let Err(e) = started {
            tracing::error!("Could not start the ASIO switch: {}", e);
        }
    }

    /// Gives up on the switch in progress, if there is one: for when ASIO is
    /// left before the driver has finished opening. The session it opens is
    /// closed instead of being reported.
    pub fn cancel(&mut self) {
        self.pending.abandon();
    }

    /// How the switch that was started went, once it has finished.
    pub fn poll(&mut self) -> Option<Result<(AsioDuplex, T), AudioError>> {
        Some(self.pending.poll()?.unwrap_or_else(|_| {
            Err(AudioError::StreamError(
                "the ASIO switch stopped".to_string(),
            ))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::CaptureRing;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    fn busy() -> AudioError {
        AudioError::DeviceBusy("in use".into())
    }

    fn slot() -> DeviceSlot<&'static str> {
        DeviceSlot::new(
            "input",
            AudioConfig::default(),
            AudioEngine::new(AudioConfig::default()),
            None,
        )
    }

    fn wait_for<T: Send + 'static>(slot: &mut DeviceSlot<T>) -> Result<T, AudioError> {
        let started = Instant::now();
        loop {
            if let Some(result) = slot.poll() {
                return result;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the open never finished"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn when_the_xruns_come_in_a_storm_the_stream_is_stopped_once_and_then_left_alone() {
        let mut slot = slot();
        let t0 = Instant::now();

        assert!(!slot.stop_playback_in_xrun_storm(t0 + Duration::from_millis(100), 10));
        assert!(slot.stop_playback_in_xrun_storm(t0 + Duration::from_millis(200), 500));
        assert!(!slot.stop_playback_in_xrun_storm(t0 + Duration::from_millis(300), 1500));
    }

    /// The count of xruns is the whole process's, so a slot made after many
    /// of them, in an earlier room, must not take them for its own storm
    #[test]
    fn when_a_slot_is_made_after_many_xruns_its_stream_is_not_in_a_storm() {
        let mut slot = slot();
        let t0 = Instant::now();

        assert!(!slot.stop_playback_in_xrun_storm(after(t0, 1), 5000));
        assert!(!slot.stop_playback_in_xrun_storm(after(t0, 500), 5050));
    }

    #[test]
    fn when_a_slot_made_after_many_xruns_has_a_storm_its_stream_is_stopped() {
        let mut slot = slot();
        let t0 = Instant::now();

        assert!(!slot.stop_playback_in_xrun_storm(after(t0, 1), 5000));
        assert!(slot.stop_playback_in_xrun_storm(after(t0, 300), 5100));
        assert!(!slot.stop_playback_in_xrun_storm(after(t0, 400), 6000));
    }

    #[test]
    fn while_a_stream_is_being_opened_xruns_are_not_a_storm() {
        let mut slot = slot();
        let t0 = Instant::now();
        slot.switch(None, |_| {
            thread::sleep(Duration::from_millis(200));
            Ok("opened")
        });

        assert!(!slot.stop_playback_in_xrun_storm(t0 + Duration::from_millis(100), 5000));
    }

    #[test]
    fn switching_returns_at_once_and_the_result_comes_when_the_open_finishes() {
        let mut slot = slot();
        let started = Instant::now();

        slot.switch(Some(AudioDeviceId("b".into())), |_| {
            thread::sleep(Duration::from_millis(200));
            Ok("opened")
        });

        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(slot.poll().is_none(), "the open has not finished yet");
        assert_eq!(wait_for(&mut slot).unwrap(), "opened");
    }

    /// The failure of the ticket: the device that was chosen never answers,
    /// and the user chooses another.
    #[test]
    fn switching_to_another_device_while_one_hangs_does_not_wait_for_the_hung_open() {
        let mut slot = slot();
        slot.switch(Some(AudioDeviceId("hangs".into())), |_| {
            thread::sleep(Duration::from_secs(30));
            Ok("late")
        });
        let started = Instant::now();

        slot.switch(Some(AudioDeviceId("works".into())), |_| Ok("opened"));

        assert_eq!(wait_for(&mut slot).unwrap(), "opened");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(slot.device(), Some(&AudioDeviceId("works".into())));
    }

    #[test]
    fn what_a_given_up_open_returns_when_it_finally_does_is_not_reported() {
        let mut slot = slot();
        slot.switch(None, |_| {
            thread::sleep(Duration::from_millis(300));
            Ok("late")
        });
        slot.switch(None, |_| Ok("current"));

        assert_eq!(wait_for(&mut slot).unwrap(), "current");
        thread::sleep(Duration::from_millis(500));
        assert!(slot.poll().is_none(), "the late open reports nothing");
    }

    #[test]
    fn a_failed_open_is_reported_and_the_next_switch_still_works() {
        let mut slot = slot();

        slot.switch(None, |_| {
            Err(AudioError::DeviceUnresponsive("input".into()))
        });
        assert!(matches!(
            wait_for(&mut slot),
            Err(AudioError::DeviceUnresponsive(_))
        ));

        slot.switch(None, |_| Ok("opened"));
        assert_eq!(wait_for(&mut slot).unwrap(), "opened");
    }

    fn watched() -> (DeviceSlot<&'static str>, Heartbeat) {
        let engine = AudioEngine::new(AudioConfig::default());
        let heartbeat = engine.heartbeat();
        let slot = DeviceSlot::new("input", AudioConfig::default(), engine, None);
        (slot, heartbeat)
    }

    fn after(from: Instant, millis: u64) -> Instant {
        from + Duration::from_millis(millis)
    }

    #[test]
    fn a_stream_whose_callback_keeps_being_called_is_never_reopened() {
        let (mut slot, heartbeat) = watched();
        let t0 = Instant::now();

        for turn in 1..=50u64 {
            heartbeat.beat();
            assert_eq!(slot.watch(after(t0, turn * 100)), Verdict::Flowing);
        }
    }

    /// The failure of the ticket: PipeWire left the stream open and quit
    /// calling it, and nothing said so.
    #[test]
    fn a_stream_that_stops_calling_back_is_opened_again_and_goes_on_when_the_new_one_calls() {
        let (mut slot, heartbeat) = watched();
        let t0 = Instant::now();
        heartbeat.beat();
        assert_eq!(slot.watch(after(t0, 100)), Verdict::Flowing);

        assert_eq!(slot.watch(after(t0, 1100)), Verdict::Reopen);
        let beats = heartbeat.clone();
        slot.switch(None, move |engine| {
            // The open takes a while, and the new stream counts on the same heartbeat
            thread::sleep(Duration::from_millis(100));
            engine.heartbeat().beat();
            Ok("opened again")
        });
        // The opening engine counts on the heartbeat the slot watches
        assert_eq!(wait_for(&mut slot).unwrap(), "opened again");
        assert_eq!(beats.count(), 2);
        assert_eq!(slot.watch(after(t0, 1200)), Verdict::Flowing);
        assert_eq!(slot.watch(after(t0, 5000)), Verdict::Flowing);
    }

    #[test]
    fn while_the_stream_is_being_opened_again_it_is_not_judged() {
        let (mut slot, heartbeat) = watched();
        let t0 = Instant::now();
        heartbeat.beat();
        slot.watch(after(t0, 0));
        assert_eq!(slot.watch(after(t0, 1000)), Verdict::Reopen);
        slot.switch(None, |_| {
            thread::sleep(Duration::from_millis(400));
            Ok("late")
        });

        // The open takes ten seconds by the clock the watch is given
        for turn in 1..=100u64 {
            assert_eq!(slot.watch(after(t0, 1000 + turn * 100)), Verdict::Flowing);
        }
    }

    #[test]
    fn a_stream_that_stays_silent_after_every_reopen_is_given_up_on() {
        let (mut slot, heartbeat) = watched();
        let t0 = Instant::now();
        heartbeat.beat();
        slot.watch(after(t0, 0));
        let mut verdicts = Vec::new();

        for second in 1..=6u64 {
            let verdict = slot.watch(after(t0, second * 1000));
            verdicts.push(verdict);
            if verdict == Verdict::Reopen {
                slot.switch(None, |_| Ok("opened, but silent"));
                assert_eq!(wait_for(&mut slot).unwrap(), "opened, but silent");
                // The turn after an open starts the wait over
                assert_eq!(slot.watch(after(t0, second * 1000)), Verdict::Flowing);
            }
        }

        assert_eq!(
            verdicts,
            vec![
                Verdict::Reopen,
                Verdict::Reopen,
                Verdict::Reopen,
                Verdict::GiveUp,
                Verdict::Flowing,
                Verdict::Flowing,
            ]
        );
    }

    #[test]
    fn a_reopen_that_fails_is_reported_by_the_open_and_the_stream_is_watched_no_more() {
        let (mut slot, heartbeat) = watched();
        let t0 = Instant::now();
        heartbeat.beat();
        slot.watch(after(t0, 0));
        assert_eq!(slot.watch(after(t0, 1000)), Verdict::Reopen);

        slot.switch(None, |_| {
            Err(AudioError::DeviceUnresponsive("input".into()))
        });

        assert!(matches!(
            wait_for(&mut slot),
            Err(AudioError::DeviceUnresponsive(_))
        ));
        for second in 2..=10u64 {
            assert_eq!(slot.watch(after(t0, second * 1000)), Verdict::Flowing);
        }
    }

    #[test]
    fn when_the_same_device_is_no_longer_listed_it_keeps_the_name_it_had() {
        let mut slot = slot();
        slot.set_name(Some("Interface".to_string()));
        slot.namer = Arc::new(|_| None);

        not_there(&mut slot, None);

        assert_eq!(slot.name(), Some("Interface".to_string()));
    }

    fn not_there(slot: &mut DeviceSlot<&'static str>, device: Option<AudioDeviceId>) {
        slot.switch(device, |_| {
            Err(AudioError::DeviceNotFound("unplugged".into()))
        });
        assert!(wait_for(slot).is_err());
    }

    #[test]
    fn when_a_running_device_cannot_be_opened_again_it_is_tried_until_it_opens() {
        let (mut slot, _heartbeat) = watched();
        let t0 = Instant::now();
        not_there(&mut slot, None);

        assert!(!slot.retry_due(t0), "not at once");
        assert!(!slot.retry_due(after(t0, 1000)));
        assert!(slot.retry_due(after(t0, 2000)));
        not_there(&mut slot, None);
        assert!(!slot.retry_due(after(t0, 2100)));
        assert!(slot.retry_due(after(t0, 4100)));
        slot.switch(None, |_| Ok("back"));
        assert!(!slot.retry_due(after(t0, 9000)), "an open is out");
        assert_eq!(wait_for(&mut slot).unwrap(), "back");
        assert!(!slot.retry_due(after(t0, 20_000)));
    }

    #[test]
    fn when_the_device_that_cannot_be_opened_is_not_the_one_that_ran_it_is_not_tried_again() {
        let (mut slot, _heartbeat) = watched();
        let t0 = Instant::now();

        not_there(&mut slot, Some(AudioDeviceId("another".into())));

        assert!(!slot.retry_due(t0));
        assert!(!slot.retry_due(after(t0, 10_000)));
    }

    #[test]
    fn when_the_device_did_not_open_at_the_start_it_is_not_tried_again() {
        let mut slot = slot().without_stream();
        let t0 = Instant::now();

        not_there(&mut slot, None);

        assert!(!slot.retry_due(t0));
        assert!(!slot.retry_due(after(t0, 10_000)));
    }

    /// An input that was busy when the session started is opened again until
    /// it opens, and what it captures from then on reaches the ring the
    /// session sends from
    #[test]
    fn when_the_input_is_busy_twice_it_is_opened_again_and_its_audio_is_read() {
        let mut slot: DeviceSlot<CaptureRing> = DeviceSlot::new(
            "input",
            AudioConfig::default(),
            AudioEngine::new(AudioConfig::default()),
            None,
        )
        .opened_busy();
        let t0 = Instant::now();
        // What the session sends from until the input opens: a ring nothing
        // is written to
        let sent_from = Arc::new(Mutex::new(CaptureRing::silent(2)));

        assert!(!slot.retry_due(t0), "not at once");
        assert!(!slot.retry_due(after(t0, 1999)));
        assert!(slot.retry_due(after(t0, 2000)));

        slot.switch(None, |_| Err(busy()));
        assert!(matches!(
            wait_for(&mut slot),
            Err(AudioError::DeviceBusy(_))
        ));
        assert_eq!(sent_from.lock().unwrap().consumer.slots(), 0);
        assert!(!slot.retry_due(after(t0, 2100)), "the wait starts over");
        assert!(!slot.retry_due(after(t0, 4099)));
        assert!(slot.retry_due(after(t0, 4100)));

        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(64);
        slot.switch(None, move |_| {
            Ok(CaptureRing {
                consumer,
                channels: 2,
            })
        });
        let opened = wait_for(&mut slot).expect("the input opened the third time");
        // The session sends from the ring that was opened from then on
        {
            let mut ring = sent_from.lock().unwrap();
            *ring = opened;
        }
        for sample in [0.25_f32, -0.5, 0.75] {
            producer.push(sample).expect("room in the ring");
            assert_eq!(sent_from.lock().unwrap().consumer.pop().unwrap(), sample);
        }

        assert!(!slot.retry_due(after(t0, 20_000)), "nothing is left to try");
    }

    #[test]
    fn when_a_device_chosen_anew_is_busy_it_is_tried_again() {
        let mut slot = slot();
        let t0 = Instant::now();
        let chosen = AudioDeviceId("another".into());

        slot.switch(Some(chosen.clone()), |_| Err(busy()));
        assert!(matches!(
            wait_for(&mut slot),
            Err(AudioError::DeviceBusy(_))
        ));

        assert!(!slot.retry_due(t0));
        assert!(slot.retry_due(after(t0, 2000)));
        assert_eq!(slot.device(), Some(&chosen));
    }

    #[test]
    fn when_listing_the_devices_does_not_answer_a_failed_open_does_not_hold_up_the_caller() {
        let mut slot = slot();
        slot.namer = Arc::new(|_| {
            thread::sleep(Duration::from_secs(3));
            Some("Interface".to_string())
        });
        let started = Instant::now();

        slot.switch(Some(AudioDeviceId("gone".into())), |_| {
            Err(AudioError::DeviceNotFound("gone".into()))
        });
        assert!(slot.poll().is_none());

        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(wait_for(&mut slot).is_err());
        assert_eq!(slot.name(), Some("Interface".to_string()));
    }

    #[test]
    fn a_slot_whose_device_never_opened_has_no_stream_to_reopen() {
        let engine = AudioEngine::new(AudioConfig::default());
        let mut slot: DeviceSlot<&'static str> =
            DeviceSlot::new("input", AudioConfig::default(), engine, None).without_stream();
        let t0 = Instant::now();

        for second in 1..=10u64 {
            assert_eq!(slot.watch(after(t0, second * 1000)), Verdict::Flowing);
        }

        slot.switch(None, |_| Ok("opened"));
        wait_for(&mut slot).unwrap();
        slot.watch(after(t0, 11_000));
        assert_eq!(
            slot.watch(after(t0, 12_000)),
            Verdict::Reopen,
            "once a switch has opened a stream, it is watched"
        );
    }

    #[test]
    fn an_engine_made_while_another_open_is_out_counts_on_the_same_heartbeat() {
        let (mut slot, heartbeat) = watched();
        slot.switch(None, |_| {
            thread::sleep(Duration::from_millis(300));
            Ok("late")
        });

        slot.switch(None, |engine| {
            engine.heartbeat().beat();
            Ok("current")
        });

        assert_eq!(wait_for(&mut slot).unwrap(), "current");
        assert_eq!(heartbeat.count(), 1);
    }

    /// A session that says when it is closed
    struct FakeSession(mpsc::Sender<()>);

    impl Drop for FakeSession {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    #[test]
    fn when_an_open_is_given_up_on_the_session_it_opens_is_closed_and_never_reported() {
        let mut pending = PendingOpen::idle();
        let (finish, finished) = mpsc::channel::<()>();
        let (closed, was_closed) = mpsc::channel();
        pending
            .start("test-open", move || {
                let _ = finished.recv();
                FakeSession(closed)
            })
            .unwrap();
        assert!(pending.is_running());

        pending.abandon();
        finish.send(()).unwrap();

        was_closed
            .recv_timeout(Duration::from_secs(5))
            .expect("the session was closed");
        assert!(pending.poll().is_none());
    }
}
