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

The panel derives its pace from when a passenger needs to leave. It refreshes every minute within 15 minutes of leaving, every two and a half minutes within 25 minutes, and otherwise every five minutes. At slower rates it checks for data changes between refreshes.

### Partial refresh and red ink

Partial refresh changes black and white pixels in small windows clear of red. Red ink and stop changes require a full refresh. The planner groups red changes and periodic cleanup into full refreshes, holds row order when moving rows would leave inconsistent red pixels, and turns notice pages on full refresh boundaries. `display.panel.sort` controls how eagerly the panel reflects departure order changes. See the [panel simulation](operations.md#panel-simulation) to inspect the planner's decisions.

| Refresh decision           | Rule                                                                                                                                          |
| -------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| Partial windows            | Use up to six windows per refresh and keep them clear of visible red ink.                                                                     |
| Red additions and movement | Wait for a full refresh. A new red mark can appear in black while the panel waits.                                                            |
| Red removal                | Wait up to ten minutes when a mark goes away. Data-driven changes such as delays or cancellations allow up to five minutes.                   |
| Cleanup                    | Plan cleanup after ten partial refreshes or an hour and combine it with a scheduled full refresh when possible.                               |
| Notices                    | Change pages during full refreshes. The planner considers a page change after three minutes and allows a dedicated refresh after six minutes. |

### Check and trigger refreshes

The local diagnostics page (`/debug`) shows the panel's refresh counts, the last full and partial refresh, the wiring, and its last 20 refreshes with their duration and the time the controller reported BUSY. A refresh with almost no BUSY time did not change the panel; the page flags it.

The buttons under **Control the e-paper** ask the panel service for a thorough or fast full refresh, a partial refresh test, or the next stop. Full refreshes wait for the panel's rest of 180 seconds. The partial test inverts a black-and-white window for three seconds and restores it, so both directions of partial refresh show. Only forms of the page itself may send requests; the local board needs write access to the `panel-state` volume for them.

## Synchronize the clock

Enable the host's `systemd-timesyncd` service and use the time synchronization overlay on installations that rely on its sync marker.

```sh
sudo systemctl enable --now systemd-timesyncd.service
docker compose -f compose.yaml -f compose.ntp.yaml up -d
```

Keep the overlay in subsequent Compose commands for that installation.
