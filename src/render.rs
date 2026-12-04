use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};
use image::RgbaImage;
use std::path::Path;
use tiny_skia::{Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::model::{Annotation, contrast_text_color};

pub struct FontBundle {
    pub regular_bytes: Option<Vec<u8>>,
    pub regular: Option<FontArc>,
    pub bold: Option<FontArc>,
}

impl FontBundle {
    /// Load Windows system fonts that have full Vietnamese diacritics support.
    pub fn load_windows() -> Self {
        let regular_bytes = read_first_existing(&[
            r"C:\Windows\Fonts\segoeui.ttf",
            r"C:\Windows\Fonts\arial.ttf",
            r"C:\Windows\Fonts\tahoma.ttf",
        ]);
        let bold_bytes = read_first_existing(&[
            r"C:\Windows\Fonts\segoeuib.ttf",
            r"C:\Windows\Fonts\arialbd.ttf",
            r"C:\Windows\Fonts\tahomabd.ttf",
        ]);

        let regular = regular_bytes.as_ref().and_then(|b| FontArc::try_from_vec(b.clone()).ok());
        let bold = bold_bytes
            .as_ref()
            .and_then(|b| FontArc::try_from_vec(b.clone()).ok())
            .or_else(|| regular.clone());

        Self {
            regular_bytes,
            regular,
            bold,
        }
    }
}

fn read_first_existing(paths: &[&str]) -> Option<Vec<u8>> {
    for p in paths {
        if Path::new(p).exists()
            && let Ok(bytes) = std::fs::read(p)
        {
            return Some(bytes);
        }
    }
    None
}

fn to_skia_color(c: [u8; 4]) -> Color {
    Color::from_rgba8(c[0], c[1], c[2], c[3])
}

/// Render the base screenshot + all annotations into a crisp full-resolution RGBA image.
pub fn render_annotated(base: &RgbaImage, annotations: &[Annotation], fonts: &FontBundle) -> RgbaImage {
    let (w, h) = base.dimensions();
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return base.clone();
    };

    // Copy RGBA pixels into premultiplied Pixmap buffer
    let dst = pixmap.data_mut();
    let src = base.as_raw();
    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        let a = s[3] as u16;
        d[0] = ((s[0] as u16 * a + 127) / 255) as u8;
        d[1] = ((s[1] as u16 * a + 127) / 255) as u8;
        d[2] = ((s[2] as u16 * a + 127) / 255) as u8;
        d[3] = s[3];
    }

    for ann in annotations {
        match ann {
            Annotation::Rect { min, max, color, stroke, filled } => {
                draw_rect(&mut pixmap, *min, *max, *color, *stroke, *filled);
            }
            Annotation::Oval { min, max, color, stroke, filled } => {
                draw_oval(&mut pixmap, *min, *max, *color, *stroke, *filled);
            }
            Annotation::Line { start, end, color, stroke } => {
                draw_line_seg(&mut pixmap, *start, *end, *color, *stroke);
            }
            Annotation::Arrow { start, end, color, stroke } => {
                draw_arrow(&mut pixmap, *start, *end, *color, *stroke);
            }
            Annotation::Pen { points, color, stroke } => {
                draw_pen(&mut pixmap, points, *color, *stroke);
            }
            Annotation::Text { pos, text, color, font_size, bg_pill } => {
                if let Some(font) = &fonts.regular {
                    draw_text_annotation(&mut pixmap, font, *pos, text, *color, *font_size, *bg_pill);
                }
            }
            Annotation::Number { pos, value, color, radius } => {
                draw_number_badge(&mut pixmap, fonts.bold.as_ref(), *pos, *value, *color, *radius);
            }
            Annotation::Blur { min, max, block_size } => {
                draw_blur(&mut pixmap, *min, *max, *block_size);
            }
        }
    }

    // Unpremultiply back to straight RGBA
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    for (o, s) in out.chunks_exact_mut(4).zip(pixmap.data().chunks_exact(4)) {
        let a = s[3];
        if a == 255 || a == 0 {
            o.copy_from_slice(s);
        } else {
            let af = a as f32 / 255.0;
            o[0] = ((s[0] as f32 / af).min(255.0)) as u8;
            o[1] = ((s[1] as f32 / af).min(255.0)) as u8;
            o[2] = ((s[2] as f32 / af).min(255.0)) as u8;
            o[3] = a;
        }
    }

    RgbaImage::from_raw(w, h, out).unwrap_or_else(|| base.clone())
}

fn draw_blur(pixmap: &mut Pixmap, min: [f32; 2], max: [f32; 2], block_size: u32) {
    let pw = pixmap.width();
    let ph = pixmap.height();
    let x0 = (min[0].min(max[0]).floor().max(0.0) as u32).min(pw);
    let y0 = (min[1].min(max[1]).floor().max(0.0) as u32).min(ph);
    let x1 = (min[0].max(max[0]).ceil().max(0.0) as u32).min(pw);
    let y1 = (min[1].max(max[1]).ceil().max(0.0) as u32).min(ph);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let step = block_size.clamp(4, 40);
    let data = pixmap.data_mut();
    let stride = pw as usize;

    let mut by = y0;
    while by < y1 {
        let by_end = (by + step).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let bx_end = (bx + step).min(x1);
            let mut sum_r: u64 = 0;
            let mut sum_g: u64 = 0;
            let mut sum_b: u64 = 0;
            let mut sum_a: u64 = 0;
            let mut count: u64 = 0;

            for y in by..by_end {
                let row = y as usize * stride;
                for x in bx..bx_end {
                    let idx = (row + x as usize) * 4;
                    sum_r += data[idx] as u64;
                    sum_g += data[idx + 1] as u64;
                    sum_b += data[idx + 2] as u64;
                    sum_a += data[idx + 3] as u64;
                    count += 1;
                }
            }

            if count > 0 {
                let avg = [
                    (sum_r / count) as u8,
                    (sum_g / count) as u8,
                    (sum_b / count) as u8,
                    (sum_a / count) as u8,
                ];
                for y in by..by_end {
                    let row = y as usize * stride;
                    for x in bx..bx_end {
                        let idx = (row + x as usize) * 4;
                        data[idx..idx + 4].copy_from_slice(&avg);
                    }
                }
            }
            bx = bx_end;
        }
        by = by_end;
    }
}

fn draw_rect(pixmap: &mut Pixmap, min: [f32; 2], max: [f32; 2], color: [u8; 4], stroke_w: f32, filled: bool) {
    let w = (max[0] - min[0]).abs();
    let h = (max[1] - min[1]).abs();
    if w < 1.0 || h < 1.0 {
        return;
    }
    let Some(rect) = Rect::from_xywh(min[0].min(max[0]), min[1].min(max[1]), w, h) else {
        return;
    };
    let path = PathBuilder::from_rect(rect);

    if filled {
        let mut fill_paint = Paint::default();
        fill_paint.anti_alias = true;
        fill_paint.set_color(Color::from_rgba8(color[0], color[1], color[2], 70));
        pixmap.fill_path(&path, &fill_paint, FillRule::Winding, Transform::identity(), None);
    }

    let mut paint = Paint::default();
    paint.anti_alias = true;
    paint.set_color(to_skia_color(color));
    let stroke = Stroke {
        width: stroke_w,
        line_join: LineJoin::Miter,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn draw_oval(pixmap: &mut Pixmap, min: [f32; 2], max: [f32; 2], color: [u8; 4], stroke_w: f32, filled: bool) {
    let w = (max[0] - min[0]).abs();
    let h = (max[1] - min[1]).abs();
    if w < 1.0 || h < 1.0 {
        return;
    }
    let Some(rect) = Rect::from_xywh(min[0].min(max[0]), min[1].min(max[1]), w, h) else {
        return;
    };
    let Some(path) = PathBuilder::from_oval(rect) else {
        return;
    };

    if filled {
        let mut fill_paint = Paint::default();
        fill_paint.anti_alias = true;
        fill_paint.set_color(Color::from_rgba8(color[0], color[1], color[2], 70));
        pixmap.fill_path(&path, &fill_paint, FillRule::Winding, Transform::identity(), None);
    }

    let mut paint = Paint::default();
    paint.anti_alias = true;
    paint.set_color(to_skia_color(color));
    let stroke = Stroke {
        width: stroke_w,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn draw_line_seg(pixmap: &mut Pixmap, start: [f32; 2], end: [f32; 2], color: [u8; 4], stroke_w: f32) {
    let mut pb = PathBuilder::new();
    pb.move_to(start[0], start[1]);
    pb.line_to(end[0], end[1]);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(to_skia_color(color));
        let stroke = Stroke {
            width: stroke_w,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn draw_arrow(pixmap: &mut Pixmap, start: [f32; 2], end: [f32; 2], color: [u8; 4], stroke_w: f32) {
    let dx = end[0] - start[0];
    let dy = end[1] - start[1];
    let len = (dx * dx + dy * dy).sqrt();
    if len < 2.0 {
        return;
    }

    let ux = dx / len;
    let uy = dy / len;
    let head_len = (stroke_w * 4.2).max(12.0).min(len * 0.6);
    let head_half_w = head_len * 0.45;
    let shaft_end = [end[0] - ux * head_len * 0.72, end[1] - uy * head_len * 0.72];

    let mut paint = Paint::default();
    paint.anti_alias = true;
    paint.set_color(to_skia_color(color));

    let mut pb = PathBuilder::new();
    pb.move_to(start[0], start[1]);
    pb.line_to(shaft_end[0], shaft_end[1]);
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: stroke_w,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    let base = [end[0] - ux * head_len, end[1] - uy * head_len];
    let perp = [-uy, ux];
    let left = [base[0] + perp[0] * head_half_w, base[1] + perp[1] * head_half_w];
    let right = [base[0] - perp[0] * head_half_w, base[1] - perp[1] * head_half_w];

    let mut hb = PathBuilder::new();
    hb.move_to(end[0], end[1]);
    hb.line_to(left[0], left[1]);
    hb.line_to(right[0], right[1]);
    hb.close();
    if let Some(head_path) = hb.finish() {
        pixmap.fill_path(&head_path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn draw_pen(pixmap: &mut Pixmap, points: &[[f32; 2]], color: [u8; 4], stroke_w: f32) {
    if points.len() < 2 {
        return;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(points[0][0], points[0][1]);
    for pt in &points[1..] {
        pb.line_to(pt[0], pt[1]);
    }
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(to_skia_color(color));
        let stroke = Stroke {
            width: stroke_w,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn draw_rounded_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, color: [u8; 4]) {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();

    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(to_skia_color(color));
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn draw_number_badge(
    pixmap: &mut Pixmap,
    font: Option<&FontArc>,
    pos: [f32; 2],
    value: u32,
    color: [u8; 4],
    radius: f32,
) {
    if let Some(shadow_path) = PathBuilder::from_circle(pos[0] + 1.5, pos[1] + 2.0, radius + 1.0) {
        let mut sp = Paint::default();
        sp.anti_alias = true;
        sp.set_color(Color::from_rgba8(0, 0, 0, 95));
        pixmap.fill_path(&shadow_path, &sp, FillRule::Winding, Transform::identity(), None);
    }

    if let Some(circle) = PathBuilder::from_circle(pos[0], pos[1], radius) {
        let mut fill = Paint::default();
        fill.anti_alias = true;
        fill.set_color(to_skia_color(color));
        pixmap.fill_path(&circle, &fill, FillRule::Winding, Transform::identity(), None);

        let mut ring = Paint::default();
        ring.anti_alias = true;
        ring.set_color(Color::from_rgba8(255, 255, 255, 235));
        let stroke = Stroke {
            width: (radius * 0.13).max(2.0),
            ..Stroke::default()
        };
        pixmap.stroke_path(&circle, &ring, &stroke, Transform::identity(), None);
    }

    if let Some(font) = font {
        let label = value.to_string();
        let font_size = if label.len() <= 1 {
            radius * 1.45
        } else if label.len() == 2 {
            radius * 1.2
        } else {
            radius * 0.95
        };
        let text_color = contrast_text_color(color);
        draw_text_centered(pixmap, font, &label, pos[0], pos[1], font_size, text_color);
    }
}

fn draw_text_annotation(
    pixmap: &mut Pixmap,
    font: &FontArc,
    pos: [f32; 2],
    text: &str,
    color: [u8; 4],
    font_size: f32,
    bg_pill: bool,
) {
    if text.is_empty() {
        return;
    }
    let scale = PxScale::from(font_size);
    let scaled = font.as_scaled(scale);
    let line_height = (scaled.height() + scaled.line_gap()).max(font_size * 1.2);
    let lines: Vec<&str> = text.lines().collect();

    let mut max_w = 0.0f32;
    for line in &lines {
        let w = measure_line_width(&scaled, line);
        max_w = max_w.max(w);
    }
    let total_h = line_height * lines.len().max(1) as f32;

    if bg_pill {
        let pad_x = font_size * 0.35;
        let pad_y = font_size * 0.22;
        let bg = if contrast_text_color(color)[0] < 128 {
            [17, 24, 39, 215]
        } else {
            [255, 255, 255, 235]
        };
        draw_rounded_rect(
            pixmap,
            pos[0] - pad_x,
            pos[1] - pad_y,
            max_w + pad_x * 2.0,
            total_h + pad_y * 2.0,
            (font_size * 0.25).clamp(4.0, 10.0),
            bg,
        );
    }

    for (idx, line) in lines.iter().enumerate() {
        let baseline_y = pos[1] + scaled.ascent() + idx as f32 * line_height;
        draw_line(pixmap, font, scale, line, pos[0], baseline_y, color);
    }
}

fn measure_line_width<F: Font>(scaled: &ab_glyph::PxScaleFont<&F>, line: &str) -> f32 {
    let mut x = 0.0f32;
    let mut prev = None;
    for ch in line.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            x += scaled.kern(p, id);
        }
        x += scaled.h_advance(id);
        prev = Some(id);
    }
    x
}

fn draw_line(
    pixmap: &mut Pixmap,
    font: &FontArc,
    scale: PxScale,
    line: &str,
    start_x: f32,
    baseline_y: f32,
    color: [u8; 4],
) {
    let scaled = font.as_scaled(scale);
    let mut x = start_x;
    let mut prev = None;
    for ch in line.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            x += scaled.kern(p, id);
        }
        let glyph = id.with_scale_and_position(scale, point(x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            blend_glyph(pixmap, &outlined, color);
        }
        x += scaled.h_advance(id);
        prev = Some(id);
    }
}

fn draw_text_centered(
    pixmap: &mut Pixmap,
    font: &FontArc,
    text: &str,
    cx: f32,
    cy: f32,
    font_size: f32,
    color: [u8; 4],
) {
    let scale = PxScale::from(font_size);
    let scaled = font.as_scaled(scale);

    let mut glyphs = Vec::new();
    let mut x = 0.0f32;
    let mut prev = None;
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            x += scaled.kern(p, id);
        }
        let g = id.with_scale_and_position(scale, point(x, 0.0));
        if let Some(o) = font.outline_glyph(g) {
            let bb = o.px_bounds();
            min_x = min_x.min(bb.min.x);
            min_y = min_y.min(bb.min.y);
            max_x = max_x.max(bb.max.x);
            max_y = max_y.max(bb.max.y);
            glyphs.push((id, x));
        }
        x += scaled.h_advance(id);
        prev = Some(id);
    }

    if !min_x.is_finite() {
        return;
    }

    let dx = cx - (min_x + max_x) * 0.5;
    let dy = cy - (min_y + max_y) * 0.5;

    for (id, gx) in glyphs {
        let g = id.with_scale_and_position(scale, point(gx + dx, dy));
        if let Some(outlined) = font.outline_glyph(g) {
            blend_glyph(pixmap, &outlined, color);
        }
    }
}

fn blend_glyph(pixmap: &mut Pixmap, outlined: &ab_glyph::OutlinedGlyph, color: [u8; 4]) {
    let bb = outlined.px_bounds();
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();
    let src_alpha = color[3] as f32 / 255.0;

    outlined.draw(|gx, gy, cov| {
        let px = bb.min.x as i32 + gx as i32;
        let py = bb.min.y as i32 + gy as i32;
        if px < 0 || py < 0 || px >= pw || py >= ph {
            return;
        }
        let a = (cov * src_alpha).clamp(0.0, 1.0);
        if a <= 0.001 {
            return;
        }
        let idx = ((py as usize) * (pw as usize) + (px as usize)) * 4;
        let inv = 1.0 - a;
        let sr = color[0] as f32 * a;
        let sg = color[1] as f32 * a;
        let sb = color[2] as f32 * a;
        data[idx] = (sr + data[idx] as f32 * inv).min(255.0) as u8;
        data[idx + 1] = (sg + data[idx + 1] as f32 * inv).min(255.0) as u8;
        data[idx + 2] = (sb + data[idx + 2] as f32 * inv).min(255.0) as u8;
        data[idx + 3] = (255.0 * a + data[idx + 3] as f32 * inv).min(255.0) as u8;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn renders_shapes_text_and_number_onto_image() {
        let base = RgbaImage::from_pixel(320, 220, Rgba([240, 240, 240, 255]));
        let fonts = FontBundle::load_windows();
        let anns = vec![
            Annotation::Rect {
                min: [20.0, 20.0],
                max: [120.0, 90.0],
                color: [34, 197, 94, 255],
                stroke: 4.0,
                filled: false,
            },
            Annotation::Oval {
                min: [140.0, 20.0],
                max: [220.0, 80.0],
                color: [37, 99, 235, 255],
                stroke: 3.0,
                filled: false,
            },
            Annotation::Line {
                start: [20.0, 110.0],
                end: [120.0, 110.0],
                color: [249, 115, 22, 255],
                stroke: 3.0,
            },
            Annotation::Arrow {
                start: [140.0, 100.0],
                end: [240.0, 140.0],
                color: [239, 68, 68, 255],
                stroke: 3.0,
            },
            // Regression test: very short arrow must never panic on head_len bounds
            Annotation::Arrow {
                start: [10.0, 10.0],
                end: [13.0, 12.0],
                color: [239, 68, 68, 255],
                stroke: 4.0,
            },
            Annotation::Number {
                pos: [60.0, 165.0],
                value: 1,
                color: [239, 68, 68, 255],
                radius: 18.0,
            },
            Annotation::Text {
                pos: [110.0, 150.0],
                text: "Kiểm tra tiếng Việt 123".into(),
                color: [255, 255, 255, 255],
                font_size: 20.0,
                bg_pill: true,
            },
        ];

        let out = render_annotated(&base, &anns, &fonts);
        assert_eq!(out.dimensions(), (320, 220));

        let border_px = out.get_pixel(70, 20);
        assert!(border_px[1] > 180 && border_px[0] < 80, "expected green border, got {:?}", border_px);

        let badge_edge = out.get_pixel(60, 151);
        assert_ne!(badge_edge, &Rgba([240, 240, 240, 255]));
    }

    #[test]
    fn blur_averages_pixels_inside_region_only() {
        let mut base = RgbaImage::from_pixel(64, 64, Rgba([20, 20, 20, 255]));
        // Checkerboard high-contrast pattern inside blur region
        for y in 8..32 {
            for x in 8..32 {
                let v = if (x + y) % 2 == 0 { 240 } else { 20 };
                base.put_pixel(x, y, Rgba([v, v, v, 255]));
            }
        }
        let fonts = FontBundle {
            regular_bytes: None,
            regular: None,
            bold: None,
        };
        let anns = vec![Annotation::Blur {
            min: [8.0, 8.0],
            max: [32.0, 32.0],
            block_size: 8,
        }];
        let out = render_annotated(&base, &anns, &fonts);
        let p_in = out.get_pixel(12, 12);
        assert!(p_in[0] > 100 && p_in[0] < 160, "expected averaged gray, got {:?}", p_in);
        assert_eq!(out.get_pixel(2, 2), &Rgba([20, 20, 20, 255]));
    }
}
