#![cfg_attr(not(test), windows_subsystem = "windows")]

mod audio;
mod cli;
mod framing;
mod gfx;
mod icon;
mod icon_art;
mod icy;
mod instance;
mod log;
mod m3u;
mod menu_popup;
mod menu_tooltip;
mod paths;
mod prefetch;
mod settings_model;
mod settings_window;
mod startup_logic;
mod state;
mod state_file;
mod tray_menu;
mod ui;
mod version;
mod windows_startup;

use std::sync::Arc;
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

use crate::cli::{CliAction, help_text, parse_args};
use crate::instance::InstanceGuard;
use crate::log::AppLogger;
use crate::paths::AppPaths;
use crate::version::cli_version_line;
use crate::windows_startup::WindowsStartup;

fn main() {
    let action = match parse_args(std::env::args()) {
        Ok(a) => a,
        Err(err) => {
            attach_parent_console();
            eprintln!("TrayRadio error: {err}");
            eprintln!("{}", help_text());
            std::process::exit(2);
        }
    };

    match action {
        CliAction::PrintVersion => {
            attach_parent_console();
            println!("{}", cli_version_line());
        }
        CliAction::PrintHelp => {
            attach_parent_console();
            print!("{}", help_text());
        }
        CliAction::Run(opts) => {
            let _guard = match InstanceGuard::acquire(opts.development) {
                Ok(Some(g)) => g,
                Ok(None) => return, // Duplicate instance rejected cleanly before touching data.
                Err(e) => {
                    attach_parent_console();
                    eprintln!("TrayRadio instance lock error: {e}");
                    std::process::exit(1);
                }
            };

            let exe_path = match std::env::current_exe() {
                Ok(p) => p,
                Err(e) => {
                    attach_parent_console();
                    eprintln!("TrayRadio could not resolve executable path: {e}");
                    std::process::exit(1);
                }
            };

            let paths = match AppPaths::from_exe_path(&exe_path, opts.development) {
                Ok(p) => p,
                Err(e) => {
                    attach_parent_console();
                    eprintln!("TrayRadio path error: {e}");
                    std::process::exit(1);
                }
            };

            let logger = Arc::new(AppLogger::new(paths.log_file.clone()));
            let smoke = opts.smoke_seconds.is_some();
            let startup = match WindowsStartup::for_normal_mode(
                opts.development,
                smoke,
                &exe_path.to_string_lossy(),
            ) {
                Ok(s) => s,
                Err(e) => {
                    logger.warn(&format!("Start with Windows unavailable: {e}"));
                    None
                }
            };

            // Live audio in normal mode (unless smoke-testing), or in dev mode with explicit --live-audio.
            let live_audio = (!opts.development && !smoke) || opts.live_audio;

            if let Err(e) = ui::run_tray_app(
                paths,
                Arc::clone(&logger),
                startup,
                opts.development,
                live_audio,
                opts.smoke_seconds,
            ) {
                logger.error(&format!("Fatal tray error: {e}"));
                std::process::exit(1);
            }
        }
    }
}

fn attach_parent_console() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(test)]
mod architecture_guards {
    use std::fs;
    use std::path::Path;

    #[test]
    fn pure_core_does_not_import_windows_or_io() {
        let core_files = [
            "src/version.rs",
            "src/cli.rs",
            "src/m3u.rs",
            "src/icy.rs",
            "src/framing.rs",
            "src/paths.rs",
            "src/startup_logic.rs",
            "src/state.rs",
            "src/state_file.rs",
            "src/settings_model.rs",
            "src/tray_menu.rs",
        ];
        for rel in core_files {
            let content = fs::read_to_string(Path::new(rel))
                .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"));
            assert!(
                !content.contains("use windows::"),
                "PURE_CORE violation: {rel} must not import windows::"
            );
            assert!(
                !content.contains("std::fs"),
                "PURE_CORE violation: {rel} must not use std::fs"
            );
            assert!(
                !content.contains("std::net"),
                "PURE_CORE violation: {rel} must not use std::net"
            );
        }
    }
}
