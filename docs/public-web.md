# Public web app

The `public-web` service delivers the installable WebAssembly app and relays DING requests. Run it independently of the local collector and panel. The browser stores stop selections, filters, and display preferences.

## Use the app

| Page                    | Purpose                                                                                                       |
| ----------------------- | ------------------------------------------------------------------------------------------------------------- |
| Overview (`/`)          | Browse the next departures for each saved stop. Select a stop to open its board.                              |
| Board (`#/stop/<id>`)   | Read departures, walking cues, and service notices. Use the full-screen button to expand the board.           |
| Settings (`#/settings`) | Find stops, set walking times, filter services, reorder stops, and choose language and animation preferences. |
| Diagnostics (`#/debug`) | Inspect app and service-worker state, draw timings, relay counters, and stop requests.                        |

### Choose services and directions

Open **Services and directions** under a saved stop. Select a service to show all of its directions, or select individual destinations to narrow it. **Show all services** clears the filter. To include a service absent from the returned catalog, enter a line or pattern such as `N*`. Destination filters follow the same matching rules as [local station filters](configuration.md#stops).

### Choose walking guidance

Tap a saved stop to open its settings. Enter a walking time and enable **Show “leave in”**. Under **Display**, **Walking figure** sets how many minutes before leaving the seated figure switches to walking, for all stops, and **Show “run”** sets how many minutes after the time to leave the board shows RUN before “too late” (default 1, 0 skips it). Disable the switch to retain the saved time and show departures without walking cues. With guidance enabled, **Hide “too late”** controls early removal of departures you can no longer reach.

### Navigate the board

Use the notice buttons, arrow keys, or a swipe to change notice pages. Use the pause button or space bar to pause automatic paging. Notice pages advance every ten seconds while playback is active. The page counter stays fixed in place while the message text slides. A different notice heading cross-fades in place.

The board uses a portrait layout on upright phones. On other screens it grows vertically to show more departures, up to 1600 layout pixels; on wider screens it keeps the panel's 5:3 proportions and rows, centred. On phones held sideways the board takes the full screen height, with notes and credits below. The page is at most 1600 CSS pixels wide.

### Animations and offline use

Animations follow the system's reduced-motion preference on first use. The setting controls walking figures, urgency glows, row changes, notice transitions, and the live signal. With animations off, the board looks the same, with still pictograms and the same row tints (grey for “too late”, increasing red as the time to leave nears), steady. Late minutes are red and early minutes green in both modes.

The service worker caches the app shell and assets for offline use. Departure and search requests still go to the server. An open app can continue showing its last received departures when a request fails.

### Offline timetable

Like the panel, the app keeps each saved stop's timetable for the next two weeks. When there is no live board, or departure requests fail and the last board has gone stale, it shows departures from the timetable, marked **Offline · Schedule**, with the time of the last live data. It asks for each stop's timetable about twice a day; the service worker keeps the last one, so it is there after a restart without network or server too.

The relay downloads NVBW's GTFS timetable for DING into `PUBLIC_WEB_DATA/timetable` at start and checks it daily (unchanged files cost a `304`). `/api/v1/timetable?stop=<id>` reads one stop from it, limited to the services running from yesterday for 15 days, and keeps up to 300 stops in memory for six hours. Reading goes through the whole archive, one stop at a time. Without a data directory, or with `PUBLIC_WEB_TIMETABLE=off`, there is no offline timetable.

## DING relay

| Endpoint                                     | Purpose                         | Cache                                                                                                                               |
| -------------------------------------------- | ------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `/api/v1/departures?stop=<id>&lang=<de\|en>` | Departure monitor               | Shared per stop and language for 1–15 minutes, by the next departure (see below). Kept 10 minutes longer as stale fallback.         |
| `/api/v1/swu?stop=<id>`                      | SWU live departures             | Like departures: 1–15 minutes by the next departure, at most one SWU request per stop and minute. 404 for stops SWU does not serve. |
| `/api/v1/stops?q=<name>&lang=<de\|en>`       | Stop search for 2–60 characters | Shared per query and language for one hour.                                                                                         |
| `/api/v1/status`                             | Server counters for diagnostics | Uncached.                                                                                                                           |

The [API versioning guide](api.md) describes the version header and compatibility rules.

The board scrolls to later departures: wheel, vertical swipe, or arrow up and down, Page up and Page down. A scrolled board shows a **to top** button with the number of rows skipped. Home or that button returns to the next departures, and so does a minute without scrolling.

### Source monitoring

The relay tracks DING and SWU from every upstream answer. A source is down after three failed requests in a row and up again with the next good answer. SWU has no live data when every SWU stop answer has been empty for 10 minutes in service hours (05:00–01:00). The relay then answers `/api/v1/swu` with 503 and `Retry-After` for five minutes before it asks SWU again. Every `PUBLIC_WEB_PROBE_SECONDS`, it checks DING with a stop search when no request reached DING meanwhile, and it reads SWU's vehicle list for the diagnostics.

API answers carry `x-source-ding` and, with SWU on, `x-source-swu`: the state (`unknown`, `up`, `no_live_data`, `down`) and `since=<RFC 3339 time>`. Missing real-time data is shown quietly. On stops in SWU's network the board's live marker reads **Live · no SWU** while SWU is down, has no live data, or fails for the stop, and the footer notes **No SWU real-time information since …**. Stops outside SWU's network rely on DING alone and never show either. While DING is down, the footer notes **DING real-time information down since …** and the board shows the timetable. The diagnostics page lists state, last good answer, availability over 24 hours, and the last outages of both sources.

The collector keeps the same record for the panel. The local diagnostics page shows it under **Data sources**. The e-paper panel uses the same live marker and shows DING outages as offline with the timetable; the local pages carry the same footer note.

The diagnostics page shows this browser's anonymous client ID, per stop whether SWU times are available and how many departures use them, and the relay's DING and SWU response times, last errors, requested pauses, and requests refused for too many requests.

### SWU live times

For stops in Ulm (`de:08421:…`) and Neu-Ulm (`de:09775:…`), the app also asks `/api/v1/swu` and lays SWU's actual departure times over DING's predictions. A row takes SWU's time when line, scheduled time, and platform match. Cancellations and other operators' services keep DING's data. Without SWU, the app shows DING's times.

SWU names the vehicle on each departure. The board shows its number in the "Vehicle" column, followed by a leaf: green for electric (trams and electric buses), blue for hybrid, brown for combustion only. SWU's vehicle list has no drive field, so the relay reads it from the vehicle category and the model name (`eCitaro`, `Hybrid`; any other model counts as combustion) and serves the result at `/api/v1/swu/vehicles`. Without a number or a known drive nothing is drawn. The upright board leaves the column out where the row has no room. The settings page explains the leaves, and screen readers get the number and drive from the board's text.

The relay reads SWU's stop list daily to map DING stop IDs to SWU stop numbers and has its own request budget and backoff for SWU. Set `PUBLIC_WEB_SWU_BASE=off` to turn SWU off.

The relay forwards the chosen language to DING and asks the [fallback server](configuration.md#data-sources-and-fallback) when DING fails. It serves gzip when the client accepts it and shares upstream requests for matching concurrent queries. Each endpoint cache allows up to 512 entries and 16 MiB across plain and gzip copies.

### Request and cache tiers

The relay asks DING for a stop at most once a minute, in any language. Within that minute, other requests for the stop get the cached answer, or the other language's answer marked `x-stale`. Every answer carries `x-refresh-after`, the seconds until the relay's copy goes stale, and the app does not ask again before then.

| Next departure (relay) / time until leaving (app) | Relay cache TTL | App polling on a board | App polling on the overview |
| ------------------------------------------------- | --------------- | ---------------------- | --------------------------- |
| Under 20 minutes                                  | 1 minute        | 1 minute               | 2 minutes                   |
| 20–45 minutes                                     | 2 minutes       | 2 minutes              | 2 minutes                   |
| 45–90 minutes                                     | 5 minutes       | 5 minutes              | 5 minutes                   |
| Over 90 minutes, or none                          | 15 minutes      | 15 minutes             | 15 minutes                  |

Neither waits past the moment the next departure comes within 20 minutes, and neither waits less than one minute. The relay counts any non-cancelled departure at the stop. The app counts the filtered departures it shows, minus the walking time. Failures double the app's wait up to 15 minutes. Hidden tabs do not poll.

The relay allows four upstream requests at once, with a burst allowance of 90 and a refill rate of 90 per minute. It accepts both forms of `Retry-After` and caps the wait at one hour. Each client has a burst allowance of 30 API requests and a refill rate of one per second. The app polls according to the tiers above and backs off after failures.

## Usage and logs

Each browser makes a random ID once, keeps it in local storage, and sends it as `X-Client-Id` with every API request. The relay keeps only a salted hash of it, never the ID or an IP address, and forgets a hash after 31 days. It counts distinct users over the last hour, day, week, and 30 days.

| File in `PUBLIC_WEB_DATA` | Content                                                                                                         |
| ------------------------- | --------------------------------------------------------------------------------------------------------------- |
| `access.log`              | One line per API request: time, status, path, duration, cache outcome (`hit`, `fetched`, `stale`), client hash. |
| `metrics.log`             | One JSON line per summary period, also printed to the service log as `metrics {…}`.                             |
| `usage.json`              | The salt and the client hashes with their last visit, saved with each summary.                                  |

Both logs rotate at 5 MiB and keep five older files, so each stays below 30 MiB. A summary holds the requests by endpoint and status, cache hits, distinct users, requests per user (maximum, mean, median), DING and SWU requests with failures and mean response times, and the distinct users per hour, day, week, and month.

The diagnostics page shows the distinct-user counts and the last summary's totals. These are aggregates only. API answers carry `X-Cache` with the cache outcome.

Read the logs with `docker compose logs public-web | grep metrics`, or copy a file out with `docker compose cp public-web:/data/access.log .`.

## Deploy the public app

Set `COMPOSE_PROFILES=public` in `.env` and run `docker compose up -d`. Use HTTPS through a reverse proxy for installation and offline use. Browsers also support these features on localhost.

| Variable                     | Default          | Meaning                                                                                                             |
| ---------------------------- | ---------------- | ------------------------------------------------------------------------------------------------------------------- |
| `PUBLIC_WEB_PUBLISH`         | `127.0.0.1:8090` | Host address and port for the public app.                                                                           |
| `PUBLIC_WEB_PROXY`           | `direct`         | `direct` uses the peer IP. `cloudflare` uses `CF-Connecting-IP`. `forwarded` uses the last `X-Forwarded-For` entry. |
| `PUBLIC_WEB_TRUSTED_PROXIES` | Empty            | Comma-separated literal IP addresses of the immediate proxy peers. Required in proxy modes.                         |
| `PUBLIC_WEB_SWU_BASE`        | Empty            | Empty uses SWU's public API. `off` turns SWU live times off.                                                        |
| `PUBLIC_WEB_METRICS_SECONDS` | `900`            | Seconds between usage summaries in the log, from 10 to 86400.                                                       |
| `PUBLIC_WEB_PROBE_SECONDS`   | `300`            | Seconds between DING and SWU availability checks, from 10 to 3600.                                                  |
| `PUBLIC_WEB_TIMETABLE`       | NVBW's DING GTFS | Address of the GTFS archive for offline boards, or `off`.                                                           |
| `PUBLIC_WEB_DATA`            | `/data`          | Directory for the usage logs and client counts. `off`, or a directory that cannot be written, keeps them in memory. |

For a native run outside Compose, set `PUBLIC_WEB_LISTEN` to the listening address and `PUBLIC_WEB_ROOT` to the directory containing the [built app](development.md#build-the-public-app). The defaults are `127.0.0.1:8090` and `/app`.

### Cloudflare Tunnel

Use `ding-departures.the-jjm.dev` as the public hostname. Redirect `dd.the-jjm.dev` to it if you configure the alternate name. Keeping one origin ensures the browser shares the same settings and offline assets.

For `cloudflared` on the Docker host, publish the app on `127.0.0.1:8090` and point the tunnel at `http://127.0.0.1:8090`. Set `PUBLIC_WEB_PROXY=cloudflare` and configure the immediate source address seen by the app. A native app normally sees `127.0.0.1`. When the published port is forwarded through the Docker bridge, inspect the gateway of the public app container.

```sh
docker inspect --format '{{range .NetworkSettings.Networks}}{{.Gateway}}{{end}}' "$(docker compose ps -q public-web)"
```

For containerized `cloudflared`, use the app's private network and trust the proxy container's address. Keep the origin private and preserve the API and service-worker cache headers at the edge.
