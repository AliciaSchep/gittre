# Agent guide

gittre is a review-only git TUI (Rust). Read [README.md](README.md) for what
it does; read [PLAN.md](PLAN.md) for design decisions, their rationale, and
milestone status — **keep PLAN.md current when you change direction**.

## Hard constraints

- **Review-only, forever.** No committing, staging, merging, stashing,
  pushing, or file editing (the `$EDITOR` handoff is the sanctioned escape
  hatch). Reject features that mutate the repo.
- **The command bar teaches the UI.** Every binding lives in the
  `src/keymap.rs` tables (keys are helix-first: `x` select-line, `gg`/`ge`
  chords — never rebind them to exits). A new mode or action must appear in
  the contextual hints (`App::hints`) and the `?` help popup (`keymap::HELP`)
  — both derive key labels from the tables, or it doesn't exist.
- **No emoji in the UI.** Cell width is unreliable across terminals (and
  crashes pyte). Use single-width glyphs: ✎ ▐ ⚠ ● ▏.

## Map

```
src/main.rs        clap CLI (flags, a..b ranges, export subcommand), terminal
                   setup, mouse-capture panic hook
src/app.rs         the App state machine: Screen{Picker,Log,Base,Review} +
                   input modes (search/export/comment-draft/confirm) + all
                   key routing. Biggest file; most changes end up here.
src/keymap.rs      ALL keybindings: per-context tables of key seq -> Action
                   (chords, guards); hints + help derive labels from these
src/event.rs       AppEvent channel + background diff-loader thread
src/comments.rs    comment model, JSON store (<gitdir>/gittre/), re-anchoring
                   cascade (exact -> moved -> outdated), markdown export
src/git/cli.rs     worktree diffs via the git CLI (unified-diff parser,
                   status parsing, untracked synthesis) — see invariant below
src/git/scope.rs   Scope enum, libgit2 diff building per scope, fork-point
                   detection (branch scope), full-file content per scope
src/git/diff.rs    git2 diff -> DiffResult (tree-order sorted; tested here)
src/git/log.rs     commit list for the picker
src/ui/review.rs   the diff Stream: rows, cursor, selection, search, comment
                   blocks, syntax cache. Second-biggest; owns all position
                   logic.
src/ui/tree.rs     changed-files sidebar (jump-menu model, passive marker)
src/ui/{picker,fileview,bar,popups,highlight}.rs
```

## Load-bearing invariants

- **Everything positional keys off `Stream.cursor`** (not scroll): `c`, `o`,
  `E`, `d`, tree sync, sticky title. If you add a position-dependent feature,
  read the cursor.
- **Stream rows are rebuilt wholesale** (reload, comment change); position is
  preserved via `Stream::anchor()/restore()` (file path + offset + screen
  offset). Never hold row indices across a rebuild.
- **Tree order == stream order** (`tree_order` in git/diff.rs, tested). The
  sidebar and the stream must always traverse files identically.
- **Comments anchor to content, not positions.** The snippet is the source of
  truth for re-anchoring; "outdated" is a display state, never data loss.
  `CommentStore` persists on every mutation (atomic tmp+rename).
- **git2 handles don't cross threads**: the loader thread opens its own
  `Repository`. A `seq` counter drops stale loader responses.
- **The UI thread never computes a diff.** All git-expensive work (scope
  loads, reloads, picker counts) goes through the loader thread; the picker
  renders instantly with "…" counts that fill in. Keep it that way — a
  synchronous diff on the UI thread is exactly what made large repos hang.
- **Worktree scopes (uncommitted/staged) shell out to `git`** and parse its
  output (src/git/cli.rs); libgit2 lacks fsmonitor/untracked-cache/parallelism
  and measured 20x slower on a large repo. Object-database scopes
  (commit/branch/range) stay on libgit2, where it is fast. The libgit2
  worktree path remains only as a fallback (no git binary, unborn HEAD).
  This also means users can fix slow repos with
  `git config core.fsmonitor true` + `core.untrackedCache true` — gittre
  inherits it.
- **Untracked scanning uses `--untracked-files=normal`, never `-uall`** for
  the full scan: normal is the only mode git's untracked cache accelerates,
  and it collapses fully-untracked directories into single expandable stubs
  (`Enter` runs a cheap scoped `-uall` on just that dir). Inline-content
  budgets (200 files / 4MB) bound the file reads.
- **Independent git commands run concurrently** (`git diff` ∥ untracked scan
  in cli.rs): a load costs max(), not sum. Preserve that when adding phases.
- Rename detection is skipped above `RENAME_DETECTION_LIMIT` changed files;
  reload is always explicit with `r`, so costly repos never re-diff
  unexpectedly.
- Files over `MAX_CONTENT_FILE_SIZE` (1MB) load as **stubs** (GitHub-style):
  no content up front, `Enter` on the stub loads that one file's diff via the
  loader thread and splices it in. Diff-load phase timings go to GITTRE_LOG.
- **Worktrees:** never assume `<workdir>/.git` is a directory. Use
  `repo.path()` for the per-worktree gitdir (the comment store depends on
  this), and `repo.commondir()` if direct access to shared refs is needed.

## Verify at the surface, not just with tests

`cargo test` covers the git/comments layers, but every feature here was
verified by driving the real TUI in a pty and reading screen snapshots:

```sh
uv run --with pyte dev/tui_drive.py scenario.json
```

Scenario format is documented in the script's docstring: keystrokes
(`<ESC>`, `<C-c>` tokens), atomic `send_raw` for SGR mouse escapes, `shell`
steps to mutate the repo mid-run followed by `r` (this is how reload and
comment re-anchoring are tested), resizes, `env`, and `rawlog` for asserting
truecolor bytes. Build throwaway repos in a temp dir for scenarios; snapshot
before/after each interaction and read the dumps.

pyte limits to know: no alternate-screen buffer (the `$EDITOR` suspend/resume
flow leaves ghost rows in dumps — not a real bug), no styling in text dumps,
chokes on some emoji.

Debugging the live TUI: set `GITTRE_LOG=/tmp/gittre.log` — event traffic
(reloads, loads with timings) appends there, since the TUI owns the terminal.

**Performance playbook** (from the large-repo work, 2026-07): the target is
*parity with git itself* — compare `cli phase:` timings in GITTRE_LOG against
raw `time git diff HEAD` / `time git status` on the same tree. If gittre is
slower than those, it's our bug; if git itself is slow, the fix is repo-side
(fsmonitor, untracked cache) and gittre inherits it. A `--depth 1` clone of
mozilla/gecko-dev (~388k files) is the reference testbed: dirty it with ~30
modified files + a few hundred untracked in one directory; a healthy
uncommitted load there is ~2s, bounded by `git status`. Also watch diff-event
timings after explicit reloads. And distrust plausible theories without phase
timings: an early "obvious" stat-cache fix here changed nothing; the measured
culprits were libgit2 itself and the event loop.

A lesson the harness already encodes: kernel pty buffers are ~16KB, so the
driver drains the pty on a dedicated thread. If a TUI under test ever seems
to freeze for seconds per frame, suspect the *harness* not draining before
suspecting the app.

Before committing: `cargo fmt && cargo clippy --all-targets && cargo test`
— all three have stayed clean at every commit.

## Ecosystem gotchas (cost real time)

- **git2 0.21** returns `Result` where older versions returned values:
  `commit.summary()` is `Result<Option<&str>>`, `reference.shorthand()` /
  `signature.name()` are `Result<&str>`.
- **ratatui 0.30**: use the `ratatui::crossterm` re-export everywhere;
  `crossterm` is not a direct dependency.
- **Raw mode swallows Ctrl-C** — it's handled as a key event in
  `App::on_key`; don't remove it.
- **syntect startup is slow in debug builds** (~1s blank first frame);
  release is 0.02s. Don't chase it as a perf bug.
- Watch for **key collisions with modifier guards**: match arms like
  `Char('d')` must exclude CONTROL or they shadow Ctrl-d paging (clippy's
  unreachable-pattern warning catches this — heed it).

## Releasing

Maintain `.github/workflows/release.yml` and `dev/gittre-installer.sh.in`
directly. The read-only build job packages the Apple Silicon binary, its
SHA-256 checksum and a shell installer pinned to that version and digest.
Only the publish job can write releases. Keep it free of checkout and build
steps and never execute the downloaded artifacts there.

To release, bump the package version in Cargo.toml, update Cargo.lock,
commit and push. Tag that commit with the matching version, for example:

```sh
git tag v0.2.0
git push origin v0.2.0
```

For a local Apple Silicon build, run
`cargo build --locked --profile dist --target aarch64-apple-darwin --bin gittre`.

## Deferred by explicit decision (don't re-litigate, ask first)

Side-by-side view; comment resolve/done state (both in PLAN.md with context);
macOS code signing/notarization (unsigned is fine while installs go through
the shell installer or cargo — revisit only if browser downloads for
non-technical users become a real path).
