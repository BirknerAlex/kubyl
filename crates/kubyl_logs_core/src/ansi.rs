//! Terminal escapes in a log line: the text without them, and the runs of it they colored or
//! made bold. Search, JSON, levels, copy and download all work on the clean text. Backgrounds,
//! cursor moves, window titles and links are dropped.

use std::ops::Range;

/// A text color set by an escape sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnsiColor {
    /// 0–7 normal, 8–15 bright, 16–255 the xterm cube and grays.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// A run of a line's text (byte range) in the color and weight its escapes gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnsiSpan {
    pub range: Range<usize>,
    pub color: Option<AnsiColor>,
    pub bold: bool,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Style {
    color: Option<AnsiColor>,
    bold: bool,
}

/// `text` without its escapes, and the runs they styled (none for text in the default style).
pub fn parse(text: &str) -> (String, Vec<AnsiSpan>) {
    if !text.contains('\x1b') {
        return (text.to_string(), Vec::new());
    }
    let mut out = String::with_capacity(text.len());
    let mut spans = Vec::new();
    let mut style = Style::default();
    let mut from = 0;
    let mut close = |from: usize, to: usize, style: Style| {
        if to > from && style != Style::default() {
            spans.push(AnsiSpan {
                range: from..to,
                color: style.color,
                bold: style.bold,
            });
        }
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // A control sequence: parameters up to its final byte.
            Some('[') => {
                let mut params = String::new();
                let mut last = None;
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        last = Some(c);
                        break;
                    }
                    params.push(c);
                }
                if last == Some('m') {
                    let now = sgr(&params, style);
                    if now != style {
                        close(from, out.len(), style);
                        style = now;
                        from = out.len();
                    }
                }
            }
            // An operating system command (a title, a link), up to BEL or `ESC \`.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' {
                        chars.next_if_eq(&'\\');
                        break;
                    }
                }
            }
            // A character set selection has one more byte.
            Some('(' | ')') => {
                chars.next();
            }
            _ => {}
        }
    }
    close(from, out.len(), style);
    (out, spans)
}

/// Cuts `spans` to the first `end` bytes of their text.
pub fn truncate(spans: &mut Vec<AnsiSpan>, end: usize) {
    spans.retain_mut(|span| {
        span.range.end = span.range.end.min(end);
        span.range.start < span.range.end
    });
}

/// The style after a Select Graphic Rendition with `params`.
fn sgr(params: &str, mut style: Style) -> Style {
    // `ESC[m` is a reset, like `ESC[0m`: the empty parameter parses as 0.
    let mut params = params
        .split([';', ':'])
        .map(|p| p.parse::<u16>().unwrap_or(0));
    while let Some(p) = params.next() {
        match p {
            0 => style = Style::default(),
            1 => style.bold = true,
            22 => style.bold = false,
            30..=37 => style.color = Some(AnsiColor::Indexed((p - 30) as u8)),
            90..=97 => style.color = Some(AnsiColor::Indexed((p - 90 + 8) as u8)),
            39 => style.color = None,
            // 48 is a background: its numbers are read and passed over.
            38 | 48 => {
                let mut byte = || params.next().unwrap_or(0).min(255) as u8;
                let color = match byte() {
                    5 => Some(AnsiColor::Indexed(byte())),
                    2 => Some(AnsiColor::Rgb(byte(), byte(), byte())),
                    _ => None,
                };
                if p == 38 && color.is_some() {
                    style.color = color;
                }
            }
            _ => {}
        }
    }
    style
}

#[cfg(test)]
mod tests {
    use super::*;
    use AnsiColor::*;

    fn span(range: Range<usize>, color: AnsiColor, bold: bool) -> AnsiSpan {
        AnsiSpan {
            range,
            color: Some(color),
            bold,
        }
    }

    #[test]
    fn reads_colors_and_bold_and_leaves_clean_text() {
        let (text, spans) = parse("\x1b[32mINFO\x1b[0m server \x1b[1;31mfailed\x1b[m now");
        assert_eq!(text, "INFO server failed now");
        assert_eq!(
            spans,
            [
                span(0..4, Indexed(2), false),
                span(12..18, Indexed(1), true)
            ]
        );
        // 256 colors, true color, bright ones; a background leaves the run whole.
        let (text, spans) =
            parse("\x1b[38;5;208ma\x1b[38;2;10;20;30mb\x1b[93mc\x1b[48;5;1md\x1b[39me");
        assert_eq!(text, "abcde");
        assert_eq!(
            spans,
            [
                span(0..1, Indexed(208), false),
                span(1..2, Rgb(10, 20, 30), false),
                span(2..4, Indexed(11), false),
            ]
        );
        assert_eq!(parse("plain"), ("plain".into(), vec![]));
    }

    #[test]
    fn drops_what_is_not_a_color_and_survives_cut_sequences() {
        let strip = |text| parse(text).0;
        assert_eq!(
            strip("a\x1b[2Kb\x1b]0;title\x07c\x1b]8;;http://x\x1b\\d\x1b(Be"),
            "abcde"
        );
        for cut in ["ok\x1b", "ok\x1b[", "ok\x1b[3", "ok\x1b[38;5", "ok\x1b]0;t"] {
            assert_eq!(strip(cut), "ok", "{cut:?}");
        }
        // Ranges are byte offsets on character boundaries.
        let (text, spans) = parse("é\x1b[31mü\x1b[0m");
        assert_eq!(&text[spans[0].range.clone()], "ü");
    }

    #[test]
    fn truncating_cuts_and_drops_spans() {
        let (_, mut spans) = parse("\x1b[31mred\x1b[32mgreen");
        truncate(&mut spans, 5);
        assert_eq!(
            spans,
            [span(0..3, Indexed(1), false), span(3..5, Indexed(2), false)]
        );
        truncate(&mut spans, 3);
        assert_eq!(spans.len(), 1);
    }
}
