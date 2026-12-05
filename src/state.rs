use crate::m3u::Station;
use crate::version::display_title;

pub const RECONNECT_BACKOFF_SECS: &[u64] = &[2, 5, 10, 20, 30];
pub const MAX_TOOLTIP_CHARS: usize = 127;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserIntent {
    Stopped,
    Playing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Connecting {
        station: Station,
        attempt: u32,
    },
    Playing {
        station: Station,
        now_playing: Option<String>,
    },
    Reconnecting {
        station: Station,
        attempt: u32,
        delay_secs: u64,
        last_error: String,
    },
    Error {
        station: Station,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateAction {
    StartStream { station: Station, generation: u64 },
    StopStream,
    ScheduleReconnect { delay_secs: u64, generation: u64 },
    CancelReconnect,
    PersistSelectedUrl(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioController {
    stations: Vec<Station>,
    selected_url: Option<String>,
    intent: UserIntent,
    state: PlaybackState,
    generation: u64,
}

impl RadioController {
    pub fn new(stations: Vec<Station>, saved_url: Option<String>) -> Self {
        let selected_url = saved_url
            .filter(|u| stations.iter().any(|s| s.url == *u))
            .or_else(|| stations.first().map(|s| s.url.clone()));
        Self {
            stations,
            selected_url,
            intent: UserIntent::Stopped,
            state: PlaybackState::Stopped,
            generation: 0,
        }
    }

    pub fn stations(&self) -> &[Station] {
        &self.stations
    }

    pub fn selected_url(&self) -> Option<&str> {
        self.selected_url.as_deref()
    }

    pub fn is_active(&self) -> bool {
        self.intent == UserIntent::Playing
    }

    pub fn active_station(&self) -> Option<&Station> {
        match &self.state {
            PlaybackState::Stopped => None,
            PlaybackState::Connecting { station, .. }
            | PlaybackState::Playing { station, .. }
            | PlaybackState::Reconnecting { station, .. }
            | PlaybackState::Error { station, .. } => Some(station),
        }
    }

    /// The station at `url` is playing or connecting by the user's choice.
    fn is_live(&self, url: &str) -> bool {
        self.intent == UserIntent::Playing
            && matches!(
                &self.state,
                PlaybackState::Connecting { station, .. } | PlaybackState::Playing { station, .. }
                    if station.url == url
            )
    }

    pub fn now_playing(&self) -> Option<&str> {
        match &self.state {
            PlaybackState::Playing { now_playing, .. } => now_playing.as_deref(),
            _ => None,
        }
    }

    /// Plays the currently selected station (or the first station if none is selected).
    pub fn play_selected(&mut self) -> Vec<StateAction> {
        let Some(index) = self
            .selected_url
            .as_deref()
            .and_then(|u| self.stations.iter().position(|s| s.url == u))
            .or(if self.stations.is_empty() {
                None
            } else {
                Some(0)
            })
        else {
            return Vec::new();
        };
        self.play_index(index)
    }

    /// Selects and starts playing the station at `index`. Choosing the station that is
    /// already playing or connecting does nothing; while it waits to reconnect or after
    /// an error, choosing it again retries at once.
    pub fn play_index(&mut self, index: usize) -> Vec<StateAction> {
        let Some(station) = self.stations.get(index).cloned() else {
            return Vec::new();
        };
        if self.is_live(&station.url) {
            return Vec::new();
        }
        self.generation += 1;
        let gen_id = self.generation;
        self.selected_url = Some(station.url.clone());
        self.intent = UserIntent::Playing;
        self.state = PlaybackState::Connecting {
            station: station.clone(),
            attempt: 1,
        };
        vec![
            StateAction::CancelReconnect,
            StateAction::PersistSelectedUrl(self.selected_url.clone()),
            StateAction::StartStream {
                station,
                generation: gen_id,
            },
        ]
    }

    /// Plays the station after the selected one, wrapping from the last to the first.
    pub fn play_next(&mut self) -> Vec<StateAction> {
        self.play_adjacent(true)
    }

    /// Plays the station before the selected one, wrapping from the first to the last.
    pub fn play_previous(&mut self) -> Vec<StateAction> {
        self.play_adjacent(false)
    }

    fn play_adjacent(&mut self, forward: bool) -> Vec<StateAction> {
        let len = self.stations.len();
        if len == 0 {
            return Vec::new();
        }
        let current = self
            .selected_url
            .as_deref()
            .and_then(|u| self.stations.iter().position(|s| s.url == u));
        let index = match (current, forward) {
            (Some(i), true) => (i + 1) % len,
            (Some(i), false) => (i + len - 1) % len,
            (None, true) => 0,
            (None, false) => len - 1,
        };
        self.play_index(index)
    }

    /// Stops playback and cancels any pending reconnect.
    pub fn stop(&mut self) -> Vec<StateAction> {
        self.generation += 1;
        self.intent = UserIntent::Stopped;
        self.state = PlaybackState::Stopped;
        vec![StateAction::CancelReconnect, StateAction::StopStream]
    }

    /// Toggles between Play and Stop.
    pub fn toggle_play_stop(&mut self) -> Vec<StateAction> {
        if self.is_active() {
            self.stop()
        } else {
            self.play_selected()
        }
    }

    /// Called when the audio backend confirms playback is active for `generation`.
    pub fn on_stream_playing(&mut self, generation: u64) -> bool {
        if generation != self.generation || self.intent != UserIntent::Playing {
            return false;
        }
        let station = match &self.state {
            PlaybackState::Connecting { station, .. }
            | PlaybackState::Reconnecting { station, .. }
            | PlaybackState::Playing { station, .. } => station.clone(),
            PlaybackState::Stopped | PlaybackState::Error { .. } => return false,
        };
        let existing_title = self.now_playing().map(ToOwned::to_owned);
        self.state = PlaybackState::Playing {
            station,
            now_playing: existing_title,
        };
        true
    }

    /// Called when the ICY worker reports a song title for `generation`.
    pub fn on_icy_title(&mut self, generation: u64, title: Option<String>) -> bool {
        if generation != self.generation {
            return false;
        }
        if let PlaybackState::Playing { now_playing, .. } = &mut self.state {
            let cleaned = title
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty());
            if *now_playing != cleaned {
                *now_playing = cleaned;
                return true;
            }
        }
        false
    }

    /// Called when the active stream drops or fails for `generation`.
    pub fn on_stream_error(&mut self, generation: u64, reason: String) -> Vec<StateAction> {
        if generation != self.generation || self.intent != UserIntent::Playing {
            return Vec::new();
        }
        let (station, current_attempt) = match &self.state {
            PlaybackState::Connecting { station, attempt } => (station.clone(), *attempt),
            PlaybackState::Playing { station, .. } => (station.clone(), 0),
            PlaybackState::Reconnecting {
                station, attempt, ..
            } => (station.clone(), *attempt),
            PlaybackState::Stopped | PlaybackState::Error { .. } => return Vec::new(),
        };

        let next_idx = current_attempt as usize;
        if let Some(&delay_secs) = RECONNECT_BACKOFF_SECS.get(next_idx) {
            let next_attempt = current_attempt + 1;
            self.state = PlaybackState::Reconnecting {
                station,
                attempt: next_attempt,
                delay_secs,
                last_error: reason,
            };
            vec![
                StateAction::StopStream,
                StateAction::ScheduleReconnect {
                    delay_secs,
                    generation: self.generation,
                },
            ]
        } else {
            self.intent = UserIntent::Stopped;
            self.state = PlaybackState::Error { station, reason };
            vec![StateAction::CancelReconnect, StateAction::StopStream]
        }
    }

    /// Called when the reconnect timer fires for `generation`.
    pub fn on_reconnect_timer(&mut self, generation: u64) -> Vec<StateAction> {
        if generation != self.generation || self.intent != UserIntent::Playing {
            return Vec::new();
        }
        let PlaybackState::Reconnecting {
            station, attempt, ..
        } = &self.state
        else {
            return Vec::new();
        };
        let station = station.clone();
        let attempt = *attempt;
        self.state = PlaybackState::Connecting {
            station: station.clone(),
            attempt,
        };
        vec![StateAction::StartStream {
            station,
            generation: self.generation,
        }]
    }

    /// Called after Windows resumes from sleep. Reconnects cleanly if user intent is Playing.
    pub fn on_system_resume(&mut self) -> Vec<StateAction> {
        if self.intent != UserIntent::Playing {
            return Vec::new();
        }
        let Some(station) = self.active_station().cloned() else {
            return Vec::new();
        };
        self.generation += 1;
        let gen_id = self.generation;
        let delay_secs = RECONNECT_BACKOFF_SECS[0];
        self.state = PlaybackState::Reconnecting {
            station,
            attempt: 1,
            delay_secs,
            last_error: "resuming after sleep".to_string(),
        };
        vec![
            StateAction::StopStream,
            StateAction::CancelReconnect,
            StateAction::ScheduleReconnect {
                delay_secs,
                generation: gen_id,
            },
        ]
    }

    /// Reloads the station list from disk without interrupting an active station if its URL
    /// is still present (updating its display name if renamed). Stops cleanly if removed.
    pub fn reload_stations(&mut self, new_stations: Vec<Station>) -> Vec<StateAction> {
        self.stations = new_stations;
        let mut actions = Vec::new();

        if let Some(sel) = &self.selected_url {
            if !self.stations.iter().any(|s| s.url == *sel) {
                self.selected_url = self.stations.first().map(|s| s.url.clone());
                actions.push(StateAction::PersistSelectedUrl(self.selected_url.clone()));
            }
        } else if let Some(first) = self.stations.first() {
            self.selected_url = Some(first.url.clone());
        }

        if let Some(active_url) = self.active_station().map(|s| s.url.clone()) {
            if let Some(updated) = self.stations.iter().find(|s| s.url == active_url).cloned() {
                match &mut self.state {
                    PlaybackState::Connecting { station, .. }
                    | PlaybackState::Playing { station, .. }
                    | PlaybackState::Reconnecting { station, .. }
                    | PlaybackState::Error { station, .. } => {
                        station.name = updated.name;
                    }
                    PlaybackState::Stopped => {}
                }
            } else {
                actions.extend(self.stop());
            }
        }

        actions
    }

    pub fn status_text(&self, dev_mode: bool) -> String {
        let prefix = display_title(dev_mode);
        match &self.state {
            PlaybackState::Stopped => format!("{prefix} — Stopped"),
            PlaybackState::Connecting { station, attempt } => {
                if *attempt <= 1 {
                    format!("{prefix} — Connecting: {}", station.name)
                } else {
                    format!("{prefix} — Reconnecting ({attempt}): {}", station.name)
                }
            }
            PlaybackState::Playing { station, .. } => {
                format!("{prefix} — Playing: {}", station.name)
            }
            PlaybackState::Reconnecting {
                station,
                attempt,
                delay_secs,
                ..
            } => format!(
                "{prefix} — Retry {attempt} in {delay_secs}s: {}",
                station.name
            ),
            PlaybackState::Error { station, reason } => {
                format!("{prefix} — Error ({}): {reason}", station.name)
            }
        }
    }

    pub fn tooltip_text(&self, dev_mode: bool) -> String {
        let raw = match &self.state {
            PlaybackState::Playing {
                station,
                now_playing: Some(title),
            } => format!("{} — {}\n{}", display_title(dev_mode), station.name, title),
            _ => self.status_text(dev_mode),
        };
        truncate_chars(&raw, MAX_TOOLTIP_CHARS)
    }
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    impl RadioController {
        fn intent(&self) -> UserIntent {
            self.intent
        }

        fn state(&self) -> &PlaybackState {
            &self.state
        }

        fn generation(&self) -> u64 {
            self.generation
        }
    }

    fn sample_stations() -> Vec<Station> {
        vec![
            Station {
                name: "Jazz".into(),
                url: "https://example.com/jazz".into(),
            },
            Station {
                name: "Rock".into(),
                url: "http://example.com/rock".into(),
            },
        ]
    }

    #[test]
    fn starts_stopped_and_remembers_valid_saved_station() {
        let ctrl = RadioController::new(sample_stations(), Some("http://example.com/rock".into()));
        assert_eq!(ctrl.state(), &PlaybackState::Stopped);
        assert_eq!(ctrl.intent(), UserIntent::Stopped);
        assert_eq!(ctrl.selected_url(), Some("http://example.com/rock"));
        assert!(!ctrl.is_active());

        let fallback = RadioController::new(
            sample_stations(),
            Some("http://missing.example/stream".into()),
        );
        assert_eq!(fallback.selected_url(), Some("https://example.com/jazz"));
    }

    #[test]
    fn play_playing_icy_and_stop_lifecycle() {
        let mut ctrl = RadioController::new(sample_stations(), None);
        let actions = ctrl.toggle_play_stop();
        let gen_id = ctrl.generation();
        assert_eq!(
            actions,
            vec![
                StateAction::CancelReconnect,
                StateAction::PersistSelectedUrl(Some("https://example.com/jazz".into())),
                StateAction::StartStream {
                    station: sample_stations()[0].clone(),
                    generation: gen_id,
                },
            ]
        );
        assert!(ctrl.status_text(false).contains("Connecting: Jazz"));

        assert!(!ctrl.on_stream_playing(gen_id + 99));
        assert!(ctrl.on_stream_playing(gen_id));
        assert!(ctrl.on_icy_title(gen_id, Some("Artist - Song".into())));
        assert!(!ctrl.on_icy_title(gen_id, Some("Artist - Song".into())));
        assert_eq!(ctrl.now_playing(), Some("Artist - Song"));
        assert!(ctrl.tooltip_text(false).contains("Artist - Song"));

        let stop_actions = ctrl.toggle_play_stop();
        assert_eq!(
            stop_actions,
            vec![StateAction::CancelReconnect, StateAction::StopStream]
        );
        assert_eq!(ctrl.state(), &PlaybackState::Stopped);
        assert_eq!(ctrl.now_playing(), None);
    }

    #[test]
    fn next_and_previous_play_neighbors_and_wrap_around() {
        let mut ctrl = RadioController::new(sample_stations(), None);
        let urls: Vec<String> = sample_stations().iter().map(|s| s.url.clone()).collect();
        let last = urls.len() - 1;

        // Next from the remembered first station plays the second, even while stopped.
        let actions = ctrl.play_next();
        assert!(ctrl.is_active());
        assert_eq!(ctrl.selected_url(), Some(urls[1].as_str()));
        assert!(actions.contains(&StateAction::PersistSelectedUrl(Some(urls[1].clone()))));

        ctrl.play_index(last);
        ctrl.play_next();
        assert_eq!(
            ctrl.selected_url(),
            Some(urls[0].as_str()),
            "wraps to first"
        );
        ctrl.play_previous();
        assert_eq!(
            ctrl.selected_url(),
            Some(urls[last].as_str()),
            "wraps to last"
        );
        ctrl.play_previous();
        assert_eq!(ctrl.selected_url(), Some(urls[last - 1].as_str()));

        let mut unselected = RadioController::new(sample_stations(), None);
        unselected.selected_url = None;
        unselected.play_next();
        assert_eq!(unselected.selected_url(), Some(urls[0].as_str()));
        unselected.selected_url = None;
        unselected.play_previous();
        assert_eq!(unselected.selected_url(), Some(urls[last].as_str()));

        let mut empty = RadioController::new(Vec::new(), None);
        assert!(empty.play_next().is_empty());
        assert!(empty.play_previous().is_empty());
        assert!(!empty.is_active());
    }

    #[test]
    fn choosing_the_live_station_again_does_nothing_but_retries_when_waiting() {
        let mut ctrl = RadioController::new(sample_stations(), None);
        ctrl.play_index(0);
        let gen_id = ctrl.generation();
        assert!(ctrl.play_index(0).is_empty(), "connecting: ignored");
        assert!(ctrl.on_stream_playing(gen_id));
        assert!(ctrl.play_index(0).is_empty(), "playing: ignored");
        assert_eq!(ctrl.generation(), gen_id, "the stream is not restarted");

        // Waiting to reconnect: choosing it again retries at once.
        ctrl.on_stream_error(gen_id, "dropped".into());
        let retry = ctrl.play_index(0);
        assert!(matches!(
            retry.last(),
            Some(StateAction::StartStream { .. })
        ));

        // After Stop it starts again.
        ctrl.stop();
        assert!(!ctrl.play_index(0).is_empty());

        // A one-station list: Next wraps to the live station and does nothing.
        let mut single = RadioController::new(sample_stations()[..1].to_vec(), None);
        single.play_selected();
        assert!(single.play_next().is_empty());
        assert!(single.play_previous().is_empty());
    }

    #[test]
    fn bounded_reconnect_backoff_then_error() {
        let mut ctrl = RadioController::new(sample_stations(), None);
        ctrl.play_index(1);
        let gen_id = ctrl.generation();
        assert!(ctrl.on_stream_playing(gen_id));

        for (i, &expected_delay) in RECONNECT_BACKOFF_SECS.iter().enumerate() {
            let actions = ctrl.on_stream_error(gen_id, "dropped".into());
            assert_eq!(
                actions,
                vec![
                    StateAction::StopStream,
                    StateAction::ScheduleReconnect {
                        delay_secs: expected_delay,
                        generation: gen_id,
                    },
                ],
                "step {i}"
            );
            assert!(ctrl.status_text(true).contains("Retry"));
            let retry_actions = ctrl.on_reconnect_timer(gen_id);
            assert_eq!(
                retry_actions,
                vec![StateAction::StartStream {
                    station: sample_stations()[1].clone(),
                    generation: gen_id,
                }]
            );
            if i > 0 {
                assert!(ctrl.status_text(false).contains("Reconnecting"));
            }
        }

        // Next failure exhausts backoff and enters Error state.
        let final_actions = ctrl.on_stream_error(gen_id, "unreachable".into());
        assert_eq!(
            final_actions,
            vec![StateAction::CancelReconnect, StateAction::StopStream]
        );
        assert_eq!(ctrl.intent(), UserIntent::Stopped);
        assert!(matches!(ctrl.state(), PlaybackState::Error { .. }));
        assert!(
            ctrl.status_text(false)
                .contains("Error (Rock): unreachable")
        );
    }

    #[test]
    fn system_resume_reconnects_only_when_active() {
        let mut ctrl = RadioController::new(sample_stations(), None);
        assert!(ctrl.on_system_resume().is_empty());

        ctrl.play_index(0);
        let first_gen = ctrl.generation();
        ctrl.on_stream_playing(first_gen);

        let resume_actions = ctrl.on_system_resume();
        let new_gen = ctrl.generation();
        assert_ne!(first_gen, new_gen);
        assert_eq!(
            resume_actions,
            vec![
                StateAction::StopStream,
                StateAction::CancelReconnect,
                StateAction::ScheduleReconnect {
                    delay_secs: RECONNECT_BACKOFF_SECS[0],
                    generation: new_gen,
                },
            ]
        );
    }

    #[test]
    fn reload_stations_keeps_active_stream_and_stops_if_removed() {
        let mut ctrl = RadioController::new(sample_stations(), None);
        ctrl.play_index(0);
        let gen_id = ctrl.generation();
        ctrl.on_stream_playing(gen_id);

        // Rename active station: should keep playing without stopping.
        let renamed = vec![Station {
            name: "Jazz Station HD".into(),
            url: "https://example.com/jazz".into(),
        }];
        let actions = ctrl.reload_stations(renamed);
        assert!(actions.is_empty());
        assert_eq!(ctrl.active_station().unwrap().name, "Jazz Station HD");

        // Remove active station: should stop cleanly and update selection.
        let replaced = vec![Station {
            name: "Talk".into(),
            url: "https://example.com/talk".into(),
        }];
        let actions = ctrl.reload_stations(replaced);
        assert!(actions.contains(&StateAction::StopStream));
        assert_eq!(ctrl.state(), &PlaybackState::Stopped);
        assert_eq!(ctrl.selected_url(), Some("https://example.com/talk"));
        assert_eq!(ctrl.stations().len(), 1);
    }

    #[test]
    fn handles_empty_stations_and_tooltip_truncation() {
        let mut ctrl = RadioController::new(Vec::new(), None);
        assert!(ctrl.play_selected().is_empty());
        assert!(ctrl.play_index(0).is_empty());
        assert!(ctrl.on_reconnect_timer(0).is_empty());
        assert!(ctrl.on_stream_error(0, "x".into()).is_empty());

        let long = "a".repeat(200);
        let truncated = truncate_chars(&long, MAX_TOOLTIP_CHARS);
        assert_eq!(truncated.chars().count(), MAX_TOOLTIP_CHARS);
        assert!(truncated.ends_with('…'));
        assert_eq!(truncate_chars("abc", 0), "");

        // Reloading into an empty controller picks the first station as selected.
        let reload_actions = ctrl.reload_stations(sample_stations());
        assert!(reload_actions.is_empty());
        assert_eq!(ctrl.selected_url(), Some("https://example.com/jazz"));
        assert!(ctrl.tooltip_text(false).contains("Stopped"));
    }

    #[test]
    fn ignores_stale_and_out_of_state_events() {
        let mut ctrl = RadioController::new(sample_stations(), None);
        ctrl.play_index(0);
        let gen_id = ctrl.generation();

        // ICY title ignored before Playing or on wrong generation.
        assert!(!ctrl.on_icy_title(gen_id, Some("Early".into())));
        assert!(!ctrl.on_icy_title(gen_id + 1, Some("Stale".into())));
        assert!(ctrl.on_reconnect_timer(gen_id).is_empty());

        assert!(ctrl.on_stream_playing(gen_id));
        assert!(ctrl.on_icy_title(gen_id, Some("Song A".into())));
        assert!(ctrl.on_icy_title(gen_id, Some("   ".into())));
        assert_eq!(ctrl.now_playing(), None);

        // Error while already Reconnecting advances backoff attempt.
        let _ = ctrl.on_stream_error(gen_id, "drop 1".into());
        let retry2 = ctrl.on_stream_error(gen_id, "drop 2".into());
        assert_eq!(
            retry2,
            vec![
                StateAction::StopStream,
                StateAction::ScheduleReconnect {
                    delay_secs: RECONNECT_BACKOFF_SECS[1],
                    generation: gen_id,
                },
            ]
        );
        // Active station exists during Reconnecting.
        assert_eq!(ctrl.active_station().unwrap().name, "Jazz");

        // After stop, late events are ignored.
        ctrl.stop();
        assert!(!ctrl.on_stream_playing(gen_id));
        assert!(ctrl.on_stream_error(gen_id, "late".into()).is_empty());
    }
}
