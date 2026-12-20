// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! Waveshare 7.5-inch e-paper panels: the supported models and their
//! refresh characteristics, and (with the `spi` feature) the driver, based
//! on the Waveshare reference drivers (epd7in5bc, epd7in5b_V2, epd7in5_V2,
//! epd7in5). Attribution and permission notice: licenses/Waveshare-EPD.txt.

#[cfg(feature = "spi")]
mod driver;
#[cfg(feature = "spi")]
pub use driver::*;

use crate::{config::Palette, render::Resolution};
use anyhow::{Result, bail};

/// A supported panel, chosen with `EPD_PANEL` after checking its label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    /// 7.5" (B) V1: 640 × 384, black/white/red, UC8159-class controller.
    ColorV1,
    /// 7.5" (B) V2/V3: 800 × 480, black/white/red, UC8179-class controller.
    ColorV2,
    /// 7.5" V2: 800 × 480, black/white with four grey levels.
    MonoV2,
    /// 7.5" V1: 640 × 384, black/white.
    MonoV1,
}

pub(crate) const SMALL: Resolution = Resolution {
    width: 640,
    height: 384,
};
pub(crate) const LARGE: Resolution = Resolution {
    width: 800,
    height: 480,
};

impl Model {
    /// The panel used when `EPD_PANEL` is not set.
    pub const DEFAULT: Self = Self::ColorV2;
    /// Every supported panel.
    pub const ALL: [Self; 4] = [Self::ColorV1, Self::ColorV2, Self::MonoV2, Self::MonoV1];

    /// Looks a panel up by its `EPD_PANEL` name.
    pub fn parse(name: &str) -> Result<Self> {
        Ok(match name.trim() {
            "waveshare-7.5-b-v1" => Self::ColorV1,
            "" | "waveshare-7.5-b-v2" => Self::ColorV2,
            "waveshare-7.5-v2" => Self::MonoV2,
            "waveshare-7.5-v1" => Self::MonoV1,
            other => bail!(
                "unknown EPD_PANEL {other:?}; supported: {}",
                Self::ALL.map(Self::name).join(", ")
            ),
        })
    }

    /// The `EPD_PANEL` name.
    pub fn name(self) -> &'static str {
        match self {
            Self::ColorV1 => "waveshare-7.5-b-v1",
            Self::ColorV2 => "waveshare-7.5-b-v2",
            Self::MonoV2 => "waveshare-7.5-v2",
            Self::MonoV1 => "waveshare-7.5-v1",
        }
    }

    /// Panel size in pixels.
    pub fn resolution(self) -> Resolution {
        match self {
            Self::ColorV1 | Self::MonoV1 => SMALL,
            Self::ColorV2 | Self::MonoV2 => LARGE,
        }
    }

    /// Palettes the panel can show, the first being its native one.
    pub fn palettes(self) -> &'static [Palette] {
        match self {
            Self::ColorV1 | Self::ColorV2 => &[Palette::Tricolor, Palette::Monochrome],
            Self::MonoV2 => &[Palette::Grayscale, Palette::Monochrome],
            Self::MonoV1 => &[Palette::Monochrome],
        }
    }

    /// The configured palette if the panel can show it, otherwise the
    /// closest one it can: red becomes grey where there is grey, else black.
    pub fn palette(self, wanted: Palette) -> Palette {
        let supported = self.palettes();
        if supported.contains(&wanted) {
            wanted
        } else if wanted == Palette::Tricolor && supported.contains(&Palette::Grayscale) {
            Palette::Grayscale
        } else {
            Palette::Monochrome
        }
    }

    /// Whether the controller can update a window in black and white
    /// without refreshing the whole panel.
    pub fn partial(self) -> bool {
        matches!(self, Self::ColorV2 | Self::MonoV2)
    }

    /// Whether the controller has Waveshare's fast full refresh.
    pub fn fast(self) -> bool {
        matches!(self, Self::ColorV2 | Self::MonoV2)
    }

    /// Typical refresh times from Waveshare's specifications, in seconds:
    /// (full, partial). Cold panels take longer.
    /// Typical fast full refresh time in seconds, where there is one.
    pub fn fast_seconds(self) -> Option<f32> {
        match self {
            Self::ColorV2 => Some(16.0),
            Self::MonoV2 => Some(1.5),
            _ => None,
        }
    }

    /// Typical (full, partial) refresh times from Waveshare, in seconds.
    pub fn refresh_seconds(self) -> (f32, Option<f32>) {
        match self {
            Self::ColorV1 => (31.0, None),
            Self::ColorV2 => (26.0, Some(1.5)),
            Self::MonoV2 => (4.0, Some(0.4)),
            Self::MonoV1 => (6.0, None),
        }
    }
}

/// How a partial refresh tells the V2 controllers the old and new image.
/// Waveshare's own drivers disagree, so the panel can be tested with each
/// (`EPD_PARTIAL_MODE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PartialMode {
    /// The previous image as old data, 1 for white (Waveshare's C driver's
    /// polarity): pixels turning white are driven too.
    #[default]
    Previous,
    /// Old data all white, 1 for white: Waveshare's C driver exactly.
    White,
    /// Old data all `0xff`, new data 1 for black: Waveshare's Python driver.
    Inverted,
}

impl PartialMode {
    /// The name in `EPD_PARTIAL_MODE` and on the diagnostics page.
    pub fn name(self) -> &'static str {
        match self {
            Self::Previous => "previous",
            Self::White => "white",
            Self::Inverted => "inverted",
        }
    }

    /// Parses [`Self::name`].
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Previous, Self::White, Self::Inverted]
            .into_iter()
            .find(|mode| mode.name() == name.trim())
    }
}

/// How partial windows share the controller (`EPD_PARTIAL_CYCLE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PartialCycle {
    /// A reset and the partial set-up before every window: slower, but each
    /// window as in Waveshare's examples.
    #[default]
    Window,
    /// One set-up for all windows of a refresh: about 0.6 s less per window.
    Shared,
}

impl PartialCycle {
    /// The name in `EPD_PARTIAL_CYCLE` and on the diagnostics page.
    pub fn name(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Shared => "shared",
        }
    }

    /// Parses [`Self::name`].
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Window, Self::Shared]
            .into_iter()
            .find(|cycle| cycle.name() == name.trim())
    }
}

/// A byte-aligned window of the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    /// First column (a multiple of 8).
    pub left: usize,
    /// First row.
    pub top: usize,
    /// Column after the last (a multiple of 8).
    pub right: usize,
    /// Row after the last.
    pub bottom: usize,
}

impl Region {
    /// Pixels in the window.
    pub fn pixels(self) -> usize {
        (self.right - self.left) * (self.bottom - self.top)
    }
}
