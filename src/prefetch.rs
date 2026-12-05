//! Fast station switching without Windows (`PURE_CORE`): which stations to keep
//! streaming in the background, and when to let them go.
//!
//! After a switch the planner wants the 2 stations behind and the 3 ahead of the new
//! one in the direction the user moved, plus the station just left. Opening the menu
//! adds 2 up and 2 down of the selected station (and the selected station itself when
//! stopped). The set is dropped 10 seconds after the last switch; while the menu is
//! open it is kept, and the 10 seconds start when the menu closes.
//!
//! Times are milliseconds on any monotonic clock the caller keeps.

use crate::m3u::Station;

pub const SWITCH_BEHIND: usize = 2;
pub const SWITCH_AHEAD: usize = 3;
pub const MENU_EACH_SIDE: usize = 2;
/// Unused prefetched streams are dropped this long after the last switch or menu close.
pub const EXPIRY_MS: u64 = 10_000;
/// A failed prefetch is retried once after this delay while it is still wanted.
pub const RETRY_DELAY_MS: u64 = 2_000;
/// Audio kept in each prefetched stream's buffer; playback starts from it.
pub const BUFFER_US: u64 = 5_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Down the list (Next).
    Forward,
    /// Up the list (Previous).
    Backward,
}

impl Direction {
    /// Direction of a click from `old` to `new` by list position: lower in the list is
    /// forward. Without an old station (or the same one) it is forward.
    pub fn of_click(old: Option<usize>, new: usize) -> Self {
        match old {
            Some(old) if new < old => Self::Backward,
            _ => Self::Forward,
        }
    }
}

/// The index `steps` away from `center`, wrapping around a list of `len`.
fn wrap(len: usize, center: usize, steps: usize, forward: bool) -> usize {
    let steps = steps % len;
    if forward {
        (center + steps) % len
    } else {
        (center + len - steps) % len
    }
}

fn push_unique(out: &mut Vec<usize>, index: usize, center: usize) {
    if index != center && !out.contains(&index) {
        out.push(index);
    }
}

/// Indices to prefetch after switching to `center`: `SWITCH_AHEAD` in `direction`, then
/// `SWITCH_BEHIND` the other way. Wraps around; never repeats or includes `center`.
pub fn switch_window(len: usize, center: usize, direction: Direction) -> Vec<usize> {
    let mut out = Vec::new();
    if center >= len {
        return out;
    }
    let forward = direction == Direction::Forward;
    for step in 1..=SWITCH_AHEAD {
        push_unique(&mut out, wrap(len, center, step, forward), center);
    }
    for step in 1..=SWITCH_BEHIND {
        push_unique(&mut out, wrap(len, center, step, !forward), center);
    }
    out
}

/// Indices to prefetch when the menu opens around `center`: `MENU_EACH_SIDE` down and
/// up, nearest first. Wraps around; never repeats or includes `center`.
pub fn menu_window(len: usize, center: usize) -> Vec<usize> {
    let mut out = Vec::new();
    if center >= len {
        return out;
    }
    for step in 1..=MENU_EACH_SIDE {
        push_unique(&mut out, wrap(len, center, step, true), center);
        push_unique(&mut out, wrap(len, center, step, false), center);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expiry {
    /// Nothing wanted.
    Idle,
    /// The menu is open: kept until it closes.
    MenuOpen,
    /// Dropped at this time.
    At(u64),
}

/// What to keep prefetched (`SINGLE_OWNER`: the tray runtime owns it and sends the
/// URL list to the audio worker after every change).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefetchPlan {
    urls: Vec<String>,
    menu_open: bool,
    expiry: Expiry,
}

impl Default for PrefetchPlan {
    fn default() -> Self {
        Self::new()
    }
}

impl PrefetchPlan {
    pub fn new() -> Self {
        Self {
            urls: Vec::new(),
            menu_open: false,
            expiry: Expiry::Idle,
        }
    }

    /// Stations to keep streaming in the background, best guesses first.
    pub fn urls(&self) -> &[String] {
        &self.urls
    }

    /// When the set is dropped, if a time is set (not while the menu is open).
    pub fn deadline(&self) -> Option<u64> {
        match self.expiry {
            Expiry::At(at) => Some(at),
            Expiry::Idle | Expiry::MenuOpen => None,
        }
    }

    fn arm(&mut self, now: u64) {
        self.expiry = if self.urls.is_empty() {
            Expiry::Idle
        } else if self.menu_open {
            Expiry::MenuOpen
        } else {
            Expiry::At(now + EXPIRY_MS)
        };
    }

    /// The user switched to `stations[center]` moving in `direction`, leaving `left`
    /// (the station that was streaming, if any). Replaces the set and restarts the clock.
    pub fn on_switch(
        &mut self,
        stations: &[Station],
        center: usize,
        direction: Direction,
        left: Option<&str>,
        now: u64,
    ) {
        let Some(current) = stations.get(center) else {
            return;
        };
        self.urls = switch_window(stations.len(), center, direction)
            .into_iter()
            .map(|i| stations[i].url.clone())
            .collect();
        if let Some(left) = left
            && left != current.url
            && !self.urls.iter().any(|u| u == left)
        {
            self.urls.push(left.to_string());
        }
        self.urls.retain(|u| *u != current.url);
        self.arm(now);
    }

    /// The menu opened with `stations[center]` selected. Adds its neighbors (and, when
    /// nothing is streaming, the selected station itself) and holds the set open.
    pub fn on_menu_open(&mut self, stations: &[Station], center: Option<usize>, streaming: bool) {
        self.menu_open = true;
        if let Some(center) = center.filter(|c| *c < stations.len()) {
            let current = &stations[center].url;
            let mut add: Vec<&String> = Vec::new();
            if !streaming {
                add.push(current);
            }
            add.extend(
                menu_window(stations.len(), center)
                    .into_iter()
                    .map(|i| &stations[i].url),
            );
            for url in add {
                if !self.urls.contains(url) {
                    self.urls.push(url.clone());
                }
            }
            if streaming {
                self.urls.retain(|u| u != current);
            }
        }
        self.arm(0);
    }

    /// The menu closed: the clock starts.
    pub fn on_menu_close(&mut self, now: u64) {
        self.menu_open = false;
        self.arm(now);
    }

    /// The clock reached `now`. Returns whether the set was dropped.
    pub fn on_tick(&mut self, now: u64) -> bool {
        match self.expiry {
            Expiry::At(at) if now >= at => {
                self.clear();
                true
            }
            _ => false,
        }
    }

    /// Drops everything (setting turned off, sleep, station list reloaded).
    pub fn clear(&mut self) {
        self.urls.clear();
        self.expiry = Expiry::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stations(n: usize) -> Vec<Station> {
        (0..n)
            .map(|i| Station {
                name: format!("S{i}"),
                url: format!("u{i}"),
            })
            .collect()
    }

    fn urls(plan: &PrefetchPlan) -> Vec<&str> {
        plan.urls().iter().map(String::as_str).collect()
    }

    #[test]
    fn click_direction_follows_list_position() {
        assert_eq!(Direction::of_click(Some(2), 5), Direction::Forward);
        assert_eq!(Direction::of_click(Some(5), 2), Direction::Backward);
        assert_eq!(Direction::of_click(Some(3), 3), Direction::Forward);
        assert_eq!(Direction::of_click(None, 0), Direction::Forward);
    }

    #[test]
    fn switch_window_takes_three_ahead_two_behind_and_wraps() {
        assert_eq!(
            switch_window(10, 4, Direction::Forward),
            vec![5, 6, 7, 3, 2]
        );
        assert_eq!(
            switch_window(10, 4, Direction::Backward),
            vec![3, 2, 1, 5, 6]
        );
        assert_eq!(
            switch_window(10, 9, Direction::Forward),
            vec![0, 1, 2, 8, 7]
        );
        assert_eq!(
            switch_window(10, 0, Direction::Backward),
            vec![9, 8, 7, 1, 2]
        );
    }

    #[test]
    fn small_lists_never_repeat_or_include_the_center() {
        assert_eq!(switch_window(1, 0, Direction::Forward), Vec::<usize>::new());
        assert_eq!(switch_window(2, 0, Direction::Forward), vec![1]);
        assert_eq!(switch_window(4, 1, Direction::Forward), vec![2, 3, 0]);
        assert_eq!(menu_window(3, 0), vec![1, 2]);
        assert!(switch_window(0, 0, Direction::Forward).is_empty());
        assert!(menu_window(5, 7).is_empty());
    }

    #[test]
    fn menu_window_takes_two_each_side_nearest_first() {
        assert_eq!(menu_window(10, 5), vec![6, 4, 7, 3]);
        assert_eq!(menu_window(10, 0), vec![1, 9, 2, 8]);
    }

    #[test]
    fn switch_keeps_the_station_just_left_even_after_a_far_jump() {
        let list = stations(20);
        let mut plan = PrefetchPlan::new();
        plan.on_switch(&list, 15, Direction::Forward, Some("u2"), 1_000);
        assert_eq!(urls(&plan), vec!["u16", "u17", "u18", "u14", "u13", "u2"]);

        // A neighbor that was left is not listed twice; the new station never is.
        plan.on_switch(&list, 16, Direction::Forward, Some("u15"), 1_000);
        assert_eq!(urls(&plan), vec!["u17", "u18", "u19", "u15", "u14"]);
        plan.on_switch(&list, 16, Direction::Forward, Some("u16"), 1_000);
        assert!(!plan.urls().contains(&"u16".to_string()));

        // An index past the list changes nothing.
        let before = plan.clone();
        plan.on_switch(&list, 99, Direction::Forward, None, 1_000);
        assert_eq!(plan, before);
    }

    #[test]
    fn expires_ten_seconds_after_the_last_switch() {
        let list = stations(10);
        let mut plan = PrefetchPlan::new();
        assert_eq!(plan.deadline(), None);
        assert!(!plan.on_tick(u64::MAX));

        plan.on_switch(&list, 3, Direction::Forward, None, 1_000);
        assert_eq!(plan.deadline(), Some(1_000 + EXPIRY_MS));
        assert!(!plan.on_tick(1_000 + EXPIRY_MS - 1));

        // Another switch restarts the clock.
        plan.on_switch(&list, 4, Direction::Forward, Some("u3"), 5_000);
        assert!(!plan.on_tick(1_000 + EXPIRY_MS));
        assert!(plan.on_tick(5_000 + EXPIRY_MS));
        assert!(plan.urls().is_empty());
        assert_eq!(plan.deadline(), None);
    }

    #[test]
    fn open_menu_holds_the_set_and_the_clock_starts_on_close() {
        let list = stations(10);
        let mut plan = PrefetchPlan::new();
        plan.on_switch(&list, 3, Direction::Forward, None, 0);
        plan.on_menu_open(&list, Some(3), true);
        assert_eq!(plan.deadline(), None, "held while the menu is open");
        assert!(!plan.on_tick(u64::MAX));

        // Switching with the menu open keeps holding.
        plan.on_switch(&list, 4, Direction::Forward, Some("u3"), 50_000);
        assert_eq!(plan.deadline(), None);

        plan.on_menu_close(60_000);
        assert_eq!(plan.deadline(), Some(60_000 + EXPIRY_MS));
        assert!(plan.on_tick(60_000 + EXPIRY_MS));
    }

    #[test]
    fn menu_open_adds_neighbors_and_the_selected_station_when_stopped() {
        let list = stations(10);
        let mut stopped = PrefetchPlan::new();
        stopped.on_menu_open(&list, Some(5), false);
        assert_eq!(urls(&stopped), vec!["u5", "u6", "u4", "u7", "u3"]);

        let mut playing = PrefetchPlan::new();
        playing.on_switch(&list, 5, Direction::Backward, Some("u6"), 0);
        playing.on_menu_open(&list, Some(5), true);
        assert_eq!(
            urls(&playing),
            vec!["u4", "u3", "u2", "u6", "u7"],
            "the switch set already covers the menu window"
        );

        // Nothing selected, or an empty list: just held open, nothing to drop later.
        let mut none = PrefetchPlan::new();
        none.on_menu_open(&list, None, false);
        assert!(none.urls().is_empty());
        none.on_menu_close(0);
        assert_eq!(none.deadline(), None);
    }

    #[test]
    fn clear_drops_everything() {
        let list = stations(10);
        let mut plan = PrefetchPlan::default();
        plan.on_switch(&list, 3, Direction::Forward, None, 0);
        plan.clear();
        assert!(plan.urls().is_empty());
        assert_eq!(plan.deadline(), None);
    }
}
