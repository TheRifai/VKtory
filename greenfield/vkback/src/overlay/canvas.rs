//! The panel's pixels, drawn on the CPU at one size and enlarged by whole steps into the window's format.

use super::font;
use super::stats::{Summary, BARS};
use super::sysfs::Card;
use ash::vk;

pub(super) const WIDTH: u32 = 460;
pub(super) const HEIGHT: u32 = 232;
const LINE: usize = 20;
const MARGIN: usize = 8;
const GRAPH_H: usize = 48;
/// The graph's top is this frame time.
const GRAPH_MS: f32 = 100.0;

type Rgb = [u8; 3];
const BACK: Rgb = [16, 18, 22];
const TEXT: Rgb = [200, 204, 210];
const GOOD: Rgb = [80, 190, 90];
const SLOW: Rgb = [220, 180, 60];
const BAD: Rgb = [220, 80, 70];
const LIMIT: Rgb = [90, 96, 108];

/// Packs a colour into one texel of the window's format, `None` for a format the panel does not write.
pub(super) fn packer(format: vk::Format) -> Option<fn(Rgb) -> u32> {
    fn ten(v: u8) -> u32 {
        u32::from(v) << 2 | u32::from(v) >> 6
    }
    Some(match format {
        vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => |[r, g, b]: Rgb| u32::from_le_bytes([b, g, r, 255]),
        vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB => |[r, g, b]: Rgb| u32::from_le_bytes([r, g, b, 255]),
        vk::Format::A2B10G10R10_UNORM_PACK32 => |[r, g, b]: Rgb| 3 << 30 | ten(b) << 20 | ten(g) << 10 | ten(r),
        vk::Format::A2R10G10B10_UNORM_PACK32 => |[r, g, b]: Rgb| 3 << 30 | ten(r) << 20 | ten(g) << 10 | ten(b),
        _ => return None,
    })
}

struct Picture(Vec<Rgb>);

impl Picture {
    fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, c: Rgb) {
        for row in y..(y + h).min(HEIGHT as usize) {
            for col in x..(x + w).min(WIDTH as usize) {
                self.0[row * WIDTH as usize + col] = c;
            }
        }
    }

    /// `s` with its top left at (x, y); what runs past the right edge is cut.
    fn text(&mut self, x: usize, y: usize, s: &str, c: Rgb) {
        for (i, ch) in s.chars().enumerate() {
            for (gy, row) in font::glyph(ch).iter().enumerate() {
                for (gx, set) in row.iter().enumerate() {
                    if *set {
                        self.fill(x + i * 2 * font::WIDTH + gx, y + gy, 1, 1, c);
                    }
                }
            }
        }
    }
}

/// A frame time's colour: within 30 fps, up to 50 ms, longer.
fn colour(ms: f32) -> Rgb {
    if ms <= 34.0 {
        GOOD
    } else if ms <= 50.0 {
        SLOW
    } else {
        BAD
    }
}

fn gib(pair: Option<(u64, u64)>) -> String {
    let g = |b: u64| b as f64 / f64::from(1u32 << 30);
    pair.map_or_else(|| "-".into(), |(used, total)| format!("{:.1}/{:.1}", g(used), g(total)))
}

/// The panel's text lines, in order.
fn lines(s: &Summary, card: &Card, built: u64, waiting: u64, refused: u64, skips: &[u64; 5]) -> [String; 7] {
    let [minimised, queued, fence, acquire, out_of_date] = *skips;
    [
        format!("made {:3} fps   shown {:3} fps", s.made, s.shown),
        format!("99% {:5.1}  99.9% {:5.1}  max {:6.1}", s.low1, s.low01, s.worst),
        format!("lost: queued {queued} blit {fence} image {acquire}"),
        format!("      minimised {minimised} resized {out_of_date}"),
        format!("GPU {}%   VRAM {} GiB", card.busy.map_or_else(|| "-".into(), |b| b.to_string()), gib(card.vram)),
        format!("GTT {} GiB  tex refused {refused}", gib(card.gtt)),
        format!("pipelines {built}  waiting {waiting}"),
    ]
}

pub(super) fn draw(s: &Summary, card: &Card, built: u64, waiting: u64, refused: u64, skips: &[u64; 5]) -> Vec<[u8; 3]> {
    let mut p = Picture(vec![BACK; (WIDTH * HEIGHT) as usize]);
    let text = lines(s, card, built, waiting, refused, skips);
    p.text(MARGIN, MARGIN, &text[0], TEXT);
    // The graph: one bar a frame, oldest left, with a line at 33.3 ms.
    let top = MARGIN + LINE;
    let step = (WIDTH as usize - 2 * MARGIN) / BARS;
    for (i, ms) in s.graph.iter().enumerate() {
        let h = ((ms / GRAPH_MS).min(1.0) * GRAPH_H as f32) as usize;
        p.fill(MARGIN + i * step, top + GRAPH_H - h, step - 1, h, colour(*ms));
    }
    let limit = (33.3 / GRAPH_MS * GRAPH_H as f32) as usize;
    p.fill(MARGIN, top + GRAPH_H - limit, step * BARS, 1, LIMIT);
    for (i, line) in text.iter().enumerate().skip(1) {
        p.text(MARGIN, top + GRAPH_H + 6 + (i - 1) * LINE, line, TEXT);
    }
    p.0
}

/// Enlarges `picture` by `scale` into `out` (`WIDTH * scale` texels a row).
pub(super) fn scale_into(picture: &[[u8; 3]], scale: u32, pack: fn(Rgb) -> u32, out: &mut [u32]) {
    let (w, s) = (WIDTH as usize, scale as usize);
    let mut row = vec![0u32; w * s];
    for (y, line) in picture.chunks_exact(w).enumerate() {
        for (x, c) in line.iter().enumerate() {
            row[x * s..(x + 1) * s].fill(pack(*c));
        }
        for k in 0..s {
            let at = (y * s + k) * w * s;
            out[at..at + w * s].copy_from_slice(&row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_fits_the_panel() {
        let s = Summary { made: 999, shown: 999, graph: vec![500.0; BARS], low1: 9999.9, low01: 9999.9, worst: 9999.9 };
        let card = Card { busy: Some(100), vram: Some((16 << 30, 16 << 30)), gtt: Some((64 << 30, 64 << 30)) };
        let room = (WIDTH as usize - 2 * MARGIN) / (2 * font::WIDTH);
        for line in lines(&s, &card, 999_999, 99_999, 99_999, &[99_999; 5]) {
            assert!(line.len() <= room, "{line:?} is {} of {room}", line.len());
        }
    }

    #[test]
    fn draws_and_scales() {
        let s = Summary { graph: vec![33.0, 60.0], ..Summary::default() };
        let pic = draw(&s, &Card::default(), 0, 0, 0, &[0; 5]);
        assert_eq!(pic.len(), (WIDTH * HEIGHT) as usize);
        assert!(pic.contains(&BAD) && pic.contains(&GOOD) && pic.contains(&TEXT));
        let pack = packer(vk::Format::B8G8R8A8_UNORM).unwrap();
        let mut out = vec![0u32; pic.len() * 4];
        scale_into(&pic, 2, pack, &mut out);
        assert_eq!(out[0], pack(BACK));
        assert_eq!(out[out.len() - 1], pack(*pic.last().unwrap()));
        assert!(packer(vk::Format::R16G16B16A16_SFLOAT).is_none());
    }
}
