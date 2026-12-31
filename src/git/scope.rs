use std::io::Read;

use anyhow::{Context, Result, anyhow};
use git2::{DiffOptions, Oid, Repository};

/// What is being reviewed. Each variant maps to one entry in the scope picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Working tree + index vs HEAD, untracked included.
    Uncommitted,
    /// Index vs HEAD.
    Staged,
    /// Merge-base of HEAD and an explicitly named `base` vs HEAD.
    Branch { base: String },
    /// Everything the branch introduced: the commit right before its first
    /// own commit (the fork point) vs HEAD. The fork point is recomputed on
    /// every load, so it survives rebases and new commits.
    BranchFork { branch: String },
    /// One commit vs its first parent.
    Commit { id: Oid, summary: String },
    /// The net changes across two commits. `include_from` compares the first
    /// parent's tree of `from` (or the empty tree for a root commit) to `to`,
    /// so both endpoints are part of a picker / `a..b` range. Three-dot CLI
    /// ranges retain git-diff semantics and use `from` as the baseline.
    Range {
        from: Oid,
        to: Oid,
        include_from: bool,
    },
}

impl Scope {
    /// Short description for the title bar.
    pub fn label(&self) -> String {
        match self {
            Scope::Uncommitted => "uncommitted changes".into(),
            Scope::Staged => "staged changes".into(),
            Scope::Branch { base } => format!("branch vs {base}"),
            Scope::BranchFork { branch } => format!("{branch} vs fork point"),
            Scope::Commit { id, summary } => {
                let mut s = summary.clone();
                if s.chars().count() > 40 {
                    s = format!("{}…", s.chars().take(39).collect::<String>());
                }
                format!("commit {id:.7} \u{201c}{s}\u{201d}")
            }
            Scope::Range {
                from,
                to,
                include_from,
            } => {
                if *include_from {
                    format!("range {from:.7} through {to:.7}")
                } else {
                    format!("range {from:.7}..{to:.7}")
                }
            }
        }
    }

    /// Message shown when the scope has no changes.
    pub fn empty_message(&self) -> &'static str {
        match self {
            Scope::Uncommitted => "no uncommitted changes — working tree clean",
            Scope::Staged => "no staged changes",
            Scope::Branch { .. } => "no changes vs base — branch has no commits of its own",
            Scope::BranchFork { .. } => {
                "no changes since the fork point — branch has no commits of its own"
            }
            Scope::Commit { .. } => "empty commit",
            Scope::Range { .. } => "no changes between these commits",
        }
    }
}

/// Cap on how many branch-only commits the fork walk visits before giving
/// up (degenerate histories: no ancestor shared with any other branch).
const FORK_WALK_LIMIT: usize = 10_000;

/// The current branch's name, when a fork point is definable: HEAD is on a
/// branch and at least one other branch exists that isn't just a remote
/// copy of this one. Cheap (ref lookups only) — safe on the UI thread.
pub fn forkable_branch(repo: &Repository) -> Option<String> {
    let head = repo.head().ok()?;
    if !head.is_branch() {
        return None;
    }
    let name = head.shorthand().ok()?.to_string();
    if other_branch_tips(repo, &name).is_empty() {
        return None;
    }
    Some(name)
}

/// Tips of every branch except `current` and its remote copies (same name
/// under any remote). Pushing your branch must not make its commits look
/// like they exist elsewhere. Copies are matched by name only: the
/// configured upstream is deliberately NOT exempted, because a fresh
/// `git checkout -b feature origin/main` tracks origin/main — exempting it
/// made the fork point fall back to a stale local main, dragging the
/// remote trunk's advance into the review.
fn other_branch_tips(repo: &Repository, current: &str) -> Vec<Oid> {
    let mut tips = Vec::new();
    for branch_type in [git2::BranchType::Local, git2::BranchType::Remote] {
        let Ok(branches) = repo.branches(Some(branch_type)) else {
            continue;
        };
        for (branch, _) in branches.flatten() {
            let Ok(Some(name)) = branch.name() else {
                continue;
            };
            let skip = match branch_type {
                git2::BranchType::Local => name == current,
                git2::BranchType::Remote => {
                    name.ends_with("/HEAD")
                        || name.split_once('/').is_some_and(|(_, b)| b == current)
                }
            };
            if !skip {
                if let Some(tip) = branch.get().target() {
                    tips.push(tip);
                }
            }
        }
    }
    tips
}

/// The commit right before the first commit `branch` introduced: walk HEAD's
/// history with every other branch hidden; among the commits only this
/// branch has, the earliest one's first parent is the fork point.
///
/// `Ok(Some(oid))` — review oid..HEAD (oid == HEAD when the branch has no
/// commits of its own: the diff is honestly empty). `Ok(None)` — the
/// branch's first own commit is a root: review against the empty tree.
pub fn fork_point(repo: &Repository, branch: &str) -> Result<Option<Oid>> {
    let head = repo
        .head()
        .context("resolving HEAD")?
        .peel_to_commit()
        .context("resolving HEAD commit")?;
    let tips = other_branch_tips(repo, branch);
    if tips.is_empty() {
        return Err(anyhow!(
            "no other branches to fork from — pick a base instead (-b <base>)"
        ));
    }
    let mut walk = repo.revwalk().context("starting fork walk")?;
    walk.push(head.id())?;
    for tip in tips {
        // A hide fails if the ref points at a missing object; skip those.
        let _ = walk.hide(tip);
    }
    let mut own = std::collections::HashSet::new();
    for oid in walk {
        own.insert(oid?);
        if own.len() > FORK_WALK_LIMIT {
            return Err(anyhow!(
                "no fork point within {FORK_WALK_LIMIT} commits — pick a base instead (-b <base>)"
            ));
        }
    }
    if own.is_empty() {
        return Ok(Some(head.id()));
    }
    // The first own commit is one with no own parent (all shared). If the
    // branch has several entry points (it merged two own lines), earliest
    // commit time wins.
    let mut first: Option<git2::Commit> = None;
    for &oid in &own {
        let commit = repo.find_commit(oid)?;
        if commit.parent_ids().any(|p| own.contains(&p)) {
            continue;
        }
        if first
            .as_ref()
            .is_none_or(|f| commit.time().seconds() < f.time().seconds())
        {
            first = Some(commit);
        }
    }
    let first = first.expect("a non-empty own set has a first commit");
    Ok(first.parent_ids().next())
}

/// Candidate review bases: every local and remote branch except the current
/// one, locals first. Used when no base could be auto-detected.
pub fn base_candidates(repo: &Repository) -> Vec<String> {
    let current = repo
        .head()
        .ok()
        .and_then(|h| h.shorthand().ok().map(str::to_owned));
    let mut names = Vec::new();
    for branch_type in [git2::BranchType::Local, git2::BranchType::Remote] {
        let Ok(branches) = repo.branches(Some(branch_type)) else {
            continue;
        };
        for branch in branches.flatten() {
            let (branch, _) = branch;
            if let Ok(Some(name)) = branch.name() {
                if Some(name) != current.as_deref() && !name.ends_with("/HEAD") {
                    names.push(name.to_string());
                }
            }
        }
    }
    names
}

/// Build the raw git2 diff for a scope. Shared by the full loader (which walks
/// content) and the picker's file counts (which only look at deltas).
pub fn build_diff<'r>(repo: &'r Repository, scope: &Scope) -> Result<git2::Diff<'r>> {
    build_diff_with(repo, scope, |opts| {
        // Oversized files get no content here; collect() turns them into
        // stubs the UI expands on demand via build_file_diff.
        opts.max_size(MAX_CONTENT_FILE_SIZE);
    })
}

fn build_diff_with<'r>(
    repo: &'r Repository,
    scope: &Scope,
    configure: impl FnOnce(&mut DiffOptions),
) -> Result<git2::Diff<'r>> {
    let mut opts = DiffOptions::new();
    opts.include_typechange(true);
    configure(&mut opts);

    let mut diff = match scope {
        Scope::Uncommitted => {
            opts.include_untracked(true)
                .recurse_untracked_dirs(true)
                .show_untracked_content(true)
                // Refresh stale index stat-cache entries (like `git status`
                // does). Without this, libgit2 re-hashes every mistrusted
                // file on EVERY diff — the cost gets paid once instead.
                .update_index(true);
            let head_tree = head_tree(repo)?;
            repo.diff_tree_to_workdir_with_index(head_tree.as_ref(), Some(&mut opts))
                .context("diffing working tree vs HEAD")?
        }
        Scope::Staged => {
            let head_tree = head_tree(repo)?;
            repo.diff_tree_to_index(head_tree.as_ref(), None, Some(&mut opts))
                .context("diffing index vs HEAD")?
        }
        Scope::Branch { base } => {
            let head = repo
                .head()
                .context("resolving HEAD")?
                .peel_to_commit()
                .context("resolving HEAD commit")?;
            let base_commit = repo
                .revparse_single(base)
                .with_context(|| format!("resolving base '{base}'"))?
                .peel_to_commit()
                .map_err(|_| anyhow!("base '{base}' is not a commit"))?;
            let mb = repo
                .merge_base(head.id(), base_commit.id())
                .with_context(|| format!("no merge base between HEAD and '{base}'"))?;
            let mb_tree = repo.find_commit(mb)?.tree()?;
            repo.diff_tree_to_tree(Some(&mb_tree), Some(&head.tree()?), Some(&mut opts))
                .context("diffing merge base vs HEAD")?
        }
        Scope::BranchFork { branch } => {
            let head = repo
                .head()
                .context("resolving HEAD")?
                .peel_to_commit()
                .context("resolving HEAD commit")?;
            let fork_tree = match fork_point(repo, branch)? {
                Some(oid) => Some(repo.find_commit(oid)?.tree()?),
                None => None, // root commit is the branch's own: empty tree
            };
            repo.diff_tree_to_tree(fork_tree.as_ref(), Some(&head.tree()?), Some(&mut opts))
                .context("diffing fork point vs HEAD")?
        }
        Scope::Commit { id, .. } => {
            let commit = repo.find_commit(*id).context("finding commit")?;
            let parent_tree = match commit.parent(0) {
                Ok(parent) => Some(parent.tree()?),
                Err(_) => None, // root commit: diff against the empty tree
            };
            repo.diff_tree_to_tree(parent_tree.as_ref(), Some(&commit.tree()?), Some(&mut opts))
                .context("diffing commit vs parent")?
        }
        Scope::Range {
            from,
            to,
            include_from,
        } => {
            let from_commit = repo.find_commit(*from).context("finding range start")?;
            let from_tree = if *include_from {
                match from_commit.parent(0) {
                    Ok(parent) => Some(parent.tree()?),
                    Err(_) => None, // root start: include it via the empty tree
                }
            } else {
                Some(from_commit.tree()?)
            };
            let to_tree = repo.find_commit(*to).context("finding range end")?.tree()?;
            repo.diff_tree_to_tree(from_tree.as_ref(), Some(&to_tree), Some(&mut opts))
                .context("diffing range")?
        }
    };

    // Rename detection reads file contents pairwise; on huge diffs it can
    // dominate load time, so skip it past a threshold (statuses still show
    // as delete+add, which is honest if less pretty).
    if diff.deltas().len() <= RENAME_DETECTION_LIMIT {
        let t = std::time::Instant::now();
        diff.find_similar(None).ok();
        crate::app::debug_log(&format!("diff phase: rename detection {:?}", t.elapsed()));
    }
    Ok(diff)
}

/// Above this many changed files, skip rename detection.
const RENAME_DETECTION_LIMIT: usize = 2000;

/// Files above this size (bytes) get no content diff up front; the UI shows
/// a stub and loads the file's diff on demand (GitHub-style).
pub const MAX_CONTENT_FILE_SIZE: i64 = 1024 * 1024;

/// Build the diff for a single path within a scope, with no size cap —
/// used to expand a large-file stub on demand.
pub fn build_file_diff<'r>(
    repo: &'r Repository,
    scope: &Scope,
    path: &str,
) -> Result<git2::Diff<'r>> {
    build_file_diff_with_context(repo, scope, path, None, 3)
}

/// Build one path with a caller-selected amount of unified context.
pub fn build_file_diff_with_context<'r>(
    repo: &'r Repository,
    scope: &Scope,
    path: &str,
    old_path: Option<&str>,
    context_lines: u32,
) -> Result<git2::Diff<'r>> {
    let diff = build_diff_with(repo, scope, |opts| {
        opts.pathspec(path);
        if let Some(old_path) = old_path.filter(|old_path| *old_path != path) {
            opts.pathspec(old_path);
        }
        opts.context_lines(context_lines);
    })?;
    Ok(diff)
}

/// Number of changed files in a scope, built as cheaply as possible: no
/// untracked contents, no rename detection. Counts only — never reuse for
/// display.
pub fn file_count_fast(repo: &Repository, scope: &Scope) -> usize {
    let mut opts = DiffOptions::new();
    opts.include_typechange(true);
    let diff = match scope {
        Scope::Uncommitted => {
            opts.include_untracked(true).recurse_untracked_dirs(true);
            let Ok(head_tree) = head_tree(repo) else {
                return 0;
            };
            repo.diff_tree_to_workdir_with_index(head_tree.as_ref(), Some(&mut opts))
        }
        // The other scopes are cheap to build; reuse the real construction.
        _ => return build_diff(repo, scope).map_or(0, |d| d.deltas().len()),
    };
    diff.map_or(0, |d| d.deltas().len())
}

/// Resolve an inclusive `a..b`, a git-diff-style `a...b` (merge base to b),
/// or a single revision into a scope.
pub fn rev_scope(repo: &Repository, spec: &str) -> Result<Scope> {
    let (a, b, three_dot) = if let Some((a, b)) = spec.split_once("...") {
        (a, b, true)
    } else if let Some((a, b)) = spec.split_once("..") {
        (a, b, false)
    } else {
        return commit_scope(repo, spec);
    };
    let resolve = |rev: &str| -> Result<Oid> {
        let rev = if rev.is_empty() { "HEAD" } else { rev };
        Ok(repo
            .revparse_single(rev)
            .with_context(|| format!("unknown revision '{rev}'"))?
            .peel_to_commit()
            .map_err(|_| anyhow!("'{rev}' is not a commit"))?
            .id())
    };
    let mut from = resolve(a)?;
    let to = resolve(b)?;
    if three_dot {
        from = repo
            .merge_base(from, to)
            .context("no merge base for '...' range")?;
    }
    Ok(Scope::Range {
        from,
        to,
        include_from: !three_dot,
    })
}

/// Resolve a user-supplied revision string into a commit scope.
pub fn commit_scope(repo: &Repository, rev: &str) -> Result<Scope> {
    let commit = repo
        .revparse_single(rev)
        .with_context(|| format!("unknown revision '{rev}'"))?
        .peel_to_commit()
        .map_err(|_| anyhow!("'{rev}' is not a commit"))?;
    Ok(Scope::Commit {
        id: commit.id(),
        summary: commit.summary().unwrap_or(None).unwrap_or("").to_string(),
    })
}

/// Full content of a file as it exists on the *new* side of a scope's diff,
/// plus a short label describing where it came from. Falls back to the old
/// side for deleted files.
pub fn file_content(repo: &Repository, scope: &Scope, path: &str) -> Result<(String, String)> {
    let from_disk = || -> Option<(String, String)> {
        let full = repo.workdir()?.join(path);
        let metadata = std::fs::symlink_metadata(&full).ok()?;
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            let target = std::fs::read_link(&full).ok()?;
            let target: String = target.to_string_lossy().escape_debug().collect();
            return Some((format!("symlink -> {target}"), "working tree".into()));
        }
        if !file_type.is_file() {
            return Some((
                "[non-regular file; contents not read]".into(),
                "working tree".into(),
            ));
        }

        let cap = MAX_CONTENT_FILE_SIZE as u64;
        if metadata.len() > cap {
            return Some((
                format!("[file exceeds the {cap}-byte preview limit; contents not read]"),
                "working tree".into(),
            ));
        }

        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(&full).ok()?;
        if !file.metadata().ok()?.is_file() {
            return Some((
                "[non-regular file; contents not read]".into(),
                "working tree".into(),
            ));
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(cap.saturating_add(1))
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > cap {
            return Some((
                format!("[file exceeds the {cap}-byte preview limit; contents not read]"),
                "working tree".into(),
            ));
        }
        Some((
            String::from_utf8_lossy(&bytes).into_owned(),
            "working tree".into(),
        ))
    };
    let from_tree = |tree: &git2::Tree, label: String| -> Option<(String, String)> {
        let entry = tree.get_path(std::path::Path::new(path)).ok()?;
        let blob = repo.find_blob(entry.id()).ok()?;
        Some((String::from_utf8_lossy(blob.content()).into_owned(), label))
    };
    let head_commit_tree = || repo.head().ok().and_then(|h| h.peel_to_tree().ok());

    let content = match scope {
        Scope::Uncommitted => from_disk().or_else(|| {
            // Deleted from the working tree: show what HEAD had.
            head_commit_tree().and_then(|t| from_tree(&t, "HEAD".into()))
        }),
        Scope::Staged => {
            // The staged (index) version, else HEAD's for deletions.
            let from_index = || -> Option<(String, String)> {
                let index = repo.index().ok()?;
                let entry = index.get_path(std::path::Path::new(path), 0)?;
                let blob = repo.find_blob(entry.id).ok()?;
                Some((
                    String::from_utf8_lossy(blob.content()).into_owned(),
                    "index".into(),
                ))
            };
            from_index().or_else(|| head_commit_tree().and_then(|t| from_tree(&t, "HEAD".into())))
        }
        Scope::Branch { base } => head_commit_tree()
            .and_then(|t| from_tree(&t, "HEAD".into()))
            .or_else(|| {
                // Deleted on the branch: show the base's version.
                let tree = repo
                    .revparse_single(base)
                    .ok()?
                    .peel_to_commit()
                    .ok()?
                    .tree()
                    .ok()?;
                from_tree(&tree, base.clone())
            }),
        Scope::BranchFork { branch } => head_commit_tree()
            .and_then(|t| from_tree(&t, "HEAD".into()))
            .or_else(|| {
                // Deleted on the branch: show the fork point's version.
                let fork = fork_point(repo, branch).ok()??;
                let tree = repo.find_commit(fork).ok()?.tree().ok()?;
                from_tree(&tree, format!("{fork:.7}"))
            }),
        Scope::Commit { id, .. } => {
            let commit = repo.find_commit(*id).context("finding commit")?;
            from_tree(&commit.tree()?, format!("{id:.7}")).or_else(|| {
                // Deleted by this commit: show the parent's version.
                let parent = commit.parent(0).ok()?;
                from_tree(&parent.tree().ok()?, format!("{:.7}", parent.id()))
            })
        }
        Scope::Range {
            from,
            to,
            include_from,
        } => {
            let to_tree = repo.find_commit(*to).context("finding range end")?.tree()?;
            from_tree(&to_tree, format!("{to:.7}")).or_else(|| {
                // Deleted within the range: show the old side's version.
                let commit = repo.find_commit(*from).ok()?;
                let old = if *include_from {
                    commit.parent(0).ok()?
                } else {
                    commit
                };
                from_tree(&old.tree().ok()?, format!("{:.7}", old.id()))
            })
        }
    };
    content.ok_or_else(|| anyhow!("no content found for '{path}' in this scope"))
}

fn head_tree(repo: &Repository) -> Result<Option<git2::Tree<'_>>> {
    match repo.head() {
        Ok(head) => Ok(Some(head.peel_to_tree().context("resolving HEAD tree")?)),
        // Unborn branch (no commits yet): diff against the empty tree.
        Err(_) => Ok(None),
    }
}
