use std::io::Cursor;
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use image::ImageReader;
use resvg::usvg::fontdb::{Database, Family};
use resvg::usvg::{ImageHrefDataResolverFn, ImageHrefResolver};
use resvg::{tiny_skia, usvg};

use super::{Content, Context, DecodeError, Decoded, Still};
use crate::color::Signal;
use crate::pixels::Pixels;
use crate::tiles::{BORDER, TILE, Tile, TileKey, TileSource, level_scale, tile_rect};

const OVERVIEW_SIDE: f32 = 2048.0;
const FINEST_LEVEL: i32 = -8;
const MAX_DEPTH: u32 = 256;
const MAX_LINKED_FILE: u64 = 256 << 20;
const MAX_LINKED_IMAGE: u64 = 1 << 30;

type SetFamily = fn(&mut Database, String);

const SERIF: &[&str] = &[
    "Noto Serif",
    "DejaVu Serif",
    "Liberation Serif",
    "FreeSerif",
    "Tinos",
];
const SANS: &[&str] = &[
    "Noto Sans",
    "DejaVu Sans",
    "Liberation Sans",
    "FreeSans",
    "Adwaita Sans",
    "Cantarell",
];
const MONOSPACE: &[&str] = &[
    "Noto Sans Mono",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "FreeMono",
    "Adwaita Mono",
];

struct Drawing {
    tree: usvg::Tree,
    source_len: usize,
}

fn font_database() -> Arc<Database> {
    static FONTS: OnceLock<Arc<Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut database = Database::new();
            database.load_system_fonts();
            use_installed_families(&mut database);
            Arc::new(database)
        })
        .clone()
}

fn use_installed_families(database: &mut Database) {
    let generic: [(Family, SetFamily, &[&str]); 5] = [
        (Family::Serif, Database::set_serif_family, SERIF),
        (Family::SansSerif, Database::set_sans_serif_family, SANS),
        (Family::Monospace, Database::set_monospace_family, MONOSPACE),
        (Family::Cursive, Database::set_cursive_family, SANS),
        (Family::Fantasy, Database::set_fantasy_family, SANS),
    ];
    for (family, set, preferred) in generic {
        if is_installed(database, database.family_name(&family)) {
            continue;
        }
        let known = preferred
            .iter()
            .find(|name| is_installed(database, name))
            .map(|name| (*name).to_string());
        let any = || {
            let face = database.faces().next()?;
            Some(face.families.first()?.0.clone())
        };
        if let Some(name) = known.or_else(any) {
            set(database, name);
        }
    }
}

fn is_installed(database: &Database, name: &str) -> bool {
    database
        .faces()
        .any(|face| face.families.iter().any(|(family, _)| family == name))
}

fn fits(data: &[u8], limit: u64) -> bool {
    let size = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok());
    size.is_none_or(|(width, height)| {
        let pixels = u64::from(width) * u64::from(height);
        pixels.saturating_mul(4) <= limit
    })
}

fn linked_images(context: &Context) -> ImageHrefResolver<'static> {
    let limit = context.max_alloc.min(MAX_LINKED_IMAGE);
    let decode: ImageHrefDataResolverFn = Box::new(move |mime, data, options| {
        if !fits(&data, limit) {
            return None;
        }
        ImageHrefResolver::default_data_resolver()(mime, data, options)
    });
    ImageHrefResolver {
        resolve_data: decode,
        resolve_string: Box::new(move |link, options| {
            let path = options.get_abs_path(Path::new(link));
            let metadata = std::fs::metadata(&path).ok()?;
            if !metadata.is_file() || metadata.len() > MAX_LINKED_FILE {
                return None;
            }
            let data = Arc::new(std::fs::read(&path).ok()?);
            (options.image_href_resolver.resolve_data)("text/plain", data, options)
        }),
    }
}

impl Drawing {
    fn rasterize(
        &self,
        width: u32,
        height: u32,
        transform: tiny_skia::Transform,
    ) -> Option<Pixels> {
        let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
        resvg::render(&self.tree, transform, &mut pixmap.as_mut());
        let samples = pixmap
            .pixels()
            .iter()
            .flat_map(|pixel| {
                let color = pixel.demultiply();
                [color.red(), color.green(), color.blue(), color.alpha()]
            })
            .collect();
        Some(Pixels::from_u8(width, height, samples))
    }
}

impl TileSource for Drawing {
    fn size(&self) -> (f64, f64) {
        let size = self.tree.size();
        (f64::from(size.width()), f64::from(size.height()))
    }

    fn levels(&self) -> RangeInclusive<i32> {
        let (width, height) = self.size();
        let coarsest = (width.max(height) / f64::from(TILE)).log2().ceil() as i32;
        FINEST_LEVEL..=coarsest.max(0)
    }

    fn render(&self, key: TileKey) -> Option<Tile> {
        let (width, height) = tile_rect(self.size(), key).size;
        let scale = level_scale(key.level) as f32;
        let origin = |index: u32| BORDER as f32 - (index as f32 * TILE as f32);
        let transform =
            tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, origin(key.x), origin(key.y));
        Some(Tile {
            pixels: self.rasterize(width + 2 * BORDER, height + 2 * BORDER, transform)?,
            signal: Signal::SRGB,
        })
    }

    fn byte_len(&self) -> usize {
        self.source_len
    }
}

pub fn decode(data: &[u8], path: &Path, context: &Context) -> Result<Decoded, DecodeError> {
    let options = usvg::Options {
        resources_dir: path.parent().map(Path::to_path_buf),
        fontdb: font_database(),
        image_href_resolver: linked_images(context),
        max_depth: MAX_DEPTH,
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(data, &options)?;
    context.cancel.check()?;
    let drawing = Drawing {
        tree,
        source_len: data.len(),
    };
    let size = drawing.tree.size();
    let limit = OVERVIEW_SIDE.min(context.max_texture as f32);
    let scale = limit / size.width().max(size.height());
    let base_width = ((size.width() * scale).round() as u32).max(1);
    let base_height = ((size.height() * scale).round() as u32).max(1);
    let transform = tiny_skia::Transform::from_scale(
        base_width as f32 / size.width(),
        base_height as f32 / size.height(),
    );
    let base = drawing
        .rasterize(base_width, base_height, transform)
        .ok_or_else(|| DecodeError::Other("the image has no size".into()))?;
    Ok(Decoded {
        content: Content::Still(Still {
            base: Arc::new(base),
            base_signal: Signal::SRGB,
            gain: None,
            detail: Some(Arc::new(drawing)),
            full: None,
        }),
        width: size.width().round().max(1.0) as u32,
        height: size.height().round().max(1.0) as u32,
        format: "SVG".into(),
        color: "Vector".into(),
        signal: Signal::SRGB,
        peak: 1.0,
        fields: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_families_are_installed_when_any_font_is() {
        let database = font_database();
        if database.is_empty() {
            return;
        }
        for family in [
            Family::Serif,
            Family::SansSerif,
            Family::Monospace,
            Family::Cursive,
            Family::Fantasy,
        ] {
            let name = database.family_name(&family);
            assert!(is_installed(&database, name), "{name}");
        }
    }
}
