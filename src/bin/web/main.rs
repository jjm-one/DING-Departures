// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The web service: the board as a browser page (`/`), its frames as PNG
//! (`/frame`), the dataset (`/dataset.json`), an e-paper simulation
//! (`/panel`), the diagnostics (`/debug`) and a health endpoint (`/health`,
//! also used by `--health`).

mod diagnostics;
mod simulation;
mod system;

use anyhow::{Context, Result};
use axum::{
    Router,
    body::Body,
    extract::{Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Utc};
use ding_departures::{
    config::{Language, Palette, clock_ready},
    health,
    model::Snapshot,
    render::{self, MAX_SCALE, Options},
    storage,
};
use serde::Deserialize;
use std::{
    collections::VecDeque,
    env,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Optional DNS-rebinding guard. Access control itself belongs to where the
/// port is published (Docker `ports:` or a firewall), not to this process.
struct Hosts(Vec<String>);

impl Hosts {
    fn parse(value: &str) -> Self {
        Self(
            value
                .split(',')
                .map(|entry| hostname(entry.trim()).to_ascii_lowercase())
                .filter(|entry| !entry.is_empty())
                .collect(),
        )
    }

    fn permits(&self, host: &str) -> bool {
        let name = hostname(host).to_ascii_lowercase();
        self.0.iter().any(|entry| entry == "*")
            || matches!(name.as_str(), "localhost" | "127.0.0.1" | "[::1]")
            || self.0.contains(&name)
    }
}

/// Strips an optional `:port` from a Host header value, keeping IPv6 brackets.
fn hostname(host: &str) -> &str {
    if host.starts_with('[') {
        host.find(']').map_or(host, |end| &host[..=end])
    } else {
        host.split(':').next().unwrap_or(host)
    }
}

struct CachedFrame {
    key: u64,
    bytes: axum::body::Bytes,
}

#[derive(Default)]
struct Memory {
    stamp: Option<storage::FileStamp>,
    board: Option<Arc<Snapshot>>,
    frames: VecDeque<CachedFrame>,
    renders: u64,
    hits: u64,
}

struct Web {
    path: PathBuf,
    hosts: Hosts,
    /// `WEB_PREVIEW=smooth`: grey-level anti-aliasing instead of panel pixels.
    smooth: bool,
    cache: Mutex<Memory>,
    traffic: Mutex<diagnostics::Traffic>,
    /// Status file of the panel service, mounted read-only when it runs.
    panel_status: PathBuf,
    /// Secret of this run in the diagnostics page's panel form: only that
    /// page can ask the panel for refreshes.
    command_token: String,
    /// Where requests for the panel go (`EPD_COMMAND`), in a volume this
    /// service can write.
    panel_command: PathBuf,
    started_at: DateTime<Utc>,
    started: Instant,
    last_denial: AtomicU64,
    /// Recent e-paper simulations, including runs still in use by viewers.
    simulation: Mutex<VecDeque<Arc<simulation::Simulation>>>,
    simulation_slot: Arc<tokio::sync::Semaphore>,
    frame_slots: Arc<tokio::sync::Semaphore>,
}

impl Web {
    /// Loads a changed dataset and clears frames rendered from the previous snapshot.
    fn read(&self) -> std::sync::MutexGuard<'_, Memory> {
        let mut memory = self.cache.lock().unwrap_or_else(|error| error.into_inner());
        let stamp = storage::FileStamp::of(&self.path);
        if stamp != memory.stamp {
            memory.board = stamp
                .filter(|stamp| stamp.len <= 8 * 1024 * 1024)
                .and_then(|_| storage::snapshot(&self.path).ok())
                .map(Arc::new);
            memory.stamp = stamp;
            memory.frames.clear();
        }
        memory
    }
}

/// Applies the local host allowlist and response headers to every route.
async fn access(State(web): State<Arc<Web>>, request: Request, next: Next) -> Response {
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let host = hosts
        .next()
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let allowed = hosts.next().is_none() && web.hosts.permits(host);
    let page = matches!(request.uri().path(), "/" | "/panel" | "/debug");
    web.traffic
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .add(Utc::now(), |counts| {
            counts.requests += 1;
            counts.pages += u64::from(allowed && page);
            counts.denied += u64::from(!allowed);
        });
    let mut response = if allowed {
        next.run(request).await
    } else {
        let now = web.started.elapsed().as_secs().saturating_add(10);
        let last = web.last_denial.load(Ordering::Relaxed);
        if now >= last + 10
            && web
                .last_denial
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            eprintln!("Denied web request for Host {host:?}: not in WEB_ALLOWED_HOSTS");
        }
        (StatusCode::FORBIDDEN, "Forbidden").into_response()
    };
    let headers = response.headers_mut();
    for (name, value) in [
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob:; connect-src 'self'; font-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        ("cross-origin-resource-policy", "same-origin"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

fn credits() -> String {
    include_str!("../../../assets/credits.html").replace(
        "{{copyright}}",
        &ding_departures::copyright_credit(Utc::now()),
    )
}

/// A quiet footer note while DING is down or a stop misses SWU's real-time
/// information; empty otherwise.
fn source_note(snapshot: Option<&ding_departures::model::Snapshot>) -> String {
    use ding_departures::monitor::State;
    let Some(snapshot) = snapshot else {
        return String::new();
    };
    let lang = snapshot.language;
    let since = |since: Option<ding_departures::model::Time>| {
        since.map_or(String::new(), |since| {
            format!(
                " {} {}",
                lang.pick("seit", "since"),
                since
                    .with_timezone(&chrono_tz::Europe::Berlin)
                    .format("%H:%M")
            )
        })
    };
    let sources = &snapshot.sources;
    let mut notes = Vec::new();
    if sources.ding.state == State::Down {
        notes.push(format!(
            "{}{}",
            lang.pick(
                "DING-Echtzeitinformation gestört",
                "DING real-time information down"
            ),
            since(sources.ding.since)
        ));
    }
    let services: std::collections::BTreeSet<&str> = snapshot
        .boards
        .iter()
        .flat_map(|board| board.live_missing.iter().map(String::as_str))
        .collect();
    for service in services {
        let at = (service == "SWU" && matches!(sources.swu.state, State::Down | State::NoLiveData))
            .then_some(sources.swu.since)
            .flatten();
        notes.push(format!(
            "{}{}",
            match lang {
                ding_departures::config::Language::De =>
                    format!("Ohne {service}-Echtzeitinformation"),
                ding_departures::config::Language::En =>
                    format!("No {service} real-time information"),
            },
            since(at)
        ));
    }
    if notes.is_empty() {
        return String::new();
    }
    format!(
        "<span class=\"source-note\">{}</span>",
        diagnostics::escape(&notes.join(" · "))
    )
}

/// 128 random bits from the system, as hex.
fn random_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    let filled = rustix::rand::getrandom(&mut bytes, rustix::rand::GetRandomFlags::empty())
        .context("reading system randomness")?;
    anyhow::ensure!(filled == bytes.len(), "short read of system randomness");
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn media(content: &'static str, bytes: impl Into<Body>) -> Response {
    ([(header::CONTENT_TYPE, content)], bytes.into()).into_response()
}

async fn root(State(web): State<Arc<Web>>) -> Response {
    let lang = web
        .read()
        .board
        .as_ref()
        .map(|board| board.language)
        .unwrap_or_default();
    let mut page = include_str!("../../../assets/index.html").to_owned();
    for (key, de, en) in [
        ("language", "de", "en"),
        ("title", "E-Paper-Abfahrtstafel", "E-paper departure board"),
        ("alt", "Abfahrtstafel", "Departure board"),
        ("navigation", "Navigation", "Navigation"),
        ("board", "Abfahrtstafel", "Departure board"),
        ("simulation", "E-Paper-Simulation", "E-paper simulation"),
        ("diagnostics", "Diagnose", "Diagnostics"),
        (
            "dataset",
            "Abfahrten und Meldungen · JSON",
            "Departures and notices · JSON",
        ),
    ] {
        page = page.replace(&format!("{{{{{key}}}}}"), lang.pick(de, en));
    }
    let note = source_note(web.read().board.as_deref());
    media(
        "text/html; charset=utf-8",
        page.replace("{{credits}}", &credits())
            .replace("{{sources}}", &note),
    )
}

#[derive(Deserialize)]
struct FrameQuery {
    stop: Option<String>,
    /// Pixel density for high-DPI browsers: 1 (panel resolution) to MAX_SCALE.
    scale: Option<usize>,
}

/// Encodes panel ink indices or smooth RGB pixels as PNG.
fn encode(frame: &render::Frame) -> Result<Vec<u8>> {
    let mut encoded = Vec::new();
    if let Some(rgb) = &frame.rgb {
        let mut encoder = png::Encoder::new(&mut encoded, frame.width as u32, frame.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder
            .write_header()?
            .write_image_data(rgb.as_flattened())?;
        return Ok(encoded);
    }
    let packed: Vec<u8> = frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[0] << 6 | p[1] << 4 | p[2] << 2 | p[3])
        .collect();
    {
        let mut encoder = png::Encoder::new(&mut encoded, frame.width as u32, frame.height as u32);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Two);
        encoder.set_palette(frame.colors()[..3].concat());
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&packed)?;
    }
    Ok(encoded)
}

/// Serves a scale- and station-specific frame. Cache misses use the bounded render pool.
async fn frame(
    State(web): State<Arc<Web>>,
    Query(query): Query<FrameQuery>,
    headers: axum::http::HeaderMap,
) -> Response {
    let now = Utc::now();
    let (stamp, board) = {
        let memory = web.read();
        (memory.stamp, memory.board.clone().filter(|_| clock_ready()))
    };
    let board_ref = board.as_deref();
    let pinned = if let (Some(board), Some(id)) = (board_ref, &query.stop) {
        match board.boards.iter().position(|station| &station.id == id) {
            Some(index) => Some(index),
            None => return (StatusCode::NOT_FOUND, "Station not configured").into_response(),
        }
    } else {
        None
    };
    let options = Options {
        scale: query.scale.unwrap_or(1).clamp(1, MAX_SCALE),
        smooth: web.smooth,
        ..Options::default()
    };
    let key = render::key(board_ref, now, pinned)
        ^ (options.scale as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let tag = format!("\"{key:016x}\"");
    let if_none = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let started = Instant::now();
    let cached = {
        let mut memory = web.cache.lock().unwrap_or_else(|error| error.into_inner());
        if if_none.split(',').any(|value| value.trim() == tag) {
            memory.hits += 1;
            Some(StatusCode::NOT_MODIFIED.into_response())
        } else {
            let frame = memory
                .frames
                .iter()
                .find(|frame| frame.key == key)
                .map(|frame| frame.bytes.clone());
            if frame.is_some() {
                memory.hits += 1;
            }
            frame.map(|bytes| media("image/png", bytes))
        }
    };
    let rendered = cached.is_none();
    let mut response = if let Some(response) = cached {
        response
    } else {
        let Ok(permit) = web.frame_slots.clone().try_acquire_owned() else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "1")],
                "Preview busy",
            )
                .into_response();
        };
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let image = render::render_with(
                board.as_deref(),
                now,
                pinned,
                (Language::De, Palette::Tricolor),
                options,
            );
            encode(&image)
        })
        .await;
        match result {
            Ok(Ok(raw)) => {
                let bytes = axum::body::Bytes::from(raw);
                let mut memory = web.cache.lock().unwrap_or_else(|error| error.into_inner());
                memory.renders += 1;
                if stamp == memory.stamp && !memory.frames.iter().any(|frame| frame.key == key) {
                    if memory.frames.len() == 8 {
                        memory.frames.pop_front();
                    }
                    memory.frames.push_back(CachedFrame {
                        key,
                        bytes: bytes.clone(),
                    });
                }
                media("image/png", bytes)
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    };
    {
        let mut traffic = web
            .traffic
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if rendered && response.status().is_success() {
            traffic.rendered(started.elapsed().as_secs_f64() * 1000.0);
        }
        let status = response.status();
        traffic.add(now, |counts| {
            counts.frames += u64::from(status.is_success());
            counts.unchanged += u64::from(status == StatusCode::NOT_MODIFIED);
        });
    }
    if response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED {
        response
            .headers_mut()
            .insert(header::ETAG, HeaderValue::from_str(&tag).unwrap());
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
    }
    response
}

async fn dataset(State(web): State<Arc<Web>>) -> Response {
    let data = web.read();
    match data.board.as_deref().filter(|_| clock_ready()) {
        Some(snapshot) => axum::Json(snapshot).into_response(),
        None => (StatusCode::SERVICE_UNAVAILABLE, "No snapshot").into_response(),
    }
}

fn font(bytes: &'static [u8]) -> Response {
    (
        [
            (header::CONTENT_TYPE, "font/ttf"),
            (header::CACHE_CONTROL, "private, max-age=86400"),
        ],
        bytes,
    )
        .into_response()
}

fn listen_address() -> Result<SocketAddr> {
    env::var("WEB_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()
        .context("WEB_LISTEN must be ADDRESS:PORT, for example 0.0.0.0:8080 or [::]:8080")
}

/// `--health`: asks this service's own `/health` endpoint, so the check
/// proves that the server answers, not just that the process exists.
fn self_check() -> Result<()> {
    let mut address = listen_address()?;
    if address.ip().is_unspecified() {
        address.set_ip(match address {
            SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
            SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
        });
    }
    let timeout = Duration::from_secs(5);
    let mut stream = TcpStream::connect_timeout(&address, timeout)
        .with_context(|| format!("cannot connect to {address}"))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut reply = String::new();
    stream.take(4096).read_to_string(&mut reply)?;
    anyhow::ensure!(
        reply.starts_with("HTTP/1.1 200") || reply.starts_with("HTTP/1.0 200"),
        "unexpected answer: {}",
        reply.lines().next().unwrap_or("none")
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    if health::requested() {
        match self_check() {
            Ok(()) => {
                println!(r#"{{"state":"healthy","reason":"ok"}}"#);
                std::process::exit(0)
            }
            Err(error) => {
                eprintln!(
                    r#"{{"state":"unhealthy","reason":{:?}}}"#,
                    format!("{error:#}")
                );
                std::process::exit(1)
            }
        }
    }
    if ding_departures::print_version()? {
        return Ok(());
    }
    let listen = listen_address()?;
    let hosts = Hosts::parse(&env::var("WEB_ALLOWED_HOSTS").unwrap_or_default());
    let smooth = match env::var("WEB_PREVIEW").unwrap_or_default().trim() {
        "" | "panel" => false,
        "smooth" => true,
        other => anyhow::bail!("WEB_PREVIEW must be panel or smooth, not {other:?}"),
    };
    let web = Arc::new(Web {
        path: env::var_os("BOARD_DATASET")
            .map(PathBuf::from)
            .unwrap_or_else(|| storage::DATASET.into()),
        cache: Mutex::default(),
        traffic: Mutex::default(),
        command_token: random_token()?,
        panel_command: env::var_os("EPD_COMMAND")
            .map(PathBuf::from)
            .unwrap_or_else(|| health::PANEL_COMMAND.into()),
        panel_status: env::var_os("EPD_STATUS")
            .map(PathBuf::from)
            .unwrap_or_else(|| health::PANEL_STATUS.into()),
        hosts,
        smooth,
        started_at: Utc::now(),
        started: Instant::now(),
        last_denial: AtomicU64::new(0),
        simulation: Mutex::default(),
        simulation_slot: Arc::new(tokio::sync::Semaphore::new(1)),
        frame_slots: Arc::new(tokio::sync::Semaphore::new(2)),
    });
    let api = Router::new()
        .route("/frame", get(frame))
        .route("/dataset", get(dataset))
        .route("/diagnostics", get(diagnostics::json))
        .route("/panel/simulation", get(simulation::timeline))
        .route("/panel/frame/{generation}/{index}", get(simulation::frame))
        .route("/health", get(|| async { "ok" }))
        .layer(middleware::from_fn(ding_departures::http_api::v1));
    let app = Router::new()
        .nest(ding_departures::API_V1, api)
        .route("/", get(root))
        .route("/frame", get(frame))
        .route("/dataset.json", get(dataset))
        .route("/panel", get(simulation::page))
        .route("/panel/simulation.json", get(simulation::timeline))
        .route("/panel/frame/{generation}/{index}", get(simulation::frame))
        .route(
            "/panel.js",
            get(|| async {
                media(
                    "text/javascript; charset=utf-8",
                    include_str!("../../../assets/panel.js"),
                )
            }),
        )
        .route("/debug", get(diagnostics::page))
        .route("/panel/command", axum::routing::post(diagnostics::command))
        .route("/debug.json", get(diagnostics::json))
        .route(
            "/icons/icon.svg",
            get(|| async {
                media(
                    "image/svg+xml",
                    include_str!("../../../app/static/icons/icon.svg"),
                )
            }),
        )
        .route(
            "/jjm-one-logo.svg",
            get(|| async {
                media(
                    "image/svg+xml",
                    include_str!("../../../assets/jjm-one-logo.svg"),
                )
            }),
        )
        .route(
            "/license.txt",
            get(|| async {
                media(
                    "text/plain; charset=utf-8",
                    concat!(
                        include_str!("../../../LICENSE"),
                        "\n",
                        include_str!("../../../COPYING")
                    ),
                )
            }),
        )
        .route("/health", get(|| async { "ok" }))
        .route(
            "/preview.css",
            get(|| async {
                media(
                    "text/css; charset=utf-8",
                    include_str!("../../../assets/preview.css"),
                )
            }),
        )
        .route(
            "/debug.js",
            get(|| async {
                media(
                    "text/javascript; charset=utf-8",
                    include_str!("../../../assets/debug.js"),
                )
            }),
        )
        .route(
            "/preview.js",
            get(|| async {
                media(
                    "text/javascript; charset=utf-8",
                    include_str!("../../../assets/preview.js"),
                )
            }),
        )
        .route(
            "/fonts/inter-variable.ttf",
            get(|| async { font(include_bytes!("../../../assets/fonts/InterVariable.ttf")) }),
        )
        .layer(middleware::from_fn_with_state(web.clone(), access))
        .with_state(web);
    let socket = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    // The bound address: with port 0 the system picks it.
    eprintln!(
        "Web preview listening on {}",
        socket.local_addr().unwrap_or(listen)
    );
    axum::serve(socket, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_wildcard_accepts_any_host() {
        let hosts = Hosts::parse(" * ");
        for host in ["raspberrypi.local:8080", "192.168.1.20", "[fd00::5]:80", ""] {
            assert!(hosts.permits(host), "{host}");
        }
    }

    #[test]
    fn allowlist_ignores_port_and_case_and_always_allows_loopback() {
        let hosts = Hosts::parse("Board.Local:8080, 192.168.1.20,[fd00::5]");
        for host in [
            "board.local",
            "BOARD.local:9000",
            "192.168.1.20:8080",
            "[fd00::5]:8080",
            "localhost:8080",
            "127.0.0.1:8080",
            "[::1]:8080",
        ] {
            assert!(hosts.permits(host), "{host}");
        }
        for host in [
            "attacker.example",
            "board.local.attacker.example",
            "[fd00::6]",
            "",
        ] {
            assert!(!hosts.permits(host), "{host}");
        }
    }

    #[test]
    fn tokens_are_32_hex_digits_and_differ() {
        let (a, b) = (random_token().unwrap(), random_token().unwrap());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn hostname_strips_ports_and_keeps_ipv6_brackets() {
        assert_eq!(hostname("pi.local:8080"), "pi.local");
        assert_eq!(hostname("pi.local"), "pi.local");
        assert_eq!(hostname("[fd00::5]:80"), "[fd00::5]");
        assert_eq!(hostname("[::1]"), "[::1]");
        assert_eq!(hostname("[broken"), "[broken");
        assert_eq!(hostname(""), "");
    }

    #[test]
    fn frames_encode_as_indexed_or_rgb_png() {
        use ding_departures::{
            config::{Language, Palette},
            render::{HEIGHT, WIDTH},
        };
        let now = Utc::now();
        let fallback = (Language::En, Palette::Tricolor);
        for (smooth, color, bytes_per_row) in [
            (false, png::ColorType::Indexed, WIDTH / 4),
            (true, png::ColorType::Rgb, WIDTH * 3),
        ] {
            let options = Options {
                scale: 1,
                smooth,
                ..Options::default()
            };
            let frame = render::render_with(None, now, None, fallback, options);
            let bytes = encode(&frame).unwrap();
            let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
                .read_info()
                .unwrap();
            assert_eq!(reader.info().color_type, color);
            assert_eq!((reader.info().width, reader.info().height), (800, 480));
            let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut pixels).unwrap();
            assert_eq!(info.line_size, bytes_per_row);
            assert_eq!(pixels.len(), bytes_per_row * HEIGHT);
        }
    }

    #[test]
    fn diagnostics_escape_html() {
        assert_eq!(
            diagnostics::escape(r#"<a href="x">Tom & 'Jerry'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;Tom &amp; &#39;Jerry&#39;&lt;/a&gt;"
        );
    }
}
