# TrayRadio

A lightweight internet radio player that lives in the Windows system tray.

- Native Windows app written in Rust. Single small EXE, no installer, no
  bundled runtimes or codecs.
- Plays MP3, AAC and AAC+ (HE-AAC) streams over HTTP and HTTPS using the
  decoders built into Windows.
- Shows the station's "now playing" title when the stream provides it.
- Private and local: no accounts, cloud or telemetry.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/tray-menu-dark.png">
    <img alt="The TrayRadio tray menu with a station list and playback buttons" src="docs/images/tray-menu-light.png" width="260">
  </picture>
  &nbsp;&nbsp;
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/settings-dark.png">
    <img alt="The TrayRadio Settings window" src="docs/images/settings-light.png" width="460">
  </picture>
</p>

## Download

Get the portable ZIP for Windows 11 x64 from the
[latest release](https://github.com/georgiptr/tray-radio/releases/latest).
Extract it anywhere you can write to and run `tray-radio.exe`.

## Usage

Click the radio icon in the notification area (left or right button) to open
the menu. Click outside it, press
Esc or click the tray icon again to close it.

- Pick a station from the list. Long lists scroll with the mouse wheel.
  Choosing the station that is already playing leaves it playing.
- If the song title is too long for its line, rest the pointer on it to see
  all of it.
- **Previous / Play-Stop / Next** buttons switch stations and start or stop
  playback. Next and Previous wrap around the list.
- The buttons on the left open **Settings** (cog) and **exit** the app (power).
- The arrow keys, Enter and Esc work too.

The settings window has:

- **Open stations.m3u** to edit your station list, **Reload stations** to apply it.
- **Close menu after choosing a station** (on by default). Turn it off to keep
  the menu open while you switch between stations.
- **Fast station switching** (off by default). When on, TrayRadio quietly
  starts streaming the stations around the one you pick, without playing them.
  It keeps the 3 stations ahead and 2 behind in the direction you moved, plus
  the one you left. Opening the menu adds 2 above and 2 below the selected
  station. The next station you choose then starts almost at once, about 5
  seconds behind live. Unused streams are dropped 10 seconds after your last
  switch, or after the menu closes. This uses extra bandwidth: one stream per
  prefetched station, for those few seconds.
- **Appearance**: Auto (follows Windows), Light or Dark, for the menu and the
  settings window.
- **Start with Windows** (off by default).
- **Open log** opens the diagnostic log.

TrayRadio always starts stopped and remembers the last selected station. If a
stream drops, or Windows wakes from sleep while playing, it reconnects
automatically a few times before showing an error. Hover over the tray icon to
see the current state.

## Stations

Stations are listed in `stations.m3u`, a standard M3U playlist. On first start
TrayRadio creates one with a sample station. Add entries like this:

```text
#EXTM3U
#EXTINF:-1,Station name
https://example.com/stream.mp3
```

A bare stream URL without an `#EXTINF` line also works; its name is taken from
the URL. Changes are picked up automatically, without interrupting the station
that is playing if it is still in the list.

## Where data lives

TrayRadio is portable. Everything stays in the folder next to `tray-radio.exe`:

| File | Contents |
| --- | --- |
| `stations.m3u` | Your station list. |
| `state.json` | The last selected station and your settings. |
| `tray-radio.log` | Diagnostic log. |

To remove TrayRadio, turn off **Start with Windows** if you enabled it, exit the
app and delete the folder.

## Requirements

- Windows 11 x64.
- Run only one copy at a time; a second launch exits.

## Build from source

Requires Rust via [rustup](https://rustup.rs/) and the Visual Studio C++ build
tools with the Windows SDK. `rust-toolchain.toml` selects the Rust version.

```powershell
# Development mode: separate data in dev-data\, fake audio, no startup registration.
cargo dev
# Development mode with real audio playback.
cargo run -- --development --live-audio
# Print the version without starting the app.
cargo run -- --version
# Full quality check: formatting, Clippy, tests, coverage gate, release build.
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check.ps1
# Release executable at target\release\tray-radio.exe.
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build-release.ps1
```

The coverage gate uses [cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov).
See [docs/RELEASING.md](docs/RELEASING.md) for packaging and releases.

## License

[MIT](LICENSE). Third-party license texts are included in release packages as
`THIRD_PARTY_LICENSES.txt`.
