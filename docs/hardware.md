# E-paper hardware

## Choose a panel

Enable SPI with `sudo raspi-config` and set `EPD_PANEL` to match the model on the panel label.

| `EPD_PANEL`          | Waveshare model           | Resolution | Inks                                        | Typical full refresh | Typical partial refresh |
| -------------------- | ------------------------- | ---------- | ------------------------------------------- | -------------------- | ----------------------- |
| `waveshare-7.5-b-v2` | 7.5-inch HAT (B) V2 or V3 | 800 × 480  | Black, white, red                           | 26 s or 16 s fast    | 1.5 s, black/white      |
| `waveshare-7.5-b-v1` | 7.5-inch HAT (B) V1       | 640 × 384  | Black, white, red                           | 31 s                 | Unavailable             |
| `waveshare-7.5-v2`   | 7.5-inch HAT V2           | 800 × 480  | Black, white, four greys on supported units | 4 s or 1.5 s fast    | 0.4 s                   |
| `waveshare-7.5-v1`   | 7.5-inch HAT V1           | 640 × 384  | Black, white                                | 6 s                  | Unavailable             |

The default is `waveshare-7.5-b-v2`. Refresh times are typical values and increase when the panel is cold. Set `display.palette` in `stations.json` to match the panel. The service uses the closest supported palette.

## Wire the panel

Set device paths and BCM GPIO numbers in `.env`. Compose gives the panel service access to the configured SPI and GPIO devices.

| Variable          | Default          | Purpose                                                                                                                |
| ----------------- | ---------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `EPD_SPI_DEVICE`  | `/dev/spidev0.0` | SPI device with CE0.                                                                                                   |
| `EPD_GPIO_DEVICE` | `/dev/gpiochip0` | GPIO chip device.                                                                                                      |
| `EPD_RESET_GPIO`  | `17`             | Reset.                                                                                                                 |
| `EPD_DC_GPIO`     | `25`             | Data/command.                                                                                                          |
| `EPD_BUSY_GPIO`   | `24`             | Busy signal.                                                                                                           |
| `EPD_POWER_GPIO`  | `18`             | Power switch. Use `none` for hardware without one.                                                                     |
| `EPD_BUTTON_GPIO` | `none`           | Optional next-stop button. Wire the selected GPIO to ground through the button. The service uses the internal pull-up. |

### Several stops

The panel starts on the station marked `"default": true`, or the first station in the list. A button press switches to the next stop with a full refresh. Set `display.panel.switch_seconds` for automatic rotation. Timer-driven full refreshes respect the panel cooldown.

## Refresh policy

Use `EPD_REFRESH=auto` to enable partial refresh on panels that support it. Use `partial` or `full` to select the mode explicitly. `EPD_INTERVAL_SECONDS` sets the minimum interval. The defaults are 60 seconds with partial refresh and 180 seconds in full-refresh-only mode.

Automatic full refreshes are spaced by at least 180 seconds. On V2 panels, the controller uses fast refresh where appropriate and a conservative full sequence at startup and for periodic cleanup. The service records its last refresh so it can observe the cooldown across restarts.

### Refresh pace

With partial refresh, the panel refreshes every minute, so the clock, departure times and leave times are always current. It draws and plans the coming minute in the ten seconds before it and starts the refresh on the minute. Countdowns, "too late" and leaving rows change at each departure's own second, so the panel also refreshes within the minute when one of them changes, at least 15 seconds after the last refresh, as the browser shows it. Rows that read "too late" leave with the next refresh on stops that remove them. The collector asks DING at 40 seconds past the minute (and at 10 seconds when it asks every half minute), so the panel draws answers at most about 20 seconds old. Changed areas go to the panel as strips of at most 160 rows, each only as wide and tall as its changes, up to 16 per minute, top first: the clock and the next departures before later rows; anything left follows the next minute. Each strip gets a controller cycle of its own. Full refreshes keep at least three minutes apart.

Without partial refresh, the panel derives its pace from when a passenger needs to leave: every minute within 15 minutes of leaving (at least every three minutes, the panel's rest), every two and a half minutes within 25 minutes, and otherwise every five minutes. At slower rates it checks for data changes between refreshes and hides the clock.

### Partial refresh and red ink

Partial refresh changes black and white pixels in small windows clear of red. Red ink and stop changes require a full refresh. All content (clock, times, delays, leave times, pictograms, lines) is black, so it updates every minute; red only marks it, and red marks may lag behind by up to a panel rest. The planner groups red changes and periodic cleanup into full refreshes and turns notice pages on full refresh boundaries. `display.panel.sort` controls how eagerly the panel reflects departure order changes. See the [panel simulation](operations.md#panel-simulation) to inspect the planner's decisions.

| Refresh decision           | Rule                                                                                                                                                                                                                                |
| -------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Partial windows            | Use strips of at most 160 rows, up to 16 per refresh, top first, each in its own controller cycle, and keep them clear of visible red ink.                                                                                          |
| Red additions and movement | Content goes first: rows update at once by partial refresh, new red marks appear in black, and moved red marks stay behind. A full refresh brings the red once nothing else is pending, or after 45 seconds (and the panel's rest). |
| Red removal                | Wait up to three minutes (one panel rest) when a mark goes away. Data-driven changes such as delays or cancellations wait up to a minute.                                                                                           |
| Cleanup                    | Plan cleanup after 180 partial refreshes (`EPD_MAX_PARTIALS`) or an hour and combine it with a scheduled full refresh when possible.                                                                                                |
| Notices                    | Change pages during full refreshes. The planner considers a page change after three minutes and allows a dedicated refresh after six minutes.                                                                                       |

### Check and trigger refreshes

The local diagnostics page (`/debug`) shows the panel's refresh counts, the last full and partial refresh, the wiring, and its last 20 refreshes with their duration and the time the controller reported BUSY. A refresh with almost no BUSY time did not change the panel; the page flags it. **Planned refreshes** counts down to the next check and to the next partial, fast full and thorough full refresh, worked out ahead with the current data.

The buttons under **Control the e-paper** ask the panel service for:

- a thorough or fast full refresh, or a white panel; all wait for the panel's rest of 180 seconds, and the board returns after a clear with the next full refresh;
- partial refresh tests: a card with new text and the time shown for five seconds and removed, a window inverted for three seconds, or the last planned partial refresh undone and made again; tests are 20 seconds apart;
- the next stop.

The board writes requests to the `panel-requests` volume; the panel service only reads it. Only the page's own form, with its per-start token, may send them.

### Partial refresh variants

Waveshare's C and Python drivers send partial data differently. `EPD_PARTIAL_MODE` chooses how: `previous` (default) sends the previous image as old data, 1 for white; `white` sends all-white old data like the C driver; `inverted` sends all-`0xFF` old data and 1 for black like the Python driver. The partial tests take a variant from the page, so each can be tried before changing the setting.

`EPD_PARTIAL_CYCLE` chooses how strips share the controller: `window` (default) resets it and repeats the partial set-up before every strip; `shared` sets it up once per refresh, about 0.6 seconds faster per strip. The partial tests take a cycle from the page too; the activity table shows each strip's BUSY time, so a strip that did not refresh stands out.

If no variant changes the panel, use `EPD_REFRESH=full`: the panel then refreshes fully, at most every three minutes.

## Synchronize the clock

Enable the host's `systemd-timesyncd` service and use the time synchronization overlay on installations that rely on its sync marker.

```sh
sudo systemctl enable --now systemd-timesyncd.service
docker compose -f compose.yaml -f compose.ntp.yaml up -d
```

Keep the overlay in subsequent Compose commands for that installation.

## Start again after a restart

Every service has `restart: unless-stopped`: after a reboot or a restart of Docker, each container that was running comes back, and one you stopped by hand stays stopped. This holds with the time synchronization overlay too, which only adds a mount.

Docker must start after the clock service and the services need time to stop (a refresh of the panel takes up to two minutes). On a host with systemd:

```sh
sudo systemctl enable docker.service
sudo systemctl edit docker.service
```

```ini
[Unit]
After=systemd-timesyncd.service
Wants=systemd-timesyncd.service

[Service]
TimeoutStopSec=210
```

Shut down with `sudo shutdown -h now` or `sudo reboot`, not by cutting the power: a panel that loses power during a refresh can show a damaged image until the next full refresh.
