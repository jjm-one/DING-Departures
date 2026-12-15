# Board design

DING Departures uses one renderer for the local board, the public app, and the e-paper panel. The standard layout uses an 800 × 480 grid. The public app uses a 400-pixel-wide portrait layout on upright phones.

## Board layout

| Area       | Contents                                                                                                                                     |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| Header     | Stop name, clock, service lines, walking time, data status, and time of the last data. Dots indicate the active stop when the board rotates. |
| Departures | Line, destination, platform, planned time, and live status.                                                                                  |
| Leave in   | Whole minutes until it is time to walk. Appears when walking guidance is enabled for the stop.                                               |
| Notices    | DING service notices with a current-page/total-pages counter.                                                                                |

Live departures show whether the service is on time (`pünktlich`), late (`+n min`), early (`−n min`), or cancelled. Departures without live data, from the offline timetable, or from stale data show `laut Plan` with the scheduled time. Red marks delays, early departures, and cancellations. Cancelled rows also use a strikethrough.

## Walking guidance

For a target walking time of 14:30, the board shows two minutes from 14:27, one minute from 14:28, **JETZT** from 14:29, **RENN** from 14:30, and **zu knapp** from 14:31. RENN lasts one minute by default; `display.run_minutes` (local) or **Show “run”** (public app) changes it, and 0 skips it. A red outline marks the urgency interval. The local board and panel use the station's `leave_in.too_late` policy to determine when an unreachable departure leaves the board.

The panel uses a calm layout at slower [refresh rates](hardware.md#refresh-pace). It omits the clock and shows the time to leave, such as **Los um 14:30**. The public app can [animate walking cues and transitions](public-web.md#animations-and-offline-use).

The walking figure starts at the configured lead time before leaving. The web pages show the project credits in their footers.

## Rendering

Inter Regular and Bold use tabular figures and optical sizes matched to the text scale. Line, platform, and urgency badges use consistent corner radii and stroke widths. Black carries the primary information, and red marks urgency, service notices, and disruptions.

`harfrust` shapes text, `skrifa` hints glyphs, and `tiny-skia` draws vector paths. The panel output maps the result to the available inks. The browser preview can render at higher pixel density and use smooth greys when configured with `WEB_PREVIEW=smooth`.
