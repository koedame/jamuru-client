//! Invite links the OS hands to the app, each of them handed to the screen once.
//!
//! The deep-link plugin keeps the last link for as long as the app runs, so
//! reading it there again finds a link that was already followed. A link is
//! something that happened: it is taken from here, and is then gone.

use std::ffi::OsStr;
use std::sync::Mutex;

use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_deep_link::DeepLinkExt;

/// Says that a link is waiting to be taken.
pub const ARRIVED_EVENT: &str = "invite-link:arrived";

/// Set for the instance a restart starts. It is given the arguments of the one
/// before it, and with them a link that was already followed.
const RESTARTED_ENV: &str = "JAMURU_RESTARTED";

/// The link that has not been taken yet. A newer one takes its place.
#[derive(Default)]
pub struct WaitingLink(Mutex<Vec<String>>);

impl WaitingLink {
    fn put(&self, urls: Vec<String>) {
        if !urls.is_empty() {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = urls;
        }
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// The app is about to start again: the link among its arguments is not a new one.
pub(crate) fn restarting() {
    std::env::set_var(RESTARTED_ENV, "1");
}

/// Whether this instance was started by a restart. Read once, before anything
/// else runs: what this instance starts later is not to inherit it.
pub(crate) fn take_restarted() -> bool {
    let restarted = std::env::var_os(RESTARTED_ENV).as_deref() == Some(OsStr::new("1"));
    std::env::remove_var(RESTARTED_ENV);
    restarted
}

/// Keeps the links that arrive from here on, and the one that started the app
/// unless `arguments_are_old`. Called before the event loop runs: macOS
/// delivers the link that started the app through it.
pub(crate) fn install(app: &AppHandle, arguments_are_old: bool) {
    let waiting = WaitingLink::default();
    if !arguments_are_old {
        match app.deep_link().get_current() {
            Ok(urls) => waiting.put(strings(urls.unwrap_or_default())),
            Err(e) => tracing::warn!("Could not read the link that opened the app: {}", e),
        }
    }
    app.manage(waiting);
    let handle = app.clone();
    app.deep_link().on_open_url(move |event| {
        handle.state::<WaitingLink>().put(strings(event.urls()));
        if let Err(e) = handle.emit(ARRIVED_EVENT, ()) {
            tracing::warn!("Could not tell the screen a link arrived: {}", e);
        }
    });
}

fn strings(urls: Vec<tauri::Url>) -> Vec<String> {
    urls.iter().map(ToString::to_string).collect()
}

/// The link that is waiting, which is then gone; empty when there is none.
#[tauri::command]
pub fn invite_link_take(waiting: tauri::State<'_, WaitingLink>) -> Vec<String> {
    waiting.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(code: &str) -> Vec<String> {
        vec![format!("jamuru://join/{code}")]
    }

    #[test]
    fn a_link_was_taken_the_next_take_finds_none() {
        let waiting = WaitingLink::default();
        waiting.put(link("ABC234XYZ"));

        assert_eq!(waiting.take(), link("ABC234XYZ"));
        assert!(waiting.take().is_empty());
    }

    #[test]
    fn the_same_link_is_opened_again_after_it_was_taken_it_is_handed_out_again() {
        let waiting = WaitingLink::default();
        waiting.put(link("ABC234XYZ"));
        waiting.take();
        waiting.put(link("ABC234XYZ"));

        assert_eq!(waiting.take(), link("ABC234XYZ"));
    }

    #[test]
    fn two_links_arrive_before_either_is_taken_the_newer_one_is_handed_out() {
        let waiting = WaitingLink::default();
        waiting.put(link("ABC234XYZ"));
        waiting.put(link("ZYXW98765"));

        assert_eq!(waiting.take(), link("ZYXW98765"));
    }

    #[test]
    fn the_app_was_started_by_a_restart_it_is_told_so_once() {
        restarting();

        assert!(take_restarted());
        assert!(!take_restarted());
    }
}
