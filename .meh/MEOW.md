# MEOW.md — Project-Local Meow Harness Instructions

This file follows the `.meh/MEOW.md` convention that Meow Harness (`meh`) itself loads automatically at startup alongside global `~/.agents/` and `~/.meh/` instructions.

## Project Identity
- **Project**: Meow Harness (`meh`)
- **Primary Language**: Rust (2024/2021 edition, stable toolchain)
- **Aesthetic**: Claude Code CLI ergonomics + Sakura Blush (薄ピンク) default palette

## Coding Preferences in This Repo
- Keep functions concise, well-documented (`///` doc comments on public traits/structs/enums), and modular.
- Use `thiserror` for typed library errors (`meh-core`, `meh-providers`, `meh-storage`) and `anyhow` at the binary/command boundary (`meh-cli`).
- Prefer explicit state machines (enums with typed payloads) for OAuth flows, rate-limit states, reset events, and `/goal` execution loops.
- Every slash command must have:
  1. A `SlashCommand` definition in `meh-tui::commands` (with description, usage, and argument autocomplete).
  2. Support in both TUI interactive mode and (where sensible) non-interactive CLI subcommand or JSON output.
