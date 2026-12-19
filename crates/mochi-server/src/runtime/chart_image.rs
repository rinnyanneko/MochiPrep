//! A candle chart as a PNG, for a chat that cannot run the app's own: rectangles in a buffer and a
//! small built-in font, so it needs no font file and no drawing library.

use mochi_domain::time::iso_string;
use mochi_domain::Candle;

const WIDTH: usize = 900;
const HEIGHT: usize = 500;
const MARGIN: usize = 12;
/// Below the candles, for the times.
const FOOTER: usize = 34;
const GRID_LINES: usize = 5;
const TIMES: usize = 5;
/// Each dot of a glyph, in pixels.
const DOT: usize = 2;
/// A glyph and the gap after it.
const ADVANCE: usize = 6 * DOT;
const MARK_HEIGHT: usize = 12;

type Colour = [u8; 3];
const BACKGROUND: Colour = [0x14, 0x17, 0x1c];
const GRID: Colour = [0x2a, 0x30, 0x39];
const TEXT: Colour = [0xb4, 0xbc, 0xc8];
const BUY: Colour = [0x4d, 0xa3, 0xff];
const SELL: Colour = [0xff, 0xc1, 0x45];

/// One of the account's fills.
pub(super) struct Mark {
    pub(super) ts: i64,
    pub(super) price: f64,
    pub(super) buy: bool,
}

struct Canvas(Vec<u8>);

impl Canvas {
    fn fill(&mut self, x: usize, y: usize, width: usize, height: usize, colour: Colour) {
        for row in y..(y + height).min(HEIGHT) {
            for column in x..(x + width).min(WIDTH) {
                let at = (row * WIDTH + column) * 3;
                self.0[at..at + 3].copy_from_slice(&colour);
            }
        }
    }

    fn text(&mut self, text: &str, x: usize, y: usize) {
        for (n, glyph) in text.chars().map(glyph).enumerate() {
            for (row, bits) in glyph.iter().enumerate() {
                for column in (0..5).filter(|column| bits & (0b10000 >> column) != 0) {
                    let left = x + n * ADVANCE + column * DOT;
                    self.fill(left, y + row * DOT, DOT, DOT, TEXT);
                }
            }
        }
    }

    /// A triangle whose tip is at the fill: below it for a buy, above it for a sell.
    fn mark(&mut self, x: usize, y: usize, buy: bool) {
        for row in 0..MARK_HEIGHT {
            let half = row / 2;
            let line = if buy { y + row } else { y.saturating_sub(row) };
            let colour = if buy { BUY } else { SELL };
            self.fill(x.saturating_sub(half), line, 2 * half + 1, 1, colour);
        }
    }
}

/// 900 x 500: candles of `candle_ms` each, price and UTC time labels, and the fills as triangles.
/// `None` without a candle to draw.
pub(super) fn chart_png(
    candles: &[Candle],
    candle_ms: i64,
    marks: &[Mark],
    rise: Colour,
    fall: Colour,
) -> Option<Vec<u8>> {
    let candles: Vec<&Candle> = candles
        .iter()
        .filter(|c| {
            [c.open, c.high, c.low, c.close]
                .iter()
                .all(|p| p.is_finite())
        })
        .collect();
    let last = *candles.last()?;
    let low = candles.iter().map(|c| c.low).fold(f64::INFINITY, f64::min);
    let high = candles.iter().map(|c| c.high).fold(f64::MIN, f64::max);
    // A market that did not move still gets a scale around its price.
    let room = if high > low {
        (high - low) * 0.06
    } else {
        (high.abs() * 0.01).max(1e-8)
    };
    let (low, high) = (low - room, high + room);

    let top = MARGIN;
    let bottom = HEIGHT - FOOTER;
    let y_of = |price: f64| {
        let share = ((high - price) / (high - low)).clamp(0.0, 1.0);
        top + (share * (bottom - top) as f64) as usize
    };
    let decimals = decimals_for((high - low) / GRID_LINES as f64);
    let lines: Vec<(usize, String)> = (0..GRID_LINES)
        .map(|n| {
            let share = (n as f64 + 0.5) / GRID_LINES as f64;
            let price = high - (high - low) * share;
            (y_of(price), format!("{price:.decimals$}"))
        })
        .collect();
    let widest = lines.iter().map(|(_, label)| label.len()).max()?;
    let right = WIDTH
        .saturating_sub(widest * ADVANCE + 2 * MARGIN)
        .max(WIDTH / 2);

    let mut canvas = Canvas(BACKGROUND.repeat(WIDTH * HEIGHT));
    for (y, label) in &lines {
        canvas.fill(MARGIN, *y, right - MARGIN, 1, GRID);
        canvas.text(label, right + MARGIN, y.saturating_sub(7));
    }

    let slot = (right - MARGIN) as f64 / candles.len() as f64;
    let middle = |n: usize| MARGIN + ((n as f64 + 0.5) * slot) as usize;
    let body = ((slot * 0.7) as usize).clamp(1, 24);
    for (n, candle) in candles.iter().enumerate() {
        let x = middle(n);
        let colour = if candle.close >= candle.open {
            rise
        } else {
            fall
        };
        let (wick, end) = (y_of(candle.high), y_of(candle.low));
        canvas.fill(x, wick, 1, end - wick + 1, colour);
        let upper = y_of(candle.open.max(candle.close));
        let lower = y_of(candle.open.min(candle.close));
        canvas.fill(x - x.min(body / 2), upper, body, lower - upper + 1, colour);
    }

    for n in 0..TIMES.min(candles.len()) {
        let at = candles.len() * (2 * n + 1) / (2 * TIMES.min(candles.len()));
        // `MM-DD HH:MM`.
        let iso = iso_string(candles[at].time);
        let label = iso.get(5..16).unwrap_or_default().replace('T', " ");
        let x = middle(at).saturating_sub(label.len() * ADVANCE / 2);
        canvas.text(&label, x, bottom + MARGIN);
    }

    for mark in marks {
        let shown =
            mark.ts < last.time.saturating_add(candle_ms) && (low..=high).contains(&mark.price);
        let after = candles.partition_point(|candle| candle.time <= mark.ts);
        if let (true, Some(n)) = (shown, after.checked_sub(1)) {
            canvas.mark(middle(n), y_of(mark.price), mark.buy);
        }
    }
    encoded(&canvas.0)
}

/// Enough decimals to tell two grid lines apart.
fn decimals_for(step: f64) -> usize {
    (1.0 - step.log10().floor()).clamp(0.0, 10.0) as usize
}

fn encoded(pixels: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, WIDTH as u32, HEIGHT as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(pixels).ok()?;
    writer.finish().ok()?;
    Some(out)
}

/// Seven rows of five dots, the leftmost in the highest bit. Anything but what a price or a time
/// is made of is a space.
fn glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f],
        '3' => [0x1f, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
        '6' => [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c],
        '.' => [0, 0, 0, 0, 0, 0x0c, 0x0c],
        ':' => [0, 0x0c, 0x0c, 0, 0x0c, 0x0c, 0],
        '-' => [0, 0, 0, 0x1f, 0, 0, 0],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RISE: Colour = [1, 200, 3];
    const FALL: Colour = [200, 1, 3];
    const HOUR: i64 = 3_600_000;

    fn candle(n: i64, open: f64, close: f64) -> Candle {
        Candle {
            time: n * HOUR,
            open,
            high: open.max(close),
            low: open.min(close),
            close,
            volume: 1.0,
            closed: true,
        }
    }

    fn decoded(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let mut reader = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        (info.width, info.height, pixels)
    }

    fn has(candles: &[Candle], marks: &[Mark], colour: Colour) -> bool {
        let (_, _, pixels) = decoded(&chart_png(candles, HOUR, marks, RISE, FALL).unwrap());
        pixels.chunks(3).any(|pixel| pixel == colour)
    }

    #[test]
    fn a_chart_is_a_900_by_500_png() {
        let candles: Vec<Candle> = (0..120)
            .map(|n| {
                let wave = |n: i64| 70_000.0 + 900.0 * (n as f64 / 9.0).sin();
                candle(n, wave(n), wave(n + 1))
            })
            .collect();
        let marks = [(30, true), (80, false)].map(|(n, buy)| Mark {
            ts: n * HOUR + 5,
            price: candles[n as usize].close,
            buy,
        });
        let png = chart_png(&candles, HOUR, &marks, RISE, FALL).unwrap();
        let (width, height, _) = decoded(&png);
        assert_eq!((width, height), (900, 500));
        // To look at it.
        if let Ok(path) = std::env::var("MOCHIPREP_CHART_SAMPLE") {
            std::fs::write(path, &png).unwrap();
        }
        assert!(chart_png(&[], HOUR, &marks, RISE, FALL).is_none());
    }

    #[test]
    fn rising_and_falling_candles_use_the_owners_colours() {
        let rising = [candle(0, 1.0, 2.0), candle(1, 2.0, 3.0)];
        assert!(has(&rising, &[], RISE) && !has(&rising, &[], FALL));
        let falling = [candle(0, 3.0, 2.0), candle(1, 2.0, 1.0)];
        assert!(has(&falling, &[], FALL) && !has(&falling, &[], RISE));
    }

    #[test]
    fn flat_or_single_candles_do_not_divide_by_zero() {
        for price in [0.0, 5.0, 0.000_012_34, 1e12] {
            assert!(has(&[candle(0, price, price)], &[], RISE), "{price}");
            let flat = [candle(0, price, price), candle(1, price, price)];
            assert!(has(&flat, &[], RISE), "{price}");
        }
        let odd = [candle(0, f64::NAN, 1.0)];
        assert!(chart_png(&odd, HOUR, &[], RISE, FALL).is_none());
    }

    #[test]
    fn a_single_candle_ends_too() {
        let drawn = |ts: i64| {
            let mark = Mark {
                ts,
                price: 15.0,
                buy: true,
            };
            has(&[candle(5, 10.0, 20.0)], &[mark], BUY)
        };
        assert!(drawn(6 * HOUR - 1));
        assert!(!drawn(6 * HOUR));
    }

    #[test]
    fn marks_outside_the_candles_are_left_out() {
        let candles = [candle(5, 10.0, 20.0), candle(6, 20.0, 30.0)];
        let drawn = |ts: i64, price: f64| {
            let buy = Mark {
                ts,
                price,
                buy: true,
            };
            has(&candles, &[buy], BUY)
        };
        assert!(drawn(5 * HOUR, 15.0));
        assert!(drawn(7 * HOUR - 1, 25.0));
        assert!(!drawn(5 * HOUR - 1, 15.0));
        assert!(!drawn(7 * HOUR, 25.0));
        assert!(!drawn(6 * HOUR, 99.0));
    }
}
