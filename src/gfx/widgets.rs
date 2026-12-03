//! Stateless Windows 11 style widgets drawn from `Theme` and a `Visual` state.

use super::render::{Align, Painter, TextStyle};
use super::theme::Theme;
use crate::settings_model::Rect;

pub const RADIUS_CONTROL: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visual {
    Normal,
    Hover,
    Pressed,
    Disabled,
}

pub fn section_title(p: &Painter, th: &Theme, r: Rect, text: &str) {
    p.text(r, text, TextStyle::BodyStrong, th.text, Align::Start);
}

pub fn page_title(p: &Painter, th: &Theme, r: Rect, text: &str) {
    p.text(r, text, TextStyle::Title, th.text, Align::Start);
}

/// Standard button: light fill with a hairline border, label centred.
pub fn button(p: &Painter, th: &Theme, r: Rect, label: &str, visual: Visual) {
    let (fill, text) = match visual {
        Visual::Normal => (th.control, th.text),
        Visual::Hover => (th.control_hover, th.text),
        Visual::Pressed => (th.control_pressed, th.text_secondary),
        Visual::Disabled => (th.control_disabled, th.text_disabled),
    };
    p.fill_round(r, RADIUS_CONTROL, fill);
    if visual != Visual::Disabled {
        p.stroke_round(r, RADIUS_CONTROL, th.control_border, 1.0);
    }
    let label_rect = Rect::new(r.x + 8.0, r.y, (r.w - 16.0).max(0.0), r.h);
    p.text(label_rect, label, TextStyle::Body, text, Align::Center);
}

/// Toggle switch (40 x 20 track) with its label to the right; accent fill when on.
pub fn toggle(p: &Painter, th: &Theme, r: Rect, label: &str, on: bool, visual: Visual) {
    let track = Rect::new(r.x, r.y + (r.h - 20.0) / 2.0, 40.0, 20.0);
    let enabled = visual != Visual::Disabled;
    let hot = matches!(visual, Visual::Hover | Visual::Pressed);
    match (on, enabled) {
        (true, true) => {
            let fill = if hot { th.accent_hover } else { th.accent };
            p.fill_round(track, 10.0, fill);
        }
        (true, false) => {
            p.fill_round(track, 10.0, th.control_disabled);
            p.stroke_round(track, 10.0, th.text_disabled, 1.0);
        }
        (false, _) => {
            let fill = if hot { th.control_hover } else { th.control };
            p.fill_round(track, 10.0, fill);
            let border = if enabled {
                th.text_secondary
            } else {
                th.text_disabled
            };
            p.stroke_round(track, 10.0, border, 1.0);
        }
    }
    let knob = match (on, enabled) {
        (_, false) => th.text_disabled,
        (true, true) => th.accent_text,
        (false, true) => th.text_secondary,
    };
    let radius = match visual {
        Visual::Hover => 6.0,
        Visual::Pressed => 6.5,
        _ => 5.0,
    };
    let x = if on {
        track.right() - 10.0
    } else {
        track.x + 10.0
    };
    p.fill_circle((x, track.y + 10.0), radius, knob);
    let label_rect = Rect::new(track.right() + 12.0, r.y, (r.w - 52.0).max(0.0), r.h);
    let text = if enabled { th.text } else { th.text_disabled };
    p.text(label_rect, label, TextStyle::Body, text, Align::Start);
}

/// The outline of a row of joined segments; draw it before the segments.
pub fn segment_group(p: &Painter, th: &Theme, r: Rect) {
    p.fill_round(r, RADIUS_CONTROL, th.control);
    p.stroke_round(r, RADIUS_CONTROL, th.control_border, 1.0);
}

/// One option of a segmented choice: the selected one is filled with the accent.
pub fn segment(p: &Painter, th: &Theme, r: Rect, label: &str, selected: bool, visual: Visual) {
    let inner = r.inset(3.0);
    let text = match (selected, visual) {
        (true, Visual::Hover) => {
            p.fill_round(inner, RADIUS_CONTROL - 1.0, th.accent_hover);
            th.accent_text
        }
        (true, _) => {
            p.fill_round(inner, RADIUS_CONTROL - 1.0, th.accent);
            th.accent_text
        }
        (false, Visual::Hover) => {
            p.fill_round(inner, RADIUS_CONTROL - 1.0, th.control_hover);
            th.text
        }
        (false, Visual::Pressed) => {
            p.fill_round(inner, RADIUS_CONTROL - 1.0, th.control_pressed);
            th.text_secondary
        }
        (false, _) => th.text,
    };
    p.text(r, label, TextStyle::Body, text, Align::Center);
}
