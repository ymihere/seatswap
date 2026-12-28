//! Tray icon drawing (spec §8.1, §8.2, §7.3).
//!
//! The icon is a disc in the active account's colour with its abbreviation (or
//! the ring's percent, setting `iconText`) and a ring that shows how much of
//! the binding usage limit is used. Everything is drawn at run time so every
//! size the platform asks for is sharp.

use ab_glyph::{point, Font, FontRef, Glyph, PxScale, ScaleFont};
use tiny_skia::{FillRule, LineCap, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

use crate::format::{letter_color, LETTER_DARK};

const FONT_BYTES: &[u8] = include_bytes!("../assets/DejaVuSans-Bold.ttf");

/// The grey of the unfilled part of the ring.
const RING_GREY: [u8; 3] = [0x55, 0x5b, 0x66];
const WHITE: [u8; 3] = [0xff, 0xff, 0xff];

/// What the tray icon shows for the active account (docs/implementation.md).
pub struct IconSpec {
    /// What the disc shows: 1–2 characters, the account's validated
    /// abbreviation or the ring's percent (`tray::icon_spec`).
    pub text: String,
    /// The account's colour.
    pub account_color: [u8; 3],
    /// Base arc clockwise from 12 o'clock (`0% -> base%`) and its RGB load
    /// colour. `None` = unknown → grey ring.
    pub ring: Option<(f64, [u8; 3])>,
    /// Optional second arc drawn clockwise from `base% -> ext%` in its RGB
    /// colour when `iconLimit` is `Binding` and the 5h session exceeds the
    /// weekly limit (`ring` holds the week, `ring_extension` holds the 5h
    /// session).
    pub ring_extension: Option<(f64, [u8; 3])>,
    /// Draw the lock badge in the bottom-right quarter.
    pub locked: bool,
    /// White ring and disc outline, white letters on a transparent disc.
    pub monochrome: bool,
}

/// Straight (not premultiplied) RGBA, `size_px` × `size_px`, row-major.
pub fn render(spec: &IconSpec, size_px: u32) -> Vec<u8> {
    if size_px == 0 {
        return Vec::new();
    }
    let geometry = Geometry::new(size_px);
    let Some(mut pixmap) = Pixmap::new(size_px, size_px) else {
        // Unreachable for a non-zero size; loud in debug builds.
        debug_assert!(false, "a non-zero icon size is a valid pixmap size");
        return Vec::new();
    };

    draw_ring(&mut pixmap, spec, &geometry);
    draw_disc(&mut pixmap, spec, &geometry);
    draw_letters(&mut pixmap, spec, &geometry);
    if spec.locked {
        draw_lock(&mut pixmap, &geometry);
    }

    let mut rgba = Vec::with_capacity((size_px as usize) * (size_px as usize) * 4);
    for pixel in pixmap.pixels() {
        let color = pixel.demultiply();
        rgba.extend_from_slice(&[color.red(), color.green(), color.blue(), color.alpha()]);
    }
    rgba
}

/// Straight (not premultiplied) row-major RGBA horizontal strip of `specs`,
/// each `size_px` × `size_px` with `gap_px` transparent columns between gauges.
pub fn render_strip(specs: &[IconSpec], size_px: u32, gap_px: u32) -> (Vec<u8>, u32, u32) {
    if specs.is_empty() || size_px == 0 {
        return (Vec::new(), 0, 0);
    }
    if specs.len() == 1 {
        return (render(&specs[0], size_px), size_px, size_px);
    }
    let Ok(count) = u32::try_from(specs.len()) else {
        debug_assert!(false, "too many strip gauges for u32 dimensions");
        return (Vec::new(), 0, 0);
    };
    let Some(width) = count
        .checked_mul(size_px)
        .and_then(|gauges_w| (count - 1).checked_mul(gap_px)?.checked_add(gauges_w))
    else {
        debug_assert!(false, "strip width overflows u32");
        return (Vec::new(), 0, 0);
    };
    let height = size_px;
    let Some(byte_len) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        debug_assert!(false, "strip buffer size overflows usize");
        return (Vec::new(), 0, 0);
    };
    let mut rgba = vec![0u8; byte_len];
    let row_bytes = (size_px as usize) * 4;
    let strip_row_bytes = (width as usize) * 4;
    let stride_px = (size_px as usize) + (gap_px as usize);
    for (index, spec) in specs.iter().enumerate() {
        let tile = render(spec, size_px);
        let x_offset_bytes = index * stride_px * 4;
        for y in 0..(size_px as usize) {
            let src_start = y * row_bytes;
            let dst_start = y * strip_row_bytes + x_offset_bytes;
            rgba[dst_start..dst_start + row_bytes]
                .copy_from_slice(&tile[src_start..src_start + row_bytes]);
        }
    }
    (rgba, width, height)
}

/// The circle geometry shared by every part of the icon.
struct Geometry {
    size: f32,
    cx: f32,
    cy: f32,
    /// Outer edge of the ring.
    outer: f32,
    /// Inner edge of the ring.
    inner: f32,
    /// Radius of the account-coloured disc (inside the ring, with the 1 px gap).
    disc_radius: f32,
}

impl Geometry {
    fn new(size_px: u32) -> Geometry {
        let size = size_px as f32;
        // Keep the anti-aliased outer edge inside the canvas.
        let outer = (size / 2.0 - 0.5).max(0.5);
        let ring_width = (size / 8.0).max(2.0).min(outer);
        let inner = (outer - ring_width).max(0.0);
        let gap = if size_px >= 22 { 1.0 } else { 0.0 };
        let disc_radius = (inner - gap).max(0.0);
        Geometry {
            size,
            cx: size / 2.0,
            cy: size / 2.0,
            outer,
            inner,
            disc_radius,
        }
    }
}

fn clamp_ring_percent(percent: f64) -> f64 {
    debug_assert!(
        percent.is_nan() || percent >= 0.0,
        "ring percent must not be negative"
    );
    if percent > 0.0 {
        percent.min(100.0)
    } else {
        0.0
    }
}

fn fill_annulus(pixmap: &mut Pixmap, geometry: &Geometry, color: [u8; 3], alpha: u8) {
    if let Some(path) = annulus(geometry, geometry.outer, geometry.inner) {
        pixmap.fill_path(
            &path,
            &solid(color, alpha),
            FillRule::EvenOdd,
            Transform::identity(),
            None,
        );
    }
}

fn fill_arc(
    pixmap: &mut Pixmap,
    geometry: &Geometry,
    start: f32,
    sweep: f32,
    color: [u8; 3],
    alpha: u8,
) {
    if let Some(path) = arc_annulus(geometry, geometry.outer, geometry.inner, start, sweep) {
        pixmap.fill_path(
            &path,
            &solid(color, alpha),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn draw_ring(pixmap: &mut Pixmap, spec: &IconSpec, geometry: &Geometry) {
    // The unfilled ring is a full annulus: grey, or white at 35 % in monochrome.
    let (unfilled, unfilled_alpha) = if spec.monochrome {
        (WHITE, 89)
    } else {
        (RING_GREY, 255)
    };
    fill_annulus(pixmap, geometry, unfilled, unfilled_alpha);

    let Some((base_percent, base_color)) = spec.ring else {
        return;
    };
    let base = clamp_ring_percent(base_percent);
    let base_fill = if spec.monochrome { WHITE } else { base_color };

    let extension = spec
        .ring_extension
        .map(|(ext_percent, ext_color)| (clamp_ring_percent(ext_percent), ext_color))
        .filter(|(ext, _)| *ext > base);

    let Some((ext, ext_color)) = extension else {
        if base == 0.0 {
            return;
        }
        if base >= 100.0 {
            fill_annulus(pixmap, geometry, base_fill, 255);
        } else {
            let sweep = std::f32::consts::TAU * (base as f32 / 100.0);
            fill_arc(pixmap, geometry, 0.0, sweep, base_fill, 255);
        }
        return;
    };

    // Split ring: base arc `0 -> base`, extension arc `base -> ext`.
    if base > 0.0 {
        let sweep = std::f32::consts::TAU * (base as f32 / 100.0);
        fill_arc(pixmap, geometry, 0.0, sweep, base_fill, 255);
    }

    let (ext_fill, ext_alpha) = if spec.monochrome {
        (WHITE, 165)
    } else {
        (ext_color, 255)
    };
    if base == 0.0 && ext >= 100.0 {
        fill_annulus(pixmap, geometry, ext_fill, ext_alpha);
    } else {
        let start = std::f32::consts::TAU * (base as f32 / 100.0);
        let sweep = std::f32::consts::TAU * ((ext - base) as f32 / 100.0);
        fill_arc(pixmap, geometry, start, sweep, ext_fill, ext_alpha);
    }

    if !spec.monochrome {
        let mid_r = (geometry.outer + geometry.inner) / 2.0;
        if mid_r > 0.0 {
            let sep_px = (geometry.size / 28.0).max(0.9);
            let half_angle = ((sep_px / 2.0) / mid_r).min(std::f32::consts::FRAC_PI_4);
            if base > 1.0 && ext - base > 1.0 {
                let w_angle = std::f32::consts::TAU * (base as f32 / 100.0);
                let cut_start = (w_angle - half_angle).max(0.0);
                let cut_end = (w_angle + half_angle).min(std::f32::consts::TAU);
                fill_arc(
                    pixmap,
                    geometry,
                    cut_start,
                    cut_end - cut_start,
                    LETTER_DARK,
                    255,
                );
            }
            if ext >= 100.0 && base > 1.0 && base < 99.0 {
                // Extension wraps back to 12 o'clock where the base arc starts.
                fill_arc(
                    pixmap,
                    geometry,
                    -half_angle,
                    2.0 * half_angle,
                    LETTER_DARK,
                    255,
                );
            }
        }
    }
}

fn draw_disc(pixmap: &mut Pixmap, spec: &IconSpec, geometry: &Geometry) {
    if geometry.disc_radius <= 0.0 {
        return;
    }
    let Some(path) = PathBuilder::from_circle(geometry.cx, geometry.cy, geometry.disc_radius)
    else {
        return;
    };
    if spec.monochrome {
        // Transparent disc with a white outline.
        let stroke = Stroke {
            width: (geometry.size / 32.0).max(1.0),
            line_cap: LineCap::Butt,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &path,
            &solid(WHITE, 255),
            &stroke,
            Transform::identity(),
            None,
        );
    } else {
        pixmap.fill_path(
            &path,
            &solid(spec.account_color, 255),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn draw_letters(pixmap: &mut Pixmap, spec: &IconSpec, geometry: &Geometry) {
    let chars: Vec<char> = spec.text.chars().take(2).collect();
    if chars.is_empty() || geometry.disc_radius <= 0.0 {
        return;
    }
    let Ok(font) = FontRef::try_from_slice(FONT_BYTES) else {
        // The font is compiled in; an invalid asset is a build problem.
        debug_assert!(false, "the bundled icon font is valid");
        return;
    };
    let Some(h_glyph) = font.outline(font.glyph_id('H')) else {
        debug_assert!(false, "the bundled icon font has an H glyph");
        return;
    };
    // ab_glyph gives the outline box with y pointing up (min.y is the top, so
    // `height()` is negative); the cap height is its absolute size.
    let cap_ratio = h_glyph.bounds.height().abs() / font.height_unscaled();
    let disc_diameter = geometry.disc_radius * 2.0;
    let target_cap = disc_diameter * if chars.len() == 1 { 0.60 } else { 0.45 };
    let mut scale_y = target_cap / cap_ratio;
    if geometry.size >= 16.0 {
        // The font itself never gets smaller than 9 px.
        scale_y = scale_y.max(9.0);
    }

    // Measure the advance width at the chosen height, then squeeze x only.
    let measured = font.as_scaled(PxScale::from(scale_y));
    let mut advance = 0.0;
    for (index, ch) in chars.iter().enumerate() {
        let id = font.glyph_id(*ch);
        advance += measured.h_advance(id);
        if let Some(next) = chars.get(index + 1) {
            advance += measured.kern(id, font.glyph_id(*next));
        }
    }
    let max_width = disc_diameter * 0.8;
    let scale_x = if advance > max_width && advance > 0.0 {
        scale_y * (max_width / advance)
    } else {
        scale_y
    };

    let scale = PxScale {
        x: scale_x,
        y: scale_y,
    };
    let scaled = font.as_scaled(scale);
    let mut pen = 0.0;
    let mut positions = Vec::with_capacity(chars.len());
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (index, ch) in chars.iter().enumerate() {
        let id = font.glyph_id(*ch);
        positions.push((id, pen));
        let glyph = Glyph {
            id,
            scale,
            position: point(pen, 0.0),
        };
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            min_x = min_x.min(bounds.min.x);
            min_y = min_y.min(bounds.min.y);
            max_x = max_x.max(bounds.max.x);
            max_y = max_y.max(bounds.max.y);
        }
        pen += scaled.h_advance(id);
        if let Some(next) = chars.get(index + 1) {
            pen += scaled.kern(id, font.glyph_id(*next));
        }
    }
    if !min_x.is_finite() {
        return;
    }

    // Optical centring: the glyph bounding box, not the line metrics.
    let offset_x = geometry.cx - (min_x + max_x) / 2.0;
    let offset_y = geometry.cy - (min_y + max_y) / 2.0;

    let color = if spec.monochrome {
        WHITE
    } else {
        letter_color(spec.account_color)
    };

    let radius_squared = geometry.disc_radius * geometry.disc_radius;
    let width = pixmap.width();
    let height = pixmap.height();
    let data = pixmap.data_mut();
    for (id, glyph_pen) in positions {
        let glyph = Glyph {
            id,
            scale,
            position: point(glyph_pen + offset_x, offset_y),
        };
        let Some(outlined) = font.outline_glyph(glyph) else {
            continue;
        };
        let origin = outlined.px_bounds().min;
        outlined.draw(|x, y, coverage| {
            let px = x as f32 + origin.x + 0.5;
            let py = y as f32 + origin.y + 0.5;
            // Keep the letters inside the disc.
            let dx = px - geometry.cx;
            let dy = py - geometry.cy;
            if dx * dx + dy * dy > radius_squared {
                return;
            }
            let glyph_x = (x as f32 + origin.x) as i64;
            let glyph_y = (y as f32 + origin.y) as i64;
            if glyph_x < 0 || glyph_y < 0 || glyph_x >= width as i64 || glyph_y >= height as i64 {
                return;
            }
            blend_over(data, width, glyph_x as u32, glyph_y as u32, color, coverage);
        });
    }
}

fn draw_lock(pixmap: &mut Pixmap, geometry: &Geometry) {
    let size = geometry.size;
    let badge = (size * 0.30).max(4.0);
    let margin = (size * 0.03).max(1.0);
    let center_x = geometry.cx + badge * 0.5 + margin;
    let center_y = geometry.cy + badge * 0.5 + margin;

    let body_width = badge * 0.62;
    let body_height = badge * 0.46;
    let body_left = center_x - body_width / 2.0;
    let body_top = center_y - body_height * 0.15;
    let outline = (badge * 0.08).max(0.5);

    // Dark outline first, white body on top.
    fill_rect(
        pixmap,
        body_left - outline,
        body_top - outline,
        body_width + 2.0 * outline,
        body_height + 2.0 * outline,
        LETTER_DARK,
    );
    fill_rect(pixmap, body_left, body_top, body_width, body_height, WHITE);

    // The shackle: a half circle above the body, dark like the outline.
    let shackle_radius = badge * 0.24;
    let steps = 24;
    let mut builder = PathBuilder::new();
    for step in 0..=steps {
        let angle = std::f32::consts::PI + std::f32::consts::PI * (step as f32 / steps as f32);
        let x = center_x + shackle_radius * angle.cos();
        let y = body_top + shackle_radius * angle.sin();
        if step == 0 {
            builder.move_to(x, y);
        } else {
            builder.line_to(x, y);
        }
    }
    if let Some(path) = builder.finish() {
        let stroke = Stroke {
            width: (badge * 0.16).max(1.0),
            line_cap: LineCap::Butt,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &path,
            &solid(LETTER_DARK, 255),
            &stroke,
            Transform::identity(),
            None,
        );
    }
}

fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, width: f32, height: f32, color: [u8; 3]) {
    let Some(rect) = tiny_skia::Rect::from_xywh(x, y, width, height) else {
        return;
    };
    let mut builder = PathBuilder::new();
    builder.push_rect(rect);
    if let Some(path) = builder.finish() {
        pixmap.fill_path(
            &path,
            &solid(color, 255),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn solid(color: [u8; 3], alpha: u8) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color[0], color[1], color[2], alpha);
    paint
}

fn annulus(geometry: &Geometry, outer: f32, inner: f32) -> Option<Path> {
    if outer <= 0.0 {
        return None;
    }
    let mut builder = PathBuilder::new();
    builder.push_circle(geometry.cx, geometry.cy, outer);
    if inner > 0.0 {
        builder.push_circle(geometry.cx, geometry.cy, inner);
    }
    builder.finish()
}

/// A filled sector of an annulus, clockwise from 12 o'clock.
fn arc_annulus(
    geometry: &Geometry,
    outer: f32,
    inner: f32,
    start: f32,
    sweep: f32,
) -> Option<Path> {
    if outer <= 0.0 || sweep <= 0.0 {
        return None;
    }
    let steps = ((sweep.abs() / (std::f32::consts::PI / 64.0)).ceil() as usize).max(2);
    let mut builder = PathBuilder::new();
    for step in 0..=steps {
        let angle = start + sweep * (step as f32 / steps as f32);
        let (sin, cos) = angle.sin_cos();
        let x = geometry.cx + outer * sin;
        let y = geometry.cy - outer * cos;
        if step == 0 {
            builder.move_to(x, y);
        } else {
            builder.line_to(x, y);
        }
    }
    for step in (0..=steps).rev() {
        let angle = start + sweep * (step as f32 / steps as f32);
        let (sin, cos) = angle.sin_cos();
        builder.line_to(geometry.cx + inner * sin, geometry.cy - inner * cos);
    }
    builder.close();
    builder.finish()
}

fn blend_over(data: &mut [u8], width: u32, x: u32, y: u32, color: [u8; 3], coverage: f32) {
    if x >= width {
        return;
    }
    let index = ((y as usize * width as usize) + x as usize) * 4;
    if index + 3 >= data.len() {
        return;
    }
    let coverage = coverage.clamp(0.0, 1.0);
    let source_alpha = (coverage * 255.0).round() as u32;
    if source_alpha == 0 {
        return;
    }
    let inverse = 255 - source_alpha;
    for channel in 0..3 {
        let source = (color[channel] as u32 * source_alpha + 127) / 255;
        let destination = data[index + channel] as u32;
        data[index + channel] = (source + (destination * inverse + 127) / 255) as u8;
    }
    let destination_alpha = data[index + 3] as u32;
    data[index + 3] = (source_alpha + (destination_alpha * inverse + 127) / 255).min(255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(abbr: &str, account_color: [u8; 3], ring: Option<(f64, [u8; 3])>) -> IconSpec {
        IconSpec {
            text: abbr.to_string(),
            account_color,
            ring,
            ring_extension: None,
            locked: false,
            monochrome: false,
        }
    }

    fn pixel(data: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let index = ((y as usize * size as usize) + x as usize) * 4;
        [
            data[index],
            data[index + 1],
            data[index + 2],
            data[index + 3],
        ]
    }

    fn assert_close(actual: [u8; 4], expected: [u8; 4], tolerance: u8) {
        for channel in 0..4 {
            let difference = actual[channel].abs_diff(expected[channel]);
            assert!(
                difference <= tolerance,
                "pixel {actual:?} is not within {tolerance} of {expected:?} (channel {channel})"
            );
        }
    }

    /// The middle of the ring at `size`, using the contract's width.
    fn ring_mid_radius(size: u32) -> f32 {
        size as f32 / 2.0 - 0.5 - (size as f32 / 8.0).max(2.0) / 2.0
    }

    #[test]
    fn output_has_one_rgba_pixel_per_pixel() {
        for size in [16, 20, 22, 24, 32, 44, 64, 96] {
            let data = render(
                &spec("AS", [0x1e, 0x3a, 0x8a], Some((30.0, [0x22, 0xc5, 0x5e]))),
                size,
            );
            assert_eq!(data.len(), (size * size * 4) as usize, "size {size}");
        }
    }

    #[test]
    fn corners_are_transparent() {
        for size in [16, 20, 22, 24, 32, 44, 64, 96] {
            let data = render(
                &spec("AS", [0x1e, 0x3a, 0x8a], Some((30.0, [0x22, 0xc5, 0x5e]))),
                size,
            );
            for (x, y) in [(0, 0), (size - 1, 0), (0, size - 1), (size - 1, size - 1)] {
                assert_eq!(
                    pixel(&data, size, x, y)[3],
                    0,
                    "corner ({x},{y}) at size {size}"
                );
            }
        }
    }

    #[test]
    fn ring_begins_at_twelve_oclock() {
        let size = 22;
        let mid = ring_mid_radius(size);
        let x = size / 2;
        let y = (size as f32 / 2.0 - mid).floor() as u32;
        let green = [0x22, 0xc5, 0x5e];

        let filled = render(&spec("AS", [0x1e, 0x3a, 0x8a], Some((30.0, green))), size);
        assert_close(
            pixel(&filled, size, x, y),
            [green[0], green[1], green[2], 255],
            2,
        );

        let unknown = render(&spec("AS", [0x1e, 0x3a, 0x8a], None), size);
        assert_close(pixel(&unknown, size, x, y), [0x55, 0x5b, 0x66, 255], 2);
    }

    #[test]
    fn ring_fills_clockwise_past_three_oclock() {
        let size = 22;
        let mid = ring_mid_radius(size);
        let x = ((size as f32 / 2.0 + mid).floor()) as u32;
        let y = size / 2;
        let green = [0x22, 0xc5, 0x5e];

        let thirty = render(&spec("AS", [0x1e, 0x3a, 0x8a], Some((30.0, green))), size);
        assert_close(
            pixel(&thirty, size, x, y),
            [green[0], green[1], green[2], 255],
            2,
        );

        let twenty = render(&spec("AS", [0x1e, 0x3a, 0x8a], Some((20.0, green))), size);
        assert_close(pixel(&twenty, size, x, y), [0x55, 0x5b, 0x66, 255], 2);
    }

    #[test]
    fn disc_shows_the_account_colour_left_of_the_letters() {
        let size = 32;
        let account = [0x1e, 0x3a, 0x8a];
        let disc_radius = size as f32 / 2.0 - 0.5 - (size as f32 / 8.0).max(2.0) - 1.0;
        let data = render(&spec("WM", account, None), size);
        let x = ((size as f32 / 2.0 - disc_radius * 0.9).floor()) as u32;
        let y = size / 2;
        assert_close(
            pixel(&data, size, x, y),
            [account[0], account[1], account[2], 255],
            1,
        );
    }

    #[test]
    fn two_letters_fit_inside_the_disc_at_sixteen_px() {
        let size = 16;
        let disc_radius = size as f32 / 2.0 - 0.5 - (size as f32 / 8.0).max(2.0);
        let data = render(
            &spec("WM", [0x1e, 0x3a, 0x8a], Some((50.0, [0x22, 0xc5, 0x5e]))),
            size,
        );
        let mut white_inside = 0;
        for y in 0..size {
            for x in 0..size {
                let pixel = pixel(&data, size, x, y);
                let dx = x as f32 + 0.5 - size as f32 / 2.0;
                let dy = y as f32 + 0.5 - size as f32 / 2.0;
                let inside = dx * dx + dy * dy <= disc_radius * disc_radius + 0.01;
                let white = pixel[0] > 200 && pixel[1] > 200 && pixel[2] > 200 && pixel[3] == 255;
                if inside && white {
                    white_inside += 1;
                }
                assert!(
                    inside || !white,
                    "letter pixel outside the disc at ({x},{y})"
                );
            }
        }
        assert!(
            white_inside > 0,
            "the letters were not drawn inside the disc"
        );
    }

    #[test]
    fn letters_are_white_on_a_dark_account_and_dark_on_a_light_one() {
        let size = 64;
        let disc_radius = size as f32 / 2.0 - 0.5 - (size as f32 / 8.0).max(2.0) - 1.0;

        let dark_account = [0x1e, 0x3a, 0x8a];
        let dark_data = render(&spec("A", dark_account, None), size);
        let found = most_different_pixel(&dark_data, size, disc_radius, dark_account);
        assert!(
            found[0] > 200 && found[1] > 200 && found[2] > 200,
            "expected a white letter on #1e3a8a, found {found:?}"
        );
        assert_eq!(found[3], 255);

        let light_account = [0xfd, 0xe0, 0x47];
        let light_data = render(&spec("A", light_account, None), size);
        let found = most_different_pixel(&light_data, size, disc_radius, light_account);
        assert!(
            found[0] < 80 && found[1] < 80 && found[2] < 80,
            "expected a dark letter on #fde047, found {found:?}"
        );
        assert_eq!(found[3], 255);
    }

    fn most_different_pixel(data: &[u8], size: u32, radius: f32, reference: [u8; 3]) -> [u8; 4] {
        let mut best = [0, 0, 0, 0];
        let mut best_distance = -1i32;
        for y in 0..size {
            for x in 0..size {
                let dx = x as f32 + 0.5 - size as f32 / 2.0;
                let dy = y as f32 + 0.5 - size as f32 / 2.0;
                if dx * dx + dy * dy > (radius - 1.0) * (radius - 1.0) {
                    continue;
                }
                let pixel = pixel(data, size, x, y);
                let distance = (0..3)
                    .map(|channel| {
                        let difference = pixel[channel] as i32 - reference[channel] as i32;
                        difference * difference
                    })
                    .sum();
                if distance > best_distance {
                    best_distance = distance;
                    best = pixel;
                }
            }
        }
        best
    }

    #[test]
    fn rendering_is_deterministic() {
        let spec = spec("AS", [0x1e, 0x3a, 0x8a], Some((37.5, [0xf5, 0x9e, 0x0b])));
        for size in [16, 22, 32, 64] {
            assert_eq!(render(&spec, size), render(&spec, size), "size {size}");
        }
    }

    #[test]
    fn the_lock_badge_stays_in_the_bottom_right_quarter() {
        let size = 32;
        let unlocked_spec = spec("AS", [0x1e, 0x3a, 0x8a], Some((100.0, [0xef, 0x44, 0x44])));
        let unlocked = render(&unlocked_spec, size);
        let mut locked_spec = spec("AS", [0x1e, 0x3a, 0x8a], Some((100.0, [0xef, 0x44, 0x44])));
        locked_spec.locked = true;
        let locked = render(&locked_spec, size);

        let mut changes = 0;
        for y in 0..size {
            for x in 0..size {
                if pixel(&unlocked, size, x, y) != pixel(&locked, size, x, y) {
                    changes += 1;
                    assert!(
                        x >= size / 2 && y >= size / 2,
                        "lock badge changed ({x},{y}), outside the bottom-right quarter"
                    );
                }
            }
        }
        assert!(changes > 0, "the lock badge did not change any pixel");
    }

    /// Rows of the centre column band that hold letter ink (white letters on a
    /// dark disc). The band stays well inside the disc, so the ring and its
    /// white edge never count.
    fn letter_rows(rgba: &[u8], size: u32) -> u32 {
        let centre = size as f32 / 2.0;
        let band = size as f32 * 0.15;
        let mut rows = 0;
        for y in 0..size {
            let dy = y as f32 + 0.5 - centre;
            if dy.abs() > size as f32 * 0.3 {
                continue;
            }
            let ink = (0..size).any(|x| {
                let dx = x as f32 + 0.5 - centre;
                if dx.abs() > band {
                    return false;
                }
                let i = ((y * size + x) * 4) as usize;
                rgba[i] > 200 && rgba[i + 1] > 200 && rgba[i + 2] > 200
            });
            if ink {
                rows += 1;
            }
        }
        rows
    }

    /// Before the fix the cap height came out negative, the 9 px floor took
    /// over, and the letters were 9 px tall at every icon size.
    #[test]
    fn letters_grow_with_the_icon() {
        let spec = IconSpec {
            text: "H".to_string(),
            account_color: [0x1e, 0x3a, 0x8a],
            ring: None,
            ring_extension: None,
            locked: false,
            monochrome: false,
        };
        let small = letter_rows(&render(&spec, 64), 64);
        let large = letter_rows(&render(&spec, 256), 256);
        // One letter is 60 % of the disc; the disc is well over half the icon.
        assert!(small >= 15, "64 px icon: H is {small} rows tall");
        assert!(large >= 60, "256 px icon: H is {large} rows tall");
        assert!(
            large >= small * 3,
            "64 px: {small} rows, 256 px: {large} rows"
        );
    }

    fn ring_pixel(data: &[u8], size: u32, percent: f32) -> [u8; 4] {
        let mid = ring_mid_radius(size);
        let angle = std::f32::consts::TAU * (percent / 100.0);
        let (sin, cos) = angle.sin_cos();
        let x = (size as f32 / 2.0 + mid * sin).floor() as u32;
        let y = (size as f32 / 2.0 - mid * cos).floor() as u32;
        pixel(data, size, x, y)
    }

    fn rgb_sum(px: [u8; 4]) -> u32 {
        px[0] as u32 + px[1] as u32 + px[2] as u32
    }

    #[test]
    fn split_ring_draws_week_arc_separator_and_5h_extension_clockwise() {
        let green = [0x22, 0xc5, 0x5e];
        let amber = [0xf5, 0x9e, 0x0b];
        let mint = [0x86, 0xef, 0xac];

        for size in [32_u32, 22] {
            for ext_color in [amber, mint] {
                let mut split = spec("AC", [0x1e, 0x3a, 0x8a], Some((25.0, green)));
                split.ring_extension = Some((75.0, ext_color));
                let data = render(&split, size);

                // ~1–2 o'clock (12.5%) is the weekly base arc.
                assert_close(
                    ring_pixel(&data, size, 12.5),
                    [green[0], green[1], green[2], 255],
                    2,
                );

                // 3 o'clock (25.0%) carries the dark LETTER_DARK radial cut.
                let cut = ring_pixel(&data, size, 25.0);
                assert_eq!(cut[3], 255, "size {size}: separator pixel must be opaque");
                let ext_sum = ext_color[0] as u32 + ext_color[1] as u32 + ext_color[2] as u32;
                assert!(
                    rgb_sum(cut) < ext_sum * 3 / 4,
                    "size {size}: expected dark separator cut at 3 o'clock, got {cut:?} (ext {ext_color:?})"
                );

                // 6 o'clock (50.0%) is the 5h extension arc.
                assert_close(
                    ring_pixel(&data, size, 50.0),
                    [ext_color[0], ext_color[1], ext_color[2], 255],
                    2,
                );

                // ~10–11 o'clock (87.5%) is unfilled RING_GREY.
                assert_close(
                    ring_pixel(&data, size, 87.5),
                    [RING_GREY[0], RING_GREY[1], RING_GREY[2], 255],
                    2,
                );
            }

            // Full 100% extension: week 50% + 5h 100% draws both halves and dark cuts
            // at 6 o'clock and 12 o'clock, with no RING_GREY left in either half.
            let mut full = spec("AC", [0x1e, 0x3a, 0x8a], Some((50.0, green)));
            full.ring_extension = Some((100.0, amber));
            let data = render(&full, size);

            // 3 o'clock (25%) is green, 9 o'clock (75%) is amber.
            assert_close(
                ring_pixel(&data, size, 25.0),
                [green[0], green[1], green[2], 255],
                2,
            );
            assert_close(
                ring_pixel(&data, size, 75.0),
                [amber[0], amber[1], amber[2], 255],
                2,
            );

            // Both 6 o'clock (50%) and 12 o'clock (0%/100%) have dark cuts.
            let green_sum = green[0] as u32 + green[1] as u32 + green[2] as u32;
            let cut_six = ring_pixel(&data, size, 50.0);
            let cut_twelve = ring_pixel(&data, size, 0.0);
            assert_eq!(cut_six[3], 255);
            assert_eq!(cut_twelve[3], 255);
            assert!(
                rgb_sum(cut_six) < green_sum * 3 / 4,
                "size {size}: expected dark separator cut at 6 o'clock, got {cut_six:?}"
            );
            assert!(
                rgb_sum(cut_twelve) < green_sum * 3 / 4,
                "size {size}: expected dark separator cut at 12 o'clock, got {cut_twelve:?}"
            );

            // Neither filled half contains RING_GREY away from the cuts.
            for pct in [10.0_f32, 20.0, 35.0, 40.0, 60.0, 70.0, 85.0, 90.0] {
                let px = ring_pixel(&data, size, pct);
                let expected = if pct < 50.0 { green } else { amber };
                assert_close(px, [expected[0], expected[1], expected[2], 255], 2);
            }
        }

        // Zero-week base (0%) with 5h extension (80% and 100%) draws the extension cleanly
        // without radial dark cuts.
        let gold = [0xfd, 0xe0, 0x47];
        let mut zero_base = spec("AC", [0x1e, 0x3a, 0x8a], Some((0.0, green)));
        zero_base.ring_extension = Some((80.0, gold));
        let data = render(&zero_base, 32);
        assert_close(
            ring_pixel(&data, 32, 25.0),
            [gold[0], gold[1], gold[2], 255],
            2,
        );
        assert_close(
            ring_pixel(&data, 32, 90.0),
            [RING_GREY[0], RING_GREY[1], RING_GREY[2], 255],
            2,
        );

        let mut zero_full = spec("AC", [0x1e, 0x3a, 0x8a], Some((0.0, green)));
        zero_full.ring_extension = Some((100.0, gold));
        let data = render(&zero_full, 32);
        for pct in [0.0_f32, 25.0, 50.0, 75.0] {
            assert_close(
                ring_pixel(&data, 32, pct),
                [gold[0], gold[1], gold[2], 255],
                2,
            );
        }

        // Extension <= base or NaN renders identically to a single ring; ring = None stays grey.
        let single = spec("AC", [0x1e, 0x3a, 0x8a], Some((60.0, green)));
        let mut ignored_ext = spec("AC", [0x1e, 0x3a, 0x8a], Some((60.0, green)));
        ignored_ext.ring_extension = Some((40.0, amber));
        assert_eq!(render(&single, 32), render(&ignored_ext, 32));
        ignored_ext.ring_extension = Some((f64::NAN, amber));
        assert_eq!(render(&single, 32), render(&ignored_ext, 32));

        let unknown = spec("AC", [0x1e, 0x3a, 0x8a], None);
        let mut unknown_with_ext = spec("AC", [0x1e, 0x3a, 0x8a], None);
        unknown_with_ext.ring_extension = Some((80.0, amber));
        assert_eq!(render(&unknown, 32), render(&unknown_with_ext, 32));

        // Monochrome split ring uses distinct opacities and omits the dark radial cut.
        let mut mono = spec("AC", [0x1e, 0x3a, 0x8a], Some((25.0, green)));
        mono.ring_extension = Some((75.0, amber));
        mono.monochrome = true;
        let data = render(&mono, 32);
        let base_px = ring_pixel(&data, 32, 12.5);
        let boundary_px = ring_pixel(&data, 32, 25.0);
        let ext_px = ring_pixel(&data, 32, 50.0);
        let unfilled_px = ring_pixel(&data, 32, 87.5);
        assert_eq!(base_px[3], 255);
        assert_eq!(
            &boundary_px[..3],
            &WHITE,
            "monochrome boundary at 3 o'clock must stay white (no dark radial cut), got {boundary_px:?}"
        );
        assert!(boundary_px[3] >= ext_px[3]);
        assert!(
            ext_px[3] > unfilled_px[3] && ext_px[3] < base_px[3],
            "monochrome extension alpha ({}) should sit between unfilled ({}) and base ({})",
            ext_px[3],
            unfilled_px[3],
            base_px[3]
        );
    }

    #[test]
    fn render_strip_places_gauges_left_to_right_with_transparent_gaps() {
        let size = 44;
        let gap = 6;
        let red = [0xd9, 0x77, 0x57];
        let blue = [0x25, 0x63, 0xeb];
        let dark = [0x11, 0x13, 0x18];

        // 0 gauges or 0 size -> empty.
        assert_eq!(render_strip(&[], size, gap), (Vec::new(), 0, 0));
        let single = spec("", red, Some((40.0, [0x22, 0xc5, 0x5e])));
        assert_eq!(
            render_strip(std::slice::from_ref(&single), 0, gap),
            (Vec::new(), 0, 0)
        );

        // 1 gauge -> 44×44 identical to `render`.
        let (one_rgba, one_w, one_h) = render_strip(std::slice::from_ref(&single), size, gap);
        assert_eq!((one_w, one_h), (size, size));
        assert_eq!(one_rgba, render(&single, size));

        // 3 gauges with gap = 6 -> 144×44.
        let specs = [
            spec("", red, Some((30.0, [0x22, 0xc5, 0x5e]))),
            spec("", blue, Some((60.0, [0xf5, 0x9e, 0x0b]))),
            spec("", dark, Some((90.0, [0xef, 0x44, 0x44]))),
        ];
        let (strip, width, height) = render_strip(&specs, size, gap);
        assert_eq!((width, height), (144, 44));
        assert_eq!(strip.len(), (width * height * 4) as usize);

        // Center pixels at x = 22, 72, 122 match each gauge's disc colour.
        for (center_x, color) in [(22_u32, red), (72, blue), (122, dark)] {
            assert_close(
                pixel(&strip, width, center_x, 22),
                [color[0], color[1], color[2], 255],
                1,
            );
        }

        // Gap columns x = 44..50 and x = 94..100 are completely transparent.
        for y in 0..height {
            for x in (44..50).chain(94..100) {
                assert_eq!(
                    pixel(&strip, width, x, y),
                    [0, 0, 0, 0],
                    "gap pixel ({x},{y}) must be transparent"
                );
            }
        }
    }

    #[test]
    #[ignore]
    fn write_previews() {
        // `target/` at the workspace root, whether or not CARGO_TARGET_DIR is set.
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target/icon-preview");
        std::fs::create_dir_all(&folder).unwrap();

        let examples = [
            (
                "as-22",
                22,
                IconSpec {
                    text: "AS".to_string(),
                    account_color: [0x1e, 0x3a, 0x8a],
                    ring: Some((37.0, [0x22, 0xc5, 0x5e])),
                    ring_extension: None,
                    locked: false,
                    monochrome: false,
                },
            ),
            (
                "p-32",
                32,
                IconSpec {
                    text: "P".to_string(),
                    account_color: [0x0f, 0x76, 0x6e],
                    ring: Some((72.0, [0xf5, 0x9e, 0x0b])),
                    ring_extension: None,
                    locked: false,
                    monochrome: false,
                },
            ),
            (
                "wm-64-locked",
                64,
                IconSpec {
                    text: "WM".to_string(),
                    account_color: [0xfd, 0xe0, 0x47],
                    ring: Some((100.0, [0xef, 0x44, 0x44])),
                    ring_extension: None,
                    locked: true,
                    monochrome: false,
                },
            ),
            (
                "as-64-mono",
                64,
                IconSpec {
                    text: "AS".to_string(),
                    account_color: [0x1e, 0x3a, 0x8a],
                    ring: Some((58.0, [0x22, 0xc5, 0x5e])),
                    ring_extension: None,
                    locked: false,
                    monochrome: true,
                },
            ),
            (
                "unknown-64",
                64,
                IconSpec {
                    text: "AS".to_string(),
                    account_color: [0x1e, 0x3a, 0x8a],
                    ring: None,
                    ring_extension: None,
                    locked: false,
                    monochrome: false,
                },
            ),
        ];

        for (name, size, example) in examples {
            let rgba = render(&example, size);
            let header = format!(
                "P7\nWIDTH {size}\nHEIGHT {size}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
            );
            let mut pam = Vec::with_capacity(header.len() + rgba.len());
            pam.extend_from_slice(header.as_bytes());
            pam.extend_from_slice(&rgba);
            std::fs::write(folder.join(format!("{name}.pam")), pam).unwrap();
        }
    }
}
