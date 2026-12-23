# Operations

## Run the services

Create the files described in [Configuration](configuration.md) before starting Compose. The profile list in `.env` determines which services start.

```sh
docker compose up -d
docker compose ps
docker compose logs -f
```

Override the profiles for one command by setting `COMPOSE_PROFILES` in the shell.

```sh
COMPOSE_PROFILES=web,panel,public docker compose up -d
```

Use the build overlay for images built from the checkout. Combine it with the [clock synchronization overlay](hardware.md#synchronize-the-clock) when needed.

```sh
docker compose -f compose.yaml -f compose.build.yaml up --build -d
```

To stop all services, run `docker compose --profile '*' down`. Keep the Compose project name consistent to reuse its volumes.

## Container images

CI publishes the `collector`, `web`, `spi`, and `public-web` images under `ghcr.io/jjm-one/ding-departures-<service>`. Pull the configured tag and recreate the containers with these commands.

```sh
docker compose pull
docker compose up -d
```

Set `DING_IMAGE_TAG=sha-<commit>` in `.env` to run a specific revision. Authenticate with `docker login ghcr.io` for private packages. Set `DING_IMAGE_PREFIX` to use a different registry path.

## Data and health

The collector shares the dataset and cached GTFS timetable through the `board-data` volume. It adjusts the polling interval to the departure horizon, applies upstream backoff, and checks for timetable updates daily. If DING fails, the collector asks the [fallback server](configuration.md#data-sources-and-fallback); if that fails too, the local board and panel use the cached timetable.

The `panel-state` volume stores the panel heartbeat and refresh metadata, and the requests from the diagnostics page's panel buttons. The e-paper service uses its own device mappings and has no network connection.

Docker invokes `/service --health` in each container. The collector checks dataset freshness, the panel checks its heartbeat, and the web services check their HTTP endpoints. A service can report degraded data while still passing its container health check.

The local board exposes diagnostics at `/debug` and `/api/v1/diagnostics`. They report service health, per-source availability and request counts, per-stop answer quality, render times, system metrics, clock status, and timetable checks.

## Panel simulation

Open `/panel` on the local board to see how the current dataset would refresh over the next hour. The simulation shares the panel's planner and uses the reported panel mode or the defaults for the selected model. On a Raspberry Pi a run can take up to a minute; the page shows how long it has been waiting, and says so when there is no data yet or the Pi's clock is not synchronized.

- Choose live, 10×, or 60× playback, drag the timeline, or select a refresh from the list.
- Full and fast refreshes show a flash and then the red ink. Partial refreshes update only the highlighted windows.
- The server reuses matching runs while at least half the timeline remains. It retains six runs so open viewers can continue fetching frames.

Refresh waveforms and durations in the simulation are approximations.

## Troubleshooting

| Symptom                                           | Check                                                                      |
| ------------------------------------------------- | -------------------------------------------------------------------------- |
| DING rejects a stop                               | Verify the DING ID in `stations.json` or the public app's Settings.        |
| Panel startup fails                               | Confirm SPI is enabled and both devices are mapped.                        |
| Local board responds with HTTP 403                | Add the browser's hostname or IP to `WEB_ALLOWED_HOSTS`.                   |
| Local board is unreachable from the LAN           | Check the [local network settings](configuration.md#local-network-access). |
| Public viewers share a rate limit through a proxy | Check the proxy mode and immediate peer in `PUBLIC_WEB_TRUSTED_PROXIES`.   |

Use `docker compose logs <service>` to inspect a specific service.
