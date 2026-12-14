# DING Departures

<img src="app/static/icons/icon.svg" width="72" height="72" alt="DING Departures logo">

DING Departures shows live departures, service notices, and when to leave for stops in the DING transit network around Ulm. It runs in a browser, as an installable web app, and on a Raspberry Pi with a Waveshare e-paper panel.

[Open the public app](https://ding-departures.the-jjm.dev/)

## Run locally

Use Docker Engine 28 or newer with Docker Compose on 64-bit Raspberry Pi OS or x86-64 Linux. From the repository root, create the configuration files and start the local browser board.

```sh
cp .env.example .env
cp stations.example.json stations.json
docker compose up -d
```

Open the [local board](http://127.0.0.1:8080), [panel simulation](http://127.0.0.1:8080/panel), or [diagnostics](http://127.0.0.1:8080/debug). Set the stops in `stations.json` and choose the services with `COMPOSE_PROFILES` in `.env`.

| Profile  | Purpose                                                              |
| -------- | -------------------------------------------------------------------- |
| `web`    | Local browser board, panel simulation, and diagnostics on port 8080. |
| `panel`  | E-paper output on a Raspberry Pi with SPI enabled.                   |
| `public` | Installable web app on port 8090. Viewers select stops in the app.   |

The local board and panel share a collector and can fall back to a cached timetable.

Departures come from DING. For services run by SWU Verkehr in Ulm and Neu-Ulm, live times from SWU's open [mobility API](https://api.swu.de/mobility/) (CC0) replace DING's predictions, to the second and including early running.

## Documentation

| Guide                                  | Contents                                                                 |
| -------------------------------------- | ------------------------------------------------------------------------ |
| [Configuration](docs/configuration.md) | Stops, departure filters, deployment settings, and local network access. |
| [Public web app](docs/public-web.md)   | Viewer settings, offline use, and Cloudflare Tunnel.                     |
| [Hardware](docs/hardware.md)           | Waveshare models, GPIO wiring, refresh policy, and time synchronization. |
| [Operations](docs/operations.md)       | Starting services, container images, diagnostics, and health.            |
| [API and schema versions](docs/api.md) | Versioned endpoints, responses, and stored formats.                      |
| [Design](docs/design.md)               | Board layout, departure states, and rendering.                           |
| [Development](docs/development.md)     | Source layout, build commands, scripts, and tests.                       |

## License

DING Departures uses the LGPL-3.0-only license. See [LICENSE](LICENSE), [COPYING](COPYING), and the [third-party notices](THIRD_PARTY.md).
