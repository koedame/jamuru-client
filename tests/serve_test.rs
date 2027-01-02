mod common;

use common::fake_signaling::FakeSignaling;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const JAMURU: &str = env!("CARGO_BIN_EXE_jamuru");
const WAIT: Duration = Duration::from_secs(20);

static AUDIO_SESSIONS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn one_audio_session_at_a_time() -> tokio::sync::MutexGuard<'static, ()> {
    AUDIO_SESSIONS.lock().await
}

struct Running {
    child: Child,
    lines: Receiver<String>,
}

impl Running {
    fn start(home: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(JAMURU)
            .args(args)
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("the jamuru binary should start");
        let stdout = child.stdout.take().expect("stdout is piped");
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self { child, lines }
    }

    fn wait_for(&self, needle: &str) -> Option<String> {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            match self.lines.recv_timeout(Duration::from_millis(200)) {
                Ok(line) if line.contains(needle) => return Some(line),
                _ => continue,
            }
        }
        None
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct TheBox {
    process: Running,
    home: tempfile::TempDir,
    base: String,
    code: String,
    client: reqwest::Client,
}

impl TheBox {
    fn start(server: &FakeSignaling) -> Self {
        let home = tempfile::tempdir().expect("temp HOME");
        let played = home.path().join("played.f32");
        let process = Running::start(
            home.path(),
            &[
                "serve",
                "--server",
                server.url(),
                "--listen",
                "127.0.0.1:0",
                "--input-tone",
                "440",
                "--output-file",
                played.to_str().expect("utf-8 path"),
            ],
        );
        let address = process.wait_for("/#code=").expect("the page address");
        let (base, code) = address
            .trim()
            .split_once("/#code=")
            .expect("the address carries the code");
        Self {
            base: base.to_string(),
            code: code.to_string(),
            process,
            home,
            client: reqwest::Client::new(),
        }
    }

    async fn send(&self, path: &str, code: Option<&str>, body: Option<Value>) -> (u16, Value) {
        let url = format!("{}/api/{path}", self.base);
        let mut request = match &body {
            Some(body) => self.client.post(url).json(body),
            None => self.client.get(url),
        };
        if let Some(code) = code {
            request = request.header("x-access-code", code);
        }
        let response = request.send().await.expect("the box answers");
        let status = response.status().as_u16();
        (status, response.json().await.expect("a JSON answer"))
    }

    async fn get(&self, path: &str) -> Value {
        let (status, answer) = self.send(path, Some(&self.code), None).await;
        assert_eq!(status, 200, "GET {path}: {answer}");
        answer
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        self.send(path, Some(&self.code), Some(body)).await
    }

    async fn done(&self, path: &str, body: Value) {
        let (status, answer) = self.post(path, body).await;
        assert_eq!(status, 200, "POST {path}: {answer}");
    }

    async fn agree(&self) {
        let version = self.get("terms").await["version"].clone();
        self.done("terms", json!({ "version": version })).await;
    }

    async fn state_when(&self, what: &str, holds: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let state = self.get("state").await;
            if holds(&state) {
                return state;
            }
            assert!(Instant::now() < deadline, "never {what}: {state}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn create_and_be_joined(&self, server: &FakeSignaling) -> Running {
        self.agree().await;
        self.done("create", json!({ "name": "box" })).await;
        let code = self.get("state").await["room"]["invite_code"]
            .as_str()
            .expect("an invite code")
            .to_string();
        let played = self.home.path().join("peer.f32");
        let peer = Running::start(
            &self.home.path().join("peer"),
            &[
                "join-room",
                "--server",
                server.url(),
                "--room",
                &code,
                "--name",
                "phone friend",
                "--input-tone",
                "1000",
                "--output-file",
                played.to_str().expect("utf-8 path"),
            ],
        );
        self.state_when("hearing the other one", |state| {
            state["room"]["participants"][0]["link"] == "heard"
        })
        .await;
        peer
    }
}

fn loudest_sample(path: &Path) -> f32 {
    loudest(&std::fs::read(path).expect("what was played is written"))
}

fn loudest(raw: &[u8]) -> f32 {
    raw.as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes).abs())
        .fold(0.0, f32::max)
}

#[tokio::test]
async fn 接続コードを持たない要求と違うコードの要求は断ること() {
    let server = FakeSignaling::start();
    let jamuru = TheBox::start(&server);

    let (without, _) = jamuru.send("state", None, None).await;
    let (wrong, _) = jamuru.send("state", Some("ZZZZ-ZZZZ"), None).await;

    assert_eq!((without, wrong), (401, 401));
}

#[tokio::test]
async fn 画面は接続コード無しで開けて外部の読み込みを許さないこと() {
    let server = FakeSignaling::start();
    let jamuru = TheBox::start(&server);

    let response = jamuru
        .client
        .get(format!("{}/", jamuru.base))
        .send()
        .await
        .expect("the page");

    assert_eq!(response.status().as_u16(), 200);
    assert!(response.headers()["content-security-policy"]
        .to_str()
        .expect("ascii")
        .contains("default-src 'self'"));
}

#[tokio::test]
async fn 利用規約に同意する前は入室を断りサーバーへ何も送らないこと() {
    let server = FakeSignaling::start();
    let jamuru = TheBox::start(&server);

    let (created, answer) = jamuru.post("create", json!({ "name": "box" })).await;
    let (old, _) = jamuru.post("terms", json!({ "version": 0 })).await;

    assert_eq!((created, answer["error"].as_str()), (409, Some("terms")));
    assert_eq!(old, 409);
    assert!(server.entering_messages().is_empty());
}

#[tokio::test]
async fn 作ったルームに相手が入ると互いの音が届き音量を変えて退室できること() {
    let _alone = one_audio_session_at_a_time().await;
    let server = FakeSignaling::start();
    let jamuru = TheBox::start(&server);
    let peer = jamuru.create_and_be_joined(&server).await;

    let state = jamuru.get("state").await;
    let other = state["room"]["participants"][0]["id"].clone();
    jamuru
        .done("peer-volume", json!({ "id": other, "volume": 50 }))
        .await;
    jamuru
        .done("volume", json!({ "input": 80, "output": 120 }))
        .await;
    jamuru.done("mute", json!({ "on": true })).await;
    let changed = jamuru
        .state_when("taking the changes", |state| {
            state["room"]["input_volume"] == 80 && state["room"]["output_volume"] == 120
        })
        .await;
    assert_eq!(changed["room"]["participants"][0]["volume"], 50);
    assert_eq!(changed["room"]["muted"], true);
    assert_eq!(changed["room"]["participants"][0]["name"], "phone friend");
    assert_eq!(changed["room"]["alone_seconds_left"], Value::Null);
    tokio::time::sleep(Duration::from_secs(1)).await;

    jamuru.done("leave", json!({})).await;

    assert_eq!(jamuru.get("state").await["room"], Value::Null);
    assert!(peer.wait_for("left the room").is_some());
    assert!(loudest_sample(&jamuru.home.path().join("played.f32")) > 0.1);
    assert!(loudest_sample(&jamuru.home.path().join("peer.f32")) > 0.1);
}

#[tokio::test]
async fn ミュートしたとき相手に自分の音が届かないこと() {
    let _alone = one_audio_session_at_a_time().await;
    let server = FakeSignaling::start();
    let jamuru = TheBox::start(&server);
    let peer = jamuru.create_and_be_joined(&server).await;
    let heard_by_peer = jamuru.home.path().join("peer.f32");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = std::fs::read(&heard_by_peer).expect("what was played");

    jamuru.done("mute", json!({ "on": true })).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let settled = std::fs::read(&heard_by_peer)
        .expect("what was played")
        .len();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let muted = std::fs::read(&heard_by_peer).expect("what was played");

    assert!(loudest(&before) > 0.1);
    assert!(muted.len() > settled);
    assert!(loudest(&muted[settled - settled % 4..]) < 0.001);
    drop(peer);
}

#[cfg(unix)]
#[tokio::test]
async fn 止められたときはルームから退室してから終わること() {
    let _alone = one_audio_session_at_a_time().await;
    let server = FakeSignaling::start();
    let mut jamuru = TheBox::start(&server);
    let peer = jamuru.create_and_be_joined(&server).await;

    let stopped = Command::new("kill")
        .args(["-TERM", &jamuru.process.child.id().to_string()])
        .status()
        .expect("kill runs");

    assert!(stopped.success());
    assert!(peer.wait_for("left the room").is_some());
    let deadline = Instant::now() + WAIT;
    while jamuru.process.child.try_wait().expect("waitable").is_none() {
        assert!(Instant::now() < deadline, "the box did not end");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[tokio::test]
async fn 応答を返した接続は開いたままにしないこと() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let server = FakeSignaling::start();
    let jamuru = TheBox::start(&server);
    let address = jamuru.base.trim_start_matches("http://").to_string();

    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("the box listens");
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: box\r\n\r\n")
        .await
        .expect("asking for the page");
    let mut answer = Vec::new();
    let closed =
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut answer)).await;

    assert!(closed.is_ok(), "the connection stayed open");
}

#[tokio::test]
async fn ほかの参加者の名前と通信先を端末に残さないこと() {
    let _alone = one_audio_session_at_a_time().await;
    let server = FakeSignaling::start();
    let mut jamuru = TheBox::start(&server);
    let peer = jamuru.create_and_be_joined(&server).await;

    drop(peer);
    jamuru.done("leave", json!({})).await;
    jamuru.process.child.kill().expect("the box can be stopped");
    let mut printed = Vec::new();
    while let Ok(line) = jamuru.process.lines.recv_timeout(WAIT) {
        printed.push(line);
    }

    assert!(
        !printed
            .iter()
            .any(|line| line.contains("phone friend") || line.contains("127.0.0.1:")),
        "{printed:#?}"
    );
}

#[tokio::test]
async fn 同じ端末の別のjamuruが同じルームに入ったとき理由を画面へ渡して退室し入り直さないこと() {
    let _alone = one_audio_session_at_a_time().await;
    let server = FakeSignaling::start();
    let jamuru = TheBox::start(&server);
    jamuru.agree().await;
    jamuru.done("create", json!({ "name": "box" })).await;
    let code = jamuru.get("state").await["room"]["invite_code"]
        .as_str()
        .expect("an invite code")
        .to_string();

    let newer = Running::start(
        jamuru.home.path(),
        &[
            "join-room",
            "--server",
            server.url(),
            "--room",
            &code,
            "--chat-only",
        ],
    );
    newer.wait_for("Joined room:").expect("the newer one joins");
    let state = jamuru
        .state_when("told that it was replaced", |state| {
            state["replaced"] == true
        })
        .await;
    tokio::time::sleep(Duration::from_secs(3)).await;

    assert!(state["room"].is_null(), "{state}");
    assert_eq!(
        server.entering_messages().len(),
        2,
        "the replaced box should not enter the room again"
    );
}

#[tokio::test]
async fn サーバーに入室を断られたとき断られた理由を画面へ返すこと() {
    let _alone = one_audio_session_at_a_time().await;
    let server = FakeSignaling::start();
    let jamuru = TheBox::start(&server);
    jamuru.agree().await;

    let (status, answer) = jamuru
        .post("join", json!({ "name": "box", "code": "NOSUCHONE" }))
        .await;

    assert_eq!(status, 502, "{answer}");
    assert_eq!(answer["error"], "room_not_found");
}

#[tokio::test]
async fn 音声の版が合わない参加者がいるときどちらが古いかを画面へ渡すこと() {
    let _alone = one_audio_session_at_a_time().await;
    let server = FakeSignaling::start_with_outdated_resident("old friend");
    let jamuru = TheBox::start(&server);
    jamuru.agree().await;

    jamuru
        .done("join", json!({ "name": "box", "code": "ABC234XYZ" }))
        .await;

    let state = jamuru.get("state").await;
    assert_eq!(state["room"]["participants"][0]["name"], "old friend");
    assert_eq!(
        state["room"]["participants"][0]["audio_mismatch"],
        "they_must_update"
    );
}
