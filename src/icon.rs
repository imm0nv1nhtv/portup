//! Tray icon: the Gentoo logo with a status badge in the lower right corner.
//!
//! The icons are built as SVG at run time from the official logo
//! (`assets/gentoo-signet.svg`, CC BY-SA 2.5, see `assets/README.md`) and
//! rendered to ARGB pixmaps with resvg. Sending pixmaps rather than icon
//! names means nothing has to be installed into an icon theme and every
//! StatusNotifierItem host shows the same thing.
//!
//! Each badge has its own colour *and* its own glyph, so the states can be
//! told apart without relying on colour.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

const LOGO: &str = include_str!("../assets/gentoo-signet.svg");

/// Path ids in the official file, bottom to top: the rim/shadow, two shading
/// layers (the second is the ring around the "eye") and the front face.
const RIM: &str = "path2973";
const SHADE: &str = "path2975";
const EYE: &str = "path4976";
const FACE: &str = "path2977";

/// Sizes sent to the panel; the host picks the closest one.
pub const SIZES: [u32; 6] = [16, 22, 24, 32, 48, 64];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Style {
    /// The official purple-white gradient logo.
    #[default]
    Color,
    /// Flat near-white logo, for dark panels.
    Light,
    /// Flat near-black logo, for light panels.
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Badge {
    None,
    Updates,
    Attention,
    News,
    Security,
    Error,
    Checking,
}

/// Centre and radius of the badge in the logo's 400×400 coordinates, and
/// the width of the transparent ring cut around it.
const CX: f32 = 300.0;
const CY: f32 = 300.0;
const R: f32 = 100.0;
const GAP: f32 = 18.0;

const WHITE_STROKE: &str =
    r##"stroke="#ffffff" stroke-linecap="round" stroke-linejoin="round" fill="none""##;

/// Badge colour and glyph. Glyphs are drawn for a radius of 92 and scaled.
fn badge_parts(b: Badge) -> Option<(&'static str, String)> {
    let w = WHITE_STROKE;
    Some(match b {
        Badge::None => return None,
        // Down arrow.
        Badge::Updates => (
            "#f67400",
            format!(r#"<path d="M300,250 V340 M264,306 L300,342 L336,306" {w} stroke-width="24"/>"#),
        ),
        // Exclamation mark, dark on yellow for contrast.
        Badge::Attention => (
            "#fdbc4b",
            r##"<path d="M300,252 V310" stroke="#232629" stroke-width="26" stroke-linecap="round"/><circle cx="300" cy="346" r="15" fill="#232629"/>"##.to_string(),
        ),
        // Lines of text: a news item.
        Badge::News => (
            "#3daee9",
            format!(r#"<path d="M260,268 H340 M260,300 H340 M260,332 H310" {w} stroke-width="20"/>"#),
        ),
        // Shield with an exclamation mark.
        Badge::Security => (
            "#da4453",
            r##"<path d="M300,244 L348,262 V298 C348,330 328,350 300,362 C272,350 252,330 252,298 V262 Z" fill="#ffffff"/><path d="M300,272 V314" stroke="#da4453" stroke-width="15" stroke-linecap="round"/><circle cx="300" cy="337" r="9" fill="#da4453"/>"##.to_string(),
        ),
        // Cross.
        Badge::Error => (
            "#7f8c8d",
            format!(r#"<path d="M268,268 L332,332 M332,268 L268,332" {w} stroke-width="24"/>"#),
        ),
        // Three dots: a check is running.
        Badge::Checking => (
            "#7f8c8d",
            r##"<circle cx="262" cy="300" r="13" fill="#fff"/><circle cx="300" cy="300" r="13" fill="#fff"/><circle cx="338" cy="300" r="13" fill="#fff"/>"##.to_string(),
        ),
    })
}

/// The `d` attribute of the path with the given id in the logo file.
fn path_data(id: &str) -> Option<&'static str> {
    let start = LOGO.find(&format!(r#"id="{id}""#))?;
    let rest = &LOGO[start..];
    let d = rest.find(" d=\"")? + 4;
    let len = rest[d..].find('"')?;
    Some(&rest[d..d + len])
}

fn defs() -> Option<&'static str> {
    let start = LOGO.find("<defs>")?;
    let end = LOGO.find("</defs>")? + "</defs>".len();
    Some(&LOGO[start..end])
}

fn logo_body(style: Style) -> Option<String> {
    let p = |id| path_data(id);
    Some(match style {
        // The gradient ids are those defined in the file's <defs>.
        Style::Color => format!(
            r#"<path d="{}" fill="url(#_Linear1)"/><path d="{}" fill="url(#_Linear2)"/><path d="{}" fill="url(#_Radial3)"/><path d="{}" fill="url(#_Radial4)"/>"#,
            p(RIM)?,
            p(SHADE)?,
            p(EYE)?,
            p(FACE)?
        ),
        // Flat: the face in full colour over a translucent rim, which keeps
        // the depth and lets the eye show through the face's hole.
        Style::Light | Style::Dark => {
            let c = if style == Style::Light {
                "#fcfcfc"
            } else {
                "#232629"
            };
            format!(
                r#"<path d="{}" fill="{c}" fill-opacity="0.45"/><path d="{}" fill="{c}"/>"#,
                p(RIM)?,
                p(FACE)?
            )
        }
    })
}

/// The complete SVG document for one icon.
pub fn svg(style: Style, badge: Badge) -> Option<String> {
    let body = logo_body(style)?;
    let defs = defs()?;
    let head = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 400">"#;
    let Some((colour, glyph)) = badge_parts(badge) else {
        return Some(format!(
            r#"{head}{defs}<g fill-rule="evenodd">{body}</g></svg>"#
        ));
    };
    let cut = R + GAP;
    let scale = R / 92.0;
    Some(format!(
        concat!(
            "{head}{defs}",
            r#"<mask id="cut" maskUnits="userSpaceOnUse" x="0" y="0" width="400" height="400">"#,
            r##"<rect width="400" height="400" fill="#fff"/><circle cx="{cx}" cy="{cy}" r="{cut}" fill="#000"/></mask>"##,
            r#"<g fill-rule="evenodd" mask="url(#cut)">{body}</g>"#,
            r#"<circle cx="{cx}" cy="{cy}" r="{r}" fill="{colour}"/>"#,
            r#"<g transform="translate({cx} {cy}) scale({scale}) translate(-{cx} -{cy})">{glyph}</g>"#,
            "</svg>"
        ),
        head = head,
        defs = defs,
        cx = CX,
        cy = CY,
        cut = cut,
        body = body,
        r = R,
        colour = colour,
        scale = scale,
        glyph = glyph,
    ))
}

/// Render an SVG document to a square ARGB32 (network byte order) image,
/// the format StatusNotifierItem expects.
pub fn render(svg: &str, size: u32) -> Option<ksni::Icon> {
    let tree = resvg::usvg::Tree::from_str(
        svg,
        &resvg::usvg::Options::default(),
        &resvg::usvg::Resolvers::default(),
    )
    .ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)?;
    let s = tree.size();
    let t =
        resvg::tiny_skia::Transform::from_scale(size as f32 / s.width(), size as f32 / s.height());
    resvg::render(&tree, t, &mut pixmap.as_mut());
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for px in pixmap.pixels() {
        // tiny-skia stores premultiplied RGBA; SNI wants straight ARGB.
        let c = px.demultiply();
        data.extend_from_slice(&[c.alpha(), c.red(), c.green(), c.blue()]);
    }
    let side = i32::try_from(size).ok()?;
    Some(ksni::Icon {
        width: side,
        height: side,
        data,
    })
}

/// Rendered icons, cached per style and badge.
#[derive(Default)]
pub struct Cache {
    rendered: HashMap<(Style, Badge), Vec<ksni::Icon>>,
}

impl Cache {
    /// All sizes for one icon. Empty if rendering failed, in which case the
    /// tray falls back to a themed icon name.
    pub fn get(&mut self, style: Style, badge: Badge) -> Vec<ksni::Icon> {
        self.rendered
            .entry((style, badge))
            .or_insert_with(|| {
                svg(style, badge)
                    .map(|doc| SIZES.iter().filter_map(|&s| render(&doc, s)).collect())
                    .unwrap_or_default()
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_BADGES: [Badge; 7] = [
        Badge::None,
        Badge::Updates,
        Badge::Attention,
        Badge::News,
        Badge::Security,
        Badge::Error,
        Badge::Checking,
    ];

    #[test]
    fn logo_parts_are_found() {
        for id in [RIM, SHADE, EYE, FACE] {
            let d = path_data(id);
            assert!(
                d.is_some_and(|d| d.starts_with('M') && d.len() > 100),
                "{id}"
            );
        }
        assert!(defs().is_some_and(|d| d.contains("_Radial4")));
    }

    #[test]
    fn every_icon_renders_at_every_size() {
        let mut cache = Cache::default();
        for style in [Style::Color, Style::Light, Style::Dark] {
            for b in ALL_BADGES {
                let icons = cache.get(style, b);
                assert_eq!(icons.len(), SIZES.len(), "{style:?} {b:?}");
                for (icon, size) in icons.iter().zip(SIZES) {
                    assert_eq!(icon.data.len(), (size * size * 4) as usize);
                }
            }
        }
    }

    /// ARGB pixel at (x, y) of a rendered icon.
    fn pixel(icon: &ksni::Icon, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * icon.width + x) * 4) as usize;
        [
            icon.data[i],
            icon.data[i + 1],
            icon.data[i + 2],
            icon.data[i + 3],
        ]
    }

    #[test]
    fn badge_and_cut_out_ring_are_where_expected() -> Result<(), String> {
        let doc = svg(Style::Color, Badge::Updates).ok_or("no svg")?;
        let icon = render(&doc, 400).ok_or("no render")?;
        // Badge rim, left of the arrow: opaque orange #f67400.
        assert_eq!(pixel(&icon, 215, 300), [255, 0xf6, 0x74, 0x00]);
        // Inside the transparent ring, where the logo would otherwise be.
        assert_eq!(pixel(&icon, 300, 191)[0], 0);
        // Logo body far from the badge stays opaque.
        assert_eq!(pixel(&icon, 100, 300)[0], 255);
        // Without a badge the same ring spot is logo.
        let plain =
            render(&svg(Style::Color, Badge::None).ok_or("no svg")?, 400).ok_or("no render")?;
        assert_eq!(pixel(&plain, 300, 191)[0], 255);
        Ok(())
    }

    #[test]
    fn flat_styles_use_one_colour() -> Result<(), String> {
        let icon =
            render(&svg(Style::Dark, Badge::None).ok_or("no svg")?, 400).ok_or("no render")?;
        assert_eq!(pixel(&icon, 100, 300), [255, 0x23, 0x26, 0x29]);
        Ok(())
    }
}
