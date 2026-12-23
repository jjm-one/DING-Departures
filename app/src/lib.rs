// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The public web app: DING departure boards in the browser, as WebAssembly.
//!
//! The overview (`#/`) shows the chosen stops; each opens its board
//! (`#/stop/<id>`), drawn by the same renderer as the web service and the
//! panel and animated between frames. Stops are found and chosen in the
//! settings (`#/settings`) and kept in the browser; `#/debug` shows the
//! diagnostics. The server only relays DING's stop finder and departure
//! monitor (`/api/…`).

#![warn(missing_docs)]

mod api;
mod board;
pub mod data;
mod dom;
pub mod motion;
mod pages;
pub mod settings;

use crate::{
    board::BoardView,
    data::StopState,
    dom::{by_id, closest_attr, document, window},
    settings::{SavedStop, Settings},
};
use chrono::Utc;
use ding_departures::{
    config::{Language, TooLate},
    feed::{self, StopMatch},
};
use std::{cell::RefCell, collections::HashMap};
use wasm_bindgen::{JsCast, prelude::*};
use web_sys::{Element, Event, HtmlCanvasElement, HtmlInputElement, HtmlSelectElement};

const STORAGE_KEY: &str = "ding-departures.settings.v1";
const ORIGINAL_STORAGE_KEY: &str = "ding-station-display.settings";

/// Which page is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Route {
    Home,
    Board(String),
    Settings,
    Debug,
}

impl Route {
    fn parse(hash: &str) -> Self {
        let path = hash.trim_start_matches('#');
        let mut parts = path.trim_start_matches('/').splitn(2, '/');
        match (parts.next(), parts.next()) {
            (Some("stop"), Some(id)) => {
                let id: String = js_sys::decode_uri_component(id)
                    .map(String::from)
                    .unwrap_or_default();
                if settings::valid_id(&id) {
                    Route::Board(id)
                } else {
                    Route::Home
                }
            }
            (Some("settings"), _) => Route::Settings,
            (Some("debug"), _) => Route::Debug,
            _ => Route::Home,
        }
    }
}

/// The stop search in the settings.
#[derive(Default)]
struct Search {
    query: String,
    results: Vec<StopMatch>,
    loading: bool,
    error: Option<String>,
    /// Numbers searches, so a late answer never replaces a newer one.
    sequence: u32,
    request: Option<web_sys::AbortController>,
}

/// The notice pages on the board: which one, and whether they turn.
#[derive(Default)]
struct Notices {
    page: u64,
    paused: bool,
    turned_ms: f64,
    /// 1 when the page was reached forward, -1 backward.
    direction: i8,
    /// What the controls show: page, pages, paused.
    shown: Option<(usize, usize, bool)>,
}

/// How long a notice page stays, in milliseconds.
const NOTICE_MS: f64 = 10_000.0;

/// The server's status, for the diagnostics.
#[derive(Default)]
struct Server {
    status: Option<serde_json::Value>,
    error: Option<String>,
    fetched_ms: f64,
}

struct App {
    settings: Settings,
    stops: HashMap<String, StopState>,
    route: Route,
    board: Option<BoardView>,
    search: Search,
    server: Server,
    started_ms: f64,
    reduced_motion: bool,
    service_worker: String,
    last_page_ms: f64,
    animating: bool,
    /// The last board's timings, kept for the diagnostics.
    timings: board::Timings,
    notices: Notices,
    /// Where a swipe on the board began.
    swipe: Option<(f64, f64)>,
    /// The board's scrolling: when it last moved, wheel movement not yet
    /// turned into rows, and the offset the "to top" button shows.
    scroll: Scroll,
    /// Open disclosures in the settings (`stop:<id>`, `services:<id>`), kept
    /// when the list is drawn again.
    open: std::collections::BTreeSet<String>,
    /// SWU's electric and hybrid vehicles, from the relay.
    fleet: Fleet,
}

/// SWU's electric and hybrid vehicles by number.
#[derive(Default)]
struct Fleet {
    drives: std::collections::BTreeMap<u32, ding_departures::feed::swu::Drive>,
    /// When the list was last asked for (`now_ms`), also after a failure.
    asked_ms: Option<f64>,
}

/// The vehicle list is asked for again after this long (the relay reads it
/// daily).
const FLEET_MS: f64 = 6.0 * 3_600_000.0;

/// Asks the relay for the vehicle list when it is due.
fn fetch_fleet() {
    let due = with(|app| {
        let due = app.fleet.asked_ms.is_none_or(|at| now_ms() - at > FLEET_MS);
        if due {
            app.fleet.asked_ms = Some(now_ms());
        }
        due
    })
    .unwrap_or(false);
    if !due {
        return;
    }
    wasm_bindgen_futures::spawn_local(async {
        let Ok(answer) = api::get(&format!("{}/swu/vehicles", ding_departures::API_V1)).await
        else {
            return;
        };
        let drives = answer.json["vehicles"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(number, drive)| {
                Some((
                    number.parse().ok()?,
                    serde_json::from_value(drive.clone()).ok()?,
                ))
            })
            .collect();
        with(|app| app.fleet.drives = drives);
        refresh_board();
    });
}

/// How the board is scrolled to later departures.
#[derive(Default)]
struct Scroll {
    moved_ms: f64,
    wheel: f64,
    shown: Option<usize>,
}

/// A scrolled board returns to the next departures after this long
/// untouched.
const SCROLL_RESET_MS: f64 = 60_000.0;
/// Wheel movement, in pixels, that scrolls one row.
const WHEEL_ROW: f64 = 60.0;
/// A swipe this long, in pixels, scrolls one row.
const SWIPE_ROW: f64 = 50.0;

/// The animation frame callback, made once.
type FrameCallback = Closure<dyn FnMut(f64)>;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static FRAME: RefCell<Option<FrameCallback>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|app| app.try_borrow_mut().ok()?.as_mut().map(f))
}

/// Milliseconds since the page loaded.
pub(crate) fn now_ms() -> f64 {
    window()
        .performance()
        .map_or(0.0, |performance| performance.now())
}

/// Text in the app's language.
pub(crate) fn t(language: Language, de: &'static str, en: &'static str) -> &'static str {
    language.pick(de, en)
}

impl App {
    /// Animated board: the switch in the settings decides.
    fn motion(&self) -> bool {
        self.settings.animations
    }

    fn save(&self) {
        if let Ok(Some(storage)) = window().local_storage() {
            let _ = storage.set_item(STORAGE_KEY, &self.settings.to_json());
        }
    }

    /// Brings the stored boards in line with changed settings (name, walk).
    fn sync_boards(&mut self) {
        for stop in &self.settings.stops {
            if let Some(board) = self
                .stops
                .get_mut(&stop.id)
                .and_then(|state| state.board.as_mut())
            {
                board.walk_minutes = stop.effective_walk_minutes();
                board.walk_lead_minutes = self.settings.walk_lead();
                board.run_minutes = self.settings.run();
                board.too_late = stop.too_late;
                board.name = stop.title();
            }
        }
        self.stops
            .retain(|id, _| self.settings.stops.iter().any(|stop| &stop.id == id));
    }
}

/// The saved settings; on first use, animations follow the system's wish for
/// reduced motion.
fn load_settings(reduced_motion: bool) -> Settings {
    let language = window()
        .navigator()
        .language()
        .filter(|language| !language.to_lowercase().starts_with("de"))
        .map_or(Language::De, |_| Language::En);
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| {
            storage
                .get_item(STORAGE_KEY)
                .ok()
                .flatten()
                .or_else(|| storage.get_item(ORIGINAL_STORAGE_KEY).ok().flatten())
        })
        .map(|json| Settings::parse(&json, language))
        .unwrap_or_else(|| Settings {
            language,
            animations: !reduced_motion,
            ..Settings::default()
        })
}

/// Starts the app.
#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    let reduced_motion = window()
        .match_media("(prefers-reduced-motion: reduce)")
        .ok()
        .flatten()
        .is_some_and(|query| query.matches());
    let app = App {
        settings: load_settings(reduced_motion),
        stops: HashMap::new(),
        route: Route::parse(&window().location().hash().unwrap_or_default()),
        board: None,
        search: Search::default(),
        server: Server::default(),
        started_ms: now_ms(),
        reduced_motion,
        service_worker: "…".into(),
        last_page_ms: 0.0,
        animating: false,
        timings: board::Timings::default(),
        notices: Notices::default(),
        swipe: None,
        scroll: Scroll::default(),
        open: Default::default(),
        fleet: Fleet::default(),
    };
    APP.with(|cell| *cell.borrow_mut() = Some(app));
    listen();
    register_service_worker();
    show();
    tick();
    let ticker = Closure::<dyn FnMut()>::new(tick);
    let _ = window().set_interval_with_callback_and_timeout_and_arguments_0(
        ticker.as_ref().unchecked_ref(),
        1000,
    );
    ticker.forget();
}

fn register_service_worker() {
    let window = window();
    if !window.is_secure_context() || api::property(&window.navigator(), "serviceWorker").is_none()
    {
        with(|app| {
            app.service_worker = t(
                app.settings.language,
                "nicht verfügbar (nur über HTTPS)",
                "not available (HTTPS only)",
            )
            .into()
        });
        return;
    }
    let promise = window.navigator().service_worker().register("/sw.js");
    wasm_bindgen_futures::spawn_local(async move {
        let result = wasm_bindgen_futures::JsFuture::from(promise).await;
        with(|app| {
            let language = app.settings.language;
            app.service_worker = match result {
                Ok(_) => t(language, "aktiv: offline nutzbar", "active: works offline"),
                Err(_) => t(
                    language,
                    "Registrierung fehlgeschlagen",
                    "registration failed",
                ),
            }
            .into();
        });
    });
}

/// Renders the current page.
fn show() {
    with(|app| {
        let Some(root) = by_id("app") else { return };
        let language = app.settings.language;
        let html = document().document_element();
        if let Some(html) = &html {
            let _ = html.set_attribute("lang", language.pick("de", "en"));
            let _ = html
                .class_list()
                .toggle_with_force("no-motion", !app.motion());
        }
        app.board = None;
        app.notices = Notices {
            turned_ms: now_ms(),
            direction: 1,
            ..Notices::default()
        };
        let page = match app.route.clone() {
            Route::Home => pages::home(app),
            Route::Board(id) => pages::board(app, &id),
            Route::Settings => pages::settings(app),
            Route::Debug => pages::debug(app),
        };
        dom::replace(&root, [page]);
        document().set_title(&pages::title(app));
        if let Route::Board(id) = &app.route
            && let Some(canvas) =
                by_id("board").and_then(|canvas| canvas.dyn_into::<HtmlCanvasElement>().ok())
        {
            app.board = Some(BoardView::new(id.clone(), canvas));
        }
        app.last_page_ms = now_ms();
    });
    refresh_board();
    if matches!(with(|app| app.route.clone()), Some(Route::Debug)) {
        fetch_status();
    }
}

/// Redraws the parts of the page that change with time or data.
fn update() {
    with(|app| {
        let elapsed = now_ms() - app.last_page_ms;
        match &app.route {
            Route::Home if elapsed > 5_000.0 => {
                if let Some(list) = by_id("stops") {
                    dom::replace(&list, pages::home_cards(app));
                }
                app.last_page_ms = now_ms();
            }
            Route::Board(_) => {
                if let Some(table) = by_id("board-text") {
                    dom::replace(&table, [pages::board_text(app)]);
                }
            }
            Route::Debug if elapsed > 5_000.0 => {
                if let Some(content) = by_id("debug") {
                    dom::replace(&content, pages::debug_sections(app));
                }
                app.last_page_ms = now_ms();
            }
            _ => {}
        }
        if let Some(status) = by_id("source-status") {
            dom::replace(&status, pages::source_status(app));
        }
    });
}

/// Draws a new board frame if needed, and keeps the animation running.
fn refresh_board() {
    let animate = with(|app| {
        let motion = app.motion();
        let language = app.settings.language;
        let now = Utc::now();
        let (walk_lead, run) = (app.settings.walk_lead(), app.settings.run());
        let Some(view) = app.board.as_mut() else {
            return false;
        };
        let snapshot = app
            .settings
            .stop(&view.stop)
            .zip(app.stops.get(&view.stop))
            .and_then(|(stop, state)| state.shown(stop, walk_lead, run, now))
            .map(|board| {
                let mut snapshot = data::snapshot(&board, language, now);
                for row in &mut snapshot.boards[0].departures {
                    row.drive = row
                        .fleet
                        .and_then(|number| app.fleet.drives.get(&number).copied());
                }
                snapshot
            });
        view.update(
            snapshot.as_ref(),
            language,
            now,
            now_ms(),
            motion,
            app.notices.page,
            app.notices.direction,
        );
        view.draw(now_ms(), motion);
        app.timings = view.timings;
        let offset = view.row_offset();
        if app.scroll.shown != Some(offset) {
            app.scroll.shown = Some(offset);
            pages::update_scroll_top(language, offset);
        }
        let (page, pages) = view.pages();
        let shown = (page, pages, app.notices.paused);
        if app.notices.shown != Some(shown) {
            app.notices.shown = Some(shown);
            pages::notice_controls(app.settings.language, shown);
        }
        let animate = view.animating(motion) && !app.animating;
        app.animating |= animate;
        animate
    })
    .unwrap_or(false);
    if animate {
        request_frame();
    }
}

fn request_frame() {
    FRAME.with(|frame| {
        let mut frame = frame.borrow_mut();
        let callback = frame.get_or_insert_with(|| {
            Closure::<dyn FnMut(f64)>::new(|time: f64| {
                let again = with(|app| {
                    let motion = app.motion();
                    match app.board.as_mut() {
                        Some(view) if !document().hidden() => {
                            view.draw(time, motion);
                            let again = view.animating(motion);
                            app.animating = again;
                            again
                        }
                        _ => {
                            app.animating = false;
                            false
                        }
                    }
                })
                .unwrap_or(false);
                if again {
                    request_frame();
                }
            })
        });
        let _ = window().request_animation_frame(callback.as_ref().unchecked_ref());
    });
}

/// Every second: ask for due departures, redraw what changed.
fn tick() {
    if document().hidden() {
        return;
    }
    let now = Utc::now();
    let due: Vec<String> = with(|app| {
        let wanted: Vec<(String, bool)> = match &app.route {
            Route::Home => app
                .settings
                .stops
                .iter()
                .map(|stop| (stop.id.clone(), false))
                .collect(),
            Route::Board(id) if app.settings.stop(id).is_some() => vec![(id.clone(), true)],
            _ => Vec::new(),
        };
        wanted
            .into_iter()
            .filter(|(id, on_board)| app.stops.entry(id.clone()).or_default().due(now, *on_board))
            .map(|(id, _)| id)
            .collect()
    })
    .unwrap_or_default();
    for id in due {
        fetch_departures(id);
    }
    // Each saved stop's timetable, one at a time, for boards offline.
    let offline = with(|app| {
        let clock = now_ms();
        if app.stops.values().any(|state| state.offline_loading) {
            return None;
        }
        app.settings
            .stops
            .iter()
            .map(|stop| stop.id.clone())
            .find(|id| app.stops.entry(id.clone()).or_default().offline_due(clock))
    })
    .flatten();
    if let Some(id) = offline {
        fetch_timetable(id);
    }
    // Notice pages turn every ten seconds unless paused.
    let turn = with(|app| {
        let (_, pages) = app.board.as_ref().map_or((0, 0), BoardView::pages);
        pages > 1 && !app.notices.paused && now_ms() - app.notices.turned_ms >= NOTICE_MS
    })
    .unwrap_or(false);
    if turn {
        turn_notice(1);
    }
    // A board left scrolled returns to the next departures.
    let reset = with(|app| {
        app.board.as_ref().is_some_and(|view| view.row_offset() > 0)
            && now_ms() - app.scroll.moved_ms >= SCROLL_RESET_MS
    })
    .unwrap_or(false);
    if reset {
        scroll_board(None);
    }
    refresh_board();
    update();
    if with(|app| app.route == Route::Debug && now_ms() - app.server.fetched_ms > 10_000.0)
        .unwrap_or(false)
    {
        fetch_status();
    }
}

/// Shows the next (1) or previous (-1) notice page.
fn turn_notice(by: i8) {
    with(|app| {
        let (page, pages) = app.board.as_ref().map_or((0, 0), BoardView::pages);
        if pages > 1 {
            let pages = pages as u64;
            app.notices.page = (page as u64 + pages).wrapping_add_signed(i64::from(by)) % pages;
            app.notices.direction = by;
            app.notices.turned_ms = now_ms();
        }
    });
    refresh_board();
}

/// Scrolls the board by `rows` (down when positive); `None` goes back to the
/// next departures. Says whether the board moved.
fn scroll_board(rows: Option<isize>) -> bool {
    let moved = with(|app| {
        let Some(view) = app.board.as_mut() else {
            return false;
        };
        let moved = match rows {
            Some(rows) => view.scroll(rows),
            None => view.scroll_to_top(),
        };
        app.scroll.moved_ms = now_ms();
        moved
    })
    .unwrap_or(false);
    if moved {
        refresh_board();
    }
    moved
}

/// Rows a page key scrolls.
fn page_rows() -> isize {
    with(|app| app.board.as_ref().map_or(1, BoardView::page_rows)).unwrap_or(1)
}

/// Stops or resumes turning the notice pages.
fn pause_notices() {
    with(|app| {
        app.notices.paused = !app.notices.paused;
        app.notices.turned_ms = now_ms();
    });
    refresh_board();
}

/// Requests a stop through the relay and builds the board and unfiltered service
/// catalog. The response is applied using the stop preferences at completion.
fn fetch_departures(id: String) {
    let Some((language, ask_swu)) = with(|app| {
        app.settings.stop(&id)?;
        let state = app.stops.entry(id.clone()).or_default();
        let now = Utc::now();
        if state.loading || state.retry_at.is_some_and(|retry| retry > now) {
            return None;
        }
        state.started(now);
        // The relay knows SWU's stops (Ulm, Neu-Ulm and some around them)
        // and answers 404 for the rest without asking SWU.
        let ask_swu = !state.no_swu;
        Some((app.settings.language, ask_swu))
    })
    .flatten() else {
        return;
    };
    render_service_options(&id);
    if ask_swu {
        fetch_fleet();
    }
    wasm_bindgen_futures::spawn_local(async move {
        let started = now_ms();
        let result = api::get(&format!(
            "{}/departures?stop={}&lang={}",
            ding_departures::API_V1,
            api::encode(&id),
            feed::language_code(language)
        ))
        .await;
        let elapsed = (now_ms() - started) as u64;
        // SWU's times for its own services, only with a good DING answer.
        let swu = if ask_swu && result.is_ok() {
            Some(
                api::get(&format!(
                    "{}/swu?stop={}",
                    ding_departures::API_V1,
                    api::encode(&id)
                ))
                .await,
            )
        } else {
            None
        };
        let now = Utc::now();
        with(|app| {
            let walk_lead = app.settings.walk_lead();
            let run = app.settings.run();
            let Some(stop) = app.settings.stop(&id) else {
                return;
            };
            let state = app.stops.entry(id.clone()).or_default();
            if app.settings.language != language {
                state.loading = false;
                state.pull.attempted_at = None;
                return;
            }
            match swu {
                // Older SWU times are not laid over current DING times.
                Some(Ok(answer)) if !answer.stale => {
                    state.swu_covered = true;
                    state.swu = feed::swu::passages(&answer.json, &id);
                    state.swu_error = None;
                }
                Some(Ok(_)) => {
                    state.swu_covered = true;
                    state.swu.clear();
                    state.swu_error = Some("older SWU answer, not used".into());
                }
                Some(Err(failure)) if failure.status == Some(404) => {
                    state.no_swu = true;
                    state.swu.clear();
                    state.swu_error = None;
                }
                Some(Err(failure)) => {
                    // The relay knew the stop but SWU failed or paused.
                    state.swu_covered |= matches!(failure.status, Some(500..=599));
                    state.swu.clear();
                    state.swu_error = Some(failure.message);
                }
                None => {}
            }
            match result {
                Ok(answer) => {
                    let fetched_at = answer.fetched_at.unwrap_or(now);
                    match data::board(stop, walk_lead, run, &answer.json, fetched_at, now) {
                        Ok(mut board) => {
                            state.sharpen(&mut board, now, api::sources().swu_down());
                            state.services = Some(feed::service_catalog(&answer.json));
                            state.last_payload =
                                (answer.bytes <= 256 * 1024).then_some(answer.json);
                            state.succeeded(
                                board,
                                fetched_at,
                                elapsed,
                                answer.bytes,
                                answer.stale,
                                answer.refresh_at,
                            )
                        }
                        Err(error) => state.failed(error.to_string(), elapsed, None),
                    }
                }
                Err(failure) => state.failed(failure.message, elapsed, failure.retry_at),
            }
            // Settings may have changed while the request ran.
            app.sync_boards();
            app.last_page_ms = 0.0;
        });
        render_service_options(&id);
        refresh_board();
        update();
    });
}

/// Asks for a stop's timetable. The service worker keeps the last answer,
/// so it is there after a restart without network too.
fn fetch_timetable(id: String) {
    with(|app| {
        let state = app.stops.entry(id.clone()).or_default();
        state.offline_loading = true;
        state.offline_asked_ms = Some(now_ms());
    });
    wasm_bindgen_futures::spawn_local(async move {
        let result = api::get(&format!(
            "{}/timetable?stop={}",
            ding_departures::API_V1,
            api::encode(&id)
        ))
        .await;
        with(|app| {
            let Some(state) = app.stops.get_mut(&id) else {
                return;
            };
            state.offline_loading = false;
            match result
                .map_err(|failure| failure.message)
                .and_then(|answer| {
                    data::Offline::parse(&answer.json).map_err(|error| error.to_string())
                }) {
                Ok(offline) => {
                    state.offline = Some(offline);
                    state.offline_error = None;
                }
                Err(error) => state.offline_error = Some(error),
            }
            app.last_page_ms = 0.0;
        });
        refresh_board();
        update();
    });
}

fn fetch_status() {
    with(|app| app.server.fetched_ms = now_ms());
    wasm_bindgen_futures::spawn_local(async {
        let result = api::get(&format!("{}/status", ding_departures::API_V1)).await;
        with(|app| {
            match result {
                Ok(answer) => {
                    app.server.status = Some(answer.json);
                    app.server.error = None;
                }
                Err(failure) => app.server.error = Some(failure.message),
            }
            app.last_page_ms = 0.0;
        });
        update();
    });
}

/// Cancels the active stop search and schedules a query after the typing pause.
fn search(query: String) {
    let Some((sequence, language, pending)) = with(|app| {
        if let Some(request) = app.search.request.take() {
            request.abort();
        }
        app.search.sequence = app.search.sequence.wrapping_add(1);
        app.search.query = query.clone();
        app.search.error = None;
        app.search.loading = query.chars().count() >= 2;
        app.search.results.clear();
        (
            app.search.sequence,
            app.settings.language,
            app.search.loading,
        )
    }) else {
        return;
    };
    render_results();
    if !pending {
        return;
    }
    let callback = Closure::once_into_js(move || run_search(query, sequence, language));
    if window()
        .set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), 300)
        .is_err()
    {
        let _ = callback
            .dyn_into::<js_sys::Function>()
            .map(|callback| callback.call0(&JsValue::NULL));
    }
}

/// Starts the pending query if its sequence still matches the search field.
fn run_search(query: String, sequence: u32, language: Language) {
    let Some(signal) = with(|app| {
        if app.search.sequence != sequence {
            return None;
        }
        app.search.request = web_sys::AbortController::new().ok();
        Some(
            app.search
                .request
                .as_ref()
                .map(web_sys::AbortController::signal),
        )
    })
    .flatten() else {
        return;
    };
    wasm_bindgen_futures::spawn_local(async move {
        let url = format!(
            "{}/stops?q={}&lang={}",
            ding_departures::API_V1,
            api::encode(&query),
            feed::language_code(language)
        );
        let result = api::get_with_signal(&url, signal.as_ref()).await;
        with(|app| {
            if app.search.sequence != sequence {
                return;
            }
            app.search.request = None;
            app.search.loading = false;
            match result {
                Ok(answer) => app.search.results = ding_departures::feed::parse_stops(&answer.json),
                Err(failure) => {
                    app.search.results.clear();
                    app.search.error = Some(failure.message);
                }
            }
        });
        render_results();
    });
}

fn render_results() {
    with(|app| {
        if let Some(results) = by_id("results") {
            dom::replace(&results, pages::search_results(app));
        }
    });
}

fn render_saved() {
    with(|app| {
        if let Some(list) = by_id("saved") {
            dom::replace(&list, pages::saved_stops(app));
        }
    });
    render_results();
}

/// Notes whether the disclosure of a clicked `summary` is about to open or
/// close, so the next drawing of the list keeps it so.
fn remember_open(summary: &Element, key: String) {
    let opening = summary
        .parent_element()
        .is_some_and(|details| !details.has_attribute("open"));
    with(|app| {
        if opening {
            app.open.insert(key);
        } else {
            app.open.remove(&key);
        }
    });
}

/// Updates one service picker without recreating the surrounding stop settings.
fn render_service_options(id: &str) {
    with(|app| {
        if let Some(container) = by_id(&format!("service-options-{id}"))
            && let Some(stop) = app.settings.stop(id)
        {
            dom::replace(&container, pages::service_options(app, stop));
        }
    });
}

/// Saves the filter and reapplies it to the last answer when one is available.
fn edit_services(
    id: &str,
    edit: impl FnOnce(&mut std::collections::BTreeMap<String, Vec<String>>),
) {
    with(|app| {
        app.settings.edit_lines(id, edit);
        let walk_lead = app.settings.walk_lead();
        let run = app.settings.run();
        app.save();
        if let Some(stop) = app.settings.stop(id)
            && let Some(state) = app.stops.get_mut(id)
        {
            state.board = state
                .last_payload
                .as_ref()
                .zip(state.pull.succeeded_at)
                .and_then(|(payload, fetched_at)| {
                    data::board(stop, walk_lead, run, payload, fetched_at, Utc::now()).ok()
                })
                .map(|mut board| {
                    state.sharpen(&mut board, Utc::now(), api::sources().swu_down());
                    board.pull = state.pull.clone();
                    board
                });
            if state.board.is_none() {
                state.pull.attempted_at = None;
            }
        }
    });
    render_service_options(id);
    update_stop_summary(id);
}

/// Redraws the line under a saved stop's name after its walk or services
/// changed, without touching the controls being used.
fn update_stop_summary(id: &str) {
    with(|app| {
        if let Some(line) = by_id(&format!("stop-summary-{id}"))
            && let Some(stop) = app.settings.stop(id)
        {
            line.set_text_content(Some(&pages::stop_line(app.settings.language, stop)));
        }
    });
}

/// Enables the early-removal control only while walking guidance is active.
fn update_too_late_control(id: &str) {
    if let Some(input) = by_id(&format!("too-late-{id}"))
        .and_then(|element| element.dyn_into::<HtmlInputElement>().ok())
    {
        let enabled = with(|app| {
            app.settings
                .stop(id)
                .and_then(SavedStop::effective_walk_minutes)
        })
        .flatten()
        .is_some();
        input.set_disabled(!enabled);
    }
}

fn input_value(target: &Element) -> String {
    target
        .dyn_ref::<HtmlInputElement>()
        .map(HtmlInputElement::value)
        .or_else(|| {
            target
                .dyn_ref::<HtmlSelectElement>()
                .map(HtmlSelectElement::value)
        })
        .unwrap_or_default()
}

fn walk_value(value: &str) -> Option<u16> {
    value.trim().parse::<u16>().ok()
}

/// One listener per kind of event for the whole page.
fn listen() {
    let document = document();
    let on = |name: &str, handler: fn(Element, Event)| {
        let closure = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
            if let Some(target) = event
                .target()
                .and_then(|target| target.dyn_into::<Element>().ok())
            {
                handler(target, event);
            }
        });
        let _ = document.add_event_listener_with_callback(name, closure.as_ref().unchecked_ref());
        closure.forget();
    };
    on("click", |target, event| {
        let Some((element, action)) = closest_attr(&target, "data-action") else {
            return;
        };
        let id = element.get_attribute("data-id").unwrap_or_default();
        match action.as_str() {
            "fullscreen" => {
                event.prevent_default();
                let document = dom::document();
                if document.fullscreen_element().is_some() {
                    document.exit_fullscreen();
                } else if let Some(frame) = by_id("board-frame") {
                    let _ = frame.request_fullscreen();
                }
            }
            "notice-next" => turn_notice(1),
            "notice-previous" => turn_notice(-1),
            "notice-pause" => pause_notices(),
            "scroll-top" => {
                event.prevent_default();
                scroll_board(None);
            }
            "add" => {
                let Some(index) = element
                    .get_attribute("data-index")
                    .and_then(|index| index.parse::<usize>().ok())
                else {
                    return;
                };
                let walk = by_id(&format!("walk-new-{index}")).map(|input| input_value(&input));
                with(|app| {
                    if let Some(found) = app.search.results.get(index).cloned() {
                        // Open the new stop, ready for its walk and services.
                        app.open.insert(format!("stop:{}", found.id));
                        app.settings.add(SavedStop {
                            id: found.id,
                            name: found.short,
                            place: found.place,
                            walk_minutes: walk.as_deref().and_then(walk_value),
                            walk_lead_minutes: None,
                            vehicles: found.vehicles,
                            too_late: Default::default(),
                            lines: Default::default(),
                            show_leave_in: None,
                        });
                        app.save();
                    }
                });
                render_saved();
            }
            "stop-toggle" => remember_open(&element, format!("stop:{id}")),
            "services-open" => {
                remember_open(&element, format!("services:{id}"));
                if with(|app| {
                    app.stops.get(&id).is_none_or(|state| {
                        state.services.is_none() && state.pull.attempted_at.is_none()
                    })
                })
                .unwrap_or(false)
                {
                    fetch_departures(id);
                }
            }
            "services-refresh" => fetch_departures(id),
            "services-clear" => edit_services(&id, std::collections::BTreeMap::clear),
            "services-add" => {
                if let Some(input) = by_id(&format!("extra-services-{id}")) {
                    let labels = settings::parse_lines(&input_value(&input));
                    edit_services(&id, |lines| {
                        for line in labels {
                            lines.entry(line).or_default();
                        }
                    });
                }
            }
            "remove" | "up" | "down" => {
                with(|app| {
                    match action.as_str() {
                        "remove" => app.settings.remove(&id),
                        "up" => app.settings.shift(&id, -1),
                        _ => app.settings.shift(&id, 1),
                    }
                    app.save();
                    app.sync_boards();
                });
                render_saved();
            }
            _ => {}
        }
    });
    on("input", |target, _| {
        if target.id() == "search" {
            search(input_value(&target));
        }
    });
    on("change", |target, _| {
        let value = input_value(&target);
        if let Some(id) = target.get_attribute("data-too-late") {
            let remove = target
                .dyn_ref::<HtmlInputElement>()
                .is_some_and(HtmlInputElement::checked);
            with(|app| {
                let choice = if remove {
                    TooLate::Remove
                } else {
                    TooLate::Keep
                };
                app.settings.set_too_late(&id, choice);
                app.save();
                app.sync_boards();
            });
            return;
        }
        if let Some(id) = target.get_attribute("data-leave-in") {
            let enabled = target
                .dyn_ref::<HtmlInputElement>()
                .is_some_and(HtmlInputElement::checked);
            with(|app| {
                app.settings.set_leave_in(&id, enabled);
                app.save();
                app.sync_boards();
            });
            update_too_late_control(&id);
            update_stop_summary(&id);
            return;
        }
        if let (Some(id), Some(line), Some(input)) = (
            target.get_attribute("data-service-stop"),
            target.get_attribute("data-service-line"),
            target.dyn_ref::<HtmlInputElement>(),
        ) {
            let control_id = target.id();
            let checked = input.checked();
            let direction = target.get_attribute("data-service-direction");
            edit_services(&id, |lines| {
                if let Some(direction) = direction {
                    let selected = lines.entry(line).or_default();
                    if checked {
                        if !selected.contains(&direction) {
                            selected.push(direction);
                        }
                    } else {
                        selected.retain(|known| known != &direction);
                    }
                } else if checked {
                    lines.entry(line).or_default();
                } else {
                    lines.remove(&line);
                }
            });
            if let Some(control) = by_id(&control_id)
                .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok())
            {
                let _ = control.focus();
            }
            return;
        }
        if target.id() == "run-minutes" {
            let Some(minutes) = walk_value(&value)
                .filter(|minutes| *minutes <= ding_departures::config::MAX_RUN_MINUTES)
            else {
                return;
            };
            with(|app| {
                app.settings.set_run(minutes);
                app.save();
                app.sync_boards();
            });
            return;
        }
        if target.id() == "walk-lead" {
            let Some(minutes) = walk_value(&value)
                .filter(|minutes| *minutes <= ding_departures::config::MAX_WALK_LEAD_MINUTES)
            else {
                return;
            };
            with(|app| {
                app.settings.set_walk_lead(minutes);
                app.save();
                app.sync_boards();
            });
            return;
        }
        if let Some(id) = target.get_attribute("data-walk") {
            with(|app| {
                app.settings.set_walk(&id, walk_value(&value));
                app.save();
                app.sync_boards();
            });
            update_too_late_control(&id);
            update_stop_summary(&id);
            return;
        }
        match target.id().as_str() {
            "language" => {
                with(|app| {
                    app.settings.language = if value == "en" {
                        Language::En
                    } else {
                        Language::De
                    };
                    // DING's texts come in the chosen language: ask again.
                    for state in app.stops.values_mut() {
                        state.pull.attempted_at = None;
                        state.services = None;
                        state.last_payload = None;
                    }
                    app.save();
                });
                show();
            }
            "animations" => {
                let on = target
                    .dyn_ref::<HtmlInputElement>()
                    .is_some_and(HtmlInputElement::checked);
                with(|app| {
                    app.settings.animations = on;
                    app.save();
                });
                show();
            }
            _ => {}
        }
    });
    on("submit", |_, event| event.prevent_default());
    // On the board: arrows turn notice pages, the space bar pauses them.
    on("keydown", |target, event| {
        let on_board = matches!(with(|app| app.route.clone()), Some(Route::Board(_)));
        let typing = matches!(
            target.tag_name().as_str(),
            "INPUT" | "SELECT" | "TEXTAREA" | "BUTTON"
        );
        let Some(key) = event
            .dyn_ref::<web_sys::KeyboardEvent>()
            .map(web_sys::KeyboardEvent::key)
        else {
            return;
        };
        if !on_board || typing {
            return;
        }
        match key.as_str() {
            "ArrowRight" => turn_notice(1),
            "ArrowLeft" => turn_notice(-1),
            " " | "k" => pause_notices(),
            "ArrowDown" => {
                scroll_board(Some(1));
            }
            "ArrowUp" => {
                scroll_board(Some(-1));
            }
            "PageDown" => {
                scroll_board(Some(page_rows()));
            }
            "PageUp" => {
                scroll_board(Some(-page_rows()));
            }
            "Home" => {
                scroll_board(None);
            }
            "End" => {
                scroll_board(Some(isize::MAX / 2));
            }
            _ => return,
        }
        event.prevent_default();
    });
    // Swiping across the board turns notice pages.
    on("pointerdown", |target, event| {
        if target.id() == "board"
            && let Some(pointer) = event.dyn_ref::<web_sys::PointerEvent>()
        {
            let start = (f64::from(pointer.client_x()), f64::from(pointer.client_y()));
            with(|app| app.swipe = Some(start));
        }
    });
    on("pointerup", |_, event| {
        let Some(pointer) = event.dyn_ref::<web_sys::PointerEvent>() else {
            return;
        };
        let Some((x, y)) = with(|app| app.swipe.take()).flatten() else {
            return;
        };
        let (dx, dy) = (
            f64::from(pointer.client_x()) - x,
            f64::from(pointer.client_y()) - y,
        );
        if dx.abs() > 50.0 && dx.abs() > 2.0 * dy.abs() {
            turn_notice(if dx < 0.0 { 1 } else { -1 });
        } else if dy.abs() > 30.0 && dy.abs() > 1.5 * dx.abs() {
            // Swiping up shows later departures, like scrolling a list.
            let rows = ((dy.abs() / SWIPE_ROW).round() as isize).max(1);
            scroll_board(Some(if dy < 0.0 { rows } else { -rows }));
        }
    });
    on("pointercancel", |_, _| {
        with(|app| app.swipe = None);
    });
    // The wheel scrolls the board's rows; the page only scrolls once the
    // board can go no further. Not passive, so the board can keep it.
    let wheel = Closure::<dyn FnMut(web_sys::Event)>::new(|event: web_sys::Event| {
        let Some(wheel) = event.dyn_ref::<web_sys::WheelEvent>() else {
            return;
        };
        let on_board = event
            .target()
            .and_then(|target| target.dyn_into::<Element>().ok())
            .is_some_and(|target| target.closest("#board-area").ok().flatten().is_some());
        if !on_board || wheel.ctrl_key() {
            return;
        }
        let unit = match wheel.delta_mode() {
            web_sys::WheelEvent::DOM_DELTA_LINE => 40.0,
            web_sys::WheelEvent::DOM_DELTA_PAGE => 800.0,
            _ => 1.0,
        };
        let rows = with(|app| {
            // A pause resets the wheel, so slow turns still count.
            if now_ms() - app.scroll.moved_ms > 400.0 {
                app.scroll.wheel = 0.0;
            }
            app.scroll.wheel += wheel.delta_y() * unit;
            let rows = (app.scroll.wheel / WHEEL_ROW).trunc();
            app.scroll.wheel -= rows * WHEEL_ROW;
            app.scroll.moved_ms = now_ms();
            rows as isize
        })
        .unwrap_or(0);
        // A board with later departures keeps the wheel; others leave it
        // to the page.
        let scrolls = with(|app| app.board.as_ref().is_some_and(|view| view.max_offset() > 0))
            .unwrap_or(false);
        if rows != 0 {
            scroll_board(Some(rows));
        }
        if scrolls {
            event.prevent_default();
        }
    });
    let options = web_sys::AddEventListenerOptions::new();
    options.set_passive(false);
    let _ = dom::document().add_event_listener_with_callback_and_add_event_listener_options(
        "wheel",
        wheel.as_ref().unchecked_ref(),
        &options,
    );
    wheel.forget();
    let hash = Closure::<dyn FnMut()>::new(|| {
        let route = Route::parse(&window().location().hash().unwrap_or_default());
        with(|app| {
            app.route = route;
            if let Some(request) = app.search.request.take() {
                request.abort();
            }
            app.search = Search {
                sequence: app.search.sequence.wrapping_add(1),
                ..Search::default()
            };
        });
        show();
        tick();
        window().scroll_to_with_x_and_y(0.0, 0.0);
    });
    window().set_onhashchange(Some(hash.as_ref().unchecked_ref()));
    hash.forget();
    let visible = Closure::<dyn FnMut()>::new(|| {
        if !dom::document().hidden() {
            tick();
        }
    });
    let _ = document
        .add_event_listener_with_callback("visibilitychange", visible.as_ref().unchecked_ref());
    visible.forget();
    let resize = Closure::<dyn FnMut()>::new(refresh_board);
    let _ = window().add_event_listener_with_callback("resize", resize.as_ref().unchecked_ref());
    resize.forget();
}

#[cfg(test)]
mod tests;
