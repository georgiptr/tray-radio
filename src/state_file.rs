//! `state.json` beside the executable: remembered station and user settings.
//!
//! The file is one flat JSON object, read and written here without external crates.
//! Unknown keys are ignored so an older build can still read a newer file. The
//! pre-JSON `state.txt` (`key=value` lines) is migrated once on first load.

use std::fmt::Write as _;

use crate::settings_model::ThemeChoice;

/// Closing the tray menu after a station click is the long-standing behavior.
pub const DEFAULT_CLOSE_MENU_ON_STATION: bool = true;

const KEY_LAST_STATION_URL: &str = "last_station_url";
const KEY_CLOSE_MENU_ON_STATION: &str = "close_menu_on_station";
const KEY_THEME: &str = "theme";
const KEY_FAST_SWITCHING: &str = "fast_switching";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedState {
    pub last_station_url: Option<String>,
    pub close_menu_on_station: bool,
    /// Prefetch nearby stations so switching is instant (off by default).
    pub fast_switching: bool,
    pub theme: ThemeChoice,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            last_station_url: None,
            close_menu_on_station: DEFAULT_CLOSE_MENU_ON_STATION,
            fast_switching: false,
            theme: ThemeChoice::Auto,
        }
    }
}

impl PersistedState {
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\n");
        let url = self
            .last_station_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty());
        match url {
            Some(url) => {
                let _ = writeln!(out, "  \"{KEY_LAST_STATION_URL}\": {},", quote(url));
            }
            None => {
                let _ = writeln!(out, "  \"{KEY_LAST_STATION_URL}\": null,");
            }
        }
        let _ = writeln!(
            out,
            "  \"{KEY_CLOSE_MENU_ON_STATION}\": {},",
            self.close_menu_on_station
        );
        let _ = writeln!(out, "  \"{KEY_FAST_SWITCHING}\": {},", self.fast_switching);
        let _ = writeln!(out, "  \"{KEY_THEME}\": \"{}\"", self.theme.as_str());
        out.push_str("}\n");
        out
    }

    /// Parses `state.json`. Missing keys keep their defaults; a value of the wrong type
    /// or malformed JSON is an error so the caller can report it. An unknown theme
    /// name (from a newer build) falls back to Auto.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let Value::Object(entries) = parse(text)? else {
            return Err("state.json must contain a JSON object".to_string());
        };
        let mut state = Self::default();
        for (key, value) in entries {
            match (key.as_str(), value) {
                (KEY_LAST_STATION_URL, Value::Null) => state.last_station_url = None,
                (KEY_LAST_STATION_URL, Value::String(url)) => {
                    let url = url.trim();
                    state.last_station_url = (!url.is_empty()).then(|| url.to_string());
                }
                (KEY_CLOSE_MENU_ON_STATION, Value::Bool(close)) => {
                    state.close_menu_on_station = close;
                }
                (KEY_FAST_SWITCHING, Value::Bool(on)) => state.fast_switching = on,
                (KEY_THEME, Value::String(name)) => {
                    state.theme = ThemeChoice::parse(&name).unwrap_or(ThemeChoice::Auto);
                }
                (
                    KEY_LAST_STATION_URL
                    | KEY_CLOSE_MENU_ON_STATION
                    | KEY_FAST_SWITCHING
                    | KEY_THEME,
                    _,
                ) => {
                    return Err(format!("state.json key '{key}' has the wrong type"));
                }
                _ => {}
            }
        }
        Ok(state)
    }

    /// Reads the pre-JSON `state.txt` format (`last_station_url=...` lines).
    pub fn from_legacy_txt(text: &str) -> Self {
        let mut state = Self::default();
        for line in text.lines() {
            if let Some(val) = line.trim().strip_prefix("last_station_url=") {
                let url = val.trim();
                if !url.is_empty() {
                    state.last_station_url = Some(url.to_string());
                }
            }
        }
        state
    }
}

/// Where the loaded state came from, so the caller knows which file work follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateSource {
    /// Read from `state.json`.
    Json,
    /// Imported from `state.txt`: write `state.json`, then remove `state.txt`.
    MigratedLegacy,
    /// Neither file exists yet.
    Fresh,
    /// `state.json` exists but could not be used; defaults apply and the file is
    /// rewritten on the next change.
    Invalid(String),
}

/// Decides the startup state from the contents of `state.json` and `state.txt`
/// (`None` when a file does not exist). `state.json` always wins over `state.txt`.
pub fn resolve_startup_state(
    json: Option<&str>,
    legacy_txt: Option<&str>,
) -> (PersistedState, StateSource) {
    match (json, legacy_txt) {
        (Some(text), _) => match PersistedState::from_json(text) {
            Ok(state) => (state, StateSource::Json),
            Err(e) => (PersistedState::default(), StateSource::Invalid(e)),
        },
        (None, Some(text)) => (
            PersistedState::from_legacy_txt(text),
            StateSource::MigratedLegacy,
        ),
        (None, None) => (PersistedState::default(), StateSource::Fresh),
    }
}

fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The JSON values the parser understands. Numbers are validated but kept as text
/// because no setting uses them yet.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Null,
    Bool(bool),
    Number,
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

const MAX_DEPTH: usize = 32;

fn parse(text: &str) -> Result<Value, String> {
    let mut parser = Parser {
        chars: text.char_indices().peekable(),
    };
    parser.skip_ws();
    let value = parser.value(0)?;
    parser.skip_ws();
    match parser.chars.next() {
        None => Ok(value),
        Some((pos, _)) => Err(format!("unexpected text after JSON value at byte {pos}")),
    }
}

struct Parser<'a> {
    chars: std::iter::Peekable<std::str::CharIndices<'a>>,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while matches!(
            self.chars.peek(),
            Some((_, ' ' | '\t' | '\n' | '\r' | '\u{feff}'))
        ) {
            self.chars.next();
        }
    }

    fn expect(&mut self, wanted: char) -> Result<(), String> {
        match self.chars.next() {
            Some((_, c)) if c == wanted => Ok(()),
            Some((pos, c)) => Err(format!("expected '{wanted}' at byte {pos}, found '{c}'")),
            None => Err(format!("expected '{wanted}', found end of file")),
        }
    }

    fn literal(&mut self, word: &str, value: Value) -> Result<Value, String> {
        for wanted in word.chars() {
            self.expect(wanted)?;
        }
        Ok(value)
    }

    fn value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > MAX_DEPTH {
            return Err("JSON nested too deeply".to_string());
        }
        match self.chars.peek().copied() {
            Some((_, '{')) => self.object(depth),
            Some((_, '[')) => self.array(depth),
            Some((_, '"')) => self.string().map(Value::String),
            Some((_, 't')) => self.literal("true", Value::Bool(true)),
            Some((_, 'f')) => self.literal("false", Value::Bool(false)),
            Some((_, 'n')) => self.literal("null", Value::Null),
            Some((_, c)) if c == '-' || c.is_ascii_digit() => self.number(),
            Some((pos, c)) => Err(format!("unexpected '{c}' at byte {pos}")),
            None => Err("unexpected end of file".to_string()),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, String> {
        self.expect('{')?;
        let mut entries = Vec::new();
        self.skip_ws();
        if matches!(self.chars.peek(), Some((_, '}'))) {
            self.chars.next();
            return Ok(Value::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(':')?;
            self.skip_ws();
            let value = self.value(depth + 1)?;
            entries.push((key, value));
            self.skip_ws();
            match self.chars.next() {
                Some((_, ',')) => continue,
                Some((_, '}')) => return Ok(Value::Object(entries)),
                Some((pos, c)) => {
                    return Err(format!("expected ',' or '}}' at byte {pos}, found '{c}'"));
                }
                None => return Err("unterminated object".to_string()),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, String> {
        self.expect('[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if matches!(self.chars.peek(), Some((_, ']'))) {
            self.chars.next();
            return Ok(Value::Array(items));
        }
        loop {
            self.skip_ws();
            items.push(self.value(depth + 1)?);
            self.skip_ws();
            match self.chars.next() {
                Some((_, ',')) => continue,
                Some((_, ']')) => return Ok(Value::Array(items)),
                Some((pos, c)) => {
                    return Err(format!("expected ',' or ']' at byte {pos}, found '{c}'"));
                }
                None => return Err("unterminated array".to_string()),
            }
        }
    }

    fn number(&mut self) -> Result<Value, String> {
        let mut text = String::new();
        while let Some(&(_, c)) = self.chars.peek() {
            if c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E') {
                text.push(c);
                self.chars.next();
            } else {
                break;
            }
        }
        text.parse::<f64>()
            .map(|_| Value::Number)
            .map_err(|_| format!("invalid number '{text}'"))
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let mut code = 0u32;
        for _ in 0..4 {
            let (_, c) = self.chars.next().ok_or("unterminated \\u escape")?;
            let digit = c
                .to_digit(16)
                .ok_or_else(|| format!("invalid hex digit '{c}'"))?;
            code = code * 16 + digit;
        }
        Ok(code)
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            match self.chars.next() {
                None => return Err("unterminated string".to_string()),
                Some((_, '"')) => return Ok(out),
                Some((_, '\\')) => match self.chars.next() {
                    Some((_, '"')) => out.push('"'),
                    Some((_, '\\')) => out.push('\\'),
                    Some((_, '/')) => out.push('/'),
                    Some((_, 'b')) => out.push('\u{8}'),
                    Some((_, 'f')) => out.push('\u{c}'),
                    Some((_, 'n')) => out.push('\n'),
                    Some((_, 'r')) => out.push('\r'),
                    Some((_, 't')) => out.push('\t'),
                    Some((_, 'u')) => {
                        let mut code = self.hex4()?;
                        if (0xD800..0xDC00).contains(&code) {
                            self.expect('\\')?;
                            self.expect('u')?;
                            let low = self.hex4()?;
                            if !(0xDC00..0xE000).contains(&low) {
                                return Err("invalid surrogate pair".to_string());
                            }
                            code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                        }
                        out.push(char::from_u32(code).ok_or("invalid \\u escape")?);
                    }
                    Some((pos, c)) => return Err(format!("invalid escape '\\{c}' at byte {pos}")),
                    None => return Err("unterminated string".to_string()),
                },
                Some((pos, c)) if (c as u32) < 0x20 => {
                    return Err(format!("control character in string at byte {pos}"));
                }
                Some((_, c)) => out.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trips_url_and_setting() {
        let state = PersistedState {
            last_station_url: Some("https://radio.example.com/jazz \"live\"\\aac".to_string()),
            close_menu_on_station: false,
            fast_switching: true,
            theme: ThemeChoice::Dark,
        };
        let text = state.to_json();
        assert!(text.contains(r#""theme": "dark""#));
        assert!(text.contains("\"close_menu_on_station\": false"));
        assert!(text.contains("\"fast_switching\": true"));
        assert_eq!(PersistedState::from_json(&text).unwrap(), state);

        let empty = PersistedState::default();
        assert!(empty.to_json().contains("\"last_station_url\": null"));
        assert_eq!(PersistedState::from_json(&empty.to_json()).unwrap(), empty);
    }

    #[test]
    fn blank_url_is_written_as_null_and_read_as_none() {
        let state = PersistedState {
            last_station_url: Some("   ".to_string()),
            close_menu_on_station: true,
            fast_switching: false,
            theme: ThemeChoice::Auto,
        };
        assert!(state.to_json().contains("null"));
        let read = PersistedState::from_json(r#"{"last_station_url": "  "}"#).unwrap();
        assert_eq!(read.last_station_url, None);
    }

    #[test]
    fn missing_keys_use_defaults_and_unknown_keys_are_ignored() {
        let state = PersistedState::from_json(
            r#"{ "future": {"nested": [1, -2.5e3, true, null, "x"]}, "other": [] , "o": {} }"#,
        )
        .unwrap();
        assert_eq!(state, PersistedState::default());
        assert!(state.close_menu_on_station);
        assert!(!state.fast_switching, "fast switching is off by default");
        assert_eq!(state.theme, ThemeChoice::Auto);
    }

    #[test]
    fn theme_names_are_read_and_unknown_names_fall_back_to_auto() {
        let light = PersistedState::from_json(r#"{"theme": "light"}"#).unwrap();
        assert_eq!(light.theme, ThemeChoice::Light);
        let future = PersistedState::from_json(r#"{"theme": "sepia"}"#).unwrap();
        assert_eq!(future.theme, ThemeChoice::Auto);
        assert!(PersistedState::from_json(r#"{"theme": 1}"#).is_err());
    }

    #[test]
    fn control_characters_are_escaped_and_unicode_escapes_decode() {
        let url = "a\tb\nc\rd\u{1}é😀";
        let state = PersistedState {
            last_station_url: Some(url.to_string()),
            ..PersistedState::default()
        };
        let text = state.to_json();
        assert!(text.contains("\\u0001"));
        assert_eq!(
            PersistedState::from_json(&text).unwrap().last_station_url,
            Some(url.trim().to_string())
        );
        let decoded =
            PersistedState::from_json(r#"{"last_station_url": "\u0041\/\b\f\ud83d\ude00"}"#)
                .unwrap();
        assert_eq!(decoded.last_station_url.as_deref(), Some("A/\u{8}\u{c}😀"));
    }

    #[test]
    fn malformed_json_and_wrong_types_are_errors() {
        for bad in [
            "",
            "[]",
            "{",
            "{\"a\" 1}",
            "{\"a\": 1,}",
            "{\"a\": tru}",
            "{\"a\": \"x}",
            "{\"a\": \"\\q\"}",
            "{\"a\": \"\\u12\"}",
            "{\"a\": \"\\ud800\\u0041\"}",
            "{\"a\": \"line\nbreak\"}",
            "{\"a\": 1.2.3}",
            "{\"a\": [1 2]}",
            "{\"a\": [1,",
            "{\"a\": @}",
            "{} extra",
            "{\"a\": 1",
            "{\"close_menu_on_station\": \"yes\"}",
            "{\"last_station_url\": 5}",
            "{\"fast_switching\": 1}",
        ] {
            assert!(PersistedState::from_json(bad).is_err(), "accepted: {bad:?}");
        }
        let deep = format!("{}{}", "[".repeat(40), "]".repeat(40));
        assert!(PersistedState::from_json(&format!("{{\"a\": {deep}}}")).is_err());
    }

    #[test]
    fn legacy_state_txt_is_read() {
        let state = PersistedState::from_legacy_txt(
            "unrelated=1\nlast_station_url=  https://example.com/a  \n",
        );
        assert_eq!(
            state.last_station_url.as_deref(),
            Some("https://example.com/a")
        );
        assert!(state.close_menu_on_station);
        assert_eq!(
            PersistedState::from_legacy_txt("last_station_url=   \n"),
            PersistedState::default()
        );
    }

    #[test]
    fn startup_prefers_json_then_migrates_legacy_then_defaults() {
        let json = r#"{"last_station_url": "https://j", "close_menu_on_station": false}"#;
        let legacy = "last_station_url=https://t\n";

        let (state, source) = resolve_startup_state(Some(json), Some(legacy));
        assert_eq!(source, StateSource::Json);
        assert_eq!(state.last_station_url.as_deref(), Some("https://j"));
        assert!(!state.close_menu_on_station);

        let (state, source) = resolve_startup_state(None, Some(legacy));
        assert_eq!(source, StateSource::MigratedLegacy);
        assert_eq!(state.last_station_url.as_deref(), Some("https://t"));

        assert_eq!(
            resolve_startup_state(None, None),
            (PersistedState::default(), StateSource::Fresh)
        );

        let (state, source) = resolve_startup_state(Some("not json"), Some(legacy));
        assert_eq!(state, PersistedState::default());
        assert!(matches!(source, StateSource::Invalid(_)));
    }
}
