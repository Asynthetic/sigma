//! Neutral colors for light and dark appearance, so that media sets the tone.

use gpui::{Hsla, WindowAppearance, rgb};

pub struct Theme {
    pub canvas: Hsla,
    pub panel: Hsla,
    pub border: Hsla,
    pub hover: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    /// Stands in for an object whose media is not shown.
    pub tile: Hsla,
    pub accent: Hsla,
    /// Marks what the user has flagged, on any picture.
    pub flag: Hsla,
}

impl Theme {
    pub fn new(appearance: WindowAppearance) -> Self {
        let [canvas, panel, border, hover, text, muted, tile, accent] = match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => [
                0x18181a, 0x232325, 0x38383b, 0x343437, 0xe8e8ea, 0x9b9ba1, 0x313135, 0x4a9eff,
            ],
            WindowAppearance::Light | WindowAppearance::VibrantLight => [
                0xe6e6e8, 0xf6f6f7, 0xcfcfd3, 0xe2e2e5, 0x1d1d1f, 0x66666b, 0xc9c9ce, 0x0a6cff,
            ],
        }
        .map(|color| rgb(color).into());
        Self {
            canvas,
            panel,
            border,
            hover,
            text,
            muted,
            tile,
            accent,
            flag: rgb(0xffb020).into(),
        }
    }
}
