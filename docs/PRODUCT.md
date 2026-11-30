# DiBi: what it stands for

> DRAFT for the owner to edit. The three pillars are the owner's words; everything under them is what the code and the decisions already
> say, restated so a contributor (or an agent) can check a change against it. "DiBi" is the project's name.

## In one line

**A database tool that is safe and fast, and easy to use whether you are a person or an AI.**

A change belongs in DiBi if it makes it safer, faster or easier. If it does none of those, it stays out, however flexible it would be.

## Safe

- Edits are **staged**, never sent on a keystroke. Preview the SQL, then commit.
- Safe mode (silent, confirm, read-only) is enforced by the engine, so the GUI, the CLI and an agent all hit the same guard.
- Statements that rewrite every row (`UPDATE`/`DELETE` without `WHERE`) are caught before they run (`dibi-core::guard`; the policy for `DROP` and `TRUNCATE` is the owner's to set).
- A row changed by someone else is refused, not overwritten (`_seq_no`/`_primary_term` on CrateDB).
- Passwords live in an encrypted vault, never in plaintext, a log, an export or program output. **No command prints a password.**
- Agents get the safe path by default: read-only unless the call says otherwise.

## Fast

- Budgets are checked, not hoped for: peak memory 150 MiB with a table open, the engine binary under 12 MiB, at most 12 threads.
- Tables are paged by primary key, results are capped, a capped read is cancelled on the server, and the grid draws only what is on screen.
- The UI repaints on events only; nothing blocks the UI thread on the network or disk.
- Numbers live in `docs/performance.md` and are re-measured when paging, the grid or `run_with` changes.

## Easy: for people

- Opinionated defaults. It works well without configuration; themes, keys and plugins are there to adjust, not required to start.
- Each database is treated as itself (CrateDB's shards and refresh, PostgreSQL's types), not flattened into one generic view.
- One window, keyboard first (command palette is planned).

## Easy: for AI

- **CLI first.** The GUI and the CLI run the same engine operations, so an agent never needs to know each database's commands.
- Output made for machines: `--format json|csv|table`, stable exit codes, errors that keep the server's own text.
- `info` tells an agent the dialect and its quirks before it writes SQL; results are capped so they cannot flood a context.
- A skill teaches an agent the commands and the safety rules once.

## What DiBi deliberately does not do

- Support every database. Drivers are plugins; the bundled ones are done properly instead of many done thinly.
- Pull in a JVM, a web runtime, an embedded browser or a continuous repaint loop.
- Put database knowledge in a front end, or a rule in the UI that a CLI would have to copy.
- Load an unbounded result into memory, or send an edit before the user commits.

## Open questions for the owner

- License and trademark policy (free to use and fork, credit kept; the name "DiBi" reserved). See the licensing discussion; nothing is decided in the repos yet.
- Telemetry: none, opt-in, or opt-out.
- Which plugins are official and how plugins that handle credentials are trusted.
- The `guard` policy for `DROP`, `TRUNCATE` and `ALTER ... DROP`.
