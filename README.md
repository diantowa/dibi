# DiBi

DiBi (ディービー) is a native database client written in Rust: an alternative to DBeaver that stays light. No JVM, no web runtime, no embedded
browser; one small binary that opens in a moment and keeps a table of millions of rows responsive.

> **Beta (0.x).** DiBi is free while it is in 0.x. What it needs most now is your feedback: what is missing, what breaks, what feels slow.
> [Report a bug or send feedback](https://github.com/diantowa/dibi/issues/new/choose).

## What it does today

- PostgreSQL and CrateDB (through the PostgreSQL wire protocol), with TLS and SSH tunnels
- Browse schemas, tables, views and functions; page through huge tables by primary key; filter and sort
- Edit rows safely: every change is staged and only sent on Commit; rows changed by someone else are refused, not overwritten
- SQL editor tabs with highlighting, a log of every statement sent, and a safe mode that blocks writes
- Saved passwords in an encrypted file vault, never in the connections file
- Import connections from connection URLs, export and import them as a file (no passwords in it)

What is still missing is listed, in priority order, in [docs/TODO.md](docs/TODO.md).

## Download

Get the latest build from [Releases](https://github.com/diantowa/dibi/releases):

| System | File |
|---|---|
| macOS 11 or newer (Apple Silicon and Intel) | `DiBi-<version>-macos-universal.zip` |
| Windows 10/11, 64-bit | `DiBi-<version>-windows-x86_64.zip` |

The beta builds are not signed with a paid certificate yet, so each system asks once before the first launch:

**macOS**
1. Unzip and move `DiBi.app` to `Applications`.
2. Open it. macOS says it cannot verify the developer; click **Done**.
3. Open **System Settings → Privacy & Security**, scroll down to the message about DiBi and click **Open Anyway**, then confirm.

Or, from Terminal: `xattr -dr com.apple.quarantine /Applications/DiBi.app`

**Windows**
1. Unzip and run `dibi-app.exe`.
2. If SmartScreen says "Windows protected your PC", click **More info → Run anyway**.

Windows builds are new: if something does not work there, please [open an issue](https://github.com/diantowa/dibi/issues/new/choose).

## Build from source

Needs a stable Rust toolchain (edition 2024).

```sh
cargo run --release -p dibi-app
```

Tests, the live test servers and the rest of the development setup: [docs/testing.md](docs/testing.md). How the project is organised: [AGENTS.md](AGENTS.md).

## License

MIT, see [LICENSE](LICENSE). You are free to use, change and fork DiBi; keep the credit.
