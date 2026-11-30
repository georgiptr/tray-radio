# TrayRadio project rules

If `AGENTS.local.md` exists beside this file, read and follow it too. It holds
private rules for this checkout (such as deployment), is ignored by Git, and
wins on conflict.

## Product and implementation

**WEIGHT_FIRST.** This is a small native Windows Rust utility. Prioritize minimal dependencies,
RAM and idle CPU. Default to Win32/native controls and Direct2D where
useful. Ask explicitly before adding dependencies or choosing changes expected to
grow the app's weight. Explain the tradeoff. No bundled browser/heavy runtime.

**SPEED_RELEASE.** `rust-toolchain.toml` pins the exact Rust version; bump it
deliberately and rerun the full quality check. Release builds optimize for
runtime speed: opt-level 3, fat LTO, one codegen unit, strip, static CRT and
`target-cpu=x86-64-v2`. Anything that sets `RUSTFLAGS` repeats the crt-static and
target-cpu flags. Panics unwind.
Choose Rust module boundaries for this app, not a generic shared framework.

**PLAN_FIRST.** Explain consequential decisions, ask high-level questions, agree on a short plan,
then implement. Reuse settled decisions below rather than guessing or re-asking.

- Interface: Tray-only native Win32 app. Single-color white old-school mono radio icon (1 speaker next to rectangle/tuner; explicit exception to the 4-color tray rule) with a subtle dev marker in --development. Both left and right clicks open the native tray menu: status/version header, optional ICY now-playing line, Play/Stop, full station list from stations.m3u, Open/Reload stations.m3u, Start with Windows, Log, Exit.
- Windows startup: Tray menu checkbox 'Start with Windows' (default off) using HKCU\Software\Microsoft\Windows\CurrentVersion\Run value 'TrayRadio' and StartupApproved check; disabled/grayed in --development and smoke modes.
- State behavior: Starts stopped on launch and remembers the last selected station in state.txt beside the executable. On unexpected stream drop or sleep/resume while playing, auto-reconnects with bounded exponential backoff (2s, 5s, 10s, 20s, 30s) before settling in Error. Auto-reloads stations.m3u when edited without interrupting an active station still in the list.
- Version policy: Semver starting at 1.0.0. Cargo.toml is the single source; `src/version.rs` and the executable version resource (build.rs) derive from it. Shown in --version, tray menu status header and tooltip. Bump only in release commits.
- Executable: `tray-radio.exe`
- GitHub release: Released on GitHub as `georgiptr/tray-radio`; portable ZIP built by the tag workflow. See [docs/RELEASING.md](docs/RELEASING.md).

## Runtime and development

**PORTABLE_DATA.** Runtime settings, state and logs live beside the executable; paths are relative
to that executable, not the working directory. Ask about changes to state policy.
**SINGLE_NORMAL_INSTANCE.** Guard normal mode against duplicate instances before it starts workers or writes
runtime data.

**ISOLATED_DEVELOPMENT.** Include explicit `--development` mode with its own instance guard, identity,
settings/state/logs and simulated/dry-run external actions. It must run alongside
the last deployed normal instance without interfering. Disable development
startup registration and unrequested global shortcuts; real external integration
tests require deliberate opt-in. A debug build alone is not isolation.

**TRAY_CONTRACT.** Tray colors: gray inactive; green active/normal; yellow pending/warning; red
failure. Mark development with a title/tooltip/badge rather than treating red as
its mode color.
For tray-only apps both mouse buttons open the menu. Baseline menu: status/version,
app controls, startup checkbox if selected, Log, Exit.

**SEMVER.** The version in Cargo.toml (`MAJOR.MINOR.PATCH`) is the single source.
Show it in tray status/tooltip and window titles where present, and provide
`--version` without starting app work. Bump it only when releasing: patch
for fixes, minor for features, major for breaking data/settings changes. Builds,
commits and local deploys do not bump it.

**DPI_AWARE.** Windows/dialogs must be DPI-aware. Themes, high-contrast features, keyboard
navigation enhancements and screenshot-review gates are not baseline scope.

## Named maintainability rules

Use this lean baseline; discuss app-specific exceptions during planning. Adapt
module boundaries to actual needs. The rules do not impose a framework, a fixed
folder count, arbitrary file/function length limits, or a trait for every type.

| Rule / principle | Required practice |
| --- | --- |
| **SIMPLE_DESIGN — KISS/YAGNI** | Implement the agreed need with few moving parts. Add abstractions, generic frameworks, dependencies and extension points for concrete needs. |
| **FOCUSED_MODULES — single responsibility (SRP)** | Give modules coherent responsibilities and reasons to change. Keep startup glue and window callbacks focused; split mixed-purpose modules when it improves ownership/readability. |
| **PURE_CORE** | Keep meaningful decisions testable without Windows, devices, networking or UI. Separate the OS/I/O glue from that core at boundaries the app actually needs. |
| **SINGLE_OWNER** | Give each mutable resource and state machine a clear owner. Use commands and read snapshots where concurrency exists; avoid a shared mutable whole-app object as the default. |
| **EXPLICIT_STATE** | Use meaningful types and invariants for state transitions. Keep user intent separate from observed connectivity, pending requests and confirmed outcomes. Use enums/newtypes where they prevent ambiguity. |
| **ONE_SOURCE_OF_TRUTH — DRY** | Define shared policy, validation and configuration knowledge once. Similar-looking code implementing different rules need not become a shared abstraction. |
| **NATIVE_LIFETIMES — RAII** | Keep unsafe/FFI boundaries small and documented. Own and release native resources on errors as well as normal exit; distinguish owned and borrowed handles. Avoid locks or mutable borrows across reentrant Win32 calls. |
| **EXPLICIT_FAILURES** | Return contextual errors for expected I/O, parse, settings and device failures. Do not silently swallow them or turn them into success-looking state. Panics/unwraps belong in tests or documented internal invariants, not ordinary recovery. |
| **BOUNDED_BACKGROUND_WORK** | Keep blocking work off UI callbacks. Bound queues/retries and make waits cancelable where applicable. Idle work should wait on events/timers rather than spin; introduce concurrency for actual needs. |
| **BEHAVIOR_TESTS** | Test observable behavior, invariants, edge cases and failures; inject time/I/O where useful. Add regressions for actual bugs. Coverage complements assertions and integration trials. |

Keep these names stable and use them in design/review discussions and relevant
test names. Add a few targeted architecture/behavior guards where they protect
real boundaries. Enforce judgment-based principles through review rather than
brittle wording checks. Definitions live here; do not create a second RULES.md
or annotate every function with a rule label.

## Quality

Quality command: powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check.ps1
(`-Headless` skips the executable smoke run that needs the real notification area; CI uses it.)

**CORE_COVERAGE_95.** Run formatting, strict Clippy, meaningful tests, measured coverage and a release
build. Require at least 95% production line coverage of the documented core;
exclude test bodies and report Windows UI/adapters separately. Do not move core
behavior into exclusions or present a test count as coverage. Test restart/state
and normal/development isolation. Report actual native/integration test limits.
Use isolated development data and fake/dry-run actions for routine verification.

**QUIET_UI_TESTS.** Tests and smoke runs must not pop up windows or dialogs, take
focus, add taskbar buttons or move the pointer on the developer's screen. Each
native window test first moves its thread (and any dialog-answering helper
thread) to a private test desktop via a `#[cfg(test)]` helper, before creating
windows. Drive UI with synthetic messages, not real input. Runs that need the
visible desktop (tray registration, pixel screenshots) open windows beyond the
virtual screen without activating them, through one show/activate helper that
leaves normal launches unchanged. Document anything that still appears briefly.

## Commit and deploy

Deployment folder and command: see AGENTS.local.md.

**COMMIT_AND_DEPLOY.** After checks pass, commit the intended changes and deploy locally without waiting
for routine confirmation. Initialize/reuse local Git. Inspect staged changes;
exclude runtime files, credentials, logs, captures, development data and build
output. Do not publish, push, or create remote repositories unless requested.

**ONE_COMMIT_PER_RELEASE.** Local work may use separate commits. The remote only
receives releases: before each release, squash all commits since the previous
release tag into one commit titled exactly `Release vX.Y.Z`, with no body, and
push nothing between releases.

**NO_PRIVATE_DETAILS.** Tracked files, commit messages, tags, release notes and
binaries never contain local machine paths, usernames, email addresses, private
tooling or environment details. Keep those in AGENTS.local.md and `.local/`,
both ignored. Review staged changes and commit messages for them before
committing.

Follow the version policy above, not an assumed bump on every build or commit.
Stop only the intended deployed process, prefer graceful exit, copy the intended
release artifacts, and start/restart according to the agreed state/external-action
policy. No mandatory rollback/archive procedure. Discuss an actual data reset or
migration if needed. Report the deployed version and the verification/coverage results.

**SHARED_AGENT_RULES.** Keep durable rules in this AGENTS.md. Claude Code reads it natively, so there is
no CLAUDE.md; add one only for rules specific to Claude Code, starting with `@AGENTS.md`.
