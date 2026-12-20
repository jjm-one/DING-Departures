// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! The panel driver over Linux SPI and GPIO.

use super::{LARGE, Model, PartialCycle, PartialMode, Region};
use crate::render::{ACCENT, BLACK, Resolution, WHITE};
use anyhow::{Context, Result, bail, ensure};
use gpiocdev::{Request, line::Value};
use spidev::{SpiModeFlags, Spidev, SpidevOptions};
use std::{
    io::Write,
    path::Path,
    thread,
    time::{Duration, Instant},
};

impl Region {
    fn entire(resolution: Resolution) -> Self {
        Self {
            left: 0,
            top: 0,
            right: resolution.width,
            bottom: resolution.height,
        }
    }
    fn stride(self) -> usize {
        (self.right - self.left) / 8
    }
    fn len(self) -> usize {
        self.stride() * (self.bottom - self.top)
    }

    /// Whether any pixel of `pixels` inside this window is the accent ink.
    fn has_accent(self, pixels: &[u8], width: usize) -> bool {
        (self.top..self.bottom)
            .any(|y| pixels[y * width + self.left..y * width + self.right].contains(&ACCENT))
    }

    fn fits(self, resolution: Resolution) -> bool {
        self.left < self.right
            && self.right <= resolution.width
            && self.top < self.bottom
            && self.bottom <= resolution.height
            && self.left.is_multiple_of(8)
            && self.right.is_multiple_of(8)
    }
}

impl Model {
    /// UC8179-class controllers report BUSY only after a status read (0x71).
    fn polls_status(self) -> bool {
        matches!(self, Self::ColorV2 | Self::MonoV2)
    }
}

/// One bit per pixel, most significant first: 1 where `ink` holds.
fn plane(
    pixels: &[u8],
    width: usize,
    region: Region,
    ink: impl Fn(u8) -> bool,
    invert: bool,
) -> Vec<u8> {
    let mut buffer = Vec::with_capacity(region.len());
    for y in region.top..region.bottom {
        for chunk in pixels[y * width + region.left..y * width + region.right]
            .as_chunks::<8>()
            .0
        {
            let byte = chunk
                .iter()
                .fold(0, |byte, &pixel| (byte << 1) | u8::from(ink(pixel)));
            buffer.push(if invert { !byte } else { byte });
        }
    }
    buffer
}

/// Four bits per pixel, two pixels per byte, as V1 controllers expect:
/// black 0, white 3, red 4 (red is black on the black/white panel).
fn nibbles(pixels: &[u8], red: bool) -> Vec<u8> {
    let code = |pixel: u8| match pixel {
        WHITE => 0x3,
        ACCENT if red => 0x4,
        _ => 0x0,
    };
    pixels
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[a, b]| code(*a) << 4 | code(*b))
        .collect()
}

/// GPIO lines the panel is wired to.
pub struct Pins {
    /// Reset (output).
    pub reset: u32,
    /// Data/command (output).
    pub dc: u32,
    /// Busy (input).
    pub busy: u32,
    /// Power switch (output), if any.
    pub power: Option<u32>,
}

/// How the driver reaches the panel; mocked in tests.
pub trait Interface {
    /// Sets the reset line.
    fn reset(&mut self, high: bool) -> Result<()>;
    /// Switches panel power, if there is a power line.
    fn power(&mut self, high: bool) -> Result<()>;
    /// Whether the controller is idle (BUSY released).
    fn ready(&mut self) -> Result<bool>;
    /// Sends bytes as data or as a command.
    fn write(&mut self, data: bool, bytes: &[u8]) -> Result<()>;
    /// Waits `ms` milliseconds.
    fn delay(&self, ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }
}

/// The panel on Linux SPI and GPIO character devices.
pub struct LinuxIo {
    spi: Spidev,
    reset: Request,
    dc: Request,
    busy: Request,
    power: Option<Request>,
}

impl LinuxIo {
    /// Opens the SPI device and requests the GPIO lines.
    pub fn open(spi_device: &Path, gpio_device: &Path, pins: Pins) -> Result<Self> {
        let mut lines = vec![pins.reset, pins.dc, pins.busy];
        lines.extend(pins.power);
        lines.sort_unstable();
        ensure!(
            !lines.windows(2).any(|pair| pair[0] == pair[1]),
            "GPIO pins must be distinct"
        );
        let output = |offset, value| -> Result<Request> {
            Ok(Request::builder()
                .on_chip(gpio_device)
                .with_consumer("stadtwerke-epd")
                .with_line(offset)
                .as_output(value)
                .request()?)
        };
        let mut spi = Spidev::open(spi_device)
            .context("open SPI device; enable SPI and check device mapping")?;
        spi.configure(
            &SpidevOptions::new()
                .bits_per_word(8)
                .max_speed_hz(4_000_000)
                .mode(SpiModeFlags::SPI_MODE_0)
                .build(),
        )?;
        let busy = Request::builder()
            .on_chip(gpio_device)
            .with_consumer("stadtwerke-epd")
            .with_line(pins.busy)
            .as_input()
            .request()?;
        Ok(Self {
            spi,
            reset: output(pins.reset, Value::Active)?,
            dc: output(pins.dc, Value::Inactive)?,
            busy,
            power: pins
                .power
                .map(|pin| output(pin, Value::Inactive))
                .transpose()?,
        })
    }
}

fn pin(high: bool) -> Value {
    if high { Value::Active } else { Value::Inactive }
}
impl Interface for LinuxIo {
    fn reset(&mut self, high: bool) -> Result<()> {
        Ok(self.reset.set_lone_value(pin(high))?)
    }
    fn power(&mut self, high: bool) -> Result<()> {
        if let Some(power) = &self.power {
            power.set_lone_value(pin(high))?;
        }
        Ok(())
    }
    fn ready(&mut self) -> Result<bool> {
        Ok(self.busy.lone_value()? == Value::Active)
    }
    fn write(&mut self, data: bool, bytes: &[u8]) -> Result<()> {
        self.dc.set_lone_value(pin(data))?;
        for chunk in bytes.chunks(4096) {
            self.spi.write_all(chunk)?;
        }
        Ok(())
    }
}

/// How a frame reaches the panel.
#[derive(Clone, Copy)]
pub enum Refresh<'a> {
    /// The panel's normal full refresh: slowest, cleans up best.
    Full,
    /// Waveshare's fast full refresh (V2 panels; the others fall back to
    /// `Full`): about 16 s instead of 26 s on the (B) V2/V3, 1.5 s instead
    /// of 4 s on the black-and-white V2, with a little more ghosting.
    Fast,
    /// Change only some windows, in black and white.
    Partial(Partial<'a>),
}

/// A partial update: the windows to change, one refresh cycle each within a
/// single wake-up, and what the panel shows now.
#[derive(Clone, Copy)]
pub struct Partial<'a> {
    /// Windows to change.
    pub regions: &'a [Region],
    /// What the panel shows now.
    pub before: &'a [u8],
}

/// Draws frames on one panel model.
pub struct Driver<I> {
    io: I,
    model: Model,
    /// How partial refreshes send their data.
    pub partial_mode: PartialMode,
    /// Whether partial windows share one set-up.
    pub partial_cycle: PartialCycle,
    /// BUSY time of each partial window of the last draw, in milliseconds.
    windows_busy: Vec<u64>,
    /// Time the controller reported BUSY after refresh commands in the
    /// last [`Driver::draw`].
    busy: Duration,
}
impl<I: Interface> Driver<I> {
    /// A driver for `model` over `io`.
    pub fn new(io: I, model: Model) -> Self {
        Self {
            io,
            model,
            partial_mode: PartialMode::default(),
            partial_cycle: PartialCycle::default(),
            windows_busy: Vec::new(),
            busy: Duration::ZERO,
        }
    }

    /// How long the controller was BUSY refreshing during the last draw, in
    /// milliseconds: a refresh that takes (almost) none did not happen.
    pub fn busy_ms(&self) -> u64 {
        self.busy.as_millis() as u64
    }

    /// BUSY time of each window of the last partial draw, in milliseconds.
    pub fn windows_busy_ms(&self) -> &[u64] {
        &self.windows_busy
    }

    fn command(&mut self, command: u8, data: &[u8]) -> Result<()> {
        self.io.write(false, &[command])?;
        if !data.is_empty() {
            self.io.write(true, data)?;
        }
        Ok(())
    }

    /// Waits for BUSY to end; returns how long it took.
    fn wait(&mut self) -> Result<Duration> {
        // A cold three-colour panel can take well over its typical 31 s.
        let started = Instant::now();
        let until = started + Duration::from_secs(120);
        loop {
            if self.model.polls_status() {
                self.command(0x71, &[])?;
            }
            if self.io.ready()? {
                let busy = started.elapsed();
                // Waveshare's C drivers settle for 20 ms (Python: 200).
                self.io.delay(20);
                return Ok(busy);
            }
            if Instant::now() >= until {
                bail!("e-paper BUSY timeout; check the panel, BUSY pin and wiring");
            }
            self.io.delay(25);
        }
    }

    fn reset(&mut self) -> Result<()> {
        self.io.power(true)?;
        self.io.reset(true)?;
        self.io.delay(200);
        self.io.reset(false)?;
        self.io.delay(4);
        self.io.reset(true)?;
        self.io.delay(200);
        Ok(())
    }

    fn power_on(&mut self) -> Result<()> {
        self.command(0x04, &[])?;
        self.io.delay(100);
        self.wait().map(drop)
    }

    fn update(&mut self) -> Result<()> {
        self.command(0x12, &[])?;
        // BUSY rises within milliseconds; the C drivers wait 10 ms.
        self.io.delay(20);
        let busy = self.wait()?;
        self.busy += busy;
        Ok(())
    }

    fn sleep(&mut self) -> Result<()> {
        if self.model == Model::MonoV2 {
            // Border floating, so it keeps its colour while asleep.
            self.command(0x50, &[0xf7])?;
        }
        self.command(0x02, &[])?;
        self.wait()?;
        self.command(0x07, &[0xa5])?;
        self.io.delay(2_000);
        self.io.power(false)
    }

    fn resolution_data(&self) -> [u8; 4] {
        let Resolution { width, height } = self.model.resolution();
        let (width, height) = ((width as u16).to_be_bytes(), (height as u16).to_be_bytes());
        [width[0], width[1], height[0], height[1]]
    }

    fn window(&mut self, region: Region) -> Result<()> {
        self.command(0x91, &[])?;
        let mut window = Vec::with_capacity(9);
        for coordinate in [region.left, region.right - 1, region.top, region.bottom - 1] {
            window.extend((coordinate as u16).to_be_bytes());
        }
        window.push(1);
        self.command(0x90, &window)
    }

    fn full_color_v1(&mut self, pixels: &[u8]) -> Result<()> {
        let resolution = self.resolution_data();
        self.command(0x01, &[0x37, 0x00])?;
        self.command(0x00, &[0xcf, 0x08])?;
        self.command(0x30, &[0x3a])?;
        self.command(0x82, &[0x28])?;
        self.command(0x06, &[0xc7, 0xcc, 0x15])?;
        self.command(0x50, &[0x77])?;
        self.command(0x60, &[0x22])?;
        self.command(0x65, &[0x00])?;
        self.command(0x61, &resolution)?;
        self.command(0xe5, &[0x03])?;
        self.command(0x10, &nibbles(pixels, true))?;
        self.power_on()?;
        self.update()
    }

    fn full_mono_v1(&mut self, pixels: &[u8]) -> Result<()> {
        let resolution = self.resolution_data();
        self.command(0x01, &[0x37, 0x00])?;
        self.command(0x00, &[0xcf, 0x08])?;
        self.command(0x06, &[0xc7, 0xcc, 0x28])?;
        self.power_on()?;
        self.command(0x30, &[0x3c])?;
        self.command(0x41, &[0x00])?;
        self.command(0x50, &[0x77])?;
        self.command(0x60, &[0x22])?;
        self.command(0x61, &resolution)?;
        self.command(0x82, &[0x1e])?;
        self.command(0xe5, &[0x03])?;
        self.command(0x10, &nibbles(pixels, false))?;
        self.update()
    }

    fn full_color_v2(&mut self, pixels: &[u8]) -> Result<()> {
        let entire = Region::entire(LARGE);
        self.command(0x01, &[0x07, 0x07, 0x3f, 0x3f])?;
        self.command(0x06, &[0x17, 0x17, 0x28, 0x17])?;
        self.power_on()?;
        self.command(0x00, &[0x0f])?;
        self.command(0x61, &self.resolution_data())?;
        self.command(0x15, &[0x00])?;
        self.command(0x50, &[0x11, 0x07])?;
        self.command(0x60, &[0x22])?;
        self.command(
            0x10,
            &plane(pixels, LARGE.width, entire, |p| p == BLACK, true),
        )?;
        self.command(
            0x13,
            &plane(pixels, LARGE.width, entire, |p| p == ACCENT, false),
        )?;
        self.update()
    }

    /// Fast full refresh (Waveshare `init_Fast`): the controller's settings
    /// as the panel's OTP provides them, with the waveform for a warm panel.
    fn fast_color_v2(&mut self, pixels: &[u8]) -> Result<()> {
        let entire = Region::entire(LARGE);
        self.command(0x00, &[0x0f])?;
        self.power_on()?;
        self.command(0x06, &[0x27, 0x27, 0x18, 0x17])?;
        self.command(0xe0, &[0x02])?;
        self.command(0xe5, &[0x5a])?;
        self.command(0x50, &[0x11, 0x07])?;
        self.command(
            0x10,
            &plane(pixels, LARGE.width, entire, |p| p == BLACK, true),
        )?;
        self.command(
            0x13,
            &plane(pixels, LARGE.width, entire, |p| p == ACCENT, false),
        )?;
        self.update()
    }

    /// Fast black-and-white full refresh (Waveshare `init_fast`).
    fn fast_mono_v2(&mut self, pixels: &[u8]) -> Result<()> {
        let entire = Region::entire(LARGE);
        self.command(0x00, &[0x1f])?;
        self.command(0x50, &[0x10, 0x07])?;
        self.power_on()?;
        self.command(0x06, &[0x27, 0x27, 0x18, 0x17])?;
        self.command(0xe0, &[0x02])?;
        self.command(0xe5, &[0x5a])?;
        self.command(
            0x10,
            &plane(pixels, LARGE.width, entire, |p| p == BLACK, true),
        )?;
        self.command(
            0x13,
            &plane(pixels, LARGE.width, entire, |p| p == BLACK, false),
        )?;
        self.update()
    }

    fn full_mono_v2(&mut self, pixels: &[u8]) -> Result<()> {
        let entire = Region::entire(LARGE);
        self.command(0x06, &[0x17, 0x17, 0x28, 0x17])?;
        self.command(0x01, &[0x07, 0x07, 0x28, 0x17])?;
        self.power_on()?;
        self.command(0x00, &[0x1f])?;
        self.command(0x61, &self.resolution_data())?;
        self.command(0x15, &[0x00])?;
        self.command(0x50, &[0x10, 0x07])?;
        self.command(0x60, &[0x22])?;
        self.command(
            0x10,
            &plane(pixels, LARGE.width, entire, |p| p == BLACK, true),
        )?;
        self.command(
            0x13,
            &plane(pixels, LARGE.width, entire, |p| p == BLACK, false),
        )?;
        self.update()
    }

    /// Four-grey refresh; the accent is the dark grey (planes 0x10 = 0,
    /// 0x13 = 1), black sets both planes.
    fn full_gray_v2(&mut self, pixels: &[u8]) -> Result<()> {
        let entire = Region::entire(LARGE);
        self.command(0x00, &[0x1f])?;
        self.command(0x50, &[0x10, 0x07])?;
        self.power_on()?;
        self.command(0x06, &[0x27, 0x27, 0x18, 0x17])?;
        self.command(0xe0, &[0x02])?;
        self.command(0xe5, &[0x5f])?;
        self.command(
            0x10,
            &plane(pixels, LARGE.width, entire, |p| p == BLACK, false),
        )?;
        let dark = |p| p == BLACK || p == ACCENT;
        self.command(0x13, &plane(pixels, LARGE.width, entire, dark, false))?;
        self.update()
    }

    /// Partial windows (Waveshare `init_part` and `Display_Partial`, the
    /// same on both V2 controllers). Partial data is 1 for white, unlike
    /// the full refresh's black plane. The controller's copy of the old
    /// image does not survive deep sleep, so the previous image goes to
    /// 0x10 for every window: pixels turning white are driven too, not only
    /// those turning black.
    ///
    /// Each window gets a cycle of its own, as in Waveshare's examples (one
    /// window per set-up): a reset and the partial set-up, then the window.
    /// Single windows proved reliable on the (B) V2; the panel sleeps only
    /// after the last.
    fn partial_v2(&mut self, pixels: &[u8], partial: Partial) -> Result<()> {
        let black = |p| p == BLACK;
        for (index, &region) in partial.regions.iter().enumerate() {
            let set_up = index == 0 || self.partial_cycle == PartialCycle::Window;
            if index > 0 && set_up {
                self.reset()?;
            }
            if set_up {
                self.command(0x00, &[0x1f])?;
                self.power_on()?;
                self.command(0xe0, &[0x02])?;
                self.command(0xe5, &[0x6e])?;
                self.command(0x50, &[0xa9, 0x07])?;
            }
            let before = self.busy;
            self.window(region)?;
            let (old, new) = match self.partial_mode {
                PartialMode::Previous => (
                    plane(partial.before, LARGE.width, region, black, true),
                    plane(pixels, LARGE.width, region, black, true),
                ),
                PartialMode::White => (
                    vec![0xff; region.len()],
                    plane(pixels, LARGE.width, region, black, true),
                ),
                PartialMode::Inverted => (
                    vec![0xff; region.len()],
                    plane(pixels, LARGE.width, region, black, false),
                ),
            };
            self.command(0x10, &old)?;
            self.command(0x13, &new)?;
            self.update()?;
            self.windows_busy
                .push((self.busy - before).as_millis() as u64);
            // Partial mode off, as Waveshare's (B) V2 driver ends a window.
            self.command(0x92, &[])?;
        }
        Ok(())
    }

    /// Wipes the panel white with a thorough full refresh.
    pub fn clear(&mut self) -> Result<()> {
        let white = vec![WHITE; self.model.resolution().pixels()];
        self.draw(&white, Refresh::Full)
    }

    /// Shows `pixels` (white, black and accent inks at the model's
    /// resolution) with the given kind of refresh.
    pub fn draw(&mut self, pixels: &[u8], refresh: Refresh) -> Result<()> {
        let resolution = self.model.resolution();
        ensure!(
            pixels.len() == resolution.pixels(),
            "wrong panel frame size"
        );
        if let Refresh::Partial(partial) = refresh {
            ensure!(
                self.model.partial(),
                "{} has no partial refresh",
                self.model.name()
            );
            let width = resolution.width;
            ensure!(
                !partial.regions.is_empty()
                    && partial.before.len() == pixels.len()
                    && partial.regions.iter().all(|region| region.fits(resolution)),
                "invalid partial window"
            );
            ensure!(
                partial.regions.iter().all(|region| {
                    !region.has_accent(pixels, width) && !region.has_accent(partial.before, width)
                }),
                "partial refresh windows must be black and white"
            );
        }
        self.busy = Duration::ZERO;
        self.windows_busy.clear();
        let grey = self.model == Model::MonoV2 && pixels.contains(&ACCENT);
        let outcome = self
            .reset()
            .and_then(|_| match (self.model, refresh) {
                (Model::ColorV1, _) => self.full_color_v1(pixels),
                (Model::MonoV1, _) => self.full_mono_v1(pixels),
                (Model::ColorV2, Refresh::Full) => self.full_color_v2(pixels),
                (Model::ColorV2, Refresh::Fast) => self.fast_color_v2(pixels),
                (Model::ColorV2 | Model::MonoV2, Refresh::Partial(partial)) => {
                    self.partial_v2(pixels, partial)
                }
                (Model::MonoV2, Refresh::Full | Refresh::Fast) if grey => self.full_gray_v2(pixels),
                (Model::MonoV2, Refresh::Full) => self.full_mono_v2(pixels),
                (Model::MonoV2, Refresh::Fast) => self.fast_mono_v2(pixels),
            })
            .and_then(|_| self.sleep());
        if outcome.is_err() {
            let _ = self.io.power(false);
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Palette;
    use crate::refresh::windows;
    #[derive(Default)]
    struct Recording(Vec<(bool, Vec<u8>)>);
    impl Interface for Recording {
        fn reset(&mut self, _: bool) -> Result<()> {
            Ok(())
        }
        fn power(&mut self, _: bool) -> Result<()> {
            Ok(())
        }
        fn ready(&mut self) -> Result<bool> {
            Ok(true)
        }
        fn write(&mut self, data: bool, bytes: &[u8]) -> Result<()> {
            self.0.push((data, bytes.to_vec()));
            Ok(())
        }
        fn delay(&self, _: u64) {}
    }

    impl Recording {
        /// Data sent after the last occurrence of `command`.
        fn after(&self, command: u8) -> &[u8] {
            let at = self
                .0
                .iter()
                .rposition(|event| *event == (false, vec![command]))
                .unwrap_or_else(|| panic!("command {command:#04x} not sent"));
            &self.0[at + 1].1
        }
        fn sent(&self, command: u8) -> bool {
            self.0.contains(&(false, vec![command]))
        }
    }

    fn blank(model: Model) -> Vec<u8> {
        vec![WHITE; model.resolution().pixels()]
    }

    #[test]
    fn models_parse_with_their_default() {
        assert_eq!(Model::parse("").unwrap(), Model::ColorV2);
        assert_eq!(Model::DEFAULT, Model::ColorV2);
        for model in Model::ALL {
            assert_eq!(Model::parse(model.name()).unwrap(), model);
            // Every panel keeps the layout's 5:3 shape.
            let Resolution { width, height } = model.resolution();
            assert_eq!(width * 3, height * 5);
        }
        assert!(Model::parse("waveshare-7.5-hd").is_err());
    }

    #[test]
    fn the_default_panel_shows_the_layout_pixel_for_pixel() {
        // The (B) V2/V3 is the panel the 800 × 480 layout is designed for:
        // drawn 1:1, no scaling, in its native black/white/red.
        let resolution = Model::DEFAULT.resolution();
        assert_eq!(resolution, crate::render::Resolution::LAYOUT);
        assert_eq!(resolution.factor(), 1.0);
        assert_eq!(Model::DEFAULT.palettes()[0], Palette::Tricolor);
        assert!(Model::DEFAULT.partial());
    }

    #[test]
    fn palettes_fall_back_to_what_the_panel_shows() {
        use Palette::*;
        assert_eq!(Model::ColorV1.palette(Tricolor), Tricolor);
        assert_eq!(Model::ColorV1.palette(Grayscale), Monochrome);
        assert_eq!(Model::MonoV2.palette(Tricolor), Grayscale);
        assert_eq!(Model::MonoV2.palette(Monochrome), Monochrome);
        assert_eq!(Model::MonoV1.palette(Tricolor), Monochrome);
        assert_eq!(Model::MonoV1.palette(Grayscale), Monochrome);
        assert!(!Model::ColorV1.partial() && !Model::MonoV1.partial());
        assert!(Model::ColorV2.partial() && Model::MonoV2.partial());
    }

    #[test]
    fn color_v1_sends_four_bit_pixels_without_status_polls() {
        let model = Model::ColorV1;
        let mut driver = Driver::new(Recording::default(), model);
        let mut pixels = blank(model);
        pixels[0] = BLACK;
        pixels[1] = WHITE;
        pixels[2] = ACCENT;
        pixels[3] = BLACK;
        driver.draw(&pixels, Refresh::Full).unwrap();
        let io = &driver.io;
        let data = io.after(0x10);
        assert_eq!(data.len(), 640 * 384 / 2);
        assert_eq!(&data[..3], &[0x03, 0x40, 0x33]);
        assert_eq!(io.after(0x61), &[0x02, 0x80, 0x01, 0x80]);
        assert!(!io.sent(0x71) && !io.sent(0x13) && !io.sent(0x91));
        assert_eq!(io.after(0x07), &[0xa5]);
    }

    #[test]
    fn mono_v1_draws_the_accent_in_black() {
        let model = Model::MonoV1;
        let mut driver = Driver::new(Recording::default(), model);
        let mut pixels = blank(model);
        pixels[0] = ACCENT;
        driver.draw(&pixels, Refresh::Full).unwrap();
        assert_eq!(driver.io.after(0x10)[0], 0x03);
        assert_eq!(driver.io.after(0x82), &[0x1e]);
    }

    #[test]
    fn color_v2_uses_correct_plane_polarity() {
        let model = Model::ColorV2;
        let mut driver = Driver::new(Recording::default(), model);
        let mut pixels = blank(model);
        pixels[0] = BLACK;
        pixels[1] = ACCENT;
        driver.draw(&pixels, Refresh::Full).unwrap();
        let io = &driver.io;
        assert_eq!(io.after(0x10).len(), 48_000);
        assert_eq!(io.after(0x10)[0], 0b0111_1111);
        assert_eq!(io.after(0x13)[0], 0b0100_0000);
        assert!(io.sent(0x71) && io.sent(0x07));
    }

    #[test]
    fn mono_v2_switches_to_four_greys_for_the_accent() {
        let model = Model::MonoV2;
        let mut pixels = blank(model);
        pixels[0] = BLACK;
        let mut driver = Driver::new(Recording::default(), model);
        driver.draw(&pixels, Refresh::Full).unwrap();
        let io = &driver.io;
        assert_eq!(io.after(0x10)[0], 0b0111_1111);
        assert_eq!(io.after(0x13)[0], 0b1000_0000);
        assert!(!io.sent(0xe5), "black and white uses the normal waveform");
        assert_eq!(io.after(0x50), &[0xf7], "border floats while asleep");

        pixels[1] = ACCENT;
        let mut driver = Driver::new(Recording::default(), model);
        driver.draw(&pixels, Refresh::Full).unwrap();
        let io = &driver.io;
        assert_eq!(io.after(0xe5), &[0x5f]);
        assert_eq!(io.after(0x10)[0], 0b1000_0000);
        assert_eq!(io.after(0x13)[0], 0b1100_0000);
    }

    #[test]
    fn fast_refresh_uses_the_warm_waveform_and_the_same_image() {
        for model in [Model::ColorV2, Model::MonoV2] {
            let mut pixels = blank(model);
            pixels[0] = BLACK;
            let mut normal = Driver::new(Recording::default(), model);
            normal.draw(&pixels, Refresh::Full).unwrap();
            let mut fast = Driver::new(Recording::default(), model);
            fast.draw(&pixels, Refresh::Fast).unwrap();
            assert_eq!(fast.io.after(0xe5), &[0x5a], "{model:?}");
            assert!(!normal.io.sent(0xe5));
            assert_eq!(fast.io.after(0x10), normal.io.after(0x10));
            assert_eq!(fast.io.after(0x13), normal.io.after(0x13));
            assert!(model.fast() && model.fast_seconds().is_some());
        }
        // Panels without it get their normal full refresh.
        let mut v1 = Driver::new(Recording::default(), Model::ColorV1);
        v1.draw(&blank(Model::ColorV1), Refresh::Fast).unwrap();
        assert_eq!(v1.io.after(0xe5), &[0x03], "V1 keeps its own setting");
        assert!(!Model::ColorV1.fast());
    }

    #[test]
    fn partial_windows_are_byte_aligned_and_black_and_white() {
        let resolution = Model::MonoV2.resolution();
        let old = vec![WHITE; resolution.pixels()];
        let mut new = old.clone();
        new[800 * 3 + 9] = BLACK;
        new[800 * 4 + 19] = BLACK;
        let regions = windows(&old, &new, resolution, 4).unwrap();
        assert_eq!(
            regions,
            [Region {
                left: 8,
                right: 24,
                top: 3,
                bottom: 5
            }]
        );
        let partial = Partial {
            regions: &regions,
            before: &old,
        };
        for model in [Model::ColorV2, Model::MonoV2] {
            let mut driver = Driver::new(Recording::default(), model);
            driver.draw(&new, Refresh::Partial(partial)).unwrap();
            let io = &driver.io;
            assert_eq!(io.after(0x90), &[0, 8, 0, 23, 0, 3, 0, 4, 1]);
            assert_eq!(io.after(0x13).len(), 4);
            assert!(!io.sent(0x61), "{model:?} keeps its resolution");
        }
        // Both V2 panels get the old image and the new one, 1 for white:
        // the pixel at x = 9 turns black.
        for model in [Model::ColorV2, Model::MonoV2] {
            let mut driver = Driver::new(Recording::default(), model);
            driver.draw(&new, Refresh::Partial(partial)).unwrap();
            assert_eq!(driver.io.after(0x10), &[0xff, 0xff, 0xff, 0xff]);
            assert_eq!(driver.io.after(0x13)[0], 0b1011_1111, "{model:?}");
            assert!(driver.io.sent(0x92));
            // Back to white: the old image says the pixel was black.
            let mut back = Driver::new(Recording::default(), model);
            let undo = Partial {
                regions: &regions,
                before: &new,
            };
            back.draw(&old, Refresh::Partial(undo)).unwrap();
            assert_eq!(back.io.after(0x10)[0], 0b1011_1111, "{model:?}");
            assert_eq!(back.io.after(0x13)[0], 0xff, "{model:?}");
        }
        let mut driver = Driver::new(Recording::default(), Model::MonoV2);

        // Red outside the windows stays; red inside one is refused.
        new[0] = ACCENT;
        driver.draw(&new, Refresh::Partial(partial)).unwrap();
        new[800 * 3 + 10] = ACCENT;
        assert!(driver.draw(&new, Refresh::Partial(partial)).is_err());
    }

    #[test]
    fn partial_modes_follow_waveshares_drivers() {
        let resolution = Model::ColorV2.resolution();
        let old = vec![WHITE; resolution.pixels()];
        let mut new = old.clone();
        new[9] = BLACK;
        let regions = [Region {
            left: 8,
            right: 16,
            top: 0,
            bottom: 1,
        }];
        let partial = Partial {
            regions: &regions,
            before: &new,
        };
        let sent = |mode: PartialMode| {
            let mut driver = Driver::new(Recording::default(), Model::ColorV2);
            driver.partial_mode = mode;
            // Back from black to white at x = 9.
            driver.draw(&old, Refresh::Partial(partial)).unwrap();
            (
                driver.io.after(0x10).to_vec(),
                driver.io.after(0x13).to_vec(),
            )
        };
        assert_eq!(sent(PartialMode::Previous), (vec![0b1011_1111], vec![0xff]));
        assert_eq!(sent(PartialMode::White), (vec![0xff], vec![0xff]));
        assert_eq!(sent(PartialMode::Inverted), (vec![0xff], vec![0x00]));
        assert_eq!(PartialMode::parse(" white "), Some(PartialMode::White));
        assert!(PartialMode::parse("other").is_none());
        // Clearing is a thorough full refresh of white.
        let mut driver = Driver::new(Recording::default(), Model::ColorV2);
        driver.clear().unwrap();
        assert!(driver.io.after(0x10).iter().all(|byte| *byte == 0xff));
        assert!(driver.io.after(0x13).iter().all(|byte| *byte == 0));
    }

    #[test]
    fn each_window_gets_a_cycle_of_its_own() {
        let model = Model::ColorV2;
        let old = blank(model);
        let mut new = old.clone();
        new[800 * 10 + 100] = BLACK;
        new[800 * 300 + 600] = BLACK;
        // Red between the two changes keeps them in separate windows.
        let mut before = old.clone();
        before[800 * 150 + 350] = ACCENT;
        new[800 * 150 + 350] = ACCENT;
        let regions = windows(&before, &new, model.resolution(), 4).unwrap();
        assert_eq!(regions.len(), 2);
        let mut driver = Driver::new(Recording::default(), model);
        let partial = Partial {
            regions: &regions,
            before: &before,
        };
        driver.draw(&new, Refresh::Partial(partial)).unwrap();
        let io = &driver.io;
        let count = |command: u8| {
            io.0.iter()
                .filter(|e| **e == (false, vec![command]))
                .count()
        };
        assert_eq!((count(0x90), count(0x12), count(0x04)), (2, 2, 2));
        assert_eq!((count(0x92), count(0x07)), (2, 1));
        assert_eq!(driver.windows_busy_ms().len(), 2);
        // Shared: one set-up for both windows.
        let mut shared = Driver::new(Recording::default(), model);
        shared.partial_cycle = PartialCycle::Shared;
        shared.draw(&new, Refresh::Partial(partial)).unwrap();
        let count = |command: u8| {
            shared
                .io
                .0
                .iter()
                .filter(|e| **e == (false, vec![command]))
                .count()
        };
        assert_eq!((count(0x90), count(0x12), count(0x04)), (2, 2, 1));
    }

    #[test]
    fn panels_without_partial_refresh_refuse_a_window() {
        let model = Model::ColorV1;
        let pixels = blank(model);
        let region = Region {
            left: 0,
            top: 0,
            right: 8,
            bottom: 1,
        };
        let mut driver = Driver::new(Recording::default(), model);
        let partial = Partial {
            regions: &[region],
            before: &pixels,
        };
        assert!(driver.draw(&pixels, Refresh::Partial(partial)).is_err());
        assert!(driver.io.0.is_empty());
    }

    #[test]
    fn unchanged_and_invalid_regions_cannot_issue_transfers() {
        let model = Model::ColorV2;
        let mut driver = Driver::new(Recording::default(), model);
        let pixels = blank(model);
        let invalid = Region {
            left: 3,
            top: 0,
            right: 16,
            bottom: 1,
        };
        for regions in [&[invalid][..], &[]] {
            let partial = Partial {
                regions,
                before: &pixels,
            };
            assert!(driver.draw(&pixels, Refresh::Partial(partial)).is_err());
        }
        assert!(driver.draw(&[WHITE; 2], Refresh::Full).is_err());
        // A frame for another panel size is refused too.
        assert!(driver.draw(&blank(Model::ColorV1), Refresh::Full).is_err());
        assert!(driver.io.0.is_empty());
    }

    #[test]
    fn power_is_disabled_after_a_transfer_error() {
        #[derive(Default)]
        struct Failure(Vec<bool>);
        impl Interface for Failure {
            fn reset(&mut self, _: bool) -> Result<()> {
                Ok(())
            }
            fn power(&mut self, on: bool) -> Result<()> {
                self.0.push(on);
                Ok(())
            }
            fn ready(&mut self) -> Result<bool> {
                Ok(true)
            }
            fn write(&mut self, _: bool, _: &[u8]) -> Result<()> {
                bail!("test SPI failure")
            }
            fn delay(&self, _: u64) {}
        }
        for model in Model::ALL {
            let mut driver = Driver::new(Failure::default(), model);
            assert!(driver.draw(&blank(model), Refresh::Full).is_err());
            assert_eq!(driver.io.0, [true, false]);
        }
    }
}
