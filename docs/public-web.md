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

Enter a walking time and enable **Show Leave in** for the stop. Use the walking-figure setting to choose how many minutes before leaving the seated figure switches to walking. Disable the switch to retain the saved time and show departures without walking cues. With guidance enabled, **Hide “too late”** controls early removal of departures you can no longer reach.

### Navigate the board

Use the notice buttons, arrow keys, or a swipe to change notice pages. Use the pause button or space bar to pause automatic paging. Notice pages advance every ten seconds while playback is active. The page counter stays fixed in place while the message text slides. A different notice heading cross-fades in place.

The board uses a portrait layout on upright phones. On other screens it keeps the panel's 5:3 proportions or grows vertically to show more departures, up to 1600 layout pixels.

### Animations and offline use

Animations follow the system's reduced-motion preference on first use. The setting controls walking figures, urgency glows, row changes, notice transitions, and the live signal. With animations off, the board uses still pictograms and urgency outlines.

The service worker caches the app shell and assets for offline use. Departure and search requests still go to the server. An open app can continue showing its last received departures when a request fails.

## DING relay

| Endpoint                                     | Purpose                         | Cache                                                                                                         |
| -------------------------------------------- | ------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `/api/v1/departures?stop=<id>&lang=<de\|en>` | Departure monitor               | Shared per stop and language for 20 seconds. Answers remain eligible for stale fallback for up to 10 minutes. |
| `/api/v1/stops?q=<name>&lang=<de\|en>`       | Stop search for 2–60 characters | Shared per query and language for one hour.                                                                   |
| `/api/v1/status`                             | Server counters for diagnostics | Uncached.                                                                                                     |

The [API versioning guide](api.md) describes the version header and compatibility rules.

The relay forwards the chosen language to DING. It serves gzip when the client accepts it and shares upstream requests for matching concurrent queries. Each endpoint cache allows up to 512 entries and 16 MiB across plain and gzip copies.

The relay allows four upstream requests at once, with a burst allowance of 90 and a refill rate of 90 per minute. It accepts both forms of `Retry-After` and caps the wait at one hour. Each client has a burst allowance of 30 API requests and a refill rate of one per second. The app polls at intervals of 30 seconds to two minutes depending on board activity and departure times, and backs off after failures.

## Deploy the public app

Set `COMPOSE_PROFILES=public` in `.env` and run `docker compose up -d`. Use HTTPS through a reverse proxy for installation and offline use. Browsers also support these features on localhost.

| Variable                     | Default          | Meaning                                                                                                             |
| ---------------------------- | ---------------- | ------------------------------------------------------------------------------------------------------------------- |
| `PUBLIC_WEB_PUBLISH`         | `127.0.0.1:8090` | Host address and port for the public app.                                                                           |
| `PUBLIC_WEB_PROXY`           | `direct`         | `direct` uses the peer IP. `cloudflare` uses `CF-Connecting-IP`. `forwarded` uses the last `X-Forwarded-For` entry. |
| `PUBLIC_WEB_TRUSTED_PROXIES` | Empty            | Comma-separated literal IP addresses of the immediate proxy peers. Required in proxy modes.                         |

For a native run outside Compose, set `PUBLIC_WEB_LISTEN` to the listening address and `PUBLIC_WEB_ROOT` to the directory containing the [built app](development.md#build-the-public-app). The defaults are `127.0.0.1:8090` and `/app`.

### Cloudflare Tunnel

Use `ding-departures.the-jjm.dev` as the public hostname. Redirect `dd.the-jjm.dev` to it if you configure the alternate name. Keeping one origin ensures the browser shares the same settings and offline assets.

For `cloudflared` on the Docker host, publish the app on `127.0.0.1:8090` and point the tunnel at `http://127.0.0.1:8090`. Set `PUBLIC_WEB_PROXY=cloudflare` and configure the immediate source address seen by the app. A native app normally sees `127.0.0.1`. When the published port is forwarded through the Docker bridge, inspect the gateway of the public app container.

```sh
docker inspect --format '{{range .NetworkSettings.Networks}}{{.Gateway}}{{end}}' "$(docker compose ps -q public-web)"
```

For containerized `cloudflared`, use the app's private network and trust the proxy container's address. Keep the origin private and preserve the API and service-worker cache headers at the edge.
