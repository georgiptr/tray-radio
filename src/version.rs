pub const APP_NAME: &str = "TrayRadio";
/// The single version source is Cargo.toml; build.rs derives the version resource from it.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RUN_VALUE_NAME: &str = "TrayRadio";

pub fn display_title(dev_mode: bool) -> String {
    if dev_mode {
        format!("{APP_NAME} [DEV] {APP_VERSION}")
    } else {
        format!("{APP_NAME} {APP_VERSION}")
    }
}

pub fn cli_version_line() -> String {
    format!("{APP_NAME} {APP_VERSION}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_normal_and_dev_titles() {
        let parts: Vec<&str> = APP_VERSION.split('.').collect();
        assert_eq!(parts.len(), 3, "semver MAJOR.MINOR.PATCH");
        assert!(parts.iter().all(|p| p.parse::<u32>().is_ok()));
        assert_eq!(RUN_VALUE_NAME, "TrayRadio");
        assert_eq!(display_title(false), format!("TrayRadio {APP_VERSION}"));
        assert_eq!(
            display_title(true),
            format!("TrayRadio [DEV] {APP_VERSION}")
        );
        assert_eq!(cli_version_line(), format!("TrayRadio {APP_VERSION}"));
    }
}
