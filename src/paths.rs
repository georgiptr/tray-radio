use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub stations_file: PathBuf,
    pub state_file: PathBuf,
    pub log_file: PathBuf,
}

impl AppPaths {
    /// Resolves portable runtime paths relative to the executable directory.
    /// Development mode isolates all runtime files under `dev-data\`.
    pub fn from_exe_path(exe_path: &Path, development: bool) -> Result<Self, String> {
        let exe_dir = exe_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| {
                format!(
                    "executable path has no parent directory: {}",
                    exe_path.display()
                )
            })?;
        let data_dir = if development {
            exe_dir.join("dev-data")
        } else {
            exe_dir.to_path_buf()
        };
        Ok(Self {
            stations_file: data_dir.join("stations.m3u"),
            state_file: data_dir.join("state.txt"),
            log_file: data_dir.join("tray-radio.log"),
            data_dir,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersistedState {
    pub last_station_url: Option<String>,
}

impl PersistedState {
    pub fn serialize(&self) -> String {
        match &self.last_station_url {
            Some(url) if !url.trim().is_empty() => format!("last_station_url={}\n", url.trim()),
            _ => String::new(),
        }
    }

    pub fn parse(text: &str) -> Self {
        let mut state = Self::default();
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(val) = trimmed.strip_prefix("last_station_url=") {
                let url = val.trim();
                if !url.is_empty() {
                    state.last_station_url = Some(url.to_string());
                }
            }
        }
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_development_uses_separate_data_root() {
        let exe = Path::new(r"C:\Apps\TrayRadio\tray-radio.exe");
        let normal = AppPaths::from_exe_path(exe, false).unwrap();
        let dev = AppPaths::from_exe_path(exe, true).unwrap();

        assert_eq!(normal.data_dir, Path::new(r"C:\Apps\TrayRadio"));
        assert_eq!(
            normal.stations_file,
            Path::new(r"C:\Apps\TrayRadio\stations.m3u")
        );
        assert_eq!(normal.state_file, Path::new(r"C:\Apps\TrayRadio\state.txt"));
        assert_eq!(
            normal.log_file,
            Path::new(r"C:\Apps\TrayRadio\tray-radio.log")
        );

        assert_eq!(dev.data_dir, Path::new(r"C:\Apps\TrayRadio\dev-data"));
        assert_ne!(normal.stations_file, dev.stations_file);
        assert_ne!(normal.state_file, dev.state_file);
        assert_ne!(normal.log_file, dev.log_file);
    }

    #[test]
    fn rejects_exe_path_without_parent() {
        assert!(AppPaths::from_exe_path(Path::new("tray-radio.exe"), false).is_err());
    }

    #[test]
    fn persisted_state_round_trip() {
        let state = PersistedState {
            last_station_url: Some("https://radio.example.com/jazz.aac".to_string()),
        };
        let text = state.serialize();
        assert_eq!(PersistedState::parse(&text), state);

        let empty = PersistedState::default();
        assert_eq!(empty.serialize(), "");
        assert_eq!(
            PersistedState::parse("unrelated=1\nlast_station_url=  \n"),
            empty
        );
    }
}
