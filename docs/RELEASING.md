# Building and releasing TrayRadio

TrayRadio targets Windows 11 x64. The executable is `tray-radio.exe`; the source
and release packages are MIT licensed.

## Version

`Cargo.toml` holds the only version (`MAJOR.MINOR.PATCH`). `--version`, the
tooltip, the Settings window title and the executable's version resource all
derive from it. Bump it only for a release: patch for fixes, minor for features,
major for changes that break existing `stations.m3u`/`state.json` data. After changing it,
run `cargo update -p tray-radio --offline` so `Cargo.lock` matches.

## Build and package

1. Install rustup for Windows MSVC and the Visual Studio C++ build tools with
   the Windows SDK (`rc.exe` compiles the icon and version resource).
   `rust-toolchain.toml` pins the exact Rust version with rustfmt, Clippy and
   llvm-tools; CI installs the same toolchain. Install the coverage tool with
   `cargo install cargo-llvm-cov --version 0.9.2 --locked`.
2. Run the quality check:
   `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check.ps1`.
   It runs formatting, strict Clippy, tests, the 95% core line coverage gate, a
   release build, `--version` and a short development-mode smoke run.
   `-Headless` skips the two checks that need an interactive desktop (the
   native menu test on a private desktop and the smoke run, which registers a
   real tray icon); CI uses it.
3. Run `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1`.
   It rebuilds the release executable, collects the license texts of every
   crate compiled into it from `Cargo.lock`, and writes
   `dist/TrayRadio-X.Y.Z-windows-x64-portable.zip` containing `TrayRadio-X.Y.Z/`
   with `tray-radio.exe`, `LICENSE`, `README.md` and `THIRD_PARTY_LICENSES.txt`.
   Packaging never launches the app and uploads nothing.

`scripts/build-release.ps1` builds the release executable alone. Release builds
optimize for speed (opt-level 3, fat LTO, one codegen unit, stripped symbols),
link the C runtime statically and target the x86-64-v2 CPU baseline that
Windows 11 requires. The script repeats those flags because environment
rustflags replace the ones in `.cargo/config.toml`, and remaps source and
toolchain paths so the binary does not contain local folder names.

## GitHub workflow

`.github/workflows/release.yml` runs the headless quality check and packaging on
`windows-2025`. A manual run uploads the ZIP as a workflow artifact. Pushing a
tag `vX.Y.Z` that matches the Cargo version also creates a **draft** GitHub
Release named `TrayRadio X.Y.Z` with the ZIP attached. Its notes are the release
commit's body under a `## What's new in TrayRadio X.Y.Z` heading; the job fails
if that body is empty. Re-running it for a moved tag refreshes the existing
draft (asset and notes) and refuses to touch a published release. Release
assets come only from this workflow, never from a local build. Third-party
actions are pinned by commit SHA.

## Release steps

1. Choose the version and update `Cargo.toml` and `Cargo.lock`.
2. Run the full quality check locally.
3. `main` on GitHub holds one commit per release, titled exactly
   `Release vX.Y.Z`. Its body is the changelog: the same text as the release
   notes below.
   If the README has screenshots, regenerate them first with
   `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/capture-screenshots.ps1`
   (synthetic stations, no window appears) and look at each image.
4. Tag it: `git tag -a vX.Y.Z -m "TrayRadio X.Y.Z"`, then push `main` and the
   tag. The workflow builds the draft release.
5. Download the draft's ZIP, compare its SHA-256 with the digest GitHub
   reports, check the archive contents and run only `tray-radio.exe --version`
   from the extracted copy.
6. Check the draft's notes (copied from the commit body), then publish it.

The ZIP is unsigned. GitHub's asset digests detect changes but are not a
publisher signature.

## Release notes

The changelog appears twice with the same content: in the GitHub Release notes
and in the body of the `Release vX.Y.Z` commit (there without the heading,
wrapped at 72 columns). Write for users: a heading
`## What's new in TrayRadio X.Y.Z` and a few bullets, one per change people will notice, each a bold summary plus one
sentence. Compare against the previous release tag. Leave out internal or
developer-only changes, build settings, tests and verification results, known
limits, upgrade steps, download instructions and checksums. Do not claim
"smaller" or "faster" without a measurement users would notice.

Example:

```markdown
## What's new in TrayRadio 1.1.0

- **Volume control.** Change the volume from the tray menu without opening
  the Windows mixer.
```
