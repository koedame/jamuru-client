//! The in-session screen: room sidebar, mixer and chat, all in the main
//! window once the user is in a room.

use crate::pom::driver::{Driver, DriverResult};
use crate::pom::element::Element;

const ROOT: &str = "[data-testid='session']";
const PEER_QUALITY_BADGE: &str = concat!(
    "[data-testid='channel-strip'][data-channel-type='remote']",
    " [data-testid='audio-quality-badge']"
);

/// Strips are addressed by whose audio they carry, not by position: the
/// user's own channel and a peer's look alike in the DOM but mean opposite
/// things - one is the microphone, the other is what arrived over the network.
const OWN_PEAK: &str = concat!(
    "[data-testid='channel-strip'][data-channel-type='local']",
    " [data-testid='channel-peak']"
);
const PEER_PEAK: &str = concat!(
    "[data-testid='channel-strip'][data-channel-type='remote']",
    " [data-testid='channel-peak']"
);
const OWN_MUTE: &str = concat!(
    "[data-testid='channel-strip'][data-channel-type='local']",
    " [data-testid='channel-mute']"
);

const PEER_FADER: &str = concat!(
    "[data-testid='channel-strip'][data-channel-type='remote']",
    " [data-testid='channel-fader']"
);
const PEER_PAN: &str = concat!(
    "[data-testid='channel-strip'][data-channel-type='remote']",
    " [data-testid='channel-pan']"
);
const PEER_MUTE: &str = concat!(
    "[data-testid='channel-strip'][data-channel-type='remote']",
    " [data-testid='channel-mute']"
);

pub struct SessionScreen<'a> {
    driver: &'a Driver,
}

impl<'a> SessionScreen<'a> {
    pub(crate) fn new(driver: &'a Driver) -> Self {
        Self { driver }
    }

    fn element(&self, selector: &'static str, name: &'static str) -> Element<'a> {
        Element::new(self.driver, selector, None, name)
    }

    pub fn is_displayed(&self) -> DriverResult<bool> {
        self.element(ROOT, "session screen").is_visible()
    }

    /// Joining involves a signaling round-trip and an audio start, so callers
    /// wait rather than assert immediately.
    pub fn wait_until_displayed(&self, timeout: std::time::Duration) -> DriverResult<()> {
        self.element(ROOT, "session screen")
            .wait_until_visible(timeout)
    }

    // --- room ---

    /// The invite code shown to the user, which is what they would share.
    pub fn room_code(&self) -> DriverResult<String> {
        Ok(self
            .element("[data-testid='room-code']", "room code")
            .text()?
            .trim()
            .to_string())
    }

    pub fn leave_button(&self) -> Element<'a> {
        self.element("[data-testid='leave-room']", "leave button")
    }

    /// The confirm button of the dialog the leave button opens.
    pub fn leave_confirm_button(&self) -> Element<'a> {
        self.element(".leave-dialog__confirm", "leave confirm button")
    }

    // --- participants ---

    pub fn visible_text(&self) -> DriverResult<String> {
        self.element("body", "window").text()
    }

    pub fn participant_detail_toggle(&self) -> Element<'a> {
        self.element(
            "[data-testid='participant-toggle']",
            "participant detail toggle",
        )
    }

    pub fn participant_detail(&self) -> Element<'a> {
        self.element("[data-testid='peer-link-dialog']", "participant detail")
    }

    /// How many people the sidebar shows, including the user themselves.
    pub fn participant_count(&self) -> DriverResult<usize> {
        self.element("[data-testid='participant-list'] > li", "participant")
            .count()
    }

    pub fn wait_for_participants(
        &self,
        expected: usize,
        timeout: std::time::Duration,
    ) -> DriverResult<()> {
        crate::pom::wait_until(timeout, || {
            self.participant_count().unwrap_or(0) == expected
        })
        .map_err(|_| {
            format!(
                "expected {} participants within {:?}, saw {:?}",
                expected,
                timeout,
                self.participant_count()
            )
        })
    }

    pub fn participant_names(&self) -> DriverResult<String> {
        self.element("[data-testid='participant-list']", "participant list")
            .text()
    }

    // --- mixer ---

    /// One strip per channel the user can adjust (their own plus each peer).
    pub fn channel_count(&self) -> DriverResult<usize> {
        self.element(".channel-strip", "channel strip").count()
    }

    pub fn wait_for_channels(
        &self,
        expected: usize,
        timeout: std::time::Duration,
    ) -> DriverResult<()> {
        crate::pom::wait_until(timeout, || self.channel_count().unwrap_or(0) == expected).map_err(
            |_| {
                format!(
                    "expected {} mixer channels within {:?}, saw {:?}",
                    expected,
                    timeout,
                    self.channel_count()
                )
            },
        )
    }

    /// The volume fader of the other participant's channel, 0 to 100. Set it
    /// with `select_value`, as a person drags it.
    pub fn peer_fader(&self) -> Element<'a> {
        self.element(PEER_FADER, "peer volume fader")
    }

    /// The pan of the other participant's channel, -100 to 100.
    pub fn peer_pan(&self) -> Element<'a> {
        self.element(PEER_PAN, "peer pan")
    }

    /// Mute of the other participant's channel.
    pub fn peer_mute_button(&self) -> Element<'a> {
        self.element(PEER_MUTE, "peer mute button")
    }

    /// Mute toggle of the user's own channel. `aria-pressed` reflects the
    /// state the user perceives, so scenarios assert on that rather than on
    /// CSS.
    pub fn own_mute_button(&self) -> Element<'a> {
        self.element(OWN_MUTE, "mute button")
    }

    pub fn own_channel_is_muted(&self) -> DriverResult<bool> {
        Ok(self
            .driver
            .query(&format!("{}[aria-pressed='true']", OWN_MUTE), None)?
            .exists)
    }

    /// Raw 0-100 peak level of the user's own meter: what their input device
    /// is picking up.
    ///
    /// Read from `data-peak` rather than the dB text, which is rounded and
    /// localised - and which shows an "-inf"-style value for silence, so
    /// parsing it would mean special-casing that.
    pub fn own_channel_peak(&self) -> DriverResult<f32> {
        self.channel_peak(OWN_PEAK)
    }

    /// Peak of the remote peer's channel: what is arriving over the network.
    ///
    /// This is the only meter that says audio actually crossed the connection.
    /// The user's own meter rises from their own capture whether or not a
    /// single packet ever left the machine.
    pub fn peer_channel_peak(&self) -> DriverResult<f32> {
        self.channel_peak(PEER_PEAK)
    }

    /// Sample rate (Hz) the remote peer's channel shows.
    ///
    /// Once the peer's audio details arrive over the connection this is the
    /// rate the peer's session runs at. Until then the channel shows the
    /// default (48 kHz), so a scenario proving a rate must use another one.
    pub fn peer_channel_sample_rate(&self) -> DriverResult<u32> {
        let raw = self
            .element(PEER_QUALITY_BADGE, "peer quality badge")
            .attribute("data-sample-rate")?
            .ok_or_else(|| format!("no quality badge matched {}", PEER_QUALITY_BADGE))?;
        raw.trim()
            .parse::<u32>()
            .map_err(|e| format!("data-sample-rate {:?} is not a number: {}", raw, e))
    }

    fn channel_peak(&self, selector: &'static str) -> DriverResult<f32> {
        let raw = self
            .element(selector, "channel peak read-out")
            .attribute("data-peak")?
            .ok_or_else(|| format!("no channel meter matched {}", selector))?;
        raw.trim()
            .parse::<f32>()
            .map_err(|e| format!("data-peak {:?} is not a number: {}", raw, e))
    }

    /// Waits until the user's own meter reads above `level`, returning what it
    /// read.
    ///
    /// Phrased as a threshold rather than "any signal" because the loopback
    /// device a scenario feeds cannot be returned to silence, so the meter has
    /// a floor - see [`crate::pom::loopback_audio`].
    pub fn wait_for_own_level_above(
        &self,
        level: f32,
        timeout: std::time::Duration,
    ) -> DriverResult<f32> {
        self.wait_for_level_above(OWN_PEAK, level, timeout)
    }

    /// Waits until the remote peer's channel reads above `level`.
    pub fn wait_for_peer_level_above(
        &self,
        level: f32,
        timeout: std::time::Duration,
    ) -> DriverResult<f32> {
        self.wait_for_level_above(PEER_PEAK, level, timeout)
    }

    fn wait_for_level_above(
        &self,
        selector: &'static str,
        level: f32,
        timeout: std::time::Duration,
    ) -> DriverResult<f32> {
        crate::pom::wait_until(timeout, || {
            self.channel_peak(selector)
                .map(|peak| peak > level)
                .unwrap_or(false)
        })
        .map_err(|_| {
            format!(
                "the meter at {} stayed at or below {} for {:?}; last peak {:?}",
                selector,
                level,
                timeout,
                self.channel_peak(selector)
            )
        })?;
        self.channel_peak(selector)
    }

    // --- helping with settings ---

    /// The button, in the room's sidebar, that starts asking for help with
    /// one's own audio settings.
    pub fn settings_help_ask_open_button(&self) -> Element<'a> {
        self.element(
            "[data-testid='settings-help-ask-open']",
            "ask for help button",
        )
    }

    /// The first step of the ask: what it means, with the button to go on.
    pub fn settings_help_ask_next_button(&self) -> Element<'a> {
        self.element(
            "[data-testid='settings-help-ask-next']",
            "choose who button",
        )
    }

    /// The first participant among those who can be asked (the only one, with
    /// two apps in the room, who is already chosen).
    pub fn settings_help_ask_first_choice(&self) -> Element<'a> {
        self.element("[data-testid='settings-help-ask-choice']", "who to ask")
    }

    /// Sends the ask to the chosen participant.
    pub fn settings_help_ask_send_button(&self) -> Element<'a> {
        self.element(
            "[data-testid='settings-help-ask-send']",
            "send the ask button",
        )
    }

    /// The question the helper answers: whether to help the one who asked.
    pub fn settings_help_question(&self) -> Element<'a> {
        self.element("[data-testid='settings-help-question']", "help question")
    }

    pub fn settings_help_allow_button(&self) -> Element<'a> {
        self.element("[data-testid='settings-help-allow']", "help button")
    }

    /// Says yes to the ask the question shows. A question that has just
    /// appeared holds the button back for a moment (a click then does
    /// nothing), so this waits until it takes clicks.
    pub fn settings_help_allow(&self, timeout: std::time::Duration) -> DriverResult<()> {
        let allow = self.settings_help_allow_button();
        crate::pom::wait_until(timeout, || {
            allow.attribute("aria-disabled").ok().flatten().as_deref() == Some("false")
        })
        .map_err(|_| format!("The help button was still held back after {:?}", timeout))?;
        allow.click()
    }

    pub fn settings_help_decline_button(&self) -> Element<'a> {
        self.element("[data-testid='settings-help-decline']", "not now button")
    }

    /// The bar that shows help is going on (either side).
    pub fn settings_help_bar(&self) -> Element<'a> {
        self.element("[data-testid='settings-help-bar']", "help bar")
    }

    /// Stop, on the helped side.
    pub fn settings_help_stop_helped_button(&self) -> Element<'a> {
        self.element(
            "[data-testid='settings-help-stop-helped']",
            "stop being helped",
        )
    }

    /// Stop helping, on the helper's side.
    pub fn settings_help_stop_helper_button(&self) -> Element<'a> {
        self.element("[data-testid='settings-help-stop-helper']", "stop helping")
    }

    /// How long until the help ends by itself, as the bar on the helped side says it.
    pub fn settings_help_status(&self) -> Element<'a> {
        self.element("[data-testid='settings-help-status']", "help bar status")
    }

    /// Put back what the help changed, in the bar shown once the help is over.
    pub fn settings_help_undo_button(&self) -> Element<'a> {
        self.element("[data-testid='settings-help-undo']", "put back")
    }

    // --- chat ---

    pub fn chat_input(&self) -> Element<'a> {
        self.element("[data-testid='chat-input']", "chat input")
    }

    pub fn chat_send_button(&self) -> Element<'a> {
        self.element("[data-testid='chat-send']", "chat send button")
    }

    pub fn chat_message_count(&self) -> DriverResult<usize> {
        self.element("[data-testid='chat-message']", "chat message")
            .count()
    }

    /// Text of the whole chat column, not of one message.
    ///
    /// `query` reports the *first* match only, so asking a message selector
    /// for its text silently hides every message after the first - which made
    /// a two-way conversation look like a delivery failure.
    pub fn chat_text(&self) -> DriverResult<String> {
        self.chat_panel_text()
    }

    /// Waits for the chat's first system line of `kind` (`join`,
    /// `settings_help_changed`, ...) and returns its text as shown.
    pub fn wait_for_system_line(
        &self,
        kind: &str,
        timeout: std::time::Duration,
    ) -> DriverResult<String> {
        let line = Element::new(
            self.driver,
            format!("[data-testid='chat-panel'] [data-system-kind='{}']", kind),
            None,
            "chat system line",
        );
        line.wait_until_visible(timeout)?;
        line.text()
    }

    /// Sends a message the way a user would: type, then press send.
    pub fn send_chat(&self, message: &str) -> DriverResult<()> {
        self.chat_input().type_text(message)?;
        self.chat_send_button()
            .click_when_enabled(crate::pom::UI_TIMEOUT)
    }

    /// Waits for `text` to appear in any chat message. Delivery goes through
    /// the signaling server and a poll on the receiving side, so this cannot
    /// be asserted synchronously.
    pub fn wait_for_chat_containing(
        &self,
        text: &str,
        timeout: std::time::Duration,
    ) -> DriverResult<()> {
        crate::pom::wait_until(timeout, || {
            self.driver
                .query("[data-testid='chat-panel']", None)
                .ok()
                .and_then(|r| r.text)
                .map(|t| t.contains(text))
                .unwrap_or(false)
        })
        .map_err(|_| {
            format!(
                "no chat message contained {:?} within {:?}; saw {:?}",
                text,
                timeout,
                self.chat_text()
            )
        })
    }

    /// Whole-panel text, for assertions phrased over everything in the chat
    /// column rather than a single message.
    pub fn chat_panel_text(&self) -> DriverResult<String> {
        self.element("[data-testid='chat-panel']", "chat panel")
            .text()
    }
}
