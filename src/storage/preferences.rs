use serde::{Deserialize, Serialize};

pub(crate) const MAX_ROWS: usize = 1_000_000;
pub(crate) const FONT_SIZES: std::ops::RangeInclusive<u16> = 10..=30;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EditorFont {
    #[default]
    Monospace,
    Proportional,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Preferences {
    pub theme: Theme,
    pub font: EditorFont,
    pub font_size: u16,
    pub row_limit: usize,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            font: EditorFont::Monospace,
            font_size: 13,
            row_limit: 10_000,
        }
    }
}

impl Preferences {
    pub fn normalize(&mut self) {
        self.font_size = self.font_size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        self.row_limit = self.row_limit.clamp(1, MAX_ROWS);
    }
}
