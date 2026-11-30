pub const MAX_RUN_COMMAND_CHARS: usize = 260;

/// Formats and validates the Windows Run registry command for the running executable.
/// Rejects relative paths, quotes, NUL characters, and commands exceeding 260 characters.
pub fn build_run_command(exe_path: &str) -> Result<String, String> {
    if exe_path.is_empty() {
        return Err("executable path is empty".to_string());
    }
    if exe_path.contains('"') || exe_path.contains('\0') {
        return Err("executable path contains invalid characters".to_string());
    }
    if !is_absolute_windows_path(exe_path) {
        return Err(format!("executable path must be absolute: {exe_path}"));
    }
    let command = format!("\"{exe_path}\"");
    if command.chars().count() > MAX_RUN_COMMAND_CHARS {
        return Err(format!(
            "Run command exceeds {MAX_RUN_COMMAND_CHARS} characters"
        ));
    }
    Ok(command)
}

fn is_absolute_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive_abs = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let unc_abs = path.starts_with(r"\\");
    drive_abs || unc_abs
}

/// Case-insensitive comparison after stripping trailing NULs (no extra path normalization).
pub fn is_our_run_command(stored_value: &str, our_command: &str) -> bool {
    let trimmed = stored_value.trim_end_matches('\0');
    trimmed.to_uppercase() == our_command.to_uppercase()
}

/// Decodes `StartupApproved\Run` binary value: missing/empty or even first byte means enabled;
/// odd first byte (e.g. `0x03` written by Task Manager) means disabled.
pub fn is_startup_approved(bytes: Option<&[u8]>) -> bool {
    match bytes {
        None | Some([]) => true,
        Some([first, ..]) => first % 2 == 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_quoted_command_and_rejects_invalid_paths() {
        let cmd = build_run_command(r"C:\Apps\TrayRadio\tray-radio.exe").unwrap();
        assert_eq!(cmd, r#""C:\Apps\TrayRadio\tray-radio.exe""#);

        assert!(build_run_command(r"\\server\share\tray-radio.exe").is_ok());
        assert!(build_run_command("").is_err());
        assert!(build_run_command("tray-radio.exe").is_err());
        assert!(build_run_command(r#"C:\bad"path\tray-radio.exe"#).is_err());
        assert!(build_run_command("C:\\bad\0\\tray-radio.exe").is_err());

        let long_path = format!(r"C:\{}\tray-radio.exe", "a".repeat(250));
        assert!(build_run_command(&long_path).is_err());
    }

    #[test]
    fn compares_run_commands_case_insensitively_ignoring_trailing_nuls() {
        let ours = r#""C:\Apps\TrayRadio\tray-radio.exe""#;
        assert!(is_our_run_command(
            "\"c:\\apps\\trayradio\\tray-radio.exe\"\0\0",
            ours
        ));
        assert!(!is_our_run_command(r#""C:\Other\tray-radio.exe""#, ours));
    }

    #[test]
    fn decodes_startup_approved_first_byte() {
        assert!(is_startup_approved(None));
        assert!(is_startup_approved(Some(&[])));
        assert!(is_startup_approved(Some(&[0x02, 0x00, 0x00, 0x00])));
        assert!(is_startup_approved(Some(&[0x06, 0x00])));
        assert!(!is_startup_approved(Some(&[0x03, 0x00, 0x00, 0x00])));
        assert!(!is_startup_approved(Some(&[0x01])));
    }
}
