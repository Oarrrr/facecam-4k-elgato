//! Tray icons drawn at runtime (ARGB32), so they look the same on every
//! StatusNotifierItem host and need no icon theme or image files.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Look {
    Streaming,
    Ready,
    Busy,
    Error,
}

impl Look {
    fn color(self) -> [u8; 3] {
        match self {
            Look::Streaming => [0x43, 0xA0, 0x47],
            Look::Ready => [0x9E, 0x9E, 0x9E],
            Look::Busy => [0xF5, 0xB3, 0x00],
            Look::Error => [0xE5, 0x39, 0x35],
        }
    }
    fn slashed(self) -> bool {
        !matches!(self, Look::Streaming | Look::Busy)
    }
}

/// Coverage in [0,1] of the glyph at a point in unit coordinates.
fn inside(look: Look, x: f32, y: f32) -> bool {
    // Camera body: rounded rectangle.
    let (bx0, by0, bx1, by1, r) = (0.06, 0.26, 0.66, 0.74, 0.09);
    let cx = x.clamp(bx0 + r, bx1 - r);
    let cy = y.clamp(by0 + r, by1 - r);
    let body = (x - cx).powi(2) + (y - cy).powi(2) <= r * r;
    // Viewfinder / lens: trapezoid on the right.
    let t = ((x - 0.70) / (0.95 - 0.70)).clamp(0.0, 1.0);
    let half = 0.10 + t * 0.14;
    let lens = (0.70..=0.95).contains(&x) && (y - 0.5).abs() <= half;
    let mut on = body || lens;
    if look.slashed() {
        // Diagonal bar from top-left to bottom-right, with a transparent gap
        // around it so it reads on both dark and light panels.
        let d = (x - y) / std::f32::consts::SQRT_2; // signed distance to y = x
        if d.abs() < 0.10 {
            on = d.abs() < 0.055 && (0.08..=0.92).contains(&x);
        }
    }
    on
}

/// Render the icon at `size`×`size`, 4×4 supersampled.
pub fn render(look: Look, size: i32) -> ksni::Icon {
    let [r, g, b] = look.color();
    let n = size as usize;
    let mut data = Vec::with_capacity(n * n * 4);
    const SS: usize = 4;
    for py in 0..n {
        for px in 0..n {
            let mut hits = 0;
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px as f32 + (sx as f32 + 0.5) / SS as f32) / n as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) / n as f32;
                    hits += inside(look, x, y) as u32;
                }
            }
            let a = (hits * 255 / (SS * SS) as u32) as u8;
            data.extend_from_slice(&[a, r, g, b]); // ARGB32, network byte order
        }
    }
    ksni::Icon { width: size, height: size, data }
}

pub fn icons(look: Look) -> Vec<ksni::Icon> {
    [22, 32, 48, 64].into_iter().map(|s| render(look, s)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_expected_size_and_has_content() {
        for look in [Look::Streaming, Look::Ready, Look::Busy, Look::Error] {
            let i = render(look, 32);
            assert_eq!(i.data.len(), 32 * 32 * 4);
            let opaque = i.data.chunks(4).filter(|p| p[0] > 200).count();
            assert!(opaque > 150, "{look:?} too empty: {opaque}");
            // Corners stay transparent.
            assert_eq!(i.data[0], 0);
        }
    }
}
