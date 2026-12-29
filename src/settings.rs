use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::color::REFERENCE_WHITE_NITS;
use crate::files::config_home;
use crate::gallery::{Order, SortKey};

pub const MIN_WHITE_NITS: f32 = 80.0;
pub const MAX_WHITE_NITS: f32 = 1000.0;
const MAX_PEAK_NITS: f32 = 10_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputMode {
    Sdr,
    ScRgb,
    Pq,
}

impl OutputMode {
    pub fn label(self) -> &'static str {
        match self {
            OutputMode::Sdr => "SDR",
            OutputMode::ScRgb => "HDR scRGB",
            OutputMode::Pq => "HDR10 PQ",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.to_lowercase().as_str() {
            "sdr" => Some(OutputMode::Sdr),
            "scrgb" => Some(OutputMode::ScRgb),
            "pq" | "hdr10" => Some(OutputMode::Pq),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<OutputMode>,
    pub white_nits: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_nits: Option<f32>,
    pub sort: SortKey,
    pub descending: bool,
    pub keep_zoom: bool,
    pub slideshow_seconds: f32,
    pub show_info: bool,
    pub show_details: bool,
    pub show_thumbnails: bool,
    pub show_bars: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            output: None,
            white_nits: REFERENCE_WHITE_NITS,
            peak_nits: None,
            sort: SortKey::Name,
            descending: false,
            keep_zoom: false,
            slideshow_seconds: 5.0,
            show_info: true,
            show_details: false,
            show_thumbnails: false,
            show_bars: true,
        }
    }
}

fn limited(value: f32, low: f32, high: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(low, high)
    } else {
        fallback
    }
}

impl Settings {
    pub fn path() -> Option<PathBuf> {
        Some(config_home()?.join("zestview").join("config.toml"))
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error.to_string()),
        };
        let mut settings: Self = toml::from_str(&text).map_err(|e| e.message().to_string())?;
        settings.sanitize();
        Ok(settings)
    }

    fn sanitize(&mut self) {
        let default = Self::default();
        self.set_white(self.white_nits);
        self.peak_nits = self
            .peak_nits
            .filter(|peak| peak.is_finite())
            .map(|peak| peak.clamp(MIN_WHITE_NITS, MAX_PEAK_NITS));
        self.slideshow_seconds = limited(
            self.slideshow_seconds,
            0.5,
            3600.0,
            default.slideshow_seconds,
        );
    }

    pub fn set_white(&mut self, nits: f32) {
        self.white_nits = limited(nits, MIN_WHITE_NITS, MAX_WHITE_NITS, REFERENCE_WHITE_NITS);
    }

    pub fn order(&self) -> Order {
        Order {
            key: self.sort,
            descending: self.descending,
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let text = toml::to_string(self).map_err(io::Error::other)?;
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let temporary = target.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = fs::File::create(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, target)
    }
}

#[cfg(test)]
mod tests;
