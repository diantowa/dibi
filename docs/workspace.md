# Workspace: tabs, the query editor and the console

DiBi's work area is a strip of **tabs** over one **console**. Everything that is a result lives in a tab; everything that is SQL but
not a result (what was sent, what a table is made of) lives in the console, and what is about to be sent lives in the **Changes** panel.
Code: `tabs.rs`, `editor.rs`, `console.rs`, `changes.rs`; the glue is in `app.rs`.

## Layout

Three zones, each with one job.

```
┌─────────────┬───────────────────────────────────────────┬────────────────┐
│ ● ● ●  ▣ ⌕  │ [people ×] [Query 1 ×] +   Schema Details Changes | Console │
│ Connections │ local-pg [dev] dibi · not encrypted …    [Disconnect] │
│ PG local-pg dev  ├─────────────────────────────┬────────────────┤
│ PG read-only  staging │  pager, filter, edit bar    │ the panel on   │
│ CR crate-prod production │  the grid               │ the right      │
│             │  console (Ctrl+J): Log, Structure │                │
├─────────────┴─────────────────────────────┴────────────────┤
│ status line                                                │
```

- **Left, the sidebar** (Ctrl+B): the saved connections, one line each, drawn the same way as on the launcher:
  status colour as a bar, square driver badge, name, tag at the right, the address in the tooltip, the open one filled. Connections
  without a group come first, then each group under a quiet header that folds on a click. Double-click (or *Switch to this connection* in its menu) closes this connection and opens that one.
  A new connection starts with fresh tabs, as a database switch does, so it is refused while any tab has staged edits (the Changes panel
  opens to show them). Editing, deleting and grouping connections stay on the launcher, where the form is.
- **Top, the title bar**: the tabs of the work area and `+`; at the right, the panel buttons. The traffic lights sit on the sidebar, or on
  the title bar when the sidebar is hidden.
- **Right, one panel at a time** (clicking the lit button closes it): **Schema** (the explorer tree, F5 reads it again), **Details** (the
  selected row as a form, Ctrl+Shift+D) and **Changes** (below). *Console* is the bottom window.
- Under the title bar, the connection bar in the connection's status colour, with *Disconnect* at its right.

## Tabs

| Tab | Opened by | Holds |
|---|---|---|
| Table | double-click a table or view in the explorer | the pager, filter, columns, the grid and the staged edits of that table |
| SQL Query | `+ SQL Query` in the toolbar, the `+` in the strip, **Ctrl+T**, "Open in query tab", "Show definition" | an editor and the result of what it ran |
| List | "List" on an explorer folder (functions, ...) | the folder as a grid |

- Opening a table that already has a tab brings that tab forward instead of opening a second one. The untouched starting query tab
  ("SELECT 1;", no result) is replaced by the first table you open, so a session does not start with a stray tab.
- Each tab keeps its own result, staged edits, selection, filter, column choice, editor text and cursor. Switching moves a struct; no rows are copied.
- **Ctrl+W** closes the tab, middle-click and the `×` too; the context menu has *Close others*. A tab with staged edits cannot be closed
  (and survives *Close others*): the edits would be lost silently. Closing the last tab leaves a fresh query tab.
- At most **16 tabs** (`MAX_TABS`): every tab holds its own result in memory (a query result is up to `MAX_RESULT_CELLS`), and the
  150 MiB budget has to hold with all of them open.
- Tab commands carry the tab's id to the worker (`Cmd::Page/Execute/More/Apply { tab, .. }`) and the answers carry it back
  (`Event::Result/Appended/Saved/Failed { tab, .. }`), so an answer reaches its tab even when you have moved on; an answer for a tab that
  was closed meanwhile is dropped. A failure is shown in the tab (red line, *Dismiss*) and in the status line.

### The cursor limit

A query result that has more rows (**Load more**) is a server-side cursor, and a connection has one. Any other statement closes it —
including one run from another tab. Clicking *Load more* afterwards says so ("the rest of this result is gone ... run the query again")
instead of failing in a confusing way. The worker checks both that the cursor belongs to the asking tab and that the server still has it
(`Connection::has_cursor`). Tracked in TODO.md.

## The query editor

- Line numbers (one per logical line, correct with wrapping), "line N, column M", highlighting from `sql_highlight.rs`.
- **Run** (Ctrl+Enter) runs the *selection* if there is one, otherwise the *statement the cursor is in*. Statements are split at `;`
  outside strings, comments and quoted names (`editor::statements`); a cursor between two statements picks the one before it.
- **Run All** (Ctrl+Shift+Enter) runs the whole text. **Cancel** stops the running statement on the server.
- Safe mode applies to whatever is run: read-only connections refuse non-reads, confirming ones show the exact text first.

## The console (Ctrl+J, or the toolbar's *Console*)

| Page | Shows |
|---|---|
| **Log** | every statement `dibi-db` sent on this connection: time (UTC, to the millisecond), duration, rows (rows touched for a write) or the server's error, then the SQL, highlighted. Newest at the bottom. *Copy* copies it all, *Clear* empties it. |
| **Structure** | the statement that creates the table in the current tab, printed by the driver (`Driver::definition`; PostgreSQL builds it from the catalog, CrateDB uses `SHOW CREATE TABLE`). *Copy*, *Reload*, *Open in query tab*. |

- *Enable syntax highlighting* lives here and governs the editor, the log, the structure and the Changes panel.
- The log is kept by `dibi-db` (`Connection::take_log`, at most 500 entries between reads, each statement cut at 4 KiB) and drained by the
  worker after every command (`Event::Log`); the app keeps the last 500. Only the entries in view are drawn, so a full log costs nothing per frame.
- The statement log is also what proves the editing rule: a staged edit adds nothing to it until you commit.
- A new connection (or a database switch) clears the log and the structure.
- The console keeps its height for the session; a page with little to show does not shrink it (`set_min_height`).

## The Changes panel

The staged edits of the tab on screen as the SQL *Commit* will send, updated as you edit, with *Commit*, *Discard* and *Copy* at the bottom
(what will be sent is read before the button that sends it). Above the SQL, every other tab that has edits waiting, with its count; a click brings it forward. The
title bar's *Changes* button is yellow and counts the staged edits of all tabs together, so nothing staged is ever out of sight.

## Verified

Unit tests: tab switching/closing/limits/numbering (`tabs.rs`), statement splitting and what a run sends (`editor.rs`), time formatting and
log trimming (`console.rs`). Integration tests: the log against both engines, rows touched by a write, the PostgreSQL `CREATE TABLE` round trip.
In the real window (Xvfb + xdotool): staging two edits in one tab, working in another, the yellow dots and sidebar mark, the refused close,
commit from the Changes page (the two `UPDATE`s appear in the Log; now the Changes panel, see the note in TODO.md about `gui-smoke.sh`), Structure on PostgreSQL and CrateDB, Run on the statement at the cursor,
and the lost-cursor message after another tab ran a statement.
