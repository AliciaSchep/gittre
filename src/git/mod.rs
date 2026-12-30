pub mod cli;
pub mod diff;
pub mod log;
pub mod scope;

use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use git2::{Repository, RepositoryOpenFlags};

/// Resolve once, before Git's own -C changes the base for relative paths.
pub enum Location {
    Discover(PathBuf),
    Pinned {
        git_dir: PathBuf,
        common: Option<PathBuf>,
        work_tree: Option<PathBuf>,
        base: PathBuf,
    },
}

fn directory(base: &Path, name: &str, value: &Path) -> Result<PathBuf> {
    ensure!(!value.as_os_str().is_empty(), "{name} is empty");
    let path = base.join(value);
    let resolved = path
        .canonicalize()
        .with_context(|| format!("resolving {name}: {}", path.display()))?;
    ensure!(
        resolved.is_dir(),
        "{name} must be a directory: {}",
        path.display()
    );
    Ok(resolved)
}

impl Location {
    pub fn from_env(base: PathBuf) -> Result<Self> {
        let Some(dir) = env::var_os("GIT_DIR") else {
            return Ok(Self::Discover(base));
        };
        let base = directory(Path::new(""), "-C", &base)?;
        let optional = |name| {
            env::var_os(name)
                .map(|v| directory(&base, name, Path::new(&v)))
                .transpose()
        };
        Ok(Self::Pinned {
            git_dir: directory(&base, "GIT_DIR", Path::new(&dir))?,
            common: optional("GIT_COMMON_DIR")?,
            work_tree: optional("GIT_WORK_TREE")?,
            base,
        })
    }

    pub fn open(&self) -> Result<Repository> {
        match self {
            Self::Discover(path) => Repository::discover(path)
                .with_context(|| format!("not a git repository: {}", path.display())),
            Self::Pinned {
                git_dir,
                common,
                work_tree,
                base,
            } => {
                // Even NO_DOTGIT accepts a gitfile as the explicit path.
                ensure!(git_dir.is_dir(), "invalid GIT_DIR: {}", git_dir.display());
                let repo = Repository::open_ext(
                    git_dir,
                    RepositoryOpenFlags::NO_SEARCH | RepositoryOpenFlags::NO_DOTGIT,
                    std::iter::empty::<&Path>(),
                )
                .with_context(|| format!("opening GIT_DIR: {}", git_dir.display()))?;
                ensure!(
                    repo.path() == git_dir,
                    "unexpected GIT_DIR: {}",
                    repo.path().display()
                );
                if let Some(common) = common {
                    ensure!(
                        repo.commondir() == common,
                        "GIT_COMMON_DIR {} disagrees with {} from GIT_DIR",
                        common.display(),
                        repo.commondir().display()
                    );
                }
                if repo.is_bare() && work_tree.is_none() {
                    return Ok(repo);
                }
                let work_tree = work_tree.as_ref().unwrap_or(base);
                // Linked worktrees override GIT_WORK_TREE in libgit2 1.9.4.
                // false updates only this handle, never the gitfile or config.
                repo.set_workdir(work_tree, false)
                    .with_context(|| format!("setting GIT_WORK_TREE: {}", work_tree.display()))?;
                Ok(repo)
            }
        }
    }
}

#[cfg(all(test, unix))]
mod location_tests;
