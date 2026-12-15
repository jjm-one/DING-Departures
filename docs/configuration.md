# Configuration

Use `stations.json` for the local browser board and e-paper panel, and `.env` for deployment settings. Viewers of the public app choose their stops and filters in the app's Settings.

## Stops

Copy [stations.example.json](../stations.example.json) to `stations.json`. Set `schema` to `ding-departures.stations` and `version` to `1`. The `stations` array and each station's DING ID are required. The collector rejects unknown schema identifiers and versions. See the [v1 JSON Schema](../schemas/stations/v1.schema.json) for the available fields and enumerated values. The collector accepts 1–16 distinct stops. It rejects unknown fields.

```json
{
  "schema": "ding-departures.stations",
  "version": 1,
  "stations": [{ "id": "de:08421:1350" }]
}
```

| Station field       | Default                    | Meaning                                                                                                                                   |
| ------------------- | -------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `id`                | Required                   | DING stop ID.                                                                                                                             |
| `name`              | DING stop name             | Display name.                                                                                                                             |
| `lines`             | All services               | Line-to-destination map. An empty destination list includes every direction for that line.                                                |
| `default`           | `false`                    | Initial panel stop. Otherwise the panel starts with the first stop.                                                                       |
| `leave_in`          | Omitted                    | Walking guidance for this stop.                                                                                                           |
| `leave_in.minutes`  | Required within `leave_in` | Walking time from 0 to 120 minutes, including a boarding buffer.                                                                          |
| `leave_in.enabled`  | `true`                     | Shows walking guidance and applies the configured walking time. Set to `false` to retain the time in the file while turning off guidance. |
| `leave_in.too_late` | `remove`                   | `remove` hides departures you can no longer reach. `keep` shows them until departure time.                                                |

A filter such as `{"2":["Kuhberg"],"5":[],"N*":[]}` shows line 2 towards Kuhberg, line 5 in all directions, and all night lines. Use `*` to match any line. Destination filters match parts of the destination name after case, spacing, and Unicode normalization.

## Display settings

Add an optional `display` object at the top level of `stations.json`.

| Field                  | Default    | Meaning                                                                                                                 |
| ---------------------- | ---------- | ----------------------------------------------------------------------------------------------------------------------- |
| `language`             | `de`       | Use `de` or `en` for the board and diagnostics. DING receives the same language preference for service notices.         |
| `palette`              | `tricolor` | Choose `tricolor`, `grayscale`, or `monochrome`. Match the palette to the panel.                                        |
| `rotation_seconds`     | `20`       | Seconds per stop on the local browser board, from 5 to 3600.                                                            |
| `panel.switch_seconds` | Omitted    | Seconds between automatic stop changes on the panel, from 30 to 86400.                                                  |
| `panel.sort`           | `true`     | Shows reordered departures on the next panel refresh. Set to `false` to keep rows in place until the next full refresh. |
| `walk_lead_minutes`    | `10`       | Minutes before leaving when the seated figure starts walking, from 0 to 120. Applies to all stops.                      |
| `run_minutes`          | `1`        | Optional. Minutes the board shows RUN after the time to leave, from 0 to 10, before “too late”. 0 skips RUN. All stops. |

Older files may still set `leave_in.walk_lead_minutes` per stop. It is read only when `display.walk_lead_minutes` is missing, and the first stop's value then applies to all stops.

Apply station and display settings with `docker compose up -d --force-recreate collector`. See the [panel guide](hardware.md#several-stops) for manual stop switching.

## Deployment settings

Copy [.env.example](../.env.example) to `.env` and uncomment the overrides you need.

| Variable            | Default                           | Meaning                                                                                              |
| ------------------- | --------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `COMPOSE_PROFILES`  | `web` in the example file         | Any comma-separated combination of `web`, `panel`, and `public`.                                     |
| `STATIONS_FILE`     | `./stations.json`                 | Host path to the local station configuration.                                                        |
| `DING_IMAGE_PREFIX` | `ghcr.io/jjm-one/ding-departures` | Registry path for the service images.                                                                |
| `DING_IMAGE_TAG`    | `latest`                          | Image tag. Use `sha-<commit>` to pin the services to one commit.                                     |
| `WEB_PUBLISH`       | `127.0.0.1:8080`                  | Host address and port for the local board. Write IPv6 addresses with brackets, such as `[::1]:8080`. |
| `WEB_ALLOWED_HOSTS` | Empty                             | Comma-separated hostname and IP allowlist. Loopback hosts always work. Use `*` to allow any host.    |
| `WEB_PREVIEW`       | `panel`                           | `panel` displays panel pixels. `smooth` displays anti-aliased greys.                                 |

The [panel guide](hardware.md) documents `EPD_*` settings. The [public app guide](public-web.md#deploy-the-public-app) documents `PUBLIC_WEB_*` settings.

## Local network access

Use the default loopback binding for host-only access. For LAN access, set `WEB_PUBLISH` to the Pi's LAN address and port and add the hostname or IP used in browser URLs to `WEB_ALLOWED_HOSTS`. For example, use `WEB_PUBLISH=192.168.1.20:8080` and `WEB_ALLOWED_HOSTS=raspberrypi.local,192.168.1.20` when those addresses match your network.

For access through a reverse proxy, keep the loopback binding and forward to the local board. Add the public-facing hostname to the allowlist if the proxy preserves it. Keep diagnostics and the dataset within the private network or behind proxy authentication.

For a native run outside Compose, set `WEB_LISTEN` to the listening address. It defaults to `127.0.0.1:8080`.
