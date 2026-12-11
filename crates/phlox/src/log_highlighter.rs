//! `tailspin`-backed log syntax highlighter for the read-only GPUI Logs editor.

use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;

use gpui_kit::component::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory, Rope,
};
use gpui_kit::component::theme::{ActiveTheme as _, Theme};
use gpui_kit::{
    px, rgb, Context, FontStyle, FontWeight, HighlightStyle, Hsla, SharedString, UnderlineStyle,
    Window,
};
use tailspin::config::{
    DateTimeConfig, DurationConfig, EmailConfig, IpV4Config, IpV6Config, JsonConfig,
    KeyValueConfig, KeywordConfig, NumberConfig, PointerConfig, QuoteConfig, UnixPathConfig,
    UnixProcessConfig, UrlConfig, UuidConfig,
};
use tailspin::style::{Color as AnsiColor, Style as TailspinStyle};
use tailspin::Highlighter as TailspinHighlighter;

/// Language identifier registered for the Phlox log viewer editor.
pub const LOG_HIGHLIGHTER_LANGUAGE: &str = "phlox-log";

/// Shared compiled `tailspin` highlighter reused across log updates.
static TAILSPIN_HIGHLIGHTER: OnceLock<TailspinHighlighter> = OnceLock::new();

/// Returns the shared [`TailspinHighlighter`] configured for PHP and service logs.
fn shared_tailspin_highlighter() -> &'static TailspinHighlighter {
    TAILSPIN_HIGHLIGHTER.get_or_init(build_tailspin_highlighter)
}

/// Builds a [`TailspinHighlighter`] with default log tokenizers and foreground-only severity keywords.
fn build_tailspin_highlighter() -> TailspinHighlighter {
    let keywords = vec![
        KeywordConfig {
            words: vec![
                "ERROR".to_string(),
                "FATAL".to_string(),
                "CRITICAL".to_string(),
                "ALERT".to_string(),
                "EMERG".to_string(),
                "FAILED".to_string(),
                "Fatal".to_string(),
                "Exception".to_string(),
                "Uncaught".to_string(),
                "Parse".to_string(),
            ],
            style: TailspinStyle::new().fg(AnsiColor::Red).bold(),
        },
        KeywordConfig {
            words: vec![
                "WARN".to_string(),
                "WARNING".to_string(),
                "Warning".to_string(),
                "Deprecated".to_string(),
            ],
            style: TailspinStyle::new().fg(AnsiColor::Yellow).bold(),
        },
        KeywordConfig {
            words: vec![
                "INFO".to_string(),
                "NOTICE".to_string(),
                "Notice".to_string(),
                "READY".to_string(),
                "SUCCESS".to_string(),
                "OK".to_string(),
                "true".to_string(),
            ],
            style: TailspinStyle::new().fg(AnsiColor::Green),
        },
        KeywordConfig {
            words: vec![
                "DEBUG".to_string(),
                "TRACE".to_string(),
                "false".to_string(),
                "null".to_string(),
            ],
            style: TailspinStyle::new().fg(AnsiColor::Cyan),
        },
        KeywordConfig {
            words: vec![
                "GET".to_string(),
                "POST".to_string(),
                "PUT".to_string(),
                "PATCH".to_string(),
                "DELETE".to_string(),
                "HEAD".to_string(),
                "OPTIONS".to_string(),
            ],
            style: TailspinStyle::new().fg(AnsiColor::Magenta).bold(),
        },
    ];

    TailspinHighlighter::builder()
        .with_keyword_highlighters(keywords)
        .with_json_highlighter(JsonConfig::default())
        .with_date_time_highlighter(DateTimeConfig::default())
        .with_ip_v4_highlighter(IpV4Config::default())
        .with_ip_v6_highlighter(IpV6Config::default())
        .with_url_highlighter(UrlConfig::default())
        .with_email_highlighter(EmailConfig::default())
        .with_unix_path_highlighter(UnixPathConfig::default())
        .with_key_value_highlighter(KeyValueConfig::default())
        .with_uuid_highlighter(UuidConfig::default())
        .with_pointer_highlighter(PointerConfig::default())
        .with_unix_process_highlighter(UnixProcessConfig::default())
        .with_duration_highlighter(DurationConfig::default())
        .with_number_highlighter(NumberConfig::default())
        .with_quote_highlighter(QuoteConfig::default())
        .build()
        .unwrap_or_default()
}

/// Returns an [`InputHighlighterFactory`] that produces a [`TailspinLogHighlighter`] for [`LOG_HIGHLIGHTER_LANGUAGE`].
pub fn log_highlighter_factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        if language == LOG_HIGHLIGHTER_LANGUAGE {
            Some(Box::new(TailspinLogHighlighter::new()))
        } else {
            None
        }
    })
}

/// Active theme palette snapshot used to map ANSI colors into GPUI [`HighlightStyle`] values.
#[derive(Debug, Clone, Copy)]
struct LogPalette {
    foreground: Hsla,
    muted: Hsla,
    red: Hsla,
    green: Hsla,
    yellow: Hsla,
    blue: Hsla,
    magenta: Hsla,
    cyan: Hsla,
}

impl LogPalette {
    /// Captures semantic ANSI-compatible colors from the active GPUI [`Theme`].
    fn from_theme(theme: &Theme) -> Self {
        Self {
            foreground: theme.foreground,
            muted: theme.muted_foreground,
            red: theme.red,
            green: theme.green,
            yellow: theme.yellow,
            blue: theme.blue,
            magenta: theme.magenta,
            cyan: theme.cyan,
        }
    }

    /// Resolves an [`AnsiSpanStyle`] into a GPUI [`HighlightStyle`].
    fn resolve(&self, style: AnsiSpanStyle) -> HighlightStyle {
        let mut out = HighlightStyle::default();

        if let Some(code) = style.fg {
            out.color = Some(self.color_for_code(code));
        }

        if style.bold {
            out.font_weight = Some(FontWeight::SEMIBOLD);
        }

        if style.italic {
            out.font_style = Some(FontStyle::Italic);
        }

        if style.underline {
            out.underline = Some(UnderlineStyle {
                thickness: px(1.0),
                color: out.color,
                wavy: false,
            });
        }

        if style.faint {
            out.fade_out = Some(0.35);
        }

        out
    }

    /// Maps an ANSI SGR foreground color code (`30..=37`, `90..=97`) to a theme color.
    fn color_for_code(&self, code: u8) -> Hsla {
        match code {
            30 | 90 => self.muted,
            31 | 91 => self.red,
            32 | 92 => self.green,
            33 | 93 => self.yellow,
            34 | 94 => self.blue,
            35 | 95 => self.magenta,
            36 | 96 => self.cyan,
            37 | 97 => self.foreground,
            _ => self.foreground,
        }
    }
}

impl Default for LogPalette {
    fn default() -> Self {
        Self {
            foreground: rgb(0xe5e7eb).into(),
            muted: rgb(0x9ca3af).into(),
            red: rgb(0xef4444).into(),
            green: rgb(0x22c55e).into(),
            yellow: rgb(0xeab308).into(),
            blue: rgb(0x3b82f6).into(),
            magenta: rgb(0xc084fc).into(),
            cyan: rgb(0x06b6d4).into(),
        }
    }
}

/// Parsed ANSI SGR text attributes for a single styled span.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct AnsiSpanStyle {
    fg: Option<u8>,
    bold: bool,
    faint: bool,
    italic: bool,
    underline: bool,
}

impl AnsiSpanStyle {
    /// Returns `true` when no visual attributes are active.
    fn is_default(&self) -> bool {
        self.fg.is_none() && !self.bold && !self.faint && !self.italic && !self.underline
    }

    /// Updates this style state from a semicolon-delimited ANSI SGR parameter sequence.
    fn apply_sgr(&mut self, params: &str) {
        if params.is_empty() {
            *self = Self::default();
            return;
        }

        for part in params.split(';') {
            let Ok(code) = part.parse::<u16>() else {
                continue;
            };

            match code {
                0 => *self = Self::default(),
                1 => self.bold = true,
                2 => self.faint = true,
                3 => self.italic = true,
                4 => self.underline = true,
                22 => {
                    self.bold = false;
                    self.faint = false;
                }
                23 => self.italic = false,
                24 => self.underline = false,
                30..=37 | 90..=97 => self.fg = Some(code as u8),
                39 => self.fg = None,
                _ => {}
            }
        }
    }
}

/// A non-overlapping styled byte range in the plain log buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StyledSpan {
    range: Range<usize>,
    style: AnsiSpanStyle,
}

/// GPUI [`InputHighlighter`] powered by `tailspin` for Phlox log inspection.
pub struct TailspinLogHighlighter {
    spans: Vec<StyledSpan>,
    palette: LogPalette,
}

impl TailspinLogHighlighter {
    /// Creates an empty [`TailspinLogHighlighter`].
    pub fn new() -> Self {
        Self {
            spans: Vec::new(),
            palette: LogPalette::default(),
        }
    }
}

impl Default for TailspinLogHighlighter {
    fn default() -> Self {
        Self::new()
    }
}

impl InputHighlighter for TailspinLogHighlighter {
    fn language(&self) -> SharedString {
        LOG_HIGHLIGHTER_LANGUAGE.into()
    }

    fn update(
        &mut self,
        _edit: Option<InputEdit>,
        text: &Rope,
        _folding: bool,
        _window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        self.palette = LogPalette::from_theme(cx.theme());
        let plain = text.to_string();
        self.spans = highlight_log_text(&plain);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        _resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        if range.is_empty() {
            return Vec::new();
        }

        let mut runs = Vec::new();
        let mut cursor = range.start;
        let first_idx = self.spans.partition_point(|span| span.range.end <= range.start);

        for span in &self.spans[first_idx..] {
            if span.range.start >= range.end {
                break;
            }

            let start = span.range.start.max(range.start);
            let end = span.range.end.min(range.end);

            if start > cursor {
                runs.push((cursor..start, HighlightStyle::default()));
            }

            if end > start {
                runs.push((start..end, self.palette.resolve(span.style)));
                cursor = end;
            }
        }

        if cursor < range.end {
            runs.push((cursor..range.end, HighlightStyle::default()));
        }

        runs
    }

    fn fold_ranges(&self, _text: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

/// Runs `tailspin` line-by-line over `plain` and returns sorted, non-overlapping styled byte spans.
fn highlight_log_text(plain: &str) -> Vec<StyledSpan> {
    let highlighter = shared_tailspin_highlighter();
    let mut spans = Vec::new();
    let mut line_offset = 0usize;

    for raw_line in plain.split_inclusive('\n') {
        let content_line = raw_line.trim_end_matches(['\r', '\n']);

        if !content_line.is_empty() {
            let highlighted = highlighter.apply(content_line);
            parse_ansi_spans(&highlighted, line_offset, content_line.len(), &mut spans);
        }

        line_offset += raw_line.len();
    }

    spans
}

/// Parses ANSI SGR sequences in `ansi_line` into byte-offset [`StyledSpan`] entries relative to `base_offset`.
fn parse_ansi_spans(
    ansi_line: &str,
    base_offset: usize,
    max_plain_len: usize,
    out: &mut Vec<StyledSpan>,
) {
    let bytes = ansi_line.as_bytes();
    let mut i = 0usize;
    let mut plain_pos = 0usize;
    let mut current = AnsiSpanStyle::default();

    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let param_start = i + 2;
            let mut j = param_start;

            while j < bytes.len() && bytes[j] != b'm' {
                j += 1;
            }

            if j < bytes.len() {
                let params = &ansi_line[param_start..j];
                current.apply_sgr(params);
                i = j + 1;
                continue;
            }
        }

        let seg_start = i;

        while i < bytes.len() && !(bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[')
        {
            i += 1;
        }

        let seg_len = i - seg_start;

        if seg_len == 0 {
            continue;
        }

        let clamped_start = plain_pos.min(max_plain_len);
        let clamped_end = (plain_pos + seg_len).min(max_plain_len);
        plain_pos += seg_len;

        if !current.is_default() && clamped_end > clamped_start {
            let span_range = (base_offset + clamped_start)..(base_offset + clamped_end);

            if let Some(last) = out.last_mut() {
                if last.range.end == span_range.start && last.style == current {
                    last.range.end = span_range.end;
                    continue;
                }
            }

            out.push(StyledSpan {
                range: span_range,
                style: current,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dummy resolver used in unit tests for [`TailspinLogHighlighter::styles`].
    struct NullResolver;

    impl HighlightStyleResolver for NullResolver {
        fn style(&self, _name: &str) -> Option<HighlightStyle> {
            None
        }
    }

    #[test]
    fn highlights_php_and_service_log_tokens_with_valid_utf8_byte_offsets() {
        let sample = concat!(
            "[2026-12-11 14:22:01] PHP Fatal error: Uncaught Exception in /Users/hadi/app/index.php on line 42\n",
            "127.0.0.1 GET https://demo.test/api/users \"café\" WARN 500\n"
        );

        let spans = highlight_log_text(sample);
        assert!(!spans.is_empty());

        for pair in spans.windows(2) {
            assert!(pair[0].range.end <= pair[1].range.start);
        }

        for span in &spans {
            assert!(span.range.start < span.range.end);
            assert!(span.range.end <= sample.len());
            assert!(sample.is_char_boundary(span.range.start));
            assert!(sample.is_char_boundary(span.range.end));
        }

        let fatal_start = sample.find("Fatal").expect("Fatal token");
        assert!(spans.iter().any(|span| {
            span.range.start <= fatal_start
                && span.range.end >= fatal_start + "Fatal".len()
                && span.style.fg == Some(31)
                && span.style.bold
        }));

        let warn_start = sample.find("WARN").expect("WARN token");
        assert!(spans.iter().any(|span| {
            span.range.start <= warn_start
                && span.range.end >= warn_start + "WARN".len()
                && span.style.fg == Some(33)
        }));
    }

    #[test]
    fn styles_returns_contiguous_non_overlapping_runs_covering_requested_range() {
        let sample = "2026-12-11 ERROR failed on /var/log/app.log line 99";
        let highlighter = TailspinLogHighlighter {
            spans: highlight_log_text(sample),
            palette: LogPalette::default(),
        };

        let range = 5..sample.len();
        let runs = highlighter.styles(&range, &NullResolver);

        assert!(!runs.is_empty());
        assert_eq!(runs.first().expect("first run").0.start, range.start);
        assert_eq!(runs.last().expect("last run").0.end, range.end);

        for pair in runs.windows(2) {
            assert_eq!(pair[0].0.end, pair[1].0.start);
        }
    }
}
