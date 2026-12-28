# Repository Guidelines

## Project Structure

MacDock is a Rust 2021 desktop application for Windows 11 x64. In `src/main.rs`, Win32 window procedures queue `Ev` values for `App` to process in a single frame loop. Keep application state changes in that loop.

- Edit the Dock in `src/dock.rs`, the menu bar in `src/menubar.rs`, and individual flyouts in `src/fly_*.rs`.
- `src/gfx.rs` provides drawing helpers. On Windows, `build.rs` compiles `src/genie.hlsl` for the minimize animation.
- `fonts/` contains runtime fonts and licenses. `scripts/` holds IconTool and font utilities. `docs/` contains bilingual guides and release notes.

## Build and Run Locally

Quit any running copy of MacDock. With `rustup` installed, open PowerShell in the repository root. Install the GNU toolchain once. The release build uses versions pinned in `Cargo.lock`. Copy `fonts/` beside the executable before launching.

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
cargo +stable-x86_64-pc-windows-gnu build --release --locked --target x86_64-pc-windows-gnu
$bin = '.\target\x86_64-pc-windows-gnu\release'
Copy-Item -LiteralPath .\fonts -Destination $bin -Recurse -Force
& "$bin\macdock.exe"
```

MacDock hides the Windows taskbar by default. Choose **Quit Dock** to restore it.

## Coding Style and Naming

Indent with four spaces. Use `snake_case` for modules and functions, `PascalCase` for types, and `UPPER_SNAKE_CASE` for constants. Match nearby formatting. The repository has no custom rustfmt or Clippy configuration. Follow `.gitattributes` by using LF for Rust and Markdown and CRLF for PowerShell and C#.

Pass English UI strings through `i18n::t` and add Indonesian and Simplified Chinese translations in `src/i18n.rs`.

## Testing

Place `#[test]` functions in a `#[cfg(test)]` module beside the implementation. Name tests after the expected behavior. Store shared fixtures in `tests/fixtures/`. This example runs a single localization test with Rust’s built-in harness.

```powershell
cargo +stable-x86_64-pc-windows-gnu test --locked --target x86_64-pc-windows-gnu --bin macdock i18n::tests::falls_back_to_english -- --exact
```

Cover regressions with focused tests. No numeric coverage threshold is configured. Review each `#[ignore]` reason before opting in. Some tests use a live desktop or personal logs.

## Commits and Pull Requests

Use imperative subjects like `Reduce Stage Manager flicker when restoring windows from the sidebar`. Recent documentation commits also use `docs:`.

Describe the change, link related issues, and list checks performed. For UI changes, include a redacted screenshot, Windows version, and display scaling. Keep English and Chinese instructions in sync when behavior changes.

## Agent Instructions

Leave changes unstaged. Do not run version control commands, full builds, unfiltered tests, or repository-wide linting. Verify only the affected behavior.
