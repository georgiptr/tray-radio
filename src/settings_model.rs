//! Settings window content and geometry, independent of Windows and Direct2D.
//! Coordinates are device-independent pixels; the window scales them by its DPI.

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn inset(&self, by: f32) -> Self {
        Self::new(
            self.x + by,
            self.y + by,
            (self.w - 2.0 * by).max(0.0),
            (self.h - 2.0 * by).max(0.0),
        )
    }
}

/// The colour theme of the Settings window and the tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeChoice {
    /// Follow the Windows app theme.
    #[default]
    Auto,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Light, Self::Dark];

    /// The name stored in `state.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == name)
    }

    /// Whether to draw dark, given whether Windows apps use the dark theme.
    pub fn is_dark(self, windows_dark: bool) -> bool {
        match self {
            Self::Auto => windows_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsControl {
    OpenStations,
    ReloadStations,
    CloseMenuOnStation,
    FastSwitching,
    Theme(ThemeChoice),
    StartWithWindows,
    OpenLog,
}

impl SettingsControl {
    pub const ALL: [Self; 9] = [
        Self::OpenStations,
        Self::ReloadStations,
        Self::CloseMenuOnStation,
        Self::FastSwitching,
        Self::Theme(ThemeChoice::Auto),
        Self::Theme(ThemeChoice::Light),
        Self::Theme(ThemeChoice::Dark),
        Self::StartWithWindows,
        Self::OpenLog,
    ];

    /// Stable number carried in a window message.
    pub fn code(self) -> usize {
        Self::ALL.iter().position(|c| *c == self).unwrap_or(0) + 1
    }

    pub fn from_code(code: usize) -> Option<Self> {
        code.checked_sub(1).and_then(|i| Self::ALL.get(i).copied())
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenStations => "Open stations.m3u",
            Self::ReloadStations => "Reload stations",
            Self::CloseMenuOnStation => "Close menu after choosing a station",
            Self::FastSwitching => "Fast station switching",
            Self::Theme(ThemeChoice::Auto) => "Auto",
            Self::Theme(ThemeChoice::Light) => "Light",
            Self::Theme(ThemeChoice::Dark) => "Dark",
            Self::StartWithWindows => "Start with Windows",
            Self::OpenLog => "Open log",
        }
    }

    pub fn kind(self) -> ControlKind {
        match self {
            Self::CloseMenuOnStation | Self::FastSwitching | Self::StartWithWindows => {
                ControlKind::Toggle
            }
            Self::Theme(_) => ControlKind::Segment,
            _ => ControlKind::Button,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind {
    Button,
    Toggle,
    /// One option of a joined row of choices.
    Segment,
}

/// What the settings window shows; the tray runtime owns the real values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsView {
    /// `None` when startup registration is unavailable (development and smoke runs).
    pub start_with_windows: Option<bool>,
    pub close_menu_on_station: bool,
    pub fast_switching: bool,
    pub theme: ThemeChoice,
}

impl SettingsView {
    pub fn enabled(&self, control: SettingsControl) -> bool {
        control != SettingsControl::StartWithWindows || self.start_with_windows.is_some()
    }

    /// Toggle or segment state; buttons have none.
    pub fn is_on(&self, control: SettingsControl) -> Option<bool> {
        match control {
            SettingsControl::Theme(choice) => Some(self.theme == choice),
            SettingsControl::CloseMenuOnStation => Some(self.close_menu_on_station),
            SettingsControl::FastSwitching => Some(self.fast_switching),
            SettingsControl::StartWithWindows => Some(self.start_with_windows.unwrap_or(false)),
            _ => None,
        }
    }
}

pub const WIDTH: f32 = 460.0;
const MARGIN: f32 = 24.0;
const TITLE_H: f32 = 36.0;
const SECTION_H: f32 = 20.0;
const SECTION_GAP: f32 = 24.0;
const AFTER_SECTION: f32 = 8.0;
const CONTROL_H: f32 = 32.0;
const ROW_GAP: f32 = 8.0;
const BUTTON_GAP: f32 = 8.0;
const SEGMENT_MIN_W: f32 = 88.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub width: f32,
    pub height: f32,
    pub title: Rect,
    pub sections: Vec<(Rect, &'static str)>,
    pub controls: Vec<(SettingsControl, Rect)>,
    /// The outline around the joined theme segments.
    pub segment_group: Rect,
}

/// Lays out the fixed page. `text_width` measures a label in DIPs at body size,
/// so buttons fit their text in any font.
pub fn layout(text_width: impl Fn(&str) -> f32) -> Layout {
    let content_w = WIDTH - 2.0 * MARGIN;
    let button = |label: &str| (text_width(label) + 32.0).clamp(96.0, content_w);
    let mut sections = Vec::new();
    let mut controls = Vec::new();
    let title = Rect::new(MARGIN, 20.0, content_w, TITLE_H);
    let mut y = title.bottom() + 12.0;

    let segments = [
        SettingsControl::Theme(ThemeChoice::Auto),
        SettingsControl::Theme(ThemeChoice::Light),
        SettingsControl::Theme(ThemeChoice::Dark),
    ];
    let segment_w = segments
        .iter()
        .map(|c| text_width(c.label()) + 32.0)
        .fold(SEGMENT_MIN_W, f32::max)
        .min(content_w / 3.0);
    let mut segment_group = Rect::default();
    let groups: [(&'static str, &[SettingsControl]); 6] = [
        (
            "Stations",
            &[
                SettingsControl::OpenStations,
                SettingsControl::ReloadStations,
            ],
        ),
        ("Tray menu", &[SettingsControl::CloseMenuOnStation]),
        ("Playback", &[SettingsControl::FastSwitching]),
        ("Appearance", &segments),
        ("Startup", &[SettingsControl::StartWithWindows]),
        ("Troubleshooting", &[SettingsControl::OpenLog]),
    ];
    for (index, (name, items)) in groups.into_iter().enumerate() {
        if index > 0 {
            y += SECTION_GAP;
        }
        sections.push((Rect::new(MARGIN, y, content_w, SECTION_H), name));
        y += SECTION_H + AFTER_SECTION;
        let mut x = MARGIN;
        let mut row_started = false;
        for control in items.iter().copied() {
            match control.kind() {
                // Each group holds one kind of control, so no button row is open here.
                ControlKind::Segment => {
                    let rect = Rect::new(x, y, segment_w, CONTROL_H);
                    segment_group = if row_started {
                        Rect::new(
                            segment_group.x,
                            y,
                            rect.right() - segment_group.x,
                            CONTROL_H,
                        )
                    } else {
                        rect
                    };
                    controls.push((control, rect));
                    x += segment_w;
                    row_started = true;
                }
                ControlKind::Toggle => {
                    controls.push((control, Rect::new(MARGIN, y, content_w, CONTROL_H)));
                    y += CONTROL_H + ROW_GAP;
                }
                ControlKind::Button => {
                    let w = button(control.label());
                    if row_started && x + w > MARGIN + content_w {
                        y += CONTROL_H + ROW_GAP;
                        x = MARGIN;
                    }
                    controls.push((control, Rect::new(x, y, w, CONTROL_H)));
                    x += w + BUTTON_GAP;
                    row_started = true;
                }
            }
        }
        if row_started {
            y += CONTROL_H + ROW_GAP;
        }
        y -= ROW_GAP;
    }
    Layout {
        width: WIDTH,
        height: y + MARGIN,
        title,
        sections,
        controls,
        segment_group,
    }
}

impl Layout {
    #[cfg(test)]
    pub fn rect(&self, control: SettingsControl) -> Option<Rect> {
        self.controls
            .iter()
            .find(|(c, _)| *c == control)
            .map(|(_, r)| *r)
    }

    /// The control under a point. A toggle reacts across its whole row, like Windows.
    pub fn hit(&self, x: f32, y: f32) -> Option<SettingsControl> {
        self.controls
            .iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(c, _)| *c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_width(text: &str) -> f32 {
        text.chars().count() as f32 * 7.5
    }

    #[test]
    fn control_codes_round_trip_and_reject_unknown() {
        for control in SettingsControl::ALL {
            assert_eq!(SettingsControl::from_code(control.code()), Some(control));
            assert!(!control.label().is_empty());
        }
        assert_eq!(SettingsControl::from_code(0), None);
        assert_eq!(SettingsControl::from_code(99), None);
    }

    #[test]
    fn view_reports_toggle_state_and_disables_unavailable_startup() {
        let view = SettingsView {
            start_with_windows: None,
            close_menu_on_station: false,
            fast_switching: true,
            theme: ThemeChoice::Dark,
        };
        assert!(!view.enabled(SettingsControl::StartWithWindows));
        assert!(view.enabled(SettingsControl::OpenLog));
        assert_eq!(view.is_on(SettingsControl::StartWithWindows), Some(false));
        assert_eq!(view.is_on(SettingsControl::CloseMenuOnStation), Some(false));
        assert_eq!(view.is_on(SettingsControl::FastSwitching), Some(true));
        assert_eq!(view.is_on(SettingsControl::OpenStations), None);
        assert_eq!(
            view.is_on(SettingsControl::Theme(ThemeChoice::Dark)),
            Some(true)
        );
        assert_eq!(
            view.is_on(SettingsControl::Theme(ThemeChoice::Auto)),
            Some(false)
        );

        let enabled = SettingsView {
            start_with_windows: Some(true),
            close_menu_on_station: true,
            fast_switching: false,
            theme: ThemeChoice::Auto,
        };
        assert!(enabled.enabled(SettingsControl::StartWithWindows));
        assert_eq!(enabled.is_on(SettingsControl::StartWithWindows), Some(true));
    }

    #[test]
    fn every_control_is_laid_out_once_inside_the_page_without_overlap() {
        let page = layout(approx_width);
        assert_eq!(page.controls.len(), SettingsControl::ALL.len());
        assert_eq!(page.sections.len(), 6);
        let bounds = Rect::new(0.0, 0.0, page.width, page.height);
        let inside = |r: &Rect| {
            r.x >= bounds.x
                && r.y >= page.title.bottom()
                && r.right() <= bounds.right() - 23.0
                && r.bottom() <= bounds.bottom() - 23.0
        };
        let mut rects: Vec<Rect> = page.controls.iter().map(|(_, r)| *r).collect();
        rects.extend(page.sections.iter().map(|(r, _)| *r));
        for (i, a) in rects.iter().enumerate() {
            assert!(inside(a), "{a:?} outside page");
            for b in &rects[i + 1..] {
                let overlap =
                    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom();
                assert!(!overlap, "{a:?} overlaps {b:?}");
            }
        }
        for control in SettingsControl::ALL {
            let r = page.rect(control).unwrap();
            assert_eq!(page.hit(r.x + 1.0, r.y + 1.0), Some(control));
        }
        assert_eq!(page.hit(1.0, 1.0), None);
    }

    #[test]
    fn buttons_fit_text_and_wrap_when_too_wide() {
        let page = layout(approx_width);
        let open = page.rect(SettingsControl::OpenStations).unwrap();
        let reload = page.rect(SettingsControl::ReloadStations).unwrap();
        assert_eq!(open.y, reload.y, "short buttons share a row");
        assert!(open.w >= approx_width("Open stations.m3u") + 32.0);
        assert!(page.rect(SettingsControl::OpenLog).unwrap().w >= 96.0);

        let wide = layout(|_| 300.0);
        let open = wide.rect(SettingsControl::OpenStations).unwrap();
        let reload = wide.rect(SettingsControl::ReloadStations).unwrap();
        assert!(reload.y > open.y, "a button that does not fit wraps");
        assert!(open.right() <= WIDTH - 24.0);
        assert!(wide.height > layout(approx_width).height);
    }

    #[test]
    fn theme_segments_are_joined_equal_and_outlined() {
        let page = layout(approx_width);
        let rects: Vec<Rect> = ThemeChoice::ALL
            .iter()
            .map(|t| page.rect(SettingsControl::Theme(*t)).unwrap())
            .collect();
        assert!(
            rects
                .windows(2)
                .all(|w| w[0].right() == w[1].x && w[0].y == w[1].y)
        );
        assert!(
            rects
                .iter()
                .all(|r| r.w == rects[0].w && r.w >= SEGMENT_MIN_W)
        );
        let group = page.segment_group;
        assert_eq!((group.x, group.right()), (rects[0].x, rects[2].right()));
        assert_eq!((group.y, group.h), (rects[0].y, rects[0].h));
        let wide = layout(|_| 200.0);
        let capped = wide
            .rect(SettingsControl::Theme(ThemeChoice::Dark))
            .unwrap();
        assert_eq!(
            capped.w,
            (WIDTH - 48.0) / 3.0,
            "three segments fit the page"
        );
        assert!(capped.right() <= WIDTH - 24.0 + 0.01);
    }

    #[test]
    fn theme_choice_names_and_darkness() {
        for theme in ThemeChoice::ALL {
            assert_eq!(ThemeChoice::parse(theme.as_str()), Some(theme));
        }
        assert_eq!(ThemeChoice::parse("Dark"), None);
        assert_eq!(ThemeChoice::default(), ThemeChoice::Auto);
        assert!(ThemeChoice::Auto.is_dark(true) && !ThemeChoice::Auto.is_dark(false));
        assert!(!ThemeChoice::Light.is_dark(true) && ThemeChoice::Dark.is_dark(false));
    }

    #[test]
    fn toggle_rows_span_the_content_width() {
        let page = layout(approx_width);
        let toggle = page.rect(SettingsControl::CloseMenuOnStation).unwrap();
        assert_eq!(toggle.w, WIDTH - 48.0);
        assert!(page.hit(toggle.right() - 1.0, toggle.y + 4.0).is_some());
        let inner = toggle.inset(4.0);
        assert_eq!(inner.w, toggle.w - 8.0);
        assert_eq!(Rect::new(0.0, 0.0, 2.0, 2.0).inset(4.0).w, 0.0);
    }
}
