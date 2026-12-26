//! Software compositor, shared by the preview and the export so they always match.
use crate::model::*;
use ab_glyph::{point, Font, FontVec, PxScale, ScaleFont};
use std::sync::Arc;

#[derive(Clone)]
pub struct Bitmap {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

pub fn load_font() -> Option<FontVec> {
    let files = [r"C:\Windows\Fonts\segoeuib.ttf", r"C:\Windows\Fonts\arialbd.ttf", r"C:\Windows\Fonts\arial.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"];
    files.iter().find_map(|f| FontVec::try_from_vec(std::fs::read(f).ok()?).ok())
}

pub fn text_bitmap(font: &FontVec, text: &str, size: f32, color: [u8; 3]) -> Bitmap {
    let size = size.clamp(4.0, 600.0);
    let sf = font.as_scaled(PxScale::from(size));
    let line_height = sf.height() + sf.line_gap();
    let measure = |line: &str| {
        let (mut x, mut prev) = (0.0, None);
        for c in line.chars() {
            let id = sf.glyph_id(c);
            if let Some(p) = prev {
                x += sf.kern(p, id);
            }
            x += sf.h_advance(id);
            prev = Some(id);
        }
        x
    };
    let lines: Vec<&str> = text.split('\n').collect();
    let widths: Vec<f32> = lines.iter().map(|l| measure(l)).collect();
    let w = (widths.iter().fold(1.0f32, |a, b| a.max(*b)) + 8.0).min(8192.0) as usize;
    let h = (line_height * lines.len() as f32 + 8.0).min(8192.0) as usize;
    let mut alpha = vec![0u8; w * h];
    for (n, line) in lines.iter().enumerate() {
        let mut x = (w as f32 - widths[n]) / 2.0;
        let baseline = 4.0 + sf.ascent() + n as f32 * line_height;
        let mut prev = None;
        for c in line.chars() {
            let id = sf.glyph_id(c);
            if let Some(p) = prev {
                x += sf.kern(p, id);
            }
            if let Some(outline) = font.outline_glyph(id.with_scale_and_position(size, point(x, baseline))) {
                let b = outline.px_bounds();
                outline.draw(|gx, gy, cover| {
                    let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                    if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h {
                        let i = py as usize * w + px as usize;
                        alpha[i] = alpha[i].max((cover.clamp(0.0, 1.0) * 255.0) as u8);
                    }
                });
            }
            x += sf.h_advance(id);
            prev = Some(id);
        }
    }
    let rgba = alpha.iter().flat_map(|&a| [color[0], color[1], color[2], a]).collect();
    Bitmap { w, h, rgba }
}

fn shape_bitmap(color: [u8; 3], ellipse: bool) -> Bitmap {
    let (w, h) = (400usize, 300usize);
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let dx = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / h as f32 * 2.0 - 1.0;
            let a = if !ellipse || dx * dx + dy * dy <= 1.0 { 255 } else { 0 };
            rgba.extend([color[0], color[1], color[2], a]);
        }
    }
    Bitmap { w, h, rgba }
}

/// Draws `src`, shown at `size` project pixels, with its centre at `centre`.
fn composite(out: &mut Bitmap, src: &Bitmap, size: (f64, f64), centre: (f64, f64), zoom: f64, degrees: f64, opacity: f64) {
    if zoom <= 0.0 || opacity <= 0.0 || size.0 <= 0.0 || size.1 <= 0.0 || src.w == 0 || src.h == 0 {
        return;
    }
    let (sin, cos) = degrees.to_radians().sin_cos();
    let half_w = (size.0 * cos.abs() + size.1 * sin.abs()) * zoom / 2.0;
    let half_h = (size.0 * sin.abs() + size.1 * cos.abs()) * zoom / 2.0;
    let x0 = (centre.0 - half_w).floor().max(0.0) as usize;
    let x1 = (centre.0 + half_w).ceil().clamp(0.0, out.w as f64) as usize;
    let y0 = (centre.1 - half_h).floor().max(0.0) as usize;
    let y1 = (centre.1 + half_h).ceil().clamp(0.0, out.h as f64) as usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let (dx, dy) = (x as f64 + 0.5 - centre.0, y as f64 + 0.5 - centre.1);
            let lx = (dx * cos + dy * sin) / zoom + size.0 / 2.0;
            let ly = (-dx * sin + dy * cos) / zoom + size.1 / 2.0;
            if lx < 0.0 || ly < 0.0 || lx >= size.0 || ly >= size.1 {
                continue;
            }
            // bilinear sample
            let u = (lx / size.0 * src.w as f64 - 0.5).clamp(0.0, (src.w - 1) as f64);
            let v = (ly / size.1 * src.h as f64 - 0.5).clamp(0.0, (src.h - 1) as f64);
            let (ux, vy) = (u as usize, v as usize);
            let (fx, fy) = ((u - ux as f64) as f32, (v - vy as f64) as f32);
            let (ux2, vy2) = ((ux + 1).min(src.w - 1), (vy + 1).min(src.h - 1));
            let p = |x: usize, y: usize, c: usize| src.rgba[(y * src.w + x) * 4 + c] as f32;
            let mix = |c| {
                let top = p(ux, vy, c) * (1.0 - fx) + p(ux2, vy, c) * fx;
                let bottom = p(ux, vy2, c) * (1.0 - fx) + p(ux2, vy2, c) * fx;
                top * (1.0 - fy) + bottom * fy
            };
            let a = mix(3) / 255.0 * opacity as f32;
            if a <= 0.0 {
                continue;
            }
            let i = (y * out.w + x) * 4;
            for c in 0..3 {
                out.rgba[i + c] = (out.rgba[i + c] as f32 * (1.0 - a) + mix(c) * a + 0.5) as u8;
            }
        }
    }
}

/// `scale` is output pixels per project pixel. `source` supplies video and image pictures.
pub fn render(project: &Project, t: f64, scale: f64, font: Option<&FontVec>, source: &mut dyn FnMut(&Layer, f64) -> Option<Arc<Bitmap>>) -> Bitmap {
    let w = ((project.width as f64 * scale).round() as usize).max(2);
    let h = ((project.height as f64 * scale).round() as usize).max(2);
    let mut out = Bitmap { w, h, rgba: [0, 0, 0, 255].repeat(w * h) };
    for l in project.layers.iter().filter(|l| l.active(t)) {
        let (bitmap, size) = match l.kind {
            Kind::Audio => continue,
            Kind::Video | Kind::Image => match source(l, t - l.start + l.trim) {
                Some(b) => (b, (l.width as f64, l.height as f64)),
                None => continue,
            },
            Kind::Shape => (Arc::new(shape_bitmap(l.color, l.ellipse)), (400.0, 300.0)),
            Kind::Text => {
                let Some(font) = font else { continue };
                let b = text_bitmap(font, &l.text, l.font_size, l.color);
                let size = (b.w as f64, b.h as f64);
                (Arc::new(b), size)
            }
        };
        let centre = (w as f64 / 2.0 + l.value(X, t) * scale, h as f64 / 2.0 + l.value(Y, t) * scale);
        composite(&mut out, &bitmap, size, centre, l.value(SCALE, t) / 100.0 * scale, l.value(ROTATION, t), (l.value(OPACITY, t) / 100.0).clamp(0.0, 1.0));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_is_drawn_in_the_middle() {
        let mut layer = Layer::new(1, "s", Kind::Shape, 0.0);
        layer.color = [10, 200, 30];
        let p = Project { name: "t".into(), width: 1000, height: 1000, fps: 30, next_id: 1, layers: vec![layer] };
        let out = render(&p, 1.0, 0.5, None, &mut |_, _| None);
        let pixel = |x: usize, y: usize| out.rgba[(y * out.w + x) * 4..][..3].to_vec();
        assert_eq!(pixel(250, 250), [10, 200, 30]);
        assert_eq!(pixel(10, 10), [0, 0, 0]);
    }
}
