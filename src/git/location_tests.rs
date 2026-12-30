use super::{Location, cli, scope};
use crate::comments::{CommentStore, export_markdown};
use crate::event::{AppEvent, LoadRequest, spawn_loader};
use std::{env, fs, path::Path, process::Command, sync::mpsc, time::Duration};

fn run(cmd: &mut Command) {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn isolated(root: &Path, program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(root)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.org")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.org");
    cmd
}

#[test]
fn linked_worktree() {
    // Run the actual opener and loader in isolated processes. Neither the
    // parent test runner nor a developer's Git settings should affect Git.
    if let Ok(case) = env::var("GITTRE_LOCATION_CASE") {
        check_location(&case);
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let command = |program: &Path| isolated(&root, program);
    let git = |args: &[&str]| run(command(Path::new("git")).args(args));
    for name in ["real", "decoy"] {
        git(&["init", name]);
        fs::write(root.join(name).join("file"), format!("{name}\n")).unwrap();
        fs::write(
            root.join(name).join(".gitattributes"),
            "file diff=probe filter=probe\n",
        )
        .unwrap();
        git(&["-C", name, "add", "."]);
        git(&["-C", name, "commit", "-m", name]);
        git(&[
            "-C",
            name,
            "config",
            "diff.probe.textconv",
            "touch ../converted; echo converted; cat",
        ]);
    }
    git(&["-C", "real", "worktree", "add", "--detach", "../linked"]);
    fs::create_dir(root.join("linked/sub")).unwrap();
    fs::write(root.join("linked/file"), "staged contents\n").unwrap();
    git(&["-C", "linked", "add", "file"]);
    fs::write(root.join("linked/file"), "working contents\n").unwrap();
    git(&["-C", "linked", "diff", "HEAD"]);
    fs::remove_file(root.join("converted")).unwrap();

    let child = |case: &str| {
        let mut cmd = command(&env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "git::location_tests::linked_worktree",
            "--nocapture",
        ])
        .env("GITTRE_LOCATION_CASE", case);
        cmd
    };
    run(&mut child("honest"));
    git(&["init", "--bare", "bare"]);
    run(child("bare").env("GIT_DIR", "../../bare"));
    run(child("bare-override")
        .env("GIT_DIR", "../../bare")
        .env("GIT_WORK_TREE", ".."));
    run(child("default").env("GIT_DIR", "../../real/.git/worktrees/linked"));
    for bad in ["", "missing", ".", "..", "../.git"] {
        run(child("invalid").env("GIT_DIR", bad));
    }
    run(child("mismatch")
        .env("GIT_DIR", "../../real/.git/worktrees/linked")
        .env("GIT_COMMON_DIR", "../../decoy/.git"));
    git(&[
        "-C",
        "decoy",
        "config",
        "core.fsmonitor",
        "touch ../monitored; exit 1",
    ]);
    git(&[
        "-C",
        "decoy",
        "config",
        "filter.probe.clean",
        "touch ../filtered; cat",
    ]);
    fs::write(
        root.join("linked/.git"),
        format!("gitdir: {}/decoy/.git\n", root.display()),
    )
    .unwrap();
    run(child("pinned")
        .env("GIT_DIR", root.join("real/.git/worktrees/linked"))
        .env("GIT_COMMON_DIR", root.join("real/.git"))
        .env("GIT_WORK_TREE", root.join("linked")));
    run(child("relative")
        .env("GIT_DIR", "../../real/.git/worktrees/linked")
        .env("GIT_COMMON_DIR", "../../real/.git")
        .env("GIT_WORK_TREE", ".."));
    // A linked worktree's private gitdir points back to linked, but an
    // explicit work tree must win even when it differs from that backlink.
    run(child("override")
        .env("GIT_DIR", "../../real/.git/worktrees/linked")
        .env("GIT_WORK_TREE", "../../real"));
    fs::write(root.join("decoy/file"), "dirty decoy contents\n").unwrap();
    run(&mut child("decoy"));
    assert!(root.join("monitored").exists());
}

fn check_location(case: &str) {
    let root = env::current_dir().unwrap();
    let location = Location::from_env("linked/sub".into());
    if matches!(case, "invalid" | "mismatch") {
        let error = location
            .and_then(|loc| loc.open())
            .err()
            .expect("must not discover");
        let name = if case == "invalid" {
            "GIT_DIR"
        } else {
            "GIT_COMMON_DIR"
        };
        assert!(error.to_string().contains(name), "{error}");
        return;
    }
    let location = location.unwrap();
    let repo = location.open().unwrap();
    match case {
        "bare" => {
            assert!(repo.is_bare());
            assert!(repo.workdir().is_none());
            return;
        }
        "bare-override" | "default" => {
            assert!(!repo.is_bare());
            let expected = if case == "default" {
                "linked/sub"
            } else {
                "linked"
            };
            assert_eq!(repo.workdir().unwrap(), root.join(expected));
            return;
        }
        _ => {}
    }
    let wd = cli::Worktree::new(&repo).unwrap();
    if case == "decoy" {
        cli::load_worktree(wd, false).unwrap();
        assert!(root.join("filtered").exists());
        assert!(root.join("monitored").exists());
        assert!(!root.join("converted").exists());
        return;
    }
    let private = root.join("real/.git/worktrees/linked");
    assert_eq!(repo.path(), private);
    assert_eq!(repo.commondir(), root.join("real/.git"));
    if case == "override" {
        assert_eq!(repo.workdir().unwrap(), root.join("real"));
        assert!(cli::load_worktree(wd, false).unwrap().files.is_empty());
        return;
    }
    assert_eq!(repo.workdir().unwrap(), root.join("linked"));
    if case == "pinned" {
        CommentStore::load(&repo)
            .unwrap()
            .add(
                "file".into(),
                true,
                (1, 1),
                vec!["+working contents".into()],
                "private note".into(),
                "uncommitted".into(),
            )
            .unwrap();
        assert!(private.join("gittre/comments.json").is_file());
    }
    if case == "relative" {
        let store = CommentStore::load(&repo).unwrap();
        assert!(export_markdown(store.comments(), "linked", "today").contains("private note"));
    }
    for (staged, expected) in [(false, "working contents"), (true, "staged contents")] {
        let diff = cli::load_worktree(wd, staged).unwrap();
        let expanded = cli::load_worktree_file_with_context(wd, staged, "file", None, 100).unwrap();
        for file in [&diff.files[0], &expanded] {
            assert!(file.hunks[0].lines.iter().any(|l| l.content == expected));
        }
    }
    let (tx, rx) = mpsc::channel();
    let loader = spawn_loader(location, tx);
    loader
        .send(LoadRequest::Diff {
            seq: 1,
            scope: scope::rev_scope(&repo, "HEAD").unwrap(),
        })
        .unwrap();
    let AppEvent::Diff { diff, .. } = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap()
    else {
        panic!()
    };
    assert!(diff.unwrap().files.iter().any(|f| f.path == "file"));
    for marker in ["filtered", "monitored", "converted"] {
        assert!(!root.join(marker).exists(), "{case}: {marker}");
    }
}

#[test]
fn redirected_submodule() {
    if let Ok(case) = env::var("GITTRE_SUBMODULE_CASE") {
        let repo = Location::from_env("linked".into()).unwrap().open().unwrap();
        let wd = cli::Worktree::new(&repo).unwrap();
        let marker = Path::new("submodule-monitor");
        let scope = scope::Scope::Uncommitted;
        if case == "fallback" {
            // With no git on PATH, exercise the real libgit2 fallback paths.
            let diff = super::diff::load(&repo, &scope).unwrap();
            assert!(diff.files.iter().any(|f| f.path == "dep"));
            super::diff::load_file(&repo, &scope, "dep").unwrap();
            assert_eq!(scope::file_count_fast(&repo, &scope), 1);
            assert!(!marker.exists());
            return;
        }
        let diff = cli::load_worktree(wd, false).unwrap();
        if case == "unpinned" {
            assert!(marker.exists());
            return;
        }
        assert!(!marker.exists(), "full diff or untracked scan");
        if case == "dirty" {
            assert!(diff.files.is_empty());
            assert_eq!(cli::worktree_counts(wd).unwrap(), (0, 0));
            assert!(!marker.exists(), "picker counts");
            // Also probe the underlying fallback with Git still available.
            scope::build_diff(&repo, &scope).unwrap();
            scope::build_file_diff(&repo, &scope, "dep").unwrap();
            scope::file_count_fast(&repo, &scope);
            assert!(!marker.exists(), "libgit2 submodule inspection");
        } else {
            assert_eq!(diff.files[0].path, "dep");
            let file = cli::load_worktree_file(wd, false, "dep").unwrap();
            assert_eq!(file.path, "dep");
            for patch in [&diff.files[0], &file] {
                assert!(patch.hunks[0].lines.iter().any(
                    |line| line.origin == '+' && line.content.starts_with("Subproject commit ")
                ));
            }
            assert!(!marker.exists(), "single-file diff or status");
            assert_eq!(cli::worktree_counts(wd).unwrap(), (1, 0));
        }
        assert!(!marker.exists(), "picker counts");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let git = |args: &[&str]| run(isolated(&root, Path::new("git")).args(args));
    git(&["init", "source"]);
    fs::write(root.join("source/file"), "original\n").unwrap();
    git(&["-C", "source", "add", "file"]);
    git(&["-C", "source", "commit", "-m", "first"]);
    git(&["init", "real"]);
    git(&[
        "-C",
        "real",
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "../source",
        "dep",
    ]);
    git(&["-C", "real", "commit", "-m", "track dep"]);
    git(&["-C", "real", "worktree", "add", "--detach", "../linked"]);
    git(&["clone", "source", "decoy"]);
    fs::write(
        root.join("linked/dep/.git"),
        format!("gitdir: {}/decoy/.git\n", root.display()),
    )
    .unwrap();
    fs::write(root.join("linked/dep/file"), "modified\n").unwrap();
    git(&[
        "-C",
        "decoy",
        "config",
        "core.fsmonitor",
        r#"echo ran > "$HOME/submodule-monitor"; exit 1"#,
    ]);
    let check = |case: &str| {
        let mut cmd = isolated(&root, &env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "git::location_tests::redirected_submodule",
            "--nocapture",
        ])
        .env("GITTRE_SUBMODULE_CASE", case);
        if case != "unpinned" {
            cmd.env("GIT_DIR", root.join("real/.git/worktrees/linked"))
                .env("GIT_COMMON_DIR", root.join("real/.git"))
                .env("GIT_WORK_TREE", root.join("linked"));
        }
        if case == "fallback" {
            cmd.env("PATH", root.join("no-git"));
        }
        run(&mut cmd);
    };
    check("unpinned");
    fs::remove_file(root.join("submodule-monitor")).unwrap();
    check("dirty");
    git(&[
        "-C",
        "decoy",
        "-c",
        "core.fsmonitor=",
        "commit",
        "--allow-empty",
        "-m",
        "second",
    ]);
    check("changed");
    check("fallback");
}
