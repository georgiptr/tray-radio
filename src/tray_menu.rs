//! The tray menu without Windows: what it shows, where each row sits, which command a
//! point or key selects, scrolling, where the popup goes and how it animates open.
//! Geometry is in device-independent pixels; the popup scales it by its DPI.
//!
//! The menu has a narrow column on the left with Settings and Exit icon buttons at
//! its bottom, and the main column: now playing, stations and the transport row.

use crate::settings_model::{Rect, ThemeChoice};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportButton {
    Previous,
    PlayStop,
    Next,
}

impl TransportButton {
    pub const ALL: [Self; 3] = [Self::Previous, Self::PlayStop, Self::Next];

    fn index(self) -> usize {
        match self {
            Self::Previous => 0,
            Self::PlayStop => 1,
            Self::Next => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCommand {
    Station(usize),
    Transport(TransportButton),
    Settings,
    Exit,
}

const STATION_CODE_BASE: usize = 16;

impl MenuCommand {
    /// Stable number carried in a window message.
    pub fn code(self) -> usize {
        match self {
            Self::Transport(button) => 1 + button.index(),
            Self::Settings => 4,
            Self::Exit => 5,
            Self::Station(index) => STATION_CODE_BASE + index,
        }
    }

    pub fn from_code(code: usize) -> Option<Self> {
        match code {
            1..=3 => Some(Self::Transport(TransportButton::ALL[code - 1])),
            4 => Some(Self::Settings),
            5 => Some(Self::Exit),
            c if c >= STATION_CODE_BASE => Some(Self::Station(c - STATION_CODE_BASE)),
            _ => None,
        }
    }
}

/// Station and transport clicks keep the menu open when the user turned off
/// "close menu after choosing a station", so they can keep switching.
pub fn keeps_menu_open(command: MenuCommand, close_menu_on_station: bool) -> bool {
    !close_menu_on_station && matches!(command, MenuCommand::Station(_) | MenuCommand::Transport(_))
}

/// What the menu shows; the tray runtime owns the real state and pushes snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MenuModel {
    /// The ICY song title. Its line is always there (blank without a title), so
    /// the menu never changes height when a title comes or goes.
    pub now_playing: Option<String>,
    pub stations: Vec<String>,
    pub selected: Option<usize>,
    /// A station is playing or connecting, so the middle button means Stop.
    pub playing: bool,
    pub theme: ThemeChoice,
}

impl MenuModel {
    pub fn transport_enabled(&self) -> bool {
        self.playing || !self.stations.is_empty()
    }

    pub fn enabled(&self, command: MenuCommand) -> bool {
        match command {
            MenuCommand::Station(index) => index < self.stations.len(),
            MenuCommand::Transport(_) => self.transport_enabled(),
            MenuCommand::Settings | MenuCommand::Exit => true,
        }
    }
}

/// A row of the main column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    NowPlaying,
    NoStations,
    Station(usize),
    Separator,
    Transport,
}

pub const PADDING: f32 = 4.0;
pub const ITEM_H: f32 = 32.0;
pub const SEPARATOR_H: f32 = 9.0;
pub const TRANSPORT_H: f32 = 40.0;
/// Width of the left column holding the Settings and Exit buttons.
pub const SIDE_W: f32 = 40.0;
pub const SIDE_BUTTON: f32 = 36.0;
pub const SIDE_GAP: f32 = 4.0;
/// Text starts after the check column.
pub const TEXT_LEFT: f32 = 32.0;
pub const TEXT_RIGHT: f32 = 16.0;
/// Limits of the main column's width.
pub const MIN_MAIN_WIDTH: f32 = 212.0;
pub const MAX_MAIN_WIDTH: f32 = 340.0;
pub const CELL_W: f32 = 40.0;
pub const CELL_H: f32 = 32.0;
pub const CELL_GAP: f32 = 12.0;
const SCROLL_ROWS_PER_NOTCH: f32 = 3.0;

pub const NO_STATIONS_TEXT: &str = "(No stations in stations.m3u)";

impl Row {
    fn height(self) -> f32 {
        match self {
            Self::Separator => SEPARATOR_H,
            Self::Transport => TRANSPORT_H,
            _ => ITEM_H,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MenuLayout {
    pub width: f32,
    pub height: f32,
    /// Main-column rows. Station rows sit at their scrolled position and are only
    /// visible (and clickable) inside `viewport`.
    pub rows: Vec<(Row, Rect)>,
    pub viewport: Rect,
    /// The left column's Settings and Exit buttons, bottom-aligned.
    pub side: [(MenuCommand, Rect); 2],
    pub scroll: f32,
    pub max_scroll: f32,
}

/// Lays out the menu. `text_width` measures a label in DIPs; `max_height` is the
/// tallest the popup may be (the monitor's work area). When the stations do not
/// fit, only their list scrolls, by `scroll` DIPs (clamped).
pub fn layout(
    model: &MenuModel,
    text_width: impl Fn(&str) -> f32,
    max_height: f32,
    scroll: f32,
) -> MenuLayout {
    let widest = if model.stations.is_empty() {
        text_width(NO_STATIONS_TEXT)
    } else {
        model
            .stations
            .iter()
            .map(|s| text_width(s))
            .fold(0.0, f32::max)
    };
    let main_w = (widest + TEXT_LEFT + TEXT_RIGHT).clamp(MIN_MAIN_WIDTH, MAX_MAIN_WIDTH);
    let main_x = PADDING + SIDE_W;
    let width = main_x + main_w + PADDING;

    let before = [Row::NowPlaying, Row::Separator];
    let after = [Row::Separator, Row::Transport];
    let fixed: f32 = before.iter().chain(&after).map(|r| r.height()).sum::<f32>() + 2.0 * PADDING;
    let list_h = model.stations.len().max(1) as f32 * ITEM_H;
    let fit_rows = ((max_height - fixed) / ITEM_H).floor().max(1.0);
    let viewport_h = list_h.min(fit_rows * ITEM_H);
    let max_scroll = list_h - viewport_h;
    let scroll = scroll.clamp(0.0, max_scroll);

    let mut rows = Vec::new();
    let mut y = PADDING;
    for row in before {
        rows.push((row, Rect::new(main_x, y, main_w, row.height())));
        y += row.height();
    }
    let viewport = Rect::new(main_x, y, main_w, viewport_h);
    if model.stations.is_empty() {
        rows.push((Row::NoStations, Rect::new(main_x, y, main_w, ITEM_H)));
    }
    for index in 0..model.stations.len() {
        let top = y + index as f32 * ITEM_H - scroll;
        rows.push((Row::Station(index), Rect::new(main_x, top, main_w, ITEM_H)));
    }
    y += viewport_h;
    for row in after {
        rows.push((row, Rect::new(main_x, y, main_w, row.height())));
        y += row.height();
    }
    let height = y + PADDING;

    let side_x = PADDING + (SIDE_W - SIDE_BUTTON) / 2.0;
    let exit_y = height - PADDING - SIDE_BUTTON;
    let settings_y = exit_y - SIDE_GAP - SIDE_BUTTON;
    let side = [
        (
            MenuCommand::Settings,
            Rect::new(side_x, settings_y, SIDE_BUTTON, SIDE_BUTTON),
        ),
        (
            MenuCommand::Exit,
            Rect::new(side_x, exit_y, SIDE_BUTTON, SIDE_BUTTON),
        ),
    ];
    MenuLayout {
        width,
        height,
        rows,
        viewport,
        side,
        scroll,
        max_scroll,
    }
}

/// The three button cells, centred as a group in the transport row.
pub fn transport_cells(row: Rect) -> [Rect; 3] {
    let group = 3.0 * CELL_W + 2.0 * CELL_GAP;
    let left = row.x + ((row.w - group) / 2.0).max(0.0);
    let top = row.y + (row.h - CELL_H) / 2.0;
    std::array::from_fn(|i| Rect::new(left + i as f32 * (CELL_W + CELL_GAP), top, CELL_W, CELL_H))
}

impl MenuLayout {
    pub fn row_rect(&self, row: Row) -> Option<Rect> {
        self.rows
            .iter()
            .find(|(r, _)| *r == row)
            .map(|(_, rect)| *rect)
    }

    /// Whether a row is at least partly visible.
    pub fn visible(&self, row: Row, rect: Rect) -> bool {
        match row {
            Row::Station(_) => rect.bottom() > self.viewport.y && rect.y < self.viewport.bottom(),
            _ => true,
        }
    }

    /// The enabled command under a point. In the transport row the nearest button
    /// wins, so the gaps between buttons still hit something.
    pub fn hit(&self, model: &MenuModel, x: f32, y: f32) -> Option<MenuCommand> {
        if let Some((command, _)) = self.side.iter().find(|(_, r)| r.contains(x, y)) {
            return Some(*command);
        }
        let (row, rect) = self.rows.iter().find(|(row, rect)| {
            rect.contains(x, y) && (!matches!(row, Row::Station(_)) || self.viewport.contains(x, y))
        })?;
        let command = match row {
            Row::Station(index) => MenuCommand::Station(*index),
            Row::Transport => {
                let cells = transport_cells(*rect);
                let distance = |r: &Rect| (x - (r.x + r.w / 2.0)).abs();
                let (button, _) = TransportButton::ALL
                    .into_iter()
                    .zip(cells)
                    .min_by(|a, b| distance(&a.1).total_cmp(&distance(&b.1)))?;
                MenuCommand::Transport(button)
            }
            Row::NowPlaying | Row::NoStations | Row::Separator => return None,
        };
        model.enabled(command).then_some(command)
    }

    /// The scroll offset after `notches` wheel notches (positive scrolls up).
    pub fn wheel(&self, notches: f32) -> f32 {
        (self.scroll - notches * SCROLL_ROWS_PER_NOTCH * ITEM_H).clamp(0.0, self.max_scroll)
    }

    /// The smallest scroll change that shows the whole station row `index`.
    pub fn scroll_to_show(&self, index: usize) -> f32 {
        let top = index as f32 * ITEM_H;
        let scroll = if top < self.scroll {
            top
        } else if top + ITEM_H > self.scroll + self.viewport.h {
            top + ITEM_H - self.viewport.h
        } else {
            self.scroll
        };
        scroll.clamp(0.0, self.max_scroll)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavKey {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
}

/// Moves the keyboard highlight. Up/Down step through stations, the transport
/// row, Settings and Exit, and wrap. The transport row is entered on Play/Stop and
/// Left/Right move across its buttons.
pub fn navigate(
    model: &MenuModel,
    current: Option<MenuCommand>,
    key: NavKey,
) -> Option<MenuCommand> {
    let mut lines: Vec<MenuCommand> = (0..model.stations.len())
        .map(MenuCommand::Station)
        .collect();
    if model.transport_enabled() {
        lines.push(MenuCommand::Transport(TransportButton::PlayStop));
    }
    lines.extend([MenuCommand::Settings, MenuCommand::Exit]);
    let position = current.and_then(|command| {
        lines.iter().position(|line| match (line, command) {
            (MenuCommand::Transport(_), MenuCommand::Transport(_)) => true,
            (line, command) => *line == command,
        })
    });
    let last = lines.len() - 1;
    match key {
        NavKey::Home => Some(lines[0]),
        NavKey::End => Some(lines[last]),
        NavKey::Down => Some(lines[position.map_or(0, |p| if p == last { 0 } else { p + 1 })]),
        NavKey::Up => Some(lines[position.map_or(last, |p| if p == 0 { last } else { p - 1 })]),
        NavKey::Left | NavKey::Right => match current {
            Some(MenuCommand::Transport(button)) if position.is_some() => {
                let i = button.index();
                let i = if key == NavKey::Left {
                    i.saturating_sub(1)
                } else {
                    (i + 1).min(2)
                };
                Some(MenuCommand::Transport(TransportButton::ALL[i]))
            }
            other => other,
        },
    }
}

/// A screen rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PxRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    /// The menu opens above the anchor (the usual case for a bottom taskbar).
    pub upward: bool,
}

impl PxRect {
    /// A zero-size rectangle at a point (the pointer, when the icon's own
    /// rectangle is unavailable).
    pub fn at(x: i32, y: i32) -> Self {
        Self {
            left: x,
            top: y,
            right: x,
            bottom: y,
        }
    }

    pub fn center(&self) -> (i32, i32) {
        ((self.left + self.right) / 2, (self.top + self.bottom) / 2)
    }
}

/// Places a `size` popup for the tray icon at `anchor`: centred horizontally on
/// the icon and above it (below it for a top taskbar), clamped inside the work
/// area. It depends only on the icon, not on where on the icon the click landed.
pub fn place(anchor: PxRect, size: (i32, i32), work: PxRect) -> Placement {
    let (w, h) = size;
    let x = (anchor.center().0 - w / 2)
        .min(work.right - w)
        .max(work.left);
    let upward = anchor.top - h >= work.top;
    let y = if upward {
        anchor.top - h
    } else {
        anchor.bottom
    };
    let y = y.min(work.bottom - h).max(work.top);
    Placement { x, y, upward }
}

/// Hover time before the full song title appears.
pub const TIP_DELAY_MS: u32 = 500;
pub const TIP_PAD_X: f32 = 8.0;
pub const TIP_PAD_Y: f32 = 6.0;
/// Widest the title tooltip gets before it wraps.
pub const TIP_MAX_W: f32 = 400.0;
pub const TIP_MAX_LINES: f32 = 3.0;
/// Space between the tooltip and the title line.
pub const TIP_GAP: f32 = 4.0;

/// The song title does not fit its line and is cut off with an ellipsis.
pub fn title_truncated(natural_width: f32, available: f32) -> bool {
    natural_width > available + 0.5
}

/// Width of the tooltip's text: the title's own width, wrapping past the maximum.
pub fn tip_text_width(natural_width: f32) -> f32 {
    natural_width.ceil().min(TIP_MAX_W - 2.0 * TIP_PAD_X)
}

/// Tooltip size in DIPs for wrapped text of `text_h`, at most `TIP_MAX_LINES` lines.
pub fn tip_size(text_w: f32, text_h: f32, line_h: f32) -> (f32, f32) {
    (
        text_w + 2.0 * TIP_PAD_X,
        text_h.min(TIP_MAX_LINES * line_h).ceil() + 2.0 * TIP_PAD_Y,
    )
}

/// Places a `size` tooltip for the title line `line` (screen pixels): text aligned
/// with the title, just above the line, or just below when there is no room above.
pub fn place_tip(line: PxRect, size: (i32, i32), pad_x: i32, gap: i32, work: PxRect) -> (i32, i32) {
    let (w, h) = size;
    let x = (line.left - pad_x).min(work.right - w).max(work.left);
    let above = line.top - gap - h;
    let y = if above >= work.top {
        above
    } else {
        line.bottom + gap
    };
    (x, y.min(work.bottom - h).max(work.top))
}

/// Fade length when the selected station or the Play/Stop icon changes.
pub const STATE_FADE_MS: u64 = 150;
/// Fade length of hover highlights.
pub const HOVER_FADE_MS: u64 = 100;

/// A value that crossfades from its previous state to its current one. Times are
/// milliseconds on any clock the caller keeps (the popup uses time since opening).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transition<T> {
    previous: T,
    current: T,
    since_ms: u64,
    duration_ms: u64,
}

impl<T: Clone + PartialEq> Transition<T> {
    /// Settled at `value`, with no fade.
    pub fn new(value: T, duration_ms: u64) -> Self {
        Self {
            previous: value.clone(),
            current: value,
            since_ms: 0,
            duration_ms: duration_ms.max(1),
        }
    }

    pub fn current(&self) -> T {
        self.current.clone()
    }

    pub fn previous(&self) -> T {
        self.previous.clone()
    }

    /// Starts a fade to `value` unless it is already current; returns whether it changed.
    pub fn set(&mut self, value: T, now_ms: u64) -> bool {
        if value == self.current {
            return false;
        }
        self.previous = std::mem::replace(&mut self.current, value);
        self.since_ms = now_ms;
        true
    }

    fn progress(&self, now_ms: u64) -> f32 {
        let t = (now_ms.saturating_sub(self.since_ms) as f32 / self.duration_ms as f32).min(1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// How visible `value` is now, from 0 to 1: the current value fades in while
    /// the previous one fades out.
    pub fn weight(&self, value: &T, now_ms: u64) -> f32 {
        if *value == self.current {
            if self.previous == self.current {
                1.0
            } else {
                self.progress(now_ms)
            }
        } else if *value == self.previous {
            1.0 - self.progress(now_ms)
        } else {
            0.0
        }
    }

    /// Whether a fade is still running.
    pub fn active(&self, now_ms: u64) -> bool {
        self.previous != self.current && now_ms.saturating_sub(self.since_ms) < self.duration_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn width_of(text: &str) -> f32 {
        text.chars().count() as f32 * 7.0
    }

    fn model(stations: usize, now_playing: bool, playing: bool) -> MenuModel {
        MenuModel {
            now_playing: now_playing.then(|| "Artist - Song".to_string()),
            stations: (0..stations).map(|i| format!("Station {i}")).collect(),
            selected: (stations > 0).then_some(0),
            playing,
            theme: ThemeChoice::Auto,
        }
    }

    #[test]
    fn command_codes_round_trip_and_reject_unknown() {
        let mut all = vec![
            MenuCommand::Settings,
            MenuCommand::Exit,
            MenuCommand::Station(0),
            MenuCommand::Station(42),
        ];
        all.extend(TransportButton::ALL.map(MenuCommand::Transport));
        for command in all {
            assert_eq!(MenuCommand::from_code(command.code()), Some(command));
        }
        assert_eq!(MenuCommand::from_code(0), None);
        assert_eq!(MenuCommand::from_code(9), None);
    }

    #[test]
    fn only_station_and_transport_clicks_keep_the_menu_open_when_setting_is_off() {
        let station = MenuCommand::Station(0);
        let transport = MenuCommand::Transport(TransportButton::Previous);
        assert!(keeps_menu_open(station, false));
        assert!(keeps_menu_open(transport, false));
        assert!(!keeps_menu_open(station, true));
        assert!(!keeps_menu_open(transport, true));
        assert!(!keeps_menu_open(MenuCommand::Settings, false));
        assert!(!keeps_menu_open(MenuCommand::Exit, false));
    }

    #[test]
    fn rows_follow_the_agreed_order_without_overlap() {
        let m = model(3, true, true);
        let page = layout(&m, width_of, 2000.0, 0.0);
        let order: Vec<Row> = page.rows.iter().map(|(r, _)| *r).collect();
        assert_eq!(
            order,
            vec![
                Row::NowPlaying,
                Row::Separator,
                Row::Station(0),
                Row::Station(1),
                Row::Station(2),
                Row::Separator,
                Row::Transport,
            ]
        );
        for pair in page.rows.windows(2) {
            assert!((pair[0].1.bottom() - pair[1].1.y).abs() < 0.01, "{pair:?}");
        }
        assert_eq!(page.max_scroll, 0.0);
        let last = page.rows.last().unwrap().1;
        assert!((page.height - (last.bottom() + PADDING)).abs() < 0.01);
        assert!((page.width - (last.right() + PADDING)).abs() < 0.01);

        let empty = layout(&model(0, false, false), width_of, 2000.0, 0.0);
        assert_eq!(empty.rows[2].0, Row::NoStations);

        // The title line keeps its place without a title: the height never changes.
        let untitled = layout(&model(3, false, true), width_of, 2000.0, 0.0);
        assert_eq!(untitled.rows[0].0, Row::NowPlaying);
        assert_eq!(untitled.height, page.height);
    }

    #[test]
    fn settings_and_exit_sit_at_the_bottom_of_the_left_column() {
        let page = layout(&model(3, true, false), width_of, 2000.0, 0.0);
        let [(settings, s), (exit, e)] = page.side;
        assert_eq!((settings, exit), (MenuCommand::Settings, MenuCommand::Exit));
        assert!((e.bottom() - (page.height - PADDING)).abs() < 0.01);
        assert!(s.bottom() < e.y, "Settings above Exit");
        let main_left = page.rows[0].1.x;
        assert!(s.x >= PADDING && s.right() <= main_left);
        assert!(
            (s.x + s.w / 2.0 - (PADDING + SIDE_W / 2.0)).abs() < 0.01,
            "centred"
        );
    }

    #[test]
    fn width_fits_the_longest_station_within_limits() {
        let narrow = layout(&model(1, false, false), width_of, 800.0, 0.0);
        let min = PADDING + SIDE_W + MIN_MAIN_WIDTH + PADDING;
        assert_eq!(narrow.width, min);
        let mut long = model(1, false, false);
        long.stations[0] = "A very long station name that keeps going".into();
        let wide = layout(&long, width_of, 800.0, 0.0);
        assert!(wide.width > min);
        long.stations[0] = "x".repeat(200);
        assert_eq!(
            layout(&long, width_of, 800.0, 0.0).width,
            PADDING + SIDE_W + MAX_MAIN_WIDTH + PADDING
        );
    }

    #[test]
    fn long_station_lists_scroll_inside_the_work_area() {
        let m = model(40, true, false);
        let page = layout(&m, width_of, 600.0, 0.0);
        assert!(page.height <= 600.0);
        assert!(page.max_scroll > 0.0);
        assert_eq!(page.viewport.h % ITEM_H, 0.0, "whole rows fit");

        let bottom = layout(&m, width_of, 600.0, 1e9);
        assert_eq!(bottom.scroll, bottom.max_scroll, "scroll is clamped");
        let last = bottom.row_rect(Row::Station(39)).unwrap();
        assert!((last.bottom() - bottom.viewport.bottom()).abs() < 0.01);
        assert!(bottom.visible(Row::Station(39), last));
        let first = bottom.row_rect(Row::Station(0)).unwrap();
        assert!(!bottom.visible(Row::Station(0), first));
        assert!(bottom.visible(Row::Transport, first));

        assert_eq!(page.wheel(-1.0), 3.0 * ITEM_H);
        assert_eq!(page.wheel(1.0), 0.0);
        assert_eq!(page.scroll_to_show(39), page.max_scroll);
        assert_eq!(page.scroll_to_show(0), 0.0);
        let mid = layout(&m, width_of, 600.0, 10.0 * ITEM_H);
        assert_eq!(mid.scroll_to_show(2), 2.0 * ITEM_H);
        assert_eq!(mid.scroll_to_show(11), 10.0 * ITEM_H, "already visible");

        // A tiny work area still shows one station row.
        let tiny = layout(&m, width_of, 10.0, 0.0);
        assert_eq!(tiny.viewport.h, ITEM_H);
    }

    #[test]
    fn hit_maps_points_to_enabled_commands() {
        let m = model(2, true, true);
        let page = layout(&m, width_of, 2000.0, 0.0);
        let center = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let at = |row: Row| {
            let (x, y) = center(page.row_rect(row).unwrap());
            page.hit(&m, x, y)
        };
        assert_eq!(at(Row::Station(1)), Some(MenuCommand::Station(1)));
        assert_eq!(at(Row::NowPlaying), None);
        assert_eq!(at(Row::Separator), None);
        assert_eq!(page.hit(&m, -1.0, -1.0), None);
        for (command, rect) in page.side {
            let (x, y) = center(rect);
            assert_eq!(page.hit(&m, x, y), Some(command));
        }
        // Empty space in the left column above the buttons hits nothing.
        assert_eq!(page.hit(&m, PADDING + 2.0, PADDING + 2.0), None);

        let row = page.row_rect(Row::Transport).unwrap();
        let cells = transport_cells(row);
        let y = row.y + row.h / 2.0;
        assert_eq!(
            page.hit(&m, row.x + 1.0, y),
            Some(MenuCommand::Transport(TransportButton::Previous))
        );
        assert_eq!(
            page.hit(&m, cells[1].x + 2.0, y),
            Some(MenuCommand::Transport(TransportButton::PlayStop))
        );
        assert_eq!(
            page.hit(&m, row.right() - 1.0, y),
            Some(MenuCommand::Transport(TransportButton::Next))
        );
        assert!(
            (cells[1].x + CELL_W / 2.0 - (row.x + row.w / 2.0)).abs() < 0.01,
            "centred"
        );

        let empty = model(0, false, false);
        let page = layout(&empty, width_of, 2000.0, 0.0);
        let r = page.row_rect(Row::Transport).unwrap();
        assert_eq!(
            page.hit(&empty, r.x + r.w / 2.0, r.y + 4.0),
            None,
            "disabled"
        );
        let r = page.row_rect(Row::NoStations).unwrap();
        assert_eq!(page.hit(&empty, r.x + 4.0, r.y + 4.0), None);
        assert!(!empty.enabled(MenuCommand::Station(0)));
        assert!(empty.enabled(MenuCommand::Settings) && empty.enabled(MenuCommand::Exit));
    }

    #[test]
    fn scrolled_out_stations_are_not_hit() {
        let m = model(40, false, false);
        let page = layout(&m, width_of, 400.0, 5.0 * ITEM_H);
        let hidden = page.row_rect(Row::Station(0)).unwrap();
        assert_eq!(page.hit(&m, hidden.x + 4.0, hidden.y + 4.0), None);
        let first = page.row_rect(Row::Station(5)).unwrap();
        assert_eq!(
            page.hit(&m, first.x + 4.0, first.y + 4.0),
            Some(MenuCommand::Station(5))
        );
    }

    #[test]
    fn keyboard_moves_through_rows_and_transport_buttons() {
        let m = model(2, false, true);
        let play = MenuCommand::Transport(TransportButton::PlayStop);
        let next = MenuCommand::Transport(TransportButton::Next);
        let nav = |current, key| navigate(&m, current, key);
        assert_eq!(nav(None, NavKey::Down), Some(MenuCommand::Station(0)));
        assert_eq!(nav(None, NavKey::Up), Some(MenuCommand::Exit));
        assert_eq!(nav(None, NavKey::Left), None);
        assert_eq!(nav(Some(MenuCommand::Station(1)), NavKey::Down), Some(play));
        assert_eq!(
            nav(Some(play), NavKey::Left),
            Some(MenuCommand::Transport(TransportButton::Previous))
        );
        assert_eq!(nav(Some(play), NavKey::Right), Some(next));
        assert_eq!(nav(Some(next), NavKey::Right), Some(next), "clamped");
        assert_eq!(nav(Some(next), NavKey::Down), Some(MenuCommand::Settings));
        assert_eq!(nav(Some(next), NavKey::Up), Some(MenuCommand::Station(1)));
        assert_eq!(
            nav(Some(MenuCommand::Exit), NavKey::Down),
            Some(MenuCommand::Station(0))
        );
        assert_eq!(
            nav(Some(MenuCommand::Station(0)), NavKey::Up),
            Some(MenuCommand::Exit)
        );
        assert_eq!(
            nav(Some(MenuCommand::Settings), NavKey::Left),
            Some(MenuCommand::Settings)
        );
        assert_eq!(nav(Some(play), NavKey::Home), Some(MenuCommand::Station(0)));
        assert_eq!(nav(None, NavKey::End), Some(MenuCommand::Exit));

        // No stations and stopped: the disabled transport row is skipped.
        let empty = model(0, false, false);
        assert_eq!(
            navigate(&empty, None, NavKey::Down),
            Some(MenuCommand::Settings)
        );
        assert_eq!(
            navigate(&empty, Some(play), NavKey::Down),
            Some(MenuCommand::Settings)
        );
    }

    #[test]
    fn placement_centres_on_the_icon_above_the_taskbar_and_stays_on_screen() {
        let work = PxRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let icon = |left: i32| PxRect {
            left,
            top: 1044,
            right: left + 32,
            bottom: 1076,
        };
        let p = place(icon(1500), (300, 400), work);
        assert_eq!(
            p,
            Placement {
                x: 1366,
                y: 640,
                upward: true
            },
            "centred on the icon, resting on the work area bottom"
        );
        // Where on the icon the click lands does not matter: only the icon does.
        assert_eq!(place(icon(1500), (300, 400), work), p);
        let p = place(icon(1880), (300, 400), work);
        assert_eq!(p.x, 1620, "pushed back from the right edge, never flipped");
        let p = place(PxRect::at(100, 1000), (300, 400), work);
        assert_eq!((p.x, p.y, p.upward), (0, 600, true), "pointer fallback");
        let p = place(PxRect::at(100, 20), (300, 400), work);
        assert_eq!((p.y, p.upward), (20, false), "top taskbar opens downward");
        let p = place(PxRect::at(-50, 500), (300, 2000), work);
        assert_eq!((p.x, p.y), (0, 0), "oversized popups pin to the work area");
    }

    #[test]
    fn title_tooltip_appears_only_when_cut_off_and_stays_on_screen() {
        assert!(title_truncated(301.0, 300.0));
        assert!(!title_truncated(300.2, 300.0));
        assert!(!title_truncated(120.0, 300.0));

        // Short enough: one line at its own width; long: capped and wrapped.
        assert_eq!(tip_text_width(250.3), 251.0);
        assert_eq!(tip_text_width(900.0), TIP_MAX_W - 2.0 * TIP_PAD_X);
        assert_eq!(tip_size(251.0, 19.0, 19.0), (267.0, 31.0));
        assert_eq!(
            tip_size(384.0, 200.0, 19.0),
            (400.0, 57.0 + 2.0 * TIP_PAD_Y),
            "at most three lines"
        );

        let work = PxRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let line = PxRect {
            left: 1500,
            top: 600,
            right: 1800,
            bottom: 632,
        };
        assert_eq!(place_tip(line, (300, 40), 8, 4, work), (1492, 556), "above");
        let top_line = PxRect {
            top: 10,
            bottom: 42,
            ..line
        };
        assert_eq!(
            place_tip(top_line, (300, 40), 8, 4, work),
            (1492, 46),
            "below"
        );
        assert_eq!(
            place_tip(line, (600, 40), 8, 4, work).0,
            1320,
            "kept on screen"
        );
    }

    #[test]
    fn transitions_crossfade_and_settle() {
        let mut t = Transition::new(Some(0usize), 100);
        assert_eq!(t.weight(&Some(0), 0), 1.0);
        assert!(!t.active(0));
        assert!(!t.set(Some(0), 10), "same value starts no fade");

        assert!(t.set(Some(2), 1000));
        assert_eq!((t.current(), t.previous()), (Some(2), Some(0)));
        assert_eq!(t.weight(&Some(2), 1000), 0.0);
        assert_eq!(t.weight(&Some(0), 1000), 1.0);
        let (fade_in, fade_out) = (t.weight(&Some(2), 1050), t.weight(&Some(0), 1050));
        assert!((fade_in - 0.5).abs() < 0.01 && (fade_in + fade_out - 1.0).abs() < 0.001);
        assert!(t.active(1050));
        assert_eq!(t.weight(&Some(2), 1100), 1.0);
        assert_eq!(t.weight(&Some(0), 1100), 0.0);
        assert_eq!(t.weight(&Some(7), 1050), 0.0, "other values are hidden");
        assert!(!t.active(1100));
        assert_eq!(
            t.weight(&Some(2), 0),
            0.0,
            "a clock before the change is clamped"
        );
        assert_eq!(Transition::new(true, 0).weight(&true, 0), 1.0);
    }
}
