# API and schema versions

## HTTP API

Public API requests may carry `X-Client-Id`, 32 hex digits a browser makes once, so the relay can count distinct users. Answers from the relay's caches carry `X-Cache: hit`, `fetched`, or `stale`.

Use the version in the URL to choose the request and response contract. Responses from the v1 handlers carry `X-API-Version: 1`, including errors. An unsupported URL version returns HTTP 404. The health endpoint at `/health` remains available for probes.

| App    | GET endpoint                                          | Response                                                              |
| ------ | ----------------------------------------------------- | --------------------------------------------------------------------- |
| Public | `/api/v1/departures?stop=<id>&lang=<de\|en>`          | DING departure JSON.                                                  |
| Public | `/api/v1/swu?stop=<id>`                               | SWU departure JSON for a DING stop ID; 404 outside SWU's network.     |
| Public | `/api/v1/swu/vehicles`                                | SWU vehicles by number: `electric`, `hybrid` or `combustion`.                           |
| Public | `/api/v1/timetable?stop=<id>`                         | The stop's GTFS timetable for 15 days from yesterday; 503 until read. |
| Public | `/api/v1/stops?q=<name>&lang=<de\|en>`                | DING stop-search JSON.                                                |
| Public | `/api/v1/status`                                      | Relay diagnostics JSON with `api_version`.                            |
| Local  | `/api/v1/dataset`                                     | Dataset JSON with its own `schema` and `version`.                     |
| Local  | `/api/v1/diagnostics`                                 | Local diagnostics JSON with `api_version`.                            |
| Local  | `/api/v1/frame?scale=<n>&stop=<id>`                   | PNG frame. Both query parameters are optional.                        |
| Local  | `/api/v1/panel/simulation?panel=<model>&fresh=<bool>` | Timeline JSON with `api_version`. Both query parameters are optional. |
| Local  | `/api/v1/panel/frame/<generation>/<index>`            | Run-length encoded panel frame for that timeline generation.          |
| Both   | `/api/v1/health`                                      | Plain-text health probe.                                              |

The relay forwards the upstream DING JSON body as received. Use the response header to identify the relay contract for those responses. Relay API answers also carry `x-source-ding` and `x-source-swu` (`<state>; since=<RFC 3339>`), and the status response has a `sources` object with both sources' state, last good answer, availability, and outages. The public status response's `version` is the software version. Its `api_version` identifies the API contract.

The unversioned endpoints are aliases for the v1 handlers, for installed clients. An incompatible revision gets its own route prefix; each served version keeps its URLs and response semantics.

## Stored formats

| Format                   | Schema and version                                                                                                         |
| ------------------------ | -------------------------------------------------------------------------------------------------------------------------- |
| Station configuration    | `ding-departures.stations`, version 2; version 1 is still read. See the [JSON Schema](../schemas/stations/v2.schema.json). |
| Shared departure dataset | `ding-station-display.dataset`, version 2.                                                                                 |
| Offline timetable cache  | `ding-station-display.timetable`, version 1.                                                                               |
| Panel status             | `ding-station-display.panel`, version 1.                                                                                   |
| Panel refresh cooldown   | Version 1 in the panel state file.                                                                                         |
| Browser settings         | Version 1 under the `ding-departures.settings.v1` browser storage key.                                                     |

Readers check the schema identifier and format version and refuse other versions; the collector rewrites the dataset at its next write. Keep incompatible disk formats in separate files when running different service versions against the same volume. Use a separate browser storage key for an incompatible settings revision. The public app reads settings from its original storage key until a versioned copy is saved.
