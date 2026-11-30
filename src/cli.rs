#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    pub development: bool,
    pub live_audio: bool,
    pub smoke_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    PrintVersion,
    PrintHelp,
    Run(RunOptions),
}

pub fn parse_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut development = false;
    let mut live_audio = false;
    let mut smoke_seconds: Option<u64> = None;

    let mut iter = args.into_iter().skip(1);
    while let Some(raw) = iter.next() {
        let arg = raw.as_ref();
        match arg {
            "--version" | "-V" => return Ok(CliAction::PrintVersion),
            "--help" | "-h" => return Ok(CliAction::PrintHelp),
            "--development" => development = true,
            "--live-audio" => live_audio = true,
            "--smoke-seconds" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--smoke-seconds requires a positive integer".to_string())?;
                let secs = val
                    .as_ref()
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --smoke-seconds value: {}", val.as_ref()))?;
                if secs == 0 {
                    return Err("--smoke-seconds must be at least 1".to_string());
                }
                smoke_seconds = Some(secs);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    if live_audio && !development {
        return Err("--live-audio is only valid together with --development".to_string());
    }

    Ok(CliAction::Run(RunOptions {
        development,
        live_audio,
        smoke_seconds,
    }))
}

pub fn help_text() -> &'static str {
    "Usage: tray-radio.exe [OPTIONS]\n\
     \n\
     Options:\n\
     \x20 --version            Print version and exit\n\
     \x20 --development        Run isolated development instance (fake audio by default)\n\
     \x20 --live-audio         Enable real audio playback in --development mode\n\
     \x20 --smoke-seconds <N>  Run quietly for N seconds and exit cleanly\n\
     \x20 --help               Show this help text\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_normal_run() {
        let action = parse_args(["tray-radio.exe"]).unwrap();
        assert_eq!(
            action,
            CliAction::Run(RunOptions {
                development: false,
                live_audio: false,
                smoke_seconds: None,
            })
        );
    }

    #[test]
    fn parses_version_and_help() {
        assert_eq!(
            parse_args(["tray-radio.exe", "--version"]).unwrap(),
            CliAction::PrintVersion
        );
        assert_eq!(
            parse_args(["tray-radio.exe", "-V"]).unwrap(),
            CliAction::PrintVersion
        );
        assert_eq!(
            parse_args(["tray-radio.exe", "--help"]).unwrap(),
            CliAction::PrintHelp
        );
        assert!(help_text().contains("--development"));
    }

    #[test]
    fn parses_dev_live_and_smoke() {
        let action = parse_args([
            "tray-radio.exe",
            "--development",
            "--live-audio",
            "--smoke-seconds",
            "3",
        ])
        .unwrap();
        assert_eq!(
            action,
            CliAction::Run(RunOptions {
                development: true,
                live_audio: true,
                smoke_seconds: Some(3),
            })
        );
    }

    #[test]
    fn rejects_invalid_args_and_combinations() {
        assert!(parse_args(["tray-radio.exe", "--unknown"]).is_err());
        assert!(parse_args(["tray-radio.exe", "--live-audio"]).is_err());
        assert!(parse_args(["tray-radio.exe", "--smoke-seconds"]).is_err());
        assert!(parse_args(["tray-radio.exe", "--smoke-seconds", "abc"]).is_err());
        assert!(parse_args(["tray-radio.exe", "--smoke-seconds", "0"]).is_err());
    }
}
