# gittre

A lean terminal UI for **reviewing** git changes: read diffs, leave comments,
export them to markdown. It deliberately does *not* commit, stage, merge, or
push — it's a review tool, nothing else.

Inspired by [gitui](https://github.com/gitui-org/gitui) (the always-visible
command bar), [hunk](https://github.com/modem-dev/hunk) (the continuous
multi-file diff stream), and [tuicr](https://github.com/agavra/tuicr)
(terminal-native commenting and structured review feedback).

## Install

On **Apple Silicon Macs**, the installer downloads the archive from
[GitHub Releases](https://github.com/AliciaSchep/gittre/releases), verifies
its SHA-256 checksum, and installs `gittre` in `$CARGO_HOME/bin` (by default
`~/.cargo/bin`):

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/AliciaSchep/gittre/releases/latest/download/gittre-installer.sh | sh
```

On Intel Macs or to build from source, run this from a checkout with Rust installed:

```sh
cargo install --locked --path .
```

## Use

Run `gittre` inside a repository and pick what to review — no flags or
keystrokes to memorize; the bar at the bottom always shows the keys that work
right now:

```
╭ review what? ────────────────────────────────────╮
│ 1  Uncommitted changes                 2 files   │
│ 2  Staged changes                       1 file   │
│ 3  Branch vs fork point                2 files   │
│ 4  Branch vs a base you pick…                    │
│ 5  A specific commit…                            │
╰──────────────────────────────────────────────────╯
```

The review screen is one scrollable stream of every changed file, with a file
tree alongside (`Tab` to jump via the tree, `t` to hide it, `</>` to resize it,
and `=` to restore automatic sizing). Press `r` to reload the diff after files,
commits, or branches change; your reading position survives. Returning from the
built-in `$EDITOR` handoff refreshes the diff too.

The branch scope reviews everything the branch introduced: it diffs from the
commit right before the branch's first own commit (its fork point), found
structurally — pushing the branch or the trunk moving on never shrinks it.

CLI shortcuts: `gittre -u` (uncommitted) · `-s` (staged) · `-b` (branch vs
fork point) · `-b <base>` (vs merge-base) · `gittre <rev>` · `gittre a..b` ·
`-C <path>`.

Commit ranges are inclusive: choosing A through B (or running `gittre A..B`)
reviews the net changes introduced by A, B, and the commits between them.
`A...B` retains Git's merge-base-to-B diff semantics.

### Reading

The keys are helix-friendly. `j`/`k` move the cursor (`gg`/`ge` top/bottom,
`⌃d`/`⌃u` half page), `]`/`[` next/prev file, `n`/`p` next/prev hunk,
`/` search (`n`/`N` between matches), `v` or `x` select + `y` copy code /
`Y` copy patch, `Enter` expand/collapse the current modified file inline with
its diff still visible, `o` view the plain full file, `E` open it in `$EDITOR`
at the current line, and `r` reload the diff. Inline expansion loads in the
background and survives reloads. Mouse works: wheel scrolls, click jumps. Long
lines wrap beneath the same gutter with a continuation marker. `?` shows
everything else.

### Commenting

`c` comments on the cursor line (or the selection); comments render inline in
the diff. Comment selections stay within one diff hunk so their stored snippet
is contiguous; copy selections can still span the stream. Comments are anchored
to the code *content*, GitHub-style: edit the file and they follow the lines
they were written on; if the code disappears they turn **outdated** — kept,
flagged, and shown with the original snippet rather than lost. Saved comments
wrap and reflow with the diff pane. The comment
editor follows the selected line, grows and scrolls as needed, and supports
normal caret navigation; Enter saves and Alt+Enter adds a line. On a comment,
`c` edits and `d` deletes (`u` undoes the last delete). `e` previews all
comments as markdown before you copy or write them, or export headlessly:

```sh
gittre export            # markdown to stdout
gittre export -o rev.md  # or to a file
```

Comments live in `<gitdir>/gittre/comments.json`. Each linked worktree has
its own private Git directory and comment store.
Extra unchanged lines revealed by inline full-file expansion are available for
reading, searching, and copying, but comments stay anchored to the original
review diff.

## Notes

- Hosts can pin a checkout by setting `GIT_DIR` to its private Git directory,
  `GIT_COMMON_DIR` to its shared Git directory and `GIT_WORK_TREE` to the
  checkout root. Use trusted absolute paths. Relative values resolve from
  `-C` (defaulting to the current directory). Always set `GIT_WORK_TREE`
  for a checkout. Otherwise non-bare repositories use that launch directory
  and bare repositories stay bare.
- With `GIT_DIR` set, Gittre skips discovery and rejects a conflicting common
  directory. libgit2 may check ownership of the checkout’s `.git` file, but
  the file cannot select the repository or its config. Hosts should clear
  other Git overrides such as `GIT_INDEX_FILE` and `GIT_OBJECT_DIRECTORY`
  because Git subprocesses inherit them and libgit2 ignores them.
- Pinned Git diffs and counts show submodule commit changes but skip
  uncommitted changes inside submodules to avoid running commands from
  submodule configuration.
- Diffs skip external diff and textconv commands. Files that use textconv
  appear as raw or binary diffs. Git can still run configured filters and
  fsmonitor commands.
- Syntax highlighting needs a truecolor terminal (`COLORTERM=truecolor`);
  otherwise plain diff colors are used.
- Copy uses the desktop clipboard when available and falls back to OSC 52 in
  remote terminals, including tmux passthrough.
- Design decisions and roadmap live in [PLAN.md](PLAN.md).
- `dev/tui_drive.py` drives the TUI headlessly for testing
  (`uv run --with pyte dev/tui_drive.py <scenario.json>`).
