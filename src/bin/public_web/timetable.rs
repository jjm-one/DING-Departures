// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The offline GTFS timetable: download, upkeep and the `/api/timetable` answer.

use super::*;

// ---------------------------------------------------------------------------
// The offline timetable

/// Days of timetable a stop's answer covers, from yesterday.
pub(super) const TIMETABLE_DAYS: i64 = 15;
/// Stop timetables kept in memory.
pub(super) const TIMETABLE_STOPS: usize = 300;
/// How long a stop's timetable is served before it is read again: it
/// covers whole days, so a day's worth is fine.
pub(super) const TIMETABLE_FRESH: Duration = Duration::from_secs(6 * 3600);

/// NVBW's GTFS archive on disk, checked daily, and the stop timetables
/// read from it when the app asks.
pub(super) struct Timetable {
    pub(super) url: String,
    pub(super) archive: PathBuf,
    pub(super) meta_path: PathBuf,
    pub(super) state: Mutex<TimetableState>,
    /// One stop is read from the archive at a time: each read goes through
    /// all of it.
    pub(super) reading: Semaphore,
}

/// What is known about the archive, kept next to it.
#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct TimetableMeta {
    pub(super) etag: Option<String>,
    pub(super) modified: Option<String>,
    pub(super) checked_at: Option<DateTime<Utc>>,
    pub(super) downloaded_at: Option<DateTime<Utc>>,
    pub(super) bytes: Option<u64>,
}

#[derive(Default)]
pub(super) struct TimetableState {
    pub(super) meta: TimetableMeta,
    /// Whether an archive is on disk.
    pub(super) available: bool,
    /// Counts archive changes, so answers read from an older one go.
    pub(super) generation: u64,
    pub(super) error: Option<String>,
    pub(super) failures: u32,
    /// Stop answers: `None` when the stop is not in the timetable.
    pub(super) stops: HashMap<String, (u64, Option<Answer>)>,
    pub(super) reads: u64,
    pub(super) last_read_ms: Option<u64>,
}

impl Timetable {
    pub(super) fn from_env(data: Option<&Path>) -> Option<Self> {
        let url = env::var("PUBLIC_WEB_TIMETABLE").unwrap_or_default();
        let url = match url.trim() {
            "off" => return None,
            "" => ding_departures::timetable::GTFS_URL.to_owned(),
            url => url.to_owned(),
        };
        let directory = data?.join("timetable");
        if let Err(error) = fs::create_dir_all(&directory) {
            eprintln!(
                "Offline timetable off: cannot use {}: {error}",
                directory.display()
            );
            return None;
        }
        let archive = directory.join("gtfs.zip");
        let meta_path = directory.join("gtfs.json");
        let meta: TimetableMeta = fs::read(&meta_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let available = archive.is_file();
        Some(Self {
            url,
            archive,
            meta_path,
            state: Mutex::new(TimetableState {
                meta: if available {
                    meta
                } else {
                    TimetableMeta::default()
                },
                available,
                ..TimetableState::default()
            }),
            reading: Semaphore::new(1),
        })
    }

    pub(super) fn report(&self) -> serde_json::Value {
        let state = lock(&self.state);
        serde_json::json!({
            "available": state.available,
            "checked_at": state.meta.checked_at,
            "downloaded_at": state.meta.downloaded_at,
            "bytes": state.meta.bytes,
            "error": state.error,
            "cached_stops": state.stops.len(),
            "reads": state.reads,
            "last_read_ms": state.last_read_ms,
        })
    }

    /// Asks NVBW for a newer archive; returns whether it changed.
    pub(super) async fn update(&self) -> Result<bool> {
        let (etag, modified) = {
            let state = lock(&self.state);
            (state.meta.etag.clone(), state.meta.modified.clone())
        };
        let client = reqwest::Client::builder()
            .user_agent(concat!(
                env!("CARGO_PKG_NAME"),
                "-public-web/",
                env!("CARGO_PKG_VERSION")
            ))
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(30 * 60))
            .build()?;
        let mut request = client.get(&self.url);
        if let Some(etag) = &etag {
            request = request.header(header::IF_NONE_MATCH, etag);
        }
        if let Some(modified) = &modified {
            request = request.header(header::IF_MODIFIED_SINCE, modified);
        }
        let mut response = request.send().await.context("asking for the timetable")?;
        let now = Utc::now();
        if response.status() == StatusCode::NOT_MODIFIED && lock(&self.state).available {
            let meta = {
                let mut state = lock(&self.state);
                state.meta.checked_at = Some(now);
                state.meta.clone()
            };
            let _ = fs::write(&self.meta_path, serde_json::to_vec(&meta)?);
            return Ok(false);
        }
        let response_status = response.status();
        if !response_status.is_success() {
            bail!("timetable download answered {response_status}");
        }
        let header_text = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value: &HeaderValue| value.to_str().ok())
                .map(str::to_owned)
        };
        let (etag, modified) = (
            header_text(header::ETAG),
            header_text(header::LAST_MODIFIED),
        );
        let download = self.archive.with_extension("download");
        let mut file = fs::File::create(&download)?;
        let mut bytes = 0u64;
        let written: Result<()> = async {
            while let Some(chunk) = response.chunk().await? {
                bytes += chunk.len() as u64;
                if bytes > ding_departures::timetable::ARCHIVE_LIMIT {
                    bail!("timetable archive larger than allowed");
                }
                file.write_all(&chunk)?;
            }
            file.sync_all()?;
            Ok(())
        }
        .await;
        drop(file);
        let checked = match written {
            Ok(()) => {
                let path = download.clone();
                tokio::task::spawn_blocking(move || -> Result<()> {
                    zip::ZipArchive::new(fs::File::open(path)?)
                        .context("the timetable is no zip archive")?;
                    Ok(())
                })
                .await
                .context("checking the timetable")
                .and_then(|checked| checked)
            }
            Err(error) => Err(error),
        };
        if let Err(error) = checked {
            let _ = fs::remove_file(&download);
            return Err(error);
        }
        // Readers hold the permit while they read the old archive.
        let _permit = self.reading.acquire().await?;
        fs::rename(&download, &self.archive)?;
        let meta = {
            let mut state = lock(&self.state);
            state.meta = TimetableMeta {
                etag,
                modified,
                checked_at: Some(now),
                downloaded_at: Some(now),
                bytes: Some(bytes),
            };
            state.available = true;
            state.generation += 1;
            state.stops.clear();
            state.meta.clone()
        };
        let _ = fs::write(&self.meta_path, serde_json::to_vec(&meta)?);
        Ok(true)
    }
}

/// Keeps the archive current: checked at start when older than a day, then
/// daily; failed checks are retried after 5, 10, 20 … minutes, up to an
/// hour.
pub(super) async fn refresh_timetable(weak: std::sync::Weak<Server>) {
    const DAY: Duration = Duration::from_secs(24 * 3600);
    loop {
        let Some(server) = weak.upgrade() else { return };
        let Some(timetable) = server.timetable.as_ref() else {
            return;
        };
        let checked = lock(&timetable.state).meta.checked_at;
        let age = checked
            .and_then(|at| (Utc::now() - at).to_std().ok())
            .unwrap_or(DAY);
        let wait = if age >= DAY || !lock(&timetable.state).available {
            match timetable.update().await {
                Ok(changed) => {
                    let mut state = lock(&timetable.state);
                    state.error = None;
                    state.failures = 0;
                    eprintln!(
                        "Offline timetable {}",
                        if changed { "downloaded" } else { "unchanged" }
                    );
                    DAY
                }
                Err(error) => {
                    let mut state = lock(&timetable.state);
                    state.failures = state.failures.saturating_add(1);
                    state.error = Some(format!("{error:#}"));
                    eprintln!("Offline timetable: {error:#}");
                    Duration::from_secs(
                        (300u64 << state.failures.saturating_sub(1).min(4)).min(3600),
                    )
                }
            }
        } else {
            DAY - age
        };
        drop(server);
        // Woken at least hourly, so clock jumps are noticed.
        tokio::time::sleep(wait.min(Duration::from_secs(3600))).await;
    }
}

/// `/api/v1/timetable?stop=…`: a stop's timetable for the next two weeks,
/// for the app to show when neither DING nor this server answers.
pub(super) async fn timetable(
    State(server): State<Arc<Server>>,
    Query(query): Query<StopQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(stop) = query.stop.filter(|stop| valid_stop(stop)) else {
        return failure(StatusCode::BAD_REQUEST, "Invalid stop", None);
    };
    let Some(timetable) = server.timetable.as_ref() else {
        return failure(
            StatusCode::NOT_FOUND,
            "No offline timetable on this server",
            None,
        );
    };
    let cached = |timetable: &Timetable| {
        let state = lock(&timetable.state);
        if !state.available {
            return Err(());
        }
        Ok(state
            .stops
            .get(&stop)
            .filter(|(generation, answer)| {
                *generation == state.generation
                    && answer.as_ref().is_none_or(|answer| answer.fresh())
            })
            .map(|(_, answer)| answer.clone()))
    };
    let not_found = || failure(StatusCode::NOT_FOUND, "Stop not in the timetable", None);
    match cached(timetable) {
        Err(()) => {
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "The offline timetable is not loaded yet",
                Some(600),
            );
        }
        Ok(Some(Some(answer))) => {
            return json_answer(&answer, &headers, Outcome::Hit, answer.refresh_after());
        }
        Ok(Some(None)) => return not_found(),
        Ok(None) => {}
    }
    let Ok(_permit) = timetable.reading.acquire().await else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "Shutting down", Some(60));
    };
    // Another request may have read it meanwhile.
    match cached(timetable) {
        Ok(Some(Some(answer))) => {
            return json_answer(&answer, &headers, Outcome::Hit, answer.refresh_after());
        }
        Ok(Some(None)) => return not_found(),
        _ => {}
    }
    let generation = lock(&timetable.state).generation;
    let path = timetable.archive.clone();
    let id = stop.clone();
    let started = Instant::now();
    let read = tokio::task::spawn_blocking(move || {
        let file = std::io::BufReader::new(fs::File::open(path)?);
        let mut schedules =
            ding_departures::timetable::load_archive(file, std::slice::from_ref(&id))?;
        Ok::<_, anyhow::Error>(schedules.remove(&id))
    })
    .await;
    let elapsed = started.elapsed().as_millis() as u64;
    let schedule = match read {
        Ok(Ok(schedule)) => schedule,
        Ok(Err(error)) => {
            eprintln!("Offline timetable for {stop}: {error:#}");
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Cannot read the offline timetable",
                Some(600),
            );
        }
        Err(error) => {
            eprintln!("Offline timetable for {stop}: {error}");
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Cannot read the offline timetable",
                Some(600),
            );
        }
    };
    let now = Utc::now();
    let answer = schedule.map(|schedule| {
        let today = now.with_timezone(&chrono_tz::Europe::Berlin).date_naive();
        let from = today - chrono::TimeDelta::days(1);
        let to = from + chrono::TimeDelta::days(TIMETABLE_DAYS - 1);
        let body = serde_json::json!({
            "api_version": ding_departures::http_api::VERSION_V1,
            "stop": stop,
            "generated_at": now,
            "from": from,
            "to": to,
            "schedule": schedule.window(from, to),
        });
        let plain: Bytes = serde_json::to_vec(&body).unwrap_or_default().into();
        Answer {
            at: Instant::now(),
            fetched_at: now,
            gzip: gzip(&plain),
            plain,
            fresh_for: TIMETABLE_FRESH,
            keep_for: TIMETABLE_FRESH,
        }
    });
    {
        let mut state = lock(&timetable.state);
        state.reads += 1;
        state.last_read_ms = Some(elapsed);
        if state.generation == generation {
            if state.stops.len() >= TIMETABLE_STOPS
                && let Some(oldest) = state
                    .stops
                    .iter()
                    .min_by_key(|(_, (_, answer))| answer.as_ref().map(|answer| answer.at))
                    .map(|(key, _)| key.clone())
            {
                state.stops.remove(&oldest);
            }
            state
                .stops
                .insert(stop.clone(), (generation, answer.clone()));
        }
    }
    match answer {
        Some(answer) => json_answer(&answer, &headers, Outcome::Fetched, answer.refresh_after()),
        None => not_found(),
    }
}
