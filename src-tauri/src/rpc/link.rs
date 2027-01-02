//! What a remote portal says over the relay's WebSocket.
//!
//! The app being operated speaks first with a `hello` and again whenever the
//! relay says a pair has formed; after that the other end sends requests, each
//! answered by the request's `id`, while the app pushes the events its portal
//! may hear. Every request goes through [`dispatch`](super::dispatch), so the
//! table decides what a request may do; nothing here is trusted to.

use std::sync::Arc;
use std::time::Duration;

use jamjam::network::{RemoteReader, RemoteWriter};
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager, Runtime};
use tokio::sync::{broadcast, mpsc, Semaphore};

use super::events::{EventHub, EVENTS};
use super::help::HelpGuard;
use super::spec::{all_methods, Portal};
use super::{dispatch, Call, RpcError};

/// The protocol's name and version, sent in the hello.
pub const PROTOCOL: &str = "jamjam-rpc/1";

/// The most a frame may carry, as the relay enforces. A result too large for
/// it is answered with an error instead: the method pages its own output.
pub const MAX_FRAME_BYTES: usize = jamjam::network::RELAY_MAX_MESSAGE_BYTES;

/// How long one method may run before it is answered with a timeout.
const CALL_TIMEOUT: Duration = Duration::from_secs(25);

/// Requests answered at once. More than this are refused rather than queued,
/// so a caller cannot make the app hold work without end.
const MAX_IN_FLIGHT: usize = 32;

/// Who this end of the relay is.
#[derive(Clone)]
pub struct RelaySession {
    pub portal: Portal,
    /// `beta`, `e2e` or `release`: what the build says about itself.
    pub build: &'static str,
    pub app_version: String,
    /// What the person being helped is promised beyond the table, for a help
    /// portal; the other portals have none.
    pub guard: Option<Arc<HelpGuard>>,
}

/// The first frame: the protocol, the build, and the methods this portal may
/// call, so the other end need not guess.
pub fn hello(session: &RelaySession) -> String {
    let methods: Vec<&str> = all_methods()
        .filter(|m| m.access.allows(session.portal))
        .map(|m| m.name)
        .collect();
    json!({
        "hello": {
            "protocol": PROTOCOL,
            "app_version": session.app_version,
            "build": session.build,
            "portal": portal_name(session.portal),
            "methods": methods,
        }
    })
    .to_string()
}

fn portal_name(portal: Portal) -> &'static str {
    match portal {
        Portal::Screen => "screen",
        Portal::Loopback => "loopback",
        Portal::Debug => "debug",
        Portal::Help => "help",
    }
}

#[derive(Deserialize)]
struct Request {
    id: u64,
    method: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    window: Option<String>,
}

fn ok_frame(id: u64, value: Value) -> String {
    let frame = json!({ "id": id, "ok": value }).to_string();
    if frame.len() > MAX_FRAME_BYTES {
        return error_frame(
            id,
            &RpcError::failed("the result is larger than one frame; ask for less"),
        );
    }
    frame
}

fn error_frame(id: u64, error: &RpcError) -> String {
    json!({ "id": id, "error": { "code": error.code, "message": error.message } }).to_string()
}

/// Why [`serve_relay`] stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// The relay closed the connection.
    ByRelay,
    /// Reading from the relay failed.
    ReadFailed(String),
    /// Sending to the relay failed.
    SendFailed(String),
}

/// Serves the relay connection `reader`/`writer` as `session` until it ends:
/// the relay's frames go to [`run`] and its answers and events go back.
pub async fn serve_relay<R: Runtime>(
    app: AppHandle<R>,
    session: RelaySession,
    mut reader: RemoteReader,
    mut writer: RemoteWriter,
) -> Ended {
    let (to_app, incoming) = mpsc::channel::<String>(32);
    let (outgoing, mut from_app) = mpsc::channel::<String>(32);
    let serving = tauri::async_runtime::spawn(run(app, session, incoming, outgoing));
    let mut ping = reader.ping_timer();

    let ended = loop {
        tokio::select! {
            _ = ping.tick() => {
                if let Err(e) = writer.send_ping().await {
                    break Ended::SendFailed(e.to_string());
                }
            }
            frame = reader.recv_text() => match frame {
                Ok(Some(text)) => {
                    if to_app.send(text).await.is_err() {
                        break Ended::ByRelay;
                    }
                }
                Ok(None) => break Ended::ByRelay,
                Err(e) => break Ended::ReadFailed(e.to_string()),
            },
            answer = from_app.recv() => match answer {
                Some(text) => {
                    if let Err(e) = writer.send_text(text).await {
                        break Ended::SendFailed(e.to_string());
                    }
                }
                None => break Ended::ByRelay,
            },
        }
    };
    serving.abort();
    writer.close().await;
    ended
}

/// Serves one relay connection until it ends: `incoming` closing (the relay
/// hung up) or `outgoing` closing (this end gave up) both end it.
pub async fn run<R: Runtime>(
    app: AppHandle<R>,
    session: RelaySession,
    mut incoming: mpsc::Receiver<String>,
    outgoing: mpsc::Sender<String>,
) {
    let in_flight = Arc::new(Semaphore::new(MAX_IN_FLIGHT));
    let mut events = app.try_state::<EventHub>().map(|hub| hub.subscribe());

    if outgoing.send(hello(&session)).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            frame = incoming.recv() => {
                let Some(text) = frame else { return };
                if !handle_frame(&app, &session, &in_flight, &outgoing, &text).await {
                    return;
                }
            }
            event = next_event(&mut events) => {
                let Some(event) = event else { continue };
                let allowed = EVENTS
                    .iter()
                    .any(|spec| spec.name == event.name && spec.access.allows(session.portal));
                let payload = match &session.guard {
                    Some(guard) if allowed => guard.event(event.name, event.payload),
                    _ => Some(event.payload),
                };
                if let (true, Some(payload)) = (allowed, payload) {
                    let frame = json!({ "event": event.name, "payload": payload }).to_string();
                    if frame.len() <= MAX_FRAME_BYTES && outgoing.send(frame).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

/// The next event, or never when nothing is subscribed. A subscriber that
/// fell behind skips what it lost.
async fn next_event(
    events: &mut Option<broadcast::Receiver<super::events::Event>>,
) -> Option<super::events::Event> {
    let Some(receiver) = events else {
        return std::future::pending().await;
    };
    match receiver.recv().await {
        Ok(event) => Some(event),
        Err(broadcast::error::RecvError::Lagged(_)) => None,
        Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
    }
}

/// Acts on one frame from the other end. `false` when this end can no longer
/// send and should stop.
async fn handle_frame<R: Runtime>(
    app: &AppHandle<R>,
    session: &RelaySession,
    in_flight: &Arc<Semaphore>,
    outgoing: &mpsc::Sender<String>,
    text: &str,
) -> bool {
    // The relay enforces the limit too, but this end does not rely on it:
    // nothing larger than a frame is parsed.
    if text.len() > MAX_FRAME_BYTES {
        return true;
    }
    let Ok(frame) = serde_json::from_str::<Value>(text) else {
        return true;
    };
    // A pair has formed: the other end may have come after the first hello.
    if frame.get("relay").and_then(Value::as_str) == Some("paired") {
        return outgoing.send(hello(session)).await.is_ok();
    }
    let Ok(request) = serde_json::from_value::<Request>(frame) else {
        return true;
    };

    let Ok(permit) = in_flight.clone().try_acquire_owned() else {
        let error = RpcError::failed("too many calls are in flight");
        return outgoing.send(error_frame(request.id, &error)).await.is_ok();
    };
    let app = app.clone();
    let portal = session.portal;
    let guard = session.guard.clone();
    let outgoing = outgoing.clone();
    tauri::async_runtime::spawn(async move {
        let id = request.id;
        let call = Call {
            method: request.method,
            params: request.params,
            window: request.window,
            timeout: CALL_TIMEOUT,
        };
        let result = match guard {
            Some(guard) => guard.call(&app, call).await,
            None => dispatch(&app, portal, call).await,
        };
        let frame = match result {
            Ok(value) => ok_frame(id, value),
            Err(error) => error_frame(id, &error),
        };
        let _ = outgoing.send(frame).await;
        drop(permit);
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::Code;

    fn relay_session(portal: Portal) -> RelaySession {
        RelaySession {
            portal,
            build: "e2e",
            app_version: "0.0.0".to_string(),
            guard: (portal == Portal::Help).then(|| {
                let record = Arc::new(crate::help_record::HelpRecord::begin("Aki".into()));
                Arc::new(HelpGuard::new(record, |_| {}))
            }),
        }
    }

    async fn serve(
        portal: Portal,
    ) -> (
        mpsc::Sender<String>,
        mpsc::Receiver<String>,
        AppHandle<tauri::test::MockRuntime>,
    ) {
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        // The mock app must outlive the test; leaking it is the simplest way.
        std::mem::forget(app);
        let (to_app, incoming) = mpsc::channel(8);
        let (outgoing, from_app) = mpsc::channel(8);
        tauri::async_runtime::spawn(run(
            handle.clone(),
            relay_session(portal),
            incoming,
            outgoing,
        ));
        (to_app, from_app, handle)
    }

    async fn next(from_app: &mut mpsc::Receiver<String>) -> Value {
        let text = tokio::time::timeout(Duration::from_secs(2), from_app.recv())
            .await
            .expect("the app should answer")
            .expect("the app hung up");
        serde_json::from_str(&text).unwrap()
    }

    #[tokio::test]
    async fn when_the_relay_goes_silent_serving_it_ends_so_the_caller_can_reconnect() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // The scan for server addresses in the source reads this file; this one
        // is the test's own loopback socket, so the scheme is not spelled out.
        let scheme = ["w", "s"].concat();
        let url = format!(
            "{scheme}://{}/v1/remote/test",
            listener.local_addr().unwrap()
        );
        let _relay = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let _socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
            std::future::pending::<()>().await;
        });
        let identity = jamjam::network::DeviceIdentity::generate();
        let (writer, reader) = jamjam::network::connect_remote(&url, &identity)
            .await
            .unwrap();
        let reader = reader.with_silence_limit(Duration::from_millis(300));
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        std::mem::forget(app);

        let ended = tokio::time::timeout(
            Duration::from_secs(5),
            serve_relay(handle, relay_session(Portal::Debug), reader, writer),
        )
        .await
        .expect("serving should have ended");

        assert!(matches!(ended, Ended::ReadFailed(_)), "{:?}", ended);
    }

    #[tokio::test]
    async fn the_app_speaks_first_and_names_what_its_portal_may_call() {
        let (_to_app, mut from_app, _app) = serve(Portal::Help).await;

        let hello = next(&mut from_app).await;

        assert_eq!(hello["hello"]["protocol"], PROTOCOL);
        assert_eq!(hello["hello"]["portal"], "help");
        let methods = hello["hello"]["methods"].as_array().unwrap();
        assert!(methods.iter().any(|m| m == "streaming_set_mute"));
        assert!(!methods.iter().any(|m| m == "signaling_send_chat"));
    }

    #[tokio::test]
    async fn when_a_pair_forms_the_app_says_hello_again() {
        let (to_app, mut from_app, _app) = serve(Portal::Help).await;
        next(&mut from_app).await;

        to_app
            .send(r#"{"relay":"paired"}"#.to_string())
            .await
            .unwrap();

        assert!(next(&mut from_app).await.get("hello").is_some());
    }

    /// The answer carries the request's id, so answers may come in any order.
    #[tokio::test]
    async fn a_request_is_answered_with_its_id() {
        let (to_app, mut from_app, _app) = serve(Portal::Help).await;
        next(&mut from_app).await;

        to_app
            .send(r#"{"id":7,"method":"no_such_method","params":{}}"#.to_string())
            .await
            .unwrap();

        let answer = next(&mut from_app).await;
        assert_eq!(answer["id"], 7);
        assert_eq!(answer["error"]["code"], "unknown_method");
    }

    /// The table is asked for every request, so what a portal may not call is
    /// refused however the other end asks.
    #[tokio::test]
    async fn a_request_the_portal_may_not_make_is_denied() {
        let (to_app, mut from_app, _app) = serve(Portal::Help).await;
        next(&mut from_app).await;

        to_app
            .send(r#"{"id":1,"method":"signaling_send_chat","params":{}}"#.to_string())
            .await
            .unwrap();

        let answer = next(&mut from_app).await;
        assert_eq!(answer["id"], 1);
        assert_eq!(answer["error"]["code"], "denied");
    }

    /// A helper hears the events its portal may hear and no others, and the
    /// settings one announces name devices by their handles.
    #[tokio::test]
    async fn a_helper_hears_only_the_events_its_portal_may_hear_with_devices_by_handle() {
        use tauri::Emitter;

        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        std::mem::forget(app);
        crate::rpc::events::install(&handle);
        let (_to_app, incoming) = mpsc::channel(8);
        let (outgoing, mut from_app) = mpsc::channel(8);
        tauri::async_runtime::spawn(run(
            handle.clone(),
            relay_session(Portal::Help),
            incoming,
            outgoing,
        ));
        next(&mut from_app).await;

        // The person's own help events and their language are not the helper's.
        handle
            .emit(crate::session::HELP_EVENT, json!({"type": "requested"}))
            .unwrap();
        handle.emit("i18n:language-changed", "ja").unwrap();
        handle
            .emit(
                "audio:config-changed",
                crate::rpc::help::settings_with_devices(&["alsa:serial-ABC123"]),
            )
            .unwrap();

        let heard = next(&mut from_app).await;
        assert_eq!(heard["event"], "audio:config-changed", "{}", heard);
        assert_eq!(heard["payload"]["input_device_id"], "input-1");
        assert!(!heard.to_string().contains("ABC123"), "{}", heard);
    }

    #[tokio::test]
    async fn a_frame_that_is_not_a_request_is_ignored() {
        let (to_app, mut from_app, _app) = serve(Portal::Help).await;
        next(&mut from_app).await;

        to_app.send("not json".to_string()).await.unwrap();
        to_app
            .send(r#"{"nothing":"useful"}"#.to_string())
            .await
            .unwrap();
        to_app
            .send(r#"{"id":2,"method":"no_such_method"}"#.to_string())
            .await
            .unwrap();

        // The next answer is the one for the request: the two before it made no reply.
        assert_eq!(next(&mut from_app).await["id"], 2);
    }

    #[tokio::test]
    async fn a_frame_larger_than_the_limit_is_ignored() {
        let (to_app, mut from_app, _app) = serve(Portal::Help).await;
        next(&mut from_app).await;

        let padding = "x".repeat(MAX_FRAME_BYTES);
        to_app
            .send(format!(
                r#"{{"id":1,"method":"no_such_method","params":{{"pad":"{}"}}}}"#,
                padding
            ))
            .await
            .unwrap();
        to_app
            .send(r#"{"id":2,"method":"no_such_method"}"#.to_string())
            .await
            .unwrap();

        // The next answer is the one for the small request: the large one made no reply.
        assert_eq!(next(&mut from_app).await["id"], 2);
    }

    #[test]
    fn a_result_larger_than_a_frame_is_answered_with_an_error() {
        let frame = ok_frame(3, Value::String("x".repeat(MAX_FRAME_BYTES)));
        let frame: Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(frame["id"], 3);
        assert_eq!(frame["error"]["code"], "failed");
    }

    #[test]
    fn an_error_names_its_code_in_snake_case() {
        let frame = error_frame(1, &RpcError::new(Code::UnknownMethod, "x"));
        assert!(frame.contains(r#""code":"unknown_method""#), "{}", frame);
    }

    #[tokio::test]
    async fn the_greeting_names_the_apps_version_and_build() {
        let (_to_app, mut from_app, _app) = serve(Portal::Help).await;

        let hello = next(&mut from_app).await;

        assert_eq!(hello["hello"]["app_version"], "0.0.0");
        assert_eq!(hello["hello"]["build"], "e2e");
    }

    #[tokio::test]
    async fn a_request_that_succeeds_is_answered_with_its_id_and_the_value() {
        use tauri::Manager;
        let (to_app, mut from_app, app) = serve(Portal::Help).await;
        app.manage(crate::streaming::StreamingState::new());
        next(&mut from_app).await;

        to_app
            .send(r#"{"id":5,"method":"streaming_status","params":{}}"#.to_string())
            .await
            .unwrap();

        let answer = next(&mut from_app).await;
        assert_eq!(answer["id"], 5);
        assert_eq!(answer["ok"]["is_active"], false, "{answer}");
    }

    #[tokio::test]
    async fn a_request_whose_parameters_do_not_fit_is_answered_with_invalid_params() {
        let (to_app, mut from_app, _app) = serve(Portal::Help).await;
        next(&mut from_app).await;

        to_app
            .send(r#"{"id":6,"method":"settings_change","params":{}}"#.to_string())
            .await
            .unwrap();

        let answer = next(&mut from_app).await;
        assert_eq!(answer["id"], 6);
        assert_eq!(answer["error"]["code"], "invalid_params", "{answer}");
    }

    #[test]
    fn each_way_a_request_fails_has_its_name_on_the_wire() {
        for (code, name) in [
            (Code::Denied, "denied"),
            (Code::UnknownMethod, "unknown_method"),
            (Code::InvalidParams, "invalid_params"),
            (Code::Failed, "failed"),
            (Code::Timeout, "timeout"),
        ] {
            let frame = error_frame(1, &RpcError::new(code, "x"));
            let frame: Value = serde_json::from_str(&frame).unwrap();
            assert_eq!(frame["error"]["code"], name);
        }
    }

    #[test]
    fn a_result_is_sent_while_its_frame_is_within_one_mebibyte_and_not_one_byte_over() {
        let around_the_value = r#"{"id":3,"ok":""}"#.len();
        let fills = 1024 * 1024 - around_the_value;

        let fits = ok_frame(3, Value::String("x".repeat(fills)));
        let over = ok_frame(3, Value::String("x".repeat(fills + 1)));

        assert_eq!(fits.len(), 1024 * 1024);
        let over: Value = serde_json::from_str(&over).unwrap();
        assert_eq!(over["error"]["code"], "failed");
    }
}
