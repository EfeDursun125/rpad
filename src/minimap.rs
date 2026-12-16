// A VS Code style overview: every character is a small block in its syntax colour.
use i_slint_core::syntax_highlight::{SyntaxCache, ASYNC_THRESHOLD};
use slint::{Color, Image, Rgba8Pixel, SharedPixelBuffer, SharedString};
use std::cell::RefCell;

/// Logical pixels per source line and per character column.
pub const LINE: f32 = 2.0;
pub const COLUMN: f32 = 1.0;

thread_local! {
    static SYNTAX: RefCell<SyntaxCache> = RefCell::new(SyntaxCache::default());
}

pub struct Request<'a> {
    pub text: &'a SharedString,
    pub filename: SharedString,
    pub dark: bool,
    pub first: usize,
    pub width: f32,
    pub height: f32,
    pub scale: f32,
    pub color: Color,
}

pub fn render(request: Request) -> Image {
    let scale = request.scale.max(1.0);
    let width = (request.width * scale).round().max(0.0) as u32;
    let height = (request.height * scale).round().max(0.0) as u32;
    if width == 0 || height == 0 {
        return Image::default();
    }
    let pitch = (LINE * scale).round().max(2.0) as u32;
    // One physical pixel of air between lines keeps rows readable at any scale.
    let block = pitch - 1;
    let column = (COLUMN * scale).round().max(1.0) as u32;
    let columns = width / column;
    let rows = height.div_ceil(pitch) as usize;

    let spans = if request.text.len() < ASYNC_THRESHOLD {
        SYNTAX.with(|cache| {
            cache
                .borrow_mut()
                .update(request.text, request.filename, request.dark)
        })
    } else {
        Default::default()
    };
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let pixels = buffer.make_mut_slice();
    let paint = |pixels: &mut [Rgba8Pixel], row: u32, col: u32, color: Color| {
        let pixel = Rgba8Pixel {
            r: color.red(),
            g: color.green(),
            b: color.blue(),
            a: (color.alpha() as u32 * 3 / 4) as u8,
        };
        for y in row * pitch..(row * pitch + block).min(height) {
            let start = (y * width + col * column) as usize;
            pixels[start..start + column as usize].fill(pixel);
        }
    };
    for (row, (index, line)) in request
        .text
        .split('\n')
        .enumerate()
        .skip(request.first)
        .take(rows)
        .enumerate()
    {
        let line_spans = spans.get(index);
        let mut col = 0u32;
        for (byte, ch) in line.char_indices() {
            if col >= columns {
                break;
            }
            if ch == '\t' {
                col = (col / 4 + 1) * 4;
                continue;
            }
            if !ch.is_whitespace() {
                let color = line_spans
                    .and_then(|spans| spans.iter().find(|span| span.range.contains(&byte)))
                    .map_or(request.color, |span| span.color);
                paint(pixels, row as u32, col, color);
            }
            col += 1;
        }
    }
    Image::from_rgba8(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_follow_columns_tabs_and_first_line() {
        let text: SharedString = "ab\n\tc\nd".into();
        let image = render(Request {
            text: &text,
            filename: "notes.txt".into(),
            dark: true,
            first: 1,
            width: 8.0,
            height: 4.0,
            scale: 2.0,
            color: Color::from_rgb_u8(255, 0, 0),
        });
        let buffer = image.to_rgba8().unwrap();
        let (w, pixels) = (buffer.width() as usize, buffer.as_slice());
        let lit = |x: usize, y: usize| pixels[y * w + x].a > 0;
        // Row 0 is "\tc": the tab skips four 2px columns, "c" fills x 8..10, y 0..3.
        assert!(!lit(0, 0) && !lit(7, 0));
        assert!(lit(8, 0) && lit(9, 2) && !lit(8, 3) && !lit(10, 0));
        // Row 1 is "d" at x 0..2, y 4..7.
        assert!(lit(0, 4) && lit(1, 6) && !lit(0, 7) && !lit(2, 4));
    }
}
