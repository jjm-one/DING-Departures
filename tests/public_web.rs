// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The public web server against a local stand-in for DING.

use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

/// A stand-in for DING: answers the departure monitor and the stop finder,
/// and throttles the stop `de:0:429`.
struct Ding {
    port: u16,
    departures: Arc<AtomicUsize>,
    searches: Arc<AtomicUsize>,
}

impl Ding {
    fn start() -> Self {
        Self::start_as(false)
    }

    /// A stand-in whose departure monitor and stop finder always fail.
    fn broken() -> Self {
        Self::start_as(true)
    }

    fn start_as(broken: bool) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let departures = Arc::new(AtomicUsize::new(0));
        let searches = Arc::new(AtomicUsize::new(0));
        let (d, s) = (departures.clone(), searches.clone());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (d, s) = (d.clone(), s.clone());
                thread::spawn(move || answer(stream, &d, &s, broken));
            }
        });
        Self {
            port,
            departures,
            searches,
        }
    }
}

fn answer(mut stream: TcpStream, departures: &AtomicUsize, searches: &AtomicUsize, broken: bool) {
    let mut request = Vec::new();
    let mut buffer = [0; 4096];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    }
    let line = String::from_utf8_lossy(&request)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    if line.contains("/gtfs.zip") {
        // NVBW's archive: unchanged once the relay has it.
        if String::from_utf8_lossy(&request).contains("If-None-Match: \"v1\"")
            || String::from_utf8_lossy(&request).contains("if-none-match: \"v1\"")
        {
            let _ = write!(
                stream,
                "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n"
            );
            return;
        }
        let archive = gtfs_archive();
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            archive.len()
        );
        let _ = stream.write_all(&archive);
        return;
    }
    let (status, extra, body) = if broken && line.contains("/XML_") {
        if line.contains("/XML_DM_REQUEST") {
            departures.fetch_add(1, Ordering::SeqCst);
        }
        ("503 Service Unavailable", "", "{}".to_owned())
    } else if line.contains("/XML_DM_REQUEST") {
        departures.fetch_add(1, Ordering::SeqCst);
        if line.contains("1351") {
            thread::sleep(Duration::from_millis(300));
        }
        if line.contains("de%3A0%3A429") || line.contains("de:0:429") {
            (
                "429 Too Many Requests",
                "Retry-After: 30\r\n",
                "{}".to_owned(),
            )
        } else {
            let rows: Vec<String> = (0..40)
                .map(|n| format!(
                    r#"{{"departureTimePlanned":"2030-01-01T11:{:02}:00Z","transportation":{{"number":"{n}","destination":{{"name":"Kuhberg Schulzentrum"}},"product":{{"class":4}}}}}}"#,
                    n % 60
                ))
                .collect();
            (
                "200 OK",
                "",
                format!(
                    r#"{{"locations":[{{"id":"de:08421:1350","name":"Ulm, Ehinger Tor"}}],"stopEvents":[{}]}}"#,
                    rows.join(",")
                ),
            )
        }
    } else if line.contains("/stop/passage/Departures") {
        departures.fetch_add(1, Ordering::SeqCst);
        (
            "200 OK",
            "",
            r#"{"StopPassage":{"State":"ok","DepartureData":[{"StopPointCode":"de:08421:1350:1:C","PlatformName":"C","RouteName":"2","DepartureTimeScheduled":"2030-01-01T12:02:00+01:00","DepartureTimeActual":"2030-01-01T12:01:30+01:00"}]}}"#.to_owned(),
        )
    } else if line.contains("/vehicle/attributes/BaseData") {
        (
            "200 OK",
            "",
            r#"{"VehicleAttributes":{"VehicleData":[{"VehicleNumber":301,"VehicleCategory":5,"ModelData":{"Model":"eCitaro"}},{"VehicleNumber":101,"VehicleCategory":5,"ModelData":{"Model":"O530G Hybrid"}},{"VehicleNumber":909,"VehicleCategory":5,"ModelData":{"Model":"Daily 70C"}}]}}"#.to_owned(),
        )
    } else if line.contains("/stop/attributes/BaseData") {
        (
            "200 OK",
            "",
            r#"{"StopAttributes":{"StopData":[{"StopNumber":1350,"StopPoints":[{"StopPointCode":"de:08421:1350:1:C"}]},{"StopNumber":5011,"StopPoints":[{"StopPointCode":"de:09775:11011:1:1"}]}]}}"#.to_owned(),
        )
    } else if line.contains("/XML_STOPFINDER_REQUEST") {
        searches.fetch_add(1, Ordering::SeqCst);
        (
            "200 OK",
            "",
            r#"{"locations":[{"id":"de:08421:1202","isGlobalId":true,"type":"stop","name":"Ulm, Multscherschule","disassembledName":"Multscherschule","parent":{"name":"Ulm"}}]}"#.to_owned(),
        )
    } else {
        ("404 Not Found", "", "{}".to_owned())
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
        body.len()
    );
}

/// A tiny GTFS archive: two departures a day at Ehinger Tor, every day.
fn gtfs_archive() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, content) in [
        (
            "stops.txt",
            "stop_id,stop_name,parent_station,platform_code\n\
             de:08421:1350,Ulm Ehinger Tor,,\n\
             de:08421:1350:1:A,Ulm Ehinger Tor Bstg A,de:08421:1350,A\n",
        ),
        (
            "routes.txt",
            "route_id,route_short_name,route_long_name,route_type\nr2,2,,0\n",
        ),
        (
            "trips.txt",
            "route_id,service_id,trip_id,trip_headsign\nr2,daily,t1,Kuhberg\nr2,daily,t2,Kuhberg\nr2,old,t3,Kuhberg\n",
        ),
        (
            "stop_times.txt",
            "trip_id,stop_id,departure_time\nt1,de:08421:1350:1:A,08:00:00\nt2,de:08421:1350:1:A,20:00:00\nt3,de:08421:1350:1:A,09:00:00\n",
        ),
        (
            "calendar.txt",
            "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n\
             daily,1,1,1,1,1,1,1,20200101,20991231\n\
             old,1,1,1,1,1,1,1,20100101,20101231\n",
        ),
    ] {
        writer.start_file(name, options).unwrap();
        writer.write_all(content.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

struct Server {
    child: Child,
    port: u16,
    root: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Server {
    fn start(ding: &Ding) -> Self {
        Self::start_with(ding, None)
    }

    /// With `fallback` as the fallback EFA server; without one, no fallback.
    fn start_with(ding: &Ding, fallback: Option<&Ding>) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "ding-public-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(root.join("icons")).unwrap();
        fs::write(
            root.join("index.html"),
            "<!doctype html><title>App</title>".repeat(20),
        )
        .unwrap();
        fs::write(root.join("app.js"), "export default 1;\n".repeat(50)).unwrap();
        fs::write(root.join("app_bg.wasm"), [0u8, 97, 115, 109, 1, 0, 0, 0]).unwrap();
        fs::write(root.join("icons/icon-192.png"), [137u8, 80, 78, 71]).unwrap();
        fs::write(root.join("notes.unknown"), "skipped").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_public-web"));
        command
            .env("PUBLIC_WEB_LISTEN", "127.0.0.1:0")
            .env("PUBLIC_WEB_ROOT", &root)
            .env(
                "PUBLIC_WEB_DING_BASE",
                format!("http://127.0.0.1:{}/ding3", ding.port),
            )
            .env(
                "PUBLIC_WEB_SWU_BASE",
                format!("http://127.0.0.1:{}/mobility/v1", ding.port),
            )
            .env(
                "PUBLIC_WEB_FALLBACK_BASE",
                fallback.map_or("off".to_owned(), |fallback| {
                    format!("http://127.0.0.1:{}/efa", fallback.port)
                }),
            )
            .env("PUBLIC_WEB_DATA", root.join("data"))
            .env(
                "PUBLIC_WEB_TIMETABLE",
                format!("http://127.0.0.1:{}/gtfs.zip", ding.port),
            );
        let (child, port) = spawn_on_free_port(command);
        let server = Self { child, port, root };
        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return server;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("public-web did not start");
    }

    fn get(&self, path: &str, headers: &str) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{headers}\r\n"
        )
        .unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        let end = reply
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap();
        let head = String::from_utf8_lossy(&reply[..end]).to_lowercase();
        (head, reply[end + 4..].to_vec())
    }
}

#[test]
fn serves_the_app_with_a_strict_policy_and_validators() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    let (head, body) = server.get("/", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains(
        "content-security-policy: default-src 'none'; script-src 'self' 'wasm-unsafe-eval'"
    ));
    assert!(head.contains("x-content-type-options: nosniff"));
    assert!(String::from_utf8_lossy(&body).contains("<title>App</title>"));
    let tag = head
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .unwrap()
        .to_owned();
    let (head, _) = server.get("/", &format!("If-None-Match: {tag}\r\n"));
    assert!(head.starts_with("http/1.1 304"), "{head}");
    let (head, body) = server.get("/app.js", "Accept-Encoding: gzip\r\n");
    assert!(head.contains("content-encoding: gzip") && body.starts_with(&[0x1f, 0x8b]));
    let (head, _) = server.get("/app_bg.wasm", "");
    assert!(head.contains("content-type: application/wasm"), "{head}");
    assert!(
        server
            .get("/icons/icon-192.png", "")
            .0
            .contains("image/png")
    );
    assert!(
        server
            .get("/notes.unknown", "")
            .0
            .starts_with("http/1.1 404")
    );
    assert!(
        server
            .get("/../Cargo.toml", "")
            .0
            .starts_with("http/1.1 404")
    );
    assert!(server.get("/health", "").0.starts_with("http/1.1 200"));
}

#[test]
fn the_v1_api_marks_success_error_and_health_responses() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    for (path, status) in [
        ("/api/v1/departures?stop=de%3A08421%3A1350", "200"),
        ("/api/v1/stops?q=x", "400"),
        ("/api/v1/health", "200"),
        ("/api/v2/status", "404"),
    ] {
        let (headers, _) = server.get(path, "");
        assert!(
            headers.starts_with(&format!("http/1.1 {status}")),
            "{headers}"
        );
        assert_eq!(
            headers.contains("x-api-version: 1"),
            path.starts_with("/api/v1/")
        );
    }
    let (_, body) = server.get("/api/v1/status", "");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["api_version"],
        1
    );
}

#[test]
fn departures_are_relayed_and_shared_between_viewers() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    let (head, body) = server.get("/api/departures?stop=de%3A08421%3A1350", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("x-fetched-at: "));
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["stopEvents"].as_array().unwrap().len(), 40);
    // A second viewer gets the same answer without asking DING again,
    // compressed if the browser accepts it.
    let (head, body) = server.get(
        "/api/departures?stop=de%3A08421%3A1350",
        "Accept-Encoding: gzip\r\n",
    );
    assert!(head.contains("content-encoding: gzip"), "{head}");
    assert!(body.starts_with(&[0x1f, 0x8b]));
    assert_eq!(ding.departures.load(Ordering::SeqCst), 1);
    for bad in [
        "",
        "?stop=",
        "?stop=..%2F..%2Fetc",
        "?stop=de%3A1%26limit%3D9999",
    ] {
        let (head, _) = server.get(&format!("/api/departures{bad}"), "");
        assert!(head.starts_with("http/1.1 400"), "{bad}: {head}");
    }
    assert_eq!(ding.departures.load(Ordering::SeqCst), 1);
}

#[test]
fn concurrent_departures_share_the_same_upstream_request() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    let barrier = std::sync::Barrier::new(4);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                barrier.wait();
                let (head, _) = server.get("/api/departures?stop=de%3A08421%3A1351", "");
                assert!(head.starts_with("http/1.1 200"), "{head}");
            });
        }
    });
    assert_eq!(ding.departures.load(Ordering::SeqCst), 1);
}

#[test]
fn stop_search_is_relayed_cached_and_bounded() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    let (head, body) = server.get("/api/stops?q=Multscher", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    let stops = ding_departures::feed::parse_stops(&serde_json::from_slice(&body).unwrap());
    assert_eq!(stops[0].id, "de:08421:1202");
    let (head, _) = server.get("/api/stops?q=%20multscher%20", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert_eq!(ding.searches.load(Ordering::SeqCst), 1);
    for bad in ["", "?q=a", &format!("?q={}", "x".repeat(61)), "?q=ab%00c"] {
        let (head, _) = server.get(&format!("/api/stops{bad}"), "");
        assert!(head.starts_with("http/1.1 400"), "{bad}: {head}");
    }
}

#[test]
fn dings_retry_after_is_respected() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    let (head, body) = server.get("/api/departures?stop=de%3A0%3A429", "");
    assert!(head.starts_with("http/1.1 503"), "{head}");
    assert!(head.contains("retry-after: "));
    assert!(String::from_utf8_lossy(&body).contains("HTTP 429"));
    // While DING asked to wait, nobody asks it.
    let (head, _) = server.get("/api/departures?stop=de%3A08421%3A1350", "");
    assert!(head.starts_with("http/1.1 503"), "{head}");
    assert_eq!(ding.departures.load(Ordering::SeqCst), 1);
    let (_, body) = server.get("/api/status", "");
    let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status["counters"]["upstream_failures"], 1);
    assert!(status["upstream_backoff_seconds"].as_u64().unwrap() > 20);
}

#[test]
fn clients_are_limited() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    let mut limited = 0;
    for _ in 0..40 {
        let (head, _) = server.get("/api/status", "");
        if head.starts_with("http/1.1 429") {
            assert!(head.contains("retry-after: "));
            limited += 1;
        }
    }
    assert!(limited >= 5, "{limited}");
    // Static files are not limited.
    assert!(server.get("/", "").0.starts_with("http/1.1 200"));
}

#[test]
fn a_stop_is_asked_for_at_most_once_a_minute_in_any_language() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    let (head, _) = server.get("/api/departures?stop=de%3A08421%3A1352&lang=de", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("x-refresh-after: "), "{head}");
    assert!(!head.contains("x-stale"), "{head}");
    // The other language within the minute gets the cached answer, marked
    // stale, with the wait until DING may be asked again.
    let (head, body) = server.get("/api/departures?stop=de%3A08421%3A1352&lang=en", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("x-stale: 1"), "{head}");
    assert!(head.contains("x-refresh-after: "), "{head}");
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["stopEvents"].is_array());
    assert_eq!(ding.departures.load(Ordering::SeqCst), 1);
    let (_, body) = server.get("/api/status", "");
    let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status["counters"]["throttled"], 1);
}

#[test]
fn swu_times_are_relayed_per_stop_and_cached() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    // The stop list loads in the background.
    thread::sleep(Duration::from_millis(500));
    let (head, body) = server.get("/api/v1/swu?stop=de%3A08421%3A1350", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("x-refresh-after: "), "{head}");
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["StopPassage"]["DepartureData"][0]["RouteName"], "2");
    // Cached: the second request does not reach SWU.
    let (head, _) = server.get("/api/v1/swu?stop=de%3A08421%3A1350", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert_eq!(ding.departures.load(Ordering::SeqCst), 1);
    // Stops outside Ulm and Neu-Ulm: 404, without asking SWU.
    let (head, _) = server.get("/api/v1/swu?stop=de%3A08425%3A1350", "");
    assert!(head.starts_with("http/1.1 404"), "{head}");
    assert_eq!(ding.departures.load(Ordering::SeqCst), 1);
    // An Ulm stop missing from SWU's list is still tried by its number.
    let (head, _) = server.get("/api/v1/swu?stop=de%3A08421%3A9999", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert_eq!(ding.departures.load(Ordering::SeqCst), 2);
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

#[test]
fn distinct_clients_are_counted_and_logged_without_their_ids() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    let a = "0123456789abcdef0123456789abcdef";
    let b = "fedcba9876543210fedcba9876543210";
    for client in [a, a, b] {
        let (head, _) = server.get(
            "/api/v1/stops?q=Ehinger",
            &format!("X-Client-Id: {client}\r\n"),
        );
        assert!(head.starts_with("http/1.1 200"), "{head}");
    }
    let (head, _) = server.get("/api/v1/stops?q=Ehinger", "");
    assert!(head.contains("x-cache: hit"), "{head}");
    let (_, body) = server.get("/api/v1/status", "");
    let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let distinct = &status["usage"]["distinct_clients"];
    assert_eq!(distinct["hour"], 2);
    assert_eq!(distinct["month"], 2);
    assert_eq!(status["counters"]["ding_requests"], 1);
    let text = String::from_utf8_lossy(&body);
    assert!(!text.contains(a) && !text.contains(b));
    let log = fs::read_to_string(server.root.join("data/access.log")).unwrap();
    // Four searches and the status request.
    assert_eq!(log.lines().count(), 5, "{log}");
    assert!(log.contains(" 200 /api/v1/stops?q=Ehinger "), "{log}");
    assert!(
        log.lines().nth(3).unwrap().ends_with("cache=hit client=-"),
        "{log}"
    );
    assert!(!log.contains(a) && !log.contains(b));
}

#[test]
fn stop_timetables_come_from_the_archive_for_offline_boards() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    let path = "/api/v1/timetable?stop=de:08421:1350";
    // The archive is downloaded at start.
    let mut answer = server.get(path, "");
    for _ in 0..100 {
        if answer.0.starts_with("http/1.1 200") {
            break;
        }
        assert!(answer.0.starts_with("http/1.1 503"), "{}", answer.0);
        thread::sleep(Duration::from_millis(50));
        answer = server.get(path, "");
    }
    let (head, body) = answer;
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("x-cache: fetched"));
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["stop"], "de:08421:1350");
    assert_eq!(json["schedule"]["name"], "Ulm Ehinger Tor");
    // Only services running in the two weeks are sent.
    let calls = json["schedule"]["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call["service"] == "daily"));
    assert_eq!(json["schedule"]["ends"], json["to"]);
    // Read once, then served from memory; unknown stops are a 404.
    assert!(server.get(path, "").0.contains("x-cache: hit"));
    assert!(
        server
            .get("/api/v1/timetable?stop=de:08421:9999", "")
            .0
            .starts_with("http/1.1 404")
    );
    assert!(
        server
            .get("/api/v1/timetable?stop=nope", "")
            .0
            .starts_with("http/1.1 400")
    );
    let (_, status) = server.get("/api/v1/status", "");
    let status: serde_json::Value = serde_json::from_slice(&status).unwrap();
    assert_eq!(status["timetable"]["available"], true);
    assert_eq!(status["timetable"]["reads"], 2);
}

#[test]
fn the_fallback_server_answers_while_ding_fails() {
    let ding = Ding::broken();
    let backup = Ding::start();
    let server = Server::start_with(&ding, Some(&backup));
    let (head, body) = server.get("/api/departures?stop=de%3A08421%3A1350", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["stopEvents"].as_array().unwrap().len(), 40);
    assert_eq!(ding.departures.load(Ordering::SeqCst), 1);
    assert_eq!(backup.departures.load(Ordering::SeqCst), 1);
    // Another stop goes straight to the fallback while DING is known to fail.
    let (head, _) = server.get("/api/departures?stop=de%3A08421%3A1351", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert_eq!(ding.departures.load(Ordering::SeqCst), 1);
    assert_eq!(backup.departures.load(Ordering::SeqCst), 2);
    let (_, body) = server.get("/api/status", "");
    let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status["counters"]["fallback_answers"], 2);
    assert_eq!(status["counters"]["fallback_failures"], 0);
}

#[test]
fn without_a_fallback_a_failing_ding_gives_an_error() {
    let ding = Ding::broken();
    let server = Server::start(&ding);
    let (head, _) = server.get("/api/departures?stop=de%3A08421%3A1350", "");
    assert!(head.starts_with("http/1.1 503"), "{head}");
}

#[test]
fn electric_and_hybrid_vehicles_are_listed_by_number() {
    let ding = Ding::start();
    let server = Server::start(&ding);
    thread::sleep(Duration::from_millis(500));
    let (head, body) = server.get("/api/v1/swu/vehicles", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json["vehicles"],
        serde_json::json!({"101": "hybrid", "301": "electric", "909": "combustion"})
    );
}
