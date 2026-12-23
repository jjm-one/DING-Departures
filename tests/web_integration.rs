// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

use std::{
    fs,
    io::{Cursor, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Server {
    process: Child,
    directory: PathBuf,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_dir_all(&self.directory);
    }
}

impl Server {
    fn start() -> Self {
        Self::start_with(&[])
    }

    fn start_with(environment: &[(&str, &str)]) -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "ding-web-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        fs::create_dir(&directory).unwrap();
        let dataset = directory.join("dataset.json");
        let now = chrono::Utc::now();
        let later = (now + chrono::TimeDelta::hours(2)).to_rfc3339();
        let json = serde_json::json!({
            "schema":"ding-station-display.dataset","version":2,"language":"en","palette":"tricolor",
            "rotation_seconds":20,"started_at":now,"updated_at":now,
            "timetable":{"checked_at":null,"next_check_at":null,"fetching":false,
                "error":null,"consecutive_failures":0,"cached_stops":0},
            "requests":{"last_5_minutes":0,"last_hour":0,"failures_last_hour":0,
                "total":0,"failures_total":0},
            "boards":[{
                "id":"de:08421:1350","name":"Äußere Straße <unsafe>","walk_minutes":5,"too_late":"keep",
                "source":"ding","stale_at":later,"timetable_through":null,
                "lines":["2"],"notices":[],
                "departures":[{
                    "line":"2","destination":"Universität Süd","platform":"A","vehicle":"tram",
                    "planned_at":later,"predicted_at":later,"cancelled":false
                }],
                "pull":{"attempted_at":now,"succeeded_at":now,"next_at":null,
                    "elapsed_ms":10,"attempts":1,"successes":1,"consecutive_failures":0,"error":null}
            }]
        });
        fs::write(&dataset, serde_json::to_vec(&json).unwrap()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_web"));
        command
            .env("BOARD_DATASET", dataset)
            .env("WEB_LISTEN", "127.0.0.1:0")
            .env("EPD_STATUS", directory.join("status.json"))
            .env("EPD_COMMAND", directory.join("command.json"))
            .env_remove("WEB_ALLOWED_HOSTS")
            .envs(environment.iter().copied())
            .stdout(Stdio::null());
        let (process, port) = spawn_on_free_port(command);
        let server = Self {
            process,
            directory,
            port,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(Instant::now() < deadline, "preview failed to start");
            thread::sleep(Duration::from_millis(20));
        }
        server
    }

    fn get(&self, path: &str, host: Option<&str>, headers: &str) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let default = format!("127.0.0.1:{}", self.port);
        let host = host.unwrap_or(&default);
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{headers}\r\n"
        )
        .unwrap();
        let mut result = Vec::new();
        stream.read_to_end(&mut result).unwrap();
        let header_end = result
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .unwrap();
        (
            String::from_utf8(result[..header_end].to_vec()).unwrap(),
            result[header_end + 4..].to_vec(),
        )
    }
}

#[test]
fn browser_board_preserves_fixed_layout_and_security_headers() {
    let server = Server::start();
    let (headers, page) = server.get("/", None, "");
    let html = String::from_utf8(page).unwrap();
    assert!(headers.starts_with("HTTP/1.1 200"));
    assert!(headers.contains("content-security-policy:"));
    assert!(headers.contains("frame-ancestors 'none'"));
    assert!(html.contains("width=\"800\" height=\"480\""));
    assert!(!html.contains("<a href=\"/frame"));
    assert!(html.contains("Departure board"));
}

#[test]
fn the_private_pages_serve_branding_and_local_credits() {
    let server = Server::start();
    let credit = ding_departures::copyright_credit(chrono::Utc::now());
    for path in ["/", "/panel", "/debug"] {
        let (headers, page) = server.get(path, None, "");
        assert!(headers.starts_with("HTTP/1.1 200"), "{headers}");
        let page = String::from_utf8(page).unwrap();
        for expected in [
            "DING Departures",
            "/icons/icon.svg",
            "https://github.com/jjm-one/Ding-Departures",
            &credit,
            r#"href="https://jjm.one/"><img src="/jjm-one-logo.svg""#,
            "/jjm-one-logo.svg",
            "/license.txt",
        ] {
            assert!(page.contains(expected), "{path}: missing {expected}");
        }
    }
    for (path, mime) in [
        ("/icons/icon.svg", "image/svg+xml"),
        ("/jjm-one-logo.svg", "image/svg+xml"),
        ("/license.txt", "text/plain"),
    ] {
        let (headers, body) = server.get(path, None, "");
        assert!(headers.starts_with("HTTP/1.1 200"), "{headers}");
        assert!(headers.contains(mime), "{headers}");
        assert!(!body.is_empty());
    }
}

#[test]
fn debug_and_dataset_handle_unicode_and_escape_names() {
    let server = Server::start();
    let (_, page) = server.get("/debug", None, "");
    let page = String::from_utf8(page).unwrap();
    assert!(page.contains("Äußere Straße &lt;unsafe&gt;"));
    assert!(!page.contains("<unsafe>"));
    let (_, body) = server.get("/dataset.json", None, "");
    let report: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        report["boards"][0]["departures"][0]["destination"],
        "Universität Süd"
    );
    let (_, body) = server.get("/debug.json", None, "");
    let report: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(report["collector"]["stations"][0]["pull"]["successes"], 1);
}

#[test]
fn the_v1_board_api_marks_json_binary_and_conditional_responses() {
    let server = Server::start();
    let (headers, body) = server.get("/api/v1/dataset", None, "");
    assert!(headers.contains("x-api-version: 1"), "{headers}");
    let snapshot: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(snapshot["version"], 2);

    let (headers, body) = server.get("/api/v1/diagnostics", None, "");
    assert!(headers.contains("x-api-version: 1"), "{headers}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["api_version"],
        1
    );

    let (first, _) = server.get("/api/v1/frame", None, "");
    let etag = first
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .unwrap();
    // A turn boundary may change the frame between requests.
    let mut validator = etag.to_owned();
    let mut revalidated = false;
    for _ in 0..4 {
        let (headers, body) = server.get(
            "/api/v1/frame",
            None,
            &format!("If-None-Match: {validator}\r\n"),
        );
        assert!(headers.contains("x-api-version: 1"), "{headers}");
        if headers.starts_with("HTTP/1.1 304") {
            assert!(body.is_empty());
            revalidated = true;
            break;
        }
        let next = headers
            .lines()
            .find_map(|line| line.strip_prefix("etag: "))
            .unwrap();
        assert_ne!(validator, next);
        validator = next.to_owned();
    }

    assert!(revalidated, "expected a conditional frame response");

    let (headers, _) = server.get("/api/v1/panel/frame/999/0", None, "");
    assert!(headers.starts_with("HTTP/1.1 404"), "{headers}");
    assert!(headers.contains("x-api-version: 1"), "{headers}");
    let (headers, _) = server.get("/api/v2/dataset", None, "");
    assert!(headers.starts_with("HTTP/1.1 404"), "{headers}");
    assert!(!headers.contains("x-api-version"), "{headers}");
}

#[test]
fn frame_palette_and_scaling_match_hardware_contract() {
    let server = Server::start();
    let (headers, bytes) = server.get("/frame?stop=de%3A08421%3A1350", None, "");
    assert!(headers.starts_with("HTTP/1.1 200"));
    assert!(headers.contains("content-type: image/png"));
    let reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
    assert_eq!((reader.info().width, reader.info().height), (800, 480));
    assert_eq!(reader.info().bit_depth, png::BitDepth::Two);
    assert_eq!(
        reader.info().palette.as_deref(),
        Some(&[255, 255, 255, 0, 0, 0, 255, 0, 0][..])
    );
    let (headers2x, bytes2x) = server.get("/frame?scale=2", None, "");
    assert!(headers2x.starts_with("HTTP/1.1 200"));
    let reader2x = png::Decoder::new(Cursor::new(bytes2x)).read_info().unwrap();
    assert_eq!((reader2x.info().width, reader2x.info().height), (1600, 960));
    let (_, clamped) = server.get("/frame?scale=50", None, "");
    let clamped = png::Decoder::new(Cursor::new(clamped)).read_info().unwrap();
    assert_eq!(clamped.info().width, 2400);
}

#[test]
fn the_default_host_policy_is_loopback_only() {
    let server = Server::start_with(&[("WEB_ALLOWED_HOSTS", "")]);
    for host in ["localhost:8080", "127.0.0.1:8080", "[::1]:8080"] {
        let (headers, _) = server.get("/", Some(host), "");
        assert!(headers.starts_with("HTTP/1.1 200"), "{host}: {headers}");
    }
    for host in [
        "raspberrypi.local:8080",
        "192.168.1.20:8080",
        "[fd00::20]:8080",
    ] {
        let (headers, _) = server.get("/", Some(host), "");
        assert!(headers.starts_with("HTTP/1.1 403"), "{host}: {headers}");
    }
}

#[test]
fn allowlist_blocks_foreign_hosts_on_every_endpoint() {
    let server = Server::start_with(&[("WEB_ALLOWED_HOSTS", "board.local")]);
    for path in [
        "/",
        "/frame",
        "/debug",
        "/debug.json",
        "/dataset.json",
        "/preview.js",
        "/panel",
        "/panel.js",
        "/panel/simulation.json",
        "/fonts/inter-variable.ttf",
    ] {
        let (headers, _) = server.get(
            path,
            Some("public.example"),
            "X-Forwarded-For: 127.0.0.1\r\n",
        );
        assert!(headers.starts_with("HTTP/1.1 403"), "{path}: {headers}");
        assert!(headers.contains("content-security-policy:"), "{path}");
    }
    for host in ["board.local:8080", "localhost:8080"] {
        let (headers, _) = server.get("/", Some(host), "");
        assert!(headers.starts_with("HTTP/1.1 200"), "{host}: {headers}");
    }
}

#[test]
fn unknown_per_stop_frame_is_a_404() {
    let server = Server::start();
    let (headers, _) = server.get("/frame?stop=de%3A0000%3A0000", None, "");
    assert!(headers.starts_with("HTTP/1.1 404"));
}

#[test]
fn smooth_preview_serves_anti_aliased_rgb() {
    let server = Server::start_with(&[("WEB_PREVIEW", "smooth")]);
    let (headers, bytes) = server.get("/frame?scale=2", None, "");
    assert!(headers.starts_with("HTTP/1.1 200"));
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
    assert_eq!(reader.info().color_type, png::ColorType::Rgb);
    assert_eq!((reader.info().width, reader.info().height), (1600, 960));
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    // Anti-aliasing produces grey levels besides pure white, black and red.
    let grey = pixels
        .chunks(3)
        .any(|p| p[0] == p[1] && p[1] == p[2] && p[0] > 40 && p[0] < 215);
    assert!(grey, "no grey edge pixels");
}

#[test]
fn invalid_settings_stop_the_server_with_a_clear_message() {
    for (name, value, message) in [
        (
            "WEB_PREVIEW",
            "crisp",
            "WEB_PREVIEW must be panel or smooth",
        ),
        ("WEB_LISTEN", "8080", "WEB_LISTEN must be ADDRESS:PORT"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_web"))
            .env("WEB_LISTEN", "127.0.0.1:0")
            .env(name, value)
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{name}={value} was accepted");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{name}: {stderr}");
    }
}

fn health_check(port: u16) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_web"))
        .arg("--health")
        .env("WEB_LISTEN", format!("0.0.0.0:{port}"))
        .output()
        .unwrap()
}

#[test]
fn health_endpoint_and_self_check() {
    let server = Server::start();
    let (headers, body) = server.get("/health", None, "");
    assert!(headers.starts_with("HTTP/1.1 200"));
    assert_eq!(body, b"ok");
    // The check connects to loopback even when listening on 0.0.0.0.
    let passing = health_check(server.port);
    assert!(passing.status.success(), "{passing:?}");
    drop(server);
    let free = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let failing = health_check(free);
    assert!(!failing.status.success());
    assert!(String::from_utf8_lossy(&failing.stderr).contains("unhealthy"));
}

#[test]
fn diagnostics_report_services_requests_and_server_load() {
    let server = Server::start_with(&[("WEB_ALLOWED_HOSTS", "board.local")]);
    for _ in 0..3 {
        server.get("/", None, "");
    }
    server.get("/frame", None, "");
    server.get("/", Some("evil.example"), "");
    let (_, body) = server.get("/debug.json", None, "");
    let report: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(report["services"]["collector"]["state"], "healthy");
    assert_eq!(report["services"]["web"]["state"], "healthy");
    assert_eq!(report["services"]["panel"]["state"], "inactive");
    assert_eq!(report["services"]["panel"]["reason"], "no_status");
    let since_start = &report["requests"]["since_start"];
    assert!(since_start["requests"].as_u64().unwrap() >= 6);
    assert_eq!(since_start["pages"], 3);
    assert_eq!(since_start["frames"], 1);
    assert_eq!(since_start["denied"], 1);
    assert_eq!(report["requests"]["rendering"]["count"], 1);
    assert!(report["system"]["cpus"].as_u64().unwrap() >= 1);
    assert!(report["system"]["disk_free_bytes"].as_u64().is_some());
    assert_eq!(report["collector"]["requests"]["total"], 0);
}

#[test]
fn diagnostics_show_the_panel_service_once_it_reports() {
    let server = Server::start();
    let now = chrono::Utc::now();
    let status = serde_json::json!({
        "schema": "ding-station-display.panel", "version": 1,
        "started_at": now - chrono::TimeDelta::hours(3), "heartbeat_at": now,
        "mode": "full", "panel": "waveshare-7.5-b-v2", "palette": "tricolor",
        "interval_seconds": 180, "full_refreshes": 12, "partial_refreshes": 0, "unchanged": 40,
        "last_refresh_at": now, "last_refresh_ms": 16_200,
        "last_station": "Ulm Ehinger Tor", "last_error": null
    });
    fs::write(server.directory.join("status.json"), status.to_string()).unwrap();
    let (_, body) = server.get("/debug.json", None, "");
    let report: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(report["services"]["panel"]["state"], "healthy");
    assert_eq!(report["panel"]["full_refreshes"], 12);
    let (_, page) = server.get("/debug", None, "");
    let page = String::from_utf8(page).unwrap();
    for expected in [
        "status status-healthy",
        "E-paper display",
        "12 / 0",
        "16.2 s",
        "Ulm Ehinger Tor",
        "Server",
        "Load 1 / 5 / 15 min",
    ] {
        assert!(page.contains(expected), "missing {expected:?}");
    }
}

#[test]
fn diagnostics_buttons_leave_requests_for_the_panel() {
    let server = Server::start();
    let post = |headers: &str, body: &str| {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        write!(
            stream,
            "POST /panel/command HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            server.port,
            body.len()
        )
        .unwrap();
        let mut result = String::new();
        stream.read_to_string(&mut result).unwrap();
        result
    };
    // The form's token comes from the page.
    let token = |page: &str| {
        page.split("name=\"token\" value=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .map(str::to_owned)
    };
    // Without the panel service there are no buttons and nobody to ask.
    let (_, page) = server.get("/debug", None, "");
    assert!(token(&String::from_utf8(page).unwrap()).is_none());
    assert!(post("", "token=x&action=full").starts_with("HTTP/1.1 403"));
    let now = chrono::Utc::now();
    let status = serde_json::json!({
        "schema": "ding-station-display.panel", "version": 1,
        "started_at": now, "heartbeat_at": now, "mode": "partial",
        "panel": "waveshare-7.5-b-v2", "palette": "tricolor", "interval_seconds": 60,
        "full_refreshes": 1, "partial_refreshes": 3, "unchanged": 0,
        "last_refresh_at": now, "last_refresh_ms": 1_600, "last_station": "Ulm Ehinger Tor",
        "last_error": null, "supports_partial": true, "last_busy_ms": 3,
        "next_refresh_at": now + chrono::TimeDelta::seconds(40), "partial_mode": "previous",
        "events": [{"at": now, "kind": "partial", "ms": 1_600, "busy_ms": 3, "windows": 2,
            "pixels": 9_600, "manual": false, "station": "Ulm Ehinger Tor", "error": null,
            "cycle": "shared", "windows_busy_ms": [1, 2]}]
    });
    fs::write(server.directory.join("status.json"), status.to_string()).unwrap();
    let command = server.directory.join("command.json");
    let (_, page) = server.get("/debug", None, "");
    let token = token(&String::from_utf8(page).unwrap()).unwrap();
    let form = |action: &str| format!("token={token}&action={action}");
    // Another site may not ask, nor anyone without the page's token; nor
    // may an unknown action.
    assert!(post("Sec-Fetch-Site: cross-site\r\n", &form("full")).starts_with("HTTP/1.1 403"));
    assert!(post("Origin: http://evil.example\r\n", &form("full")).starts_with("HTTP/1.1 403"));
    assert!(post("", "token=guess&action=full").starts_with("HTTP/1.1 403"));
    assert!(post("", &form("explode")).starts_with("HTTP/1.1 400"));
    assert!(!command.exists());
    // Plain HTTP on the LAN: no Sec-Fetch-Site, and `Origin: null` with
    // the site's referrer policy.
    let answer = post(
        "Origin: null\r\n",
        &format!("{}&mode=white&cycle=shared", form("partial-card")),
    );
    assert!(answer.starts_with("HTTP/1.1 303"), "{answer}");
    assert!(answer.contains("/debug?sent=partial-card"), "{answer}");
    assert!(answer.contains("mode=white"), "{answer}");
    let request: serde_json::Value = serde_json::from_slice(&fs::read(&command).unwrap()).unwrap();
    assert_eq!(request["action"], "partial-card");
    assert_eq!(request["mode"], "white");
    assert_eq!(request["cycle"], "shared");
    // Percent-encoding is decoded like a browser form would send it.
    let answer = post("", &format!("token={token}&action=%66%75%6c%6c"));
    assert!(answer.starts_with("HTTP/1.1 303"), "{answer}");
    assert!(answer.contains("/debug?sent=full"), "{answer}");
    let origin = format!(
        "Origin: http://127.0.0.1:{}\r\nSec-Fetch-Site: same-origin\r\n",
        server.port
    );
    assert!(post(&origin, &form("fast")).starts_with("HTTP/1.1 303"));
    // The page confirms, offers the buttons and flags a refresh without
    // BUSY.
    let at = chrono::Utc::now().timestamp();
    let (_, page) = server.get(&format!("/debug?sent=fast&at={at}"), None, "");
    let page = String::from_utf8(page).unwrap();
    for expected in [
        "action=\"/panel/command\"",
        "value=\"partial-test\"",
        "Recent panel activity",
        "probably had no effect",
        "Requested: fast full",
        "value=\"partial-card\"",
        "value=\"partial-replay\"",
        "value=\"clear\"",
        "name=\"mode\"",
        "name=\"cycle\"",
        "3 ms (1 / 2)",
        "partial · shared",
        "Planned refreshes",
        "class=\"countdown\"",
        "/debug.js",
    ] {
        assert!(page.contains(expected), "missing {expected:?}");
    }
}

#[test]
fn panel_simulation_plays_the_planned_refreshes() {
    let server = Server::start();
    let (headers, page) = server.get("/panel", None, "");
    assert!(headers.starts_with("HTTP/1.1 200"), "{headers}");
    let html = String::from_utf8(page).unwrap();
    assert!(html.contains("aria-current=\"page\""));
    assert!(html.contains("src=\"/panel.js\""));
    let (headers, body) = server.get("/panel/simulation.json", None, "");
    assert!(headers.starts_with("HTTP/1.1 200"), "{headers}");
    let simulation: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(simulation["panel"], "waveshare-7.5-b-v2");
    let events = simulation["events"].as_array().unwrap();
    // The panel service starts with the thorough full refresh.
    assert_eq!(events[0]["kind"], "full");
    let generation = simulation["generation"].as_u64().unwrap();
    // Frames decode to the panel's size.
    let (headers, runs) = server.get(&format!("/panel/frame/{generation}/0"), None, "");
    assert!(headers.starts_with("HTTP/1.1 200"), "{headers}");
    let pixels: usize = runs
        .chunks(3)
        .map(|run| usize::from(u16::from_le_bytes([run[1], run[2]])))
        .sum();
    assert_eq!(pixels, 800 * 480);
    let (headers, _) = server.get("/panel/frame/999/0", None, "");
    assert!(headers.starts_with("HTTP/1.1 404"), "{headers}");
    // Other panels can be simulated; unknown ones are refused.
    let (_, body) = server.get("/panel/simulation.json?panel=waveshare-7.5-b-v1", None, "");
    let small: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(small["width"], 640);
    assert!(
        small["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["kind"] == "full")
    );
    let (headers, previous) = server.get(&format!("/panel/frame/{generation}/0"), None, "");
    assert!(headers.starts_with("HTTP/1.1 200"), "{headers}");
    assert_eq!(previous, runs);
    let (headers, _) = server.get("/panel/simulation.json?panel=nope", None, "");
    assert!(headers.starts_with("HTTP/1.1 400"), "{headers}");
}

/// Starts `command` on port 0 and reads the port it bound from its log
/// line `… listening on ADDRESS:PORT …`, so parallel tests never share a
/// port. The rest of the log is drained in the background.
fn spawn_on_free_port(mut command: Command) -> (Child, u16) {
    let mut child = command
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        use std::io::BufRead;
        let mut sender = Some(sender);
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            if let Some(port) = line
                .split_once("listening on ")
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .and_then(|address| address.rsplit_once(':'))
                .and_then(|(_, port)| port.parse::<u16>().ok())
                && let Some(sender) = sender.take()
            {
                let _ = sender.send(port);
            }
        }
    });
    match receiver.recv_timeout(Duration::from_secs(10)) {
        Ok(port) => (child, port),
        Err(_) => {
            let _ = child.kill();
            panic!("server did not report its address");
        }
    }
}
