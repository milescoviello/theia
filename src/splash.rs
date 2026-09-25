//! The mark, drawn in the terminal: an eye made of a sunrise and its
//! reflection (docs/logo/eye.svg). Above the horizon is lit and seen
//! directly; below it is only a reflection, known secondhand, so it is
//! broken. The iris is a ring around a core: a thing inside a thing.
//!
//! It is rasterised here from the same geometry as the SVG, onto half-block
//! cells (`▀` with separate top and bottom colours, so each cell is two
//! square-ish pixels), with 3×3 supersampling blended against the splash's
//! own night background. Nothing is baked in, so it draws at any size.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

type Rgb = (f32, f32, f32);

const GOLD: Rgb = (255.0, 214.0, 110.0);
const ROSE: Rgb = (240.0, 112.0, 126.0);
const TEAL: Rgb = (42.0, 157.0, 143.0);
pub const NIGHT: Rgb = (14.0, 12.0, 24.0);

/// The part of the SVG's 512-unit viewBox the mark occupies.
const X0: f32 = 20.0;
const X1: f32 = 492.0;
const Y0: f32 = 104.0;
const Y1: f32 = 408.0;
const HORIZON: f32 = 256.0;

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t)
}

fn rgb(c: Rgb) -> Color {
    Color::Rgb(c.0.round() as u8, c.1.round() as u8, c.2.round() as u8)
}

/// The sun's gradient: gold at the top of the lid, rose at the horizon.
fn sun(y: f32) -> Rgb {
    mix(GOLD, ROSE, (y - 120.0) / (HORIZON - 120.0))
}

struct Curve {
    pts: Vec<(f32, f32)>,
    /// Arc length at each point, for dashing.
    len: Vec<f32>,
}

impl Curve {
    fn quad(p0: (f32, f32), c: (f32, f32), p1: (f32, f32)) -> Curve {
        let n = 240;
        let mut pts = Vec::with_capacity(n + 1);
        let mut len = Vec::with_capacity(n + 1);
        let mut acc = 0.0;
        for i in 0..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let p = (u * u * p0.0 + 2.0 * u * t * c.0 + t * t * p1.0, u * u * p0.1 + 2.0 * u * t * c.1 + t * t * p1.1);
            if let Some(q) = pts.last() {
                let q: &(f32, f32) = q;
                acc += ((p.0 - q.0).powi(2) + (p.1 - q.1).powi(2)).sqrt();
            }
            pts.push(p);
            len.push(acc);
        }
        Curve { pts, len }
    }

    /// Distance from `p` to the curve, and the arc length where it is closest.
    fn nearest(&self, p: (f32, f32)) -> (f32, f32) {
        let mut best = (f32::MAX, 0.0);
        for i in 0..self.pts.len() - 1 {
            let (a, b) = (self.pts[i], self.pts[i + 1]);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let l2 = dx * dx + dy * dy;
            let t = if l2 == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l2).clamp(0.0, 1.0) };
            let q = (a.0 + t * dx, a.1 + t * dy);
            let d = ((p.0 - q.0).powi(2) + (p.1 - q.1).powi(2)).sqrt();
            if d < best.0 {
                best = (d, self.len[i] + t * (self.len[i + 1] - self.len[i]));
            }
        }
        best
    }
}

fn seg_dist(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let l2 = dx * dx + dy * dy;
    let t = if l2 == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l2).clamp(0.0, 1.0) };
    ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
}

pub struct Eye {
    upper: Curve,
    lower: Curve,
}

impl Default for Eye {
    fn default() -> Eye {
        Eye {
            upper: Curve::quad((36.0, 256.0), (256.0, 16.0), (476.0, 256.0)),
            lower: Curve::quad((36.0, 256.0), (256.0, 496.0), (476.0, 256.0)),
        }
    }
}

impl Eye {
    /// The colour at one point of the mark, if any, at stage `t` of the
    /// sunrise (0 = nothing yet, 1 = fully risen).
    fn at(&self, p: (f32, f32), t: f32) -> Option<Rgb> {
        let (x, y) = p;
        // The horizon draws outward from the middle first...
        let reach = (t / 0.3).clamp(0.0, 1.0) * 222.0;
        // ...then the sun rises above it and its reflection spreads below.
        let rise = ((t - 0.2) / 0.6).clamp(0.0, 1.0);
        let above = y <= HORIZON && y >= HORIZON - rise * 150.0;
        let below = y >= HORIZON && y <= HORIZON + rise * 110.0;

        if above {
            if self.upper.nearest(p).0 <= 13.0 {
                return Some(sun(y));
            }
            let r = ((x - 256.0).powi(2) + (y - 256.0).powi(2)).sqrt();
            if (r - 78.0).abs() <= 12.0 || r <= 40.0 {
                return Some(sun(y));
            }
        }
        if (y - HORIZON).abs() <= 5.0 && (x - 256.0).abs() <= reach {
            return Some(ROSE);
        }
        if below {
            let (d, s) = self.lower.nearest(p);
            // dasharray 70 36, dashoffset -18, round caps
            let phase = (s - 18.0).rem_euclid(106.0);
            let gap = if phase < 70.0 { 0.0 } else { (phase - 70.0).min(106.0 - phase) };
            if (d.powi(2) + gap.powi(2)).sqrt() <= 11.0 {
                return Some(TEAL);
            }
            if seg_dist(p, (186.0, 296.0), (326.0, 296.0)) <= 9.0 {
                return Some(TEAL);
            }
            if seg_dist(p, (222.0, 332.0), (290.0, 332.0)) <= 9.0 {
                return Some(mix(NIGHT, TEAL, 0.7));
            }
        }
        None
    }

    /// Draw the mark into `area` at sunrise stage `t`, over `bg`.
    pub fn draw(&self, buf: &mut Buffer, area: Rect, t: f32, bg: Rgb) {
        let (w, h) = (area.width as usize, area.height as usize * 2);
        if w == 0 || h == 0 {
            return;
        }
        let sx = (X1 - X0) / w as f32;
        let sy = (Y1 - Y0) / h as f32;
        // Brighten in with the rise, so the first frames are dawn-dim.
        let glow = 0.35 + 0.65 * ((t - 0.1) / 0.7).clamp(0.0, 1.0);
        let pixel = |px: usize, py: usize| -> Rgb {
            let mut acc = (0.0, 0.0, 0.0);
            for sub_y in 0..3 {
                for sub_x in 0..3 {
                    let p = (
                        X0 + (px as f32 + (sub_x as f32 + 0.5) / 3.0) * sx,
                        Y0 + (py as f32 + (sub_y as f32 + 0.5) / 3.0) * sy,
                    );
                    let c = self.at(p, t).map(|c| mix(bg, c, glow)).unwrap_or(bg);
                    acc = (acc.0 + c.0, acc.1 + c.1, acc.2 + c.2);
                }
            }
            (acc.0 / 9.0, acc.1 / 9.0, acc.2 / 9.0)
        };
        for row in 0..area.height as usize {
            for col in 0..w {
                let top = pixel(col, row * 2);
                let bottom = pixel(col, row * 2 + 1);
                let cell = &mut buf[(area.x + col as u16, area.y + row as u16)];
                cell.set_symbol("▀");
                cell.set_style(Style::default().fg(rgb(top)).bg(rgb(bottom)));
            }
        }
    }
}

/// Rows a mark `width` cells wide needs: its pixels are square, two per row.
pub fn height_for(width: u16) -> u16 {
    ((width as f32 * (Y1 - Y0) / (X1 - X0)) / 2.0).round() as u16
}

/// The whole splash: the sunrise, then the name beneath it.
pub fn frame(buf: &mut Buffer, area: Rect, eye: &Eye, t: f32) {
    let bg = rgb(NIGHT);
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_symbol(" ").set_style(Style::default().bg(bg));
        }
    }
    let w = area.width.saturating_sub(6).clamp(20, 72).min(area.width);
    let h = height_for(w).min(area.height.saturating_sub(4));
    let w = w.min(((h as f32 * 2.0) * (X1 - X0) / (Y1 - Y0)) as u16);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let top = area.y + area.height.saturating_sub(h + 3) / 2;
    eye.draw(buf, Rect { x, y: top, width: w, height: h }, t, NIGHT);

    // The name, spaced out and lit letter by letter along the sun's gradient.
    let name: Vec<char> = crate::NAME.chars().collect();
    let shown = (((t - 0.75) / 0.2).clamp(0.0, 1.0) * name.len() as f32).ceil() as usize;
    let text_w = name.len() as u16 * 2 - 1;
    let tx = area.x + (area.width.saturating_sub(text_w)) / 2;
    let ty = top + h + 1;
    for (i, c) in name.iter().enumerate().take(shown) {
        let col = mix(GOLD, ROSE, i as f32 / (name.len() - 1).max(1) as f32);
        if ty < area.y + area.height {
            buf[(tx + i as u16 * 2, ty)]
                .set_char(*c)
                .set_style(Style::default().fg(rgb(col)).bg(bg).add_modifier(Modifier::BOLD));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_geometry() {
        let e = Eye::default();
        // the core of the sun is lit; the sky above it is not
        assert!(e.at((256.0, 240.0), 1.0).is_some());
        assert!(e.at((256.0, 200.0), 1.0).is_none());
        // the reflection is broken: a dash, then a gap, along the lower lid
        let dashes: Vec<bool> = (0..40)
            .map(|i| {
                let s = i as f32 * 12.0;
                let idx = e.lower.len.iter().position(|l| *l >= s).unwrap_or(0);
                e.at(e.lower.pts[idx], 1.0).is_some()
            })
            .collect();
        assert!(dashes.contains(&true) && dashes.contains(&false));
        // before sunrise there is nothing at all
        assert!(e.at((256.0, 240.0), 0.0).is_none());
    }
}
