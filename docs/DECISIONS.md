# Decisions and open questions

Recorded 2026-11-06 from the planning conversation. The project is **DiBi**. Status: **Decided** (said by the owner), **Proposed** (suggested, waiting for the owner), **Open** (no answer yet).
Nothing under Proposed or Open is binding. Product stance: `docs/PRODUCT.md`.

## Decided

- **0.x is a free beta** (2026-11-30): nothing is sold before 1.0; the goal of every 0.x release is feedback from users (GitHub issues, templates
  "Bug" and "Feedback"). Releases are GitHub pre-releases for macOS (universal `.app` in a `.dmg`, ad-hoc signed) and Windows (x86_64 installer
  `setup.exe`, Inno Setup, per-user install without administrator rights; an `.msi` waits until companies deploy DiBi), built by
  `.github/workflows/release.yml` on a `v*` tag, at no cost: no Apple Developer ID and no Windows code-signing certificate yet, so the first
  launch needs "Open Anyway" (macOS) or "Run anyway" (SmartScreen), explained in `README.md`. Paid signing can be added later without changing the build.
- **Name**: the project is **DiBi** (ディービー). It ships as `dibi-cli` and `dibi-app` over one engine. Crates `dibi-db`, `dibi-core`, `apps/dibi-app`
  (binary `dibi-app`), env vars `DIBI_*`, config folder `~/.config/dibi`, vault format `dibi-vault-v1`, test servers' password and database `dibi`. The project
  gets a new GitHub repository (the owner creates it).
- **Identity**: safe and fast, and easy to use for people and for AI.
- **Layers**: the engine and everything except drawing is Rust. The GUI (egui), a TUI and the CLI are thin front ends over the same operations. A native macOS
  front end in Swift may follow and may be the paid product; it is **UI only**, calling the Rust engine.
- **CLI first**: the GUI runs the same engine functions the CLI uses, so one set of operations is managed once, tested without a window, and usable by agents
  (a skill will teach them the commands) without knowing each database's own commands.
- **Drivers are plugins**; CrateDB, PostgreSQL and MariaDB are the bundled defaults, still separate from each other like any other plugin. MariaDB is
  wanted but not now (its client cost about 1.3 MiB on a probe; it must stay opt-in).
- **Budget**: the 12 MiB binary ceiling is for the **engine** only; front ends are judged separately. Release builds use `panic = "abort"` and `opt-level = "s"` on the
  engine crates (whole binary 7.13 → 6.08 MiB on macOS, measured). Speed impact of `opt-level = "s"` was **not** measured (no CrateDB here).
- **Passwords**: an encrypted file vault (`vault.bin` + per-installation `vault.key`, AES-256-GCM via `ring`) behind `PasswordStore`; never the macOS keychain for
  unsigned builds (it re-prompts on every build). A signed macOS app may use Keychain/Secure Enclave through a Rust store in the same process.
- **Community release**: free to use, develop and fork; **credit must stay**. Cloud features and plugins: anyone may build their own. Sensitive engine parts
  (password storage and similar) are the only thing the owner wants to restrict. Ideas for cloud features (remote agent/SSH model) are concept stage only.
- **Haya** (`../haya`, branch `egui`) is native egui, not Tauri/Svelte (the GitHub description is stale). It has its own smaller `haya-db` and `../haya-libs` (`haya-ui`). The plan
  is that Haya and DiBi share one engine.
- **UI stack names**: Oikaze (Tailwind vocabulary for egui, looks only), Chikara (headless behaviour), Kumiki (ready-made components), Honegumi (terminal styling).
  The owner considers the current UI good enough for now, so **only Oikaze has boilerplate; the rest stay empty** until a real DiBi need extracts them.

## Proposed (waiting for the owner)

- **License**: Apache-2.0 (credit kept through `LICENSE` and `NOTICE`), a trademark policy reserving the name "DiBi" (forks allowed, renamed), DCO sign-off instead of a CLA,
  `CODEOWNERS` on the sensitive paths. Not legal advice; confirm with a lawyer before a public release. The current public repo is under MIT.
- **Single repo**: DiBi stays one monorepo (engine crates, `dibi-cli`, `dibi-app`); no separate engine repo. The owner creates a new GitHub repository for it.
- **Driver crates**: `dibi-api` (traits and shared types), `dibi-driver-pgwire` shared by `-postgres` and `-cratedb`, `-mariadb` on its own, a `dibi` facade with default
  features, explicit registration (no `inventory`). Prerequisites: `Connection` becomes a trait, quoting per dialect, CrateDB write rules behind the driver.
- **CLI contract**: `--format json|csv|table`, stable exit codes, errors with the server's text, no prompts when non-interactive, passwords never on argv, read-only
  unless `--allow-write`, `DELETE` without `WHERE` refused unless `--force`, `dibi info` for dialect and quirks, staged edits applied from a file with `--dry-run`.
- **Rest of the rename**: the sibling repos' links, and the CLI binary `dibi` when the CLI exists.
- **Swift boundary**: coarse (commands in, pages out) over FFI such as UniFFI; never per cell.
- **Serializable commands** from the start, so a remote agent over SSH or WebSocket needs no new operations; an optional `serde` feature.

## Open

- `guard::objects()` policy for `DROP`, `TRUNCATE`, `ALTER ... DROP` (`TODO(human)` in `crates/dibi-core/src/guard.rs`).
- Where the free/paid line sits (proposal: everything one person needs on their own machine is free; paid is what needs servers or several people: sync, relay, team policy).
- Telemetry (none, opt-in, opt-out), official plugins and how credential-handling plugins are trusted.
- `async fn` in a driver trait: hand-boxed futures or the `async-trait` crate (measure binary size first).
- Whether `haya-libs/haya-ui` becomes a consumer of Oikaze; one `AGENTS.md`/`CLAUDE.md` convention across Haya and DiBi.
- Packaging and signing for macOS, Windows support (never run), accessibility (`accesskit` is off for memory), `dibi-cli` and `dibi-app` binary names.

## Where the work stands

- This repository is `diantowa/dibi` (public). The GitHub account `antoowa` is now `diantowa`.
- Pushed and CI green (Ubuntu and macOS): `oikaze`, `chikara`, `kumiki`, `honegumi` (agent instructions; Oikaze also workspace boilerplate built by Codex).
- The local `../dibi` folder is an old clone with uncommitted `AGENTS.md` and `CLAUDE.md` written before the single-repo decision; its content belongs in this repo's `AGENTS.md`.
