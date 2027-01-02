mod access;
mod station;

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;
use tokio::net::TcpListener;

use self::access::{Access, Admission, Connections};
pub use self::station::StandIns;
use self::station::{Refused, Station};

const PAGE: &str = include_str!("assets/index.html");
const SCRIPT: &str = include_str!("assets/app.js");
const STYLE: &str = include_str!("assets/app.css");
const TERMS: &str = include_str!("../../docs/terms.md");

const CODE_HEADER: &str = "x-access-code";
const MAX_BODY_BYTES: usize = 4 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECTION_LIFETIME: Duration = Duration::from_secs(30);
const ACCEPT_RETRY: Duration = Duration::from_millis(200);

struct App {
    station: Arc<Station>,
    access: Access,
}

pub async fn serve(server: String, listen: SocketAddr, stand_ins: StandIns) -> Result<()> {
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    let port = listener.local_addr()?.port();
    let access = Access::load()?;
    let station = Arc::new(Station::new(server, stand_ins)?);
    announce(listen.ip(), port, access.code());

    let app = Arc::new(App {
        station: station.clone(),
        access,
    });
    let watch = tokio::spawn(station.clone().watch_for_being_alone());
    let connections = Arc::new(Connections::default());
    let stop = stop_signal()?;
    tokio::pin!(stop);

    loop {
        tokio::select! {
            _ = &mut stop => break,
            accepted = listener.accept() => {
                let (stream, peer) = match accepted {
                    Ok(accepted) => accepted,
                    Err(e) => {
                        tracing::warn!("Failed to accept a connection: {e}");
                        tokio::time::sleep(ACCEPT_RETRY).await;
                        continue;
                    }
                };
                let has_the_code = app.access.has_admitted(peer.ip());
                let Some(connection) = connections.open(peer.ip(), has_the_code) else {
                    continue;
                };
                let app = app.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |request| {
                        let app = app.clone();
                        async move { Ok::<_, Infallible>(handle(app, peer.ip(), request).await) }
                    });
                    let served = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(READ_TIMEOUT)
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(stream), service);
                    match tokio::time::timeout(CONNECTION_LIFETIME, served).await {
                        Ok(Err(e)) => tracing::debug!("Connection ended: {e}"),
                        Err(_) => tracing::debug!("Closed a connection that stayed open"),
                        Ok(Ok(())) => {}
                    }
                    drop(connection);
                });
            }
        }
    }

    watch.abort();
    tracing::info!("Stopping: leaving the room");
    station.leave().await;
    Ok(())
}

fn announce(ip: IpAddr, port: u16, code: &str) {
    let shown = if ip.is_unspecified() {
        local_ip_address::local_ip().unwrap_or(ip)
    } else {
        ip
    };
    println!("Open this on a phone on the same network:");
    println!("  {}", page_url(SocketAddr::new(shown, port), code));
    println!("Access code: {}", access::grouped(code));
}

fn page_url(address: SocketAddr, code: &str) -> String {
    format!("http://{address}/#code={code}")
}

#[cfg(unix)]
fn stop_signal() -> Result<impl std::future::Future<Output = ()>> {
    use tokio::signal::unix::{signal, SignalKind};

    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

#[cfg(not(unix))]
fn stop_signal() -> Result<impl std::future::Future<Output = ()>> {
    Ok(async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::error!("Cannot wait for Ctrl+C: {e}");
        }
    })
}

#[derive(Deserialize)]
struct Agreement {
    version: u32,
}

#[derive(Deserialize)]
struct Create {
    name: String,
}

#[derive(Deserialize)]
struct Join {
    name: String,
    code: String,
}

#[derive(Deserialize)]
struct Switch {
    on: bool,
}

#[derive(Deserialize)]
struct Volume {
    input: Option<u32>,
    output: Option<u32>,
}

#[derive(Deserialize)]
struct PeerVolume {
    id: uuid::Uuid,
    volume: u32,
}

async fn handle(app: Arc<App>, from: IpAddr, request: Request<Incoming>) -> Response<Full<Bytes>> {
    let path = request.uri().path().to_string();
    let method = request.method().clone();

    if method == Method::GET {
        match path.as_str() {
            "/" => return asset("text/html; charset=utf-8", PAGE),
            "/app.js" => return asset("text/javascript; charset=utf-8", SCRIPT),
            "/app.css" => return asset("text/css; charset=utf-8", STYLE),
            _ => {}
        }
    }
    if !path.starts_with("/api/") {
        return refusal(StatusCode::NOT_FOUND, "not_found", None);
    }

    let offered = request
        .headers()
        .get(CODE_HEADER)
        .and_then(|value| value.to_str().ok());
    match app.access.admit(from, offered) {
        Admission::Admitted => {}
        Admission::Denied => return refusal(StatusCode::UNAUTHORIZED, "code", None),
        Admission::TooSoon => return refusal(StatusCode::TOO_MANY_REQUESTS, "too_soon", None),
    }

    match route(app.station.clone(), method, &path, request).await {
        Ok(response) => response,
        Err(refused) => refused_response(refused),
    }
}

async fn route(
    station: Arc<Station>,
    method: Method,
    path: &str,
    request: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Refused> {
    match (method, path) {
        (Method::GET, "/api/state") => Ok(reply(StatusCode::OK, &station.state())),
        (Method::GET, "/api/terms") => Ok(reply(
            StatusCode::OK,
            &json!({ "version": jamjam::config::TERMS_VERSION, "text": TERMS }),
        )),
        (Method::GET, "/api/settings") => {
            let settings = station.settings().await?;
            Ok(reply(StatusCode::OK, &settings))
        }
        (Method::POST, "/api/terms") => {
            let agreement: Agreement = read(request).await?;
            station.agree(agreement.version)?;
            Ok(done())
        }
        (Method::POST, "/api/settings") => {
            let choice = read(request).await?;
            station.choose(choice).await?;
            Ok(done())
        }
        (Method::POST, "/api/create") => {
            let Create { name } = read(request).await?;
            detached(async move { station.create(name).await }).await?;
            Ok(done())
        }
        (Method::POST, "/api/join") => {
            let Join { name, code } = read(request).await?;
            detached(async move { station.join(name, code).await }).await?;
            Ok(done())
        }
        (Method::POST, "/api/leave") => {
            detached(async move {
                station.leave().await;
                Ok(())
            })
            .await?;
            Ok(done())
        }
        (Method::POST, "/api/reconnect") => {
            detached(async move { station.reconnect().await }).await?;
            Ok(done())
        }
        (Method::POST, "/api/mute") => {
            let Switch { on } = read(request).await?;
            station.mute(on)?;
            Ok(done())
        }
        (Method::POST, "/api/monitor") => {
            let Switch { on } = read(request).await?;
            station.monitor(on)?;
            Ok(done())
        }
        (Method::POST, "/api/volume") => {
            let Volume { input, output } = read(request).await?;
            station.volume(input, output)?;
            Ok(done())
        }
        (Method::POST, "/api/peer-volume") => {
            let PeerVolume { id, volume } = read(request).await?;
            station.peer_volume(id, volume)?;
            Ok(done())
        }
        _ => Ok(refusal(StatusCode::NOT_FOUND, "not_found", None)),
    }
}

async fn detached(
    step: impl std::future::Future<Output = Result<(), Refused>> + Send + 'static,
) -> Result<(), Refused> {
    tokio::spawn(step)
        .await
        .map_err(|e| Refused::Failed(e.to_string()))?
}

async fn read<T: DeserializeOwned>(request: Request<Incoming>) -> Result<T, Refused> {
    let body = Limited::new(request.into_body(), MAX_BODY_BYTES).collect();
    let body = tokio::time::timeout(READ_TIMEOUT, body)
        .await
        .map_err(|_| Refused::BadRequest)?
        .map_err(|_| Refused::BadRequest)?
        .to_bytes();
    serde_json::from_slice(&body).map_err(|_| Refused::BadRequest)
}

fn refused_response(refused: Refused) -> Response<Full<Bytes>> {
    match refused {
        Refused::BadRequest => refusal(StatusCode::BAD_REQUEST, "bad_request", None),
        Refused::Terms => refusal(StatusCode::CONFLICT, "terms", None),
        Refused::Busy => refusal(StatusCode::CONFLICT, "busy", None),
        Refused::InRoom => refusal(StatusCode::CONFLICT, "in_room", None),
        Refused::NotInRoom => refusal(StatusCode::CONFLICT, "not_in_room", None),
        Refused::Failed(message) => refusal(StatusCode::BAD_GATEWAY, "failed", Some(&message)),
        Refused::ByServer(code, message) => refusal(StatusCode::BAD_GATEWAY, code, Some(&message)),
    }
}

fn refusal(
    status: StatusCode,
    error: impl serde::Serialize,
    message: Option<&str>,
) -> Response<Full<Bytes>> {
    reply(status, &json!({ "error": error, "message": message }))
}

fn done() -> Response<Full<Bytes>> {
    reply(StatusCode::OK, &json!({}))
}

fn reply(status: StatusCode, body: &impl serde::Serialize) -> Response<Full<Bytes>> {
    match serde_json::to_vec(body) {
        Ok(bytes) => respond(status, "application/json", Bytes::from(bytes)),
        Err(e) => {
            tracing::error!("Cannot write a reply: {e}");
            respond(
                StatusCode::INTERNAL_SERVER_ERROR,
                "application/json",
                Bytes::from_static(b"{\"error\":\"failed\"}"),
            )
        }
    }
}

fn asset(content_type: &'static str, body: &'static str) -> Response<Full<Bytes>> {
    respond(
        StatusCode::OK,
        content_type,
        Bytes::from_static(body.as_bytes()),
    )
}

fn respond(status: StatusCode, content_type: &'static str, body: Bytes) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, content_type),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
    ] {
        headers.insert(name, header::HeaderValue::from_static(value));
    }
    response
}
