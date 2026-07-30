//! Running git. One baseline, one credential model, one reading of failure.
//!
//! The bridge shells out to git from four places — this module's first caller
//! `gitrepo` (workspace clones, fetches, pulls, worktrees), `files` (the Files
//! tab's status and diffs), `pkgdraft::repo` (the authoring checkouts) and
//! `selfupdate::binaries`' checkout probe. Each of them used to build its own
//! `tokio::process::Command`, and each was missing a *different* safety
//! setting: prompt-disable, askpass removal, null stdin, a timeout,
//! `kill_on_drop`. Four hand-kept copies of one rule is four chances to keep
//! it wrong, and the rule was asserted in none of them — the only way to know
//! whether a child really ran without `GIT_ASKPASS` was to read four
//! functions and believe them.
//!
//! All four have moved (#14 built this, #26/#27/#28 folded the rest in), so
//! the four `Command`s are one and the drift they carried has nowhere to live.
//!
//! So the baseline lives here, is applied by [`build`] alone, and is asserted
//! by this module's own tests against a *real* git child (`the_baseline_
//! reaches_the_real_child`). Nothing above it can opt out, because nothing
//! above it constructs a `Command`.
//!
//! **Callers name an operation, not an argv.** [`Op`] is the whole vocabulary
//! the bridge has for git; `gitrepo` alone used to spell 26 literal string
//! arrays, so "does every fetch disable prompts?" was a question about 26
//! call sites rather than about one enum. A named operation also gives the
//! guard log and the error text a stable subject ("git worktree add failed")
//! without anyone formatting one.
//!
//! **Failure is classified here, once.** An auth-shaped refusal is the user's
//! configuration to fix, so it becomes [`Failure::Access`] with a hint about
//! token scopes and a 400 upstream; everything else stays [`Failure::Refused`]
//! and reads as a server fault. Three call sites in `gitrepo` used to build
//! their own error from a raw `Output` and so could never produce the hint —
//! reaching classification is now the default and bypassing it takes
//! [`Git::probe`] (or [`Git::probe_output`]), which exist for the ops whose
//! *non-zero exit is the answer*.
//!
//! **Credentials never touch argv.** Secrets ride as child-process env
//! ([`Cred::env`]); the one thing that cannot (a credential helper must be
//! *disabled*, which is config, not a secret) rides as `-c credential.helper=`
//! ahead of the subcommand and is spelled once, as [`Cred::without_helpers`].
//! It used to be a bool on `gitrepo::CredEnv` honoured two different ways in
//! two different places, and there was no way at all to express it to the
//! draft-checkout path.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use crate::pkg::sanitize_cli_output;

/// The leash on a git that talks to nothing but the local disk. Every handle
/// starts here: a local op that has not answered in fifteen seconds is wedged,
/// not slow, and an HTTP handler waiting on it is a pane that never paints.
///
/// Network ops widen it deliberately with [`Git::timeout`] — from config, so
/// the operator owns how long a clone may take. The default is *not* the wide
/// one: forgetting to narrow a probe costs a hung request, while forgetting to
/// widen a clone costs a retry, and only one of those is recoverable by the
/// person looking at the screen.
pub const FAST_TIMEOUT: Duration = Duration::from_secs(15);

/* -------------------------------- credential ------------------------------ */

/// What a credential does to configured credential helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Helpers {
    /// Whatever the machine has configured applies — the ambient ssh-agent,
    /// `credential.helper` from ~/.gitconfig, a container's store. This is
    /// what a repo with no assigned credential wants, and what an ssh key
    /// wants too (it authenticates through `GIT_SSH_COMMAND`, which no helper
    /// can shadow).
    Configured,
    /// `-c credential.helper=` for this invocation only. An https credential
    /// answers through `GIT_ASKPASS`, and git asks a *configured helper*
    /// first — so without this a stale helper entry for the same host wins
    /// and the assigned credential is silently never consulted.
    Disabled,
}

/// The credential half of one invocation: env pairs (where secrets are
/// allowed to live, because argv is world-readable through `/proc` and env is
/// not) plus what to do about configured helpers.
#[derive(Debug, Clone, Copy)]
pub struct Cred<'a> {
    vars: &'a [(String, String)],
    helpers: Helpers,
}

impl Cred<'_> {
    /// No credential: the machine's own ssh-agent and helpers authenticate,
    /// exactly as they would for a human at a shell. Public repos and repos
    /// with no `credential` block take this.
    pub const AMBIENT: Cred<'static> = Cred {
        vars: &[],
        helpers: Helpers::Configured,
    };
}

impl<'a> Cred<'a> {
    /// A credential delivered as child-process env — `GIT_SSH_COMMAND` for a
    /// key, `GIT_ASKPASS` plus its username/password vars for https.
    ///
    /// These are applied *after* the baseline's askpass removal, which is the
    /// whole reason the removal is safe: the baseline drops whatever askpass
    /// the bridge happened to inherit, and then the credential installs its
    /// own on top. Reverse the two and an https credential could never answer
    /// a prompt.
    pub fn env(vars: &'a [(String, String)]) -> Self {
        Cred {
            vars,
            helpers: Helpers::Configured,
        }
    }

    /// Also disable configured credential helpers for this invocation.
    pub fn without_helpers(self) -> Self {
        Cred {
            helpers: Helpers::Disabled,
            ..self
        }
    }
}

/* -------------------------------- operations ------------------------------ */

/// Which branch a new worktree checks out.
#[derive(Debug, Clone, Copy)]
pub enum Branch<'a> {
    /// Reuse a branch that already exists.
    Existing(&'a str),
    /// Create `name` off `start` (the repo's detected default branch, for
    /// every caller today).
    New { name: &'a str, start: &'a str },
}

/// Everything the bridge asks git to do. Adding a case here is how a new git
/// capability enters the bridge; there is deliberately no "run these words"
/// escape hatch, because that is what let the four old baselines drift.
#[derive(Debug, Clone, Copy)]
pub enum Op<'a> {
    /// Clone `url` into a *new* directory `into`. The handle names the
    /// directory that will contain the checkout — the one operation whose
    /// `Git::at` is a parent rather than a repo.
    Clone { url: &'a str, into: &'a str },
    /// Ask the remote which branch its HEAD is and record it locally, so
    /// `refs/remotes/origin/HEAD` exists for default-branch detection.
    SetOriginHead,
    /// The recorded `origin/<branch>`, as `origin/…`. Local read.
    OriginHead,
    /// The branch this checkout has checked out. Local read.
    HeadBranch,
    /// The commit `HEAD` names. `short` asks git for the abbreviated form,
    /// which is what a UI shows; the full sha is what an audit record keeps,
    /// and self-update writes both — the run record names the commit its
    /// artefacts were built from, so it must not be ambiguous (#28).
    HeadCommit { short: bool },
    /// The subject line of the commit `HEAD` names. Deliberately not
    /// [`Op::Log`] with a one-commit range: `--oneline` prefixes the sha, and
    /// a caller that wants the subject alone would have to unprefix it.
    HeadSubject,
    /// Does this ref resolve? (`refs/heads/x`, `refs/remotes/origin/x`, …)
    RefExists(&'a str),
    /// Does the current branch have an upstream configured?
    UpstreamRef,
    /// The shared `.git` directory — a worktree's own `.git` is a file, so
    /// anything writing `info/exclude` has to ask for this first.
    CommonDir,
    /// The root of the checkout containing this directory. A *refusal* is the
    /// interesting half: git exits 128 with "not a git repository", which is
    /// how the Files tab answers `is_repo: false` for an ordinary directory.
    TopLevel,
    /// Porcelain working-tree status; empty output means clean.
    Status,
    /// Porcelain status with **every untracked file listed individually**.
    ///
    /// Not a flag on [`Op::Status`]: git's default (`--untracked-files=normal`)
    /// collapses a new directory to one `fresh/` entry, which is the right
    /// answer for "is this tree dirty?" and the wrong one for a file browser
    /// that has to render each new file as a row.
    StatusWithUntracked,
    /// `<code>\t<path>` per file changed between `rev` and the **working
    /// tree** — not HEAD, which is what makes one call cover "everything that
    /// would land if this branch merged". `-M`, so a rename reads as one `R`
    /// rather than a delete and an add.
    DiffNameStatus(&'a str),
    /// Unified diff of one path against `rev`.
    DiffPath { rev: &'a str, path: &'a str },
    /// Unified diff of an **untracked** file against nothing, so a file git
    /// has never seen still shows its contents as additions.
    ///
    /// Read with [`Git::probe_output`], never [`Git::run`]: `--no-index`
    /// implies `--exit-code`, so git exits 1 *because* it found the very
    /// difference being asked for.
    DiffUntracked(&'a str),
    /// Does the index know this path? A question — untracked is a legitimate
    /// answer, and the caller diffs it differently.
    IsTracked(&'a str),
    /// Every checkout of this repo, porcelain.
    Worktrees,
    /// `<left> <right>` for an `a...b` range — commits in `a` and not `b`,
    /// then the reverse. Which of those is "ahead" is the *caller's* choice
    /// of range: `gitrepo` writes `origin/…...HEAD` and reads behind-then-
    /// ahead, `pkgdraft` writes `HEAD...origin/…` and reads ahead-then-behind.
    CountAheadBehind(&'a str),
    /// Fetch `origin`. `prune` drops remote-tracking refs the remote deleted.
    Fetch { prune: bool },
    /// Fetch `origin` **with tags**, overwriting tags whose target moved. The
    /// package drafts need it and the plain fetch will not do: `aciddog-pkg
    /// package publish` writes version tags, so a draft holding a stale tag
    /// of the same name re-publishes a version that already exists.
    FetchTags,
    /// Fast-forward the checkout onto `target`, never merging. The main
    /// checkout is the agents' shared base and must not grow merge commits
    /// from a button in the UI.
    FastForward(&'a str),
    /// Create `<repo>/<rel>` as a checkout of `branch`.
    AddWorktree { rel: &'a str, branch: Branch<'a> },
    /// Remove the checkout at `<repo>/<rel>`. `force` overrides git's refusal
    /// to discard a dirty tree.
    RemoveWorktree { rel: &'a str, force: bool },
    /// Forget worktree registrations whose directory is gone.
    PruneWorktrees,
    /// Delete a branch **only if it is merged** — never `-D`. Every caller
    /// wants the refusal, so it is baked into the operation rather than left
    /// as a flag someone can pass wrong.
    DeleteBranch(&'a str),
    /// Is `branch` already contained in `onto`?
    IsAncestor { branch: &'a str, onto: &'a str },
    /// The best common ancestor of two commits, as a sha. A branch review
    /// diffs against *this*, not against the other branch's tip: the tip
    /// carries every commit the other branch gained meanwhile, none of which
    /// this branch is proposing.
    MergeBase { of: &'a str, with: &'a str },
    /// One line per commit in a range.
    Log(&'a str),
    /// The URL `origin` currently points at. Local read: the package drafts
    /// compare it with the repo the catalog says they are authoring, because
    /// a checkout whose remote was repointed must be re-cloned rather than
    /// pushed to.
    RemoteUrl,
    /// Discard every local commit and every tracked change, moving the branch
    /// onto `target`. Kept apart from [`Op::FastForward`] precisely because
    /// this one *loses work* — the two must not be reachable by flipping a
    /// flag on one operation.
    ResetHard(&'a str),
    /// Delete untracked files and directories. The other half of a discard: a
    /// hard reset leaves untracked scaffolding standing, and a draft that is
    /// "reset" while still holding half a package is not reset.
    CleanUntracked,
    /// Point `HEAD` at `refs/heads/<branch>` without touching the working
    /// tree — how a freshly cloned *empty* repo is given its branch name
    /// before there is a commit to put on it.
    SetHeadBranch(&'a str),
    /// Stage one path.
    Stage(&'a str),
    /// Commit the index as the bridge's own identity.
    ///
    /// The identity is baked in rather than passed: these commits are made by
    /// the server on nobody's behalf (initialising an empty package repo), and
    /// the machine's ambient `user.email` is either absent — which fails the
    /// commit — or belongs to whoever last configured the container. It rides
    /// as `-c`, which is legal here because an operation's argv is placed
    /// *ahead* of the subcommand, in the same window as [`Cred`]'s
    /// helper-disable.
    Commit(&'a str),
    /// Push `refspec` to `origin`. `set_upstream` records the remote branch as
    /// this branch's upstream (the first push into a repo the bridge just
    /// initialised); `follow_tags` also pushes the annotated tags reachable
    /// from it, which is how a package publish's version tag leaves the draft.
    Push {
        refspec: &'a str,
        set_upstream: bool,
        follow_tags: bool,
    },
}

impl Op<'_> {
    /// The argv after `git -C <dir>` (and after any `-c` from the credential:
    /// git only reads `-c` *before* the subcommand).
    fn args(&self) -> Vec<String> {
        let s = str::to_string;
        match self {
            Op::Clone { url, into } => vec![s("clone"), s("--"), s(url), s(into)],
            Op::SetOriginHead => vec![s("remote"), s("set-head"), s("origin"), s("-a")],
            Op::OriginHead => vec![
                s("symbolic-ref"),
                s("--quiet"),
                s("--short"),
                s("refs/remotes/origin/HEAD"),
            ],
            Op::HeadBranch => vec![s("symbolic-ref"), s("--quiet"), s("--short"), s("HEAD")],
            Op::HeadCommit { short } => {
                let mut args = vec![s("rev-parse")];
                if *short {
                    args.push(s("--short"));
                }
                args.push(s("HEAD"));
                args
            }
            Op::HeadSubject => vec![s("log"), s("-1"), s("--pretty=%s")],
            Op::RefExists(r) => vec![s("rev-parse"), s("--verify"), s("--quiet"), s(r)],
            Op::UpstreamRef => vec![s("rev-parse"), s("--abbrev-ref"), s("@{upstream}")],
            Op::CommonDir => vec![s("rev-parse"), s("--git-common-dir")],
            Op::TopLevel => vec![s("rev-parse"), s("--show-toplevel")],
            Op::Status => vec![s("status"), s("--porcelain")],
            Op::StatusWithUntracked => {
                vec![s("status"), s("--porcelain=v1"), s("--untracked-files=all")]
            }
            Op::DiffNameStatus(rev) => {
                vec![s("diff"), s("--name-status"), s("-M"), s(rev)]
            }
            // `--` before every caller-supplied path here and below: a
            // repo-relative path is data, and a leading dash must land as a
            // path rather than as an option.
            Op::DiffPath { rev, path } => vec![s("diff"), s(rev), s("--"), s(path)],
            Op::DiffUntracked(path) => {
                vec![s("diff"), s("--no-index"), s("--"), s("/dev/null"), s(path)]
            }
            Op::IsTracked(path) => {
                vec![s("ls-files"), s("--error-unmatch"), s("--"), s(path)]
            }
            Op::Worktrees => vec![s("worktree"), s("list"), s("--porcelain")],
            Op::CountAheadBehind(range) => {
                vec![s("rev-list"), s("--left-right"), s("--count"), s(range)]
            }
            Op::Fetch { prune } => {
                let mut args = vec![s("fetch")];
                if *prune {
                    args.push(s("--prune"));
                }
                args.push(s("origin"));
                args
            }
            Op::FetchTags => vec![s("fetch"), s("--tags"), s("--force"), s("origin")],
            Op::FastForward(target) => vec![s("merge"), s("--ff-only"), s(target)],
            // `--` before the path in both shapes: a worktree name is a slug
            // from a URL or a task id, and a leading dash must land as a path
            // rather than as an option.
            Op::AddWorktree { rel, branch } => match branch {
                Branch::Existing(name) => vec![s("worktree"), s("add"), s("--"), s(rel), s(name)],
                Branch::New { name, start } => vec![
                    s("worktree"),
                    s("add"),
                    s("-b"),
                    s(name),
                    s("--"),
                    s(rel),
                    s(start),
                ],
            },
            Op::RemoveWorktree { rel, force } => {
                let mut args = vec![s("worktree"), s("remove")];
                if *force {
                    args.push(s("--force"));
                }
                args.extend([s("--"), s(rel)]);
                args
            }
            Op::PruneWorktrees => vec![s("worktree"), s("prune")],
            Op::DeleteBranch(name) => vec![s("branch"), s("-d"), s(name)],
            Op::IsAncestor { branch, onto } => {
                vec![s("merge-base"), s("--is-ancestor"), s(branch), s(onto)]
            }
            Op::MergeBase { of, with } => vec![s("merge-base"), s(of), s(with)],
            Op::Log(range) => vec![s("log"), s("--oneline"), s(range)],
            Op::RemoteUrl => vec![s("remote"), s("get-url"), s("origin")],
            Op::ResetHard(target) => vec![s("reset"), s("--hard"), s(target)],
            Op::CleanUntracked => vec![s("clean"), s("-fd")],
            Op::SetHeadBranch(branch) => {
                vec![s("symbolic-ref"), s("HEAD"), format!("refs/heads/{branch}")]
            }
            // `--` before the path, as everywhere else here: the caller's
            // path is data, and a leading dash must land as a path.
            Op::Stage(path) => vec![s("add"), s("--"), s(path)],
            Op::Commit(message) => vec![
                s("-c"),
                s("user.name=Aciddog"),
                s("-c"),
                s("user.email=aciddog@localhost"),
                s("commit"),
                s("-m"),
                s(message),
            ],
            Op::Push {
                refspec,
                set_upstream,
                follow_tags,
            } => {
                let mut args = vec![s("push")];
                if *set_upstream {
                    args.push(s("-u"));
                }
                if *follow_tags {
                    args.push(s("--follow-tags"));
                }
                args.extend([s("origin"), s(refspec)]);
                args
            }
        }
    }

    /// What this operation is called in an error message and in the
    /// injection-guard log line. Not the argv: `worktree add` reads better in
    /// "git worktree add failed" than the bare `worktree` the old
    /// `args.first()` produced for all four worktree operations at once.
    fn name(&self) -> &'static str {
        match self {
            Op::Clone { .. } => "clone",
            Op::SetOriginHead => "remote set-head",
            Op::OriginHead | Op::HeadBranch => "symbolic-ref",
            Op::RefExists(_)
            | Op::UpstreamRef
            | Op::CommonDir
            | Op::TopLevel
            | Op::HeadCommit { .. } => "rev-parse",
            Op::Status | Op::StatusWithUntracked => "status",
            Op::DiffNameStatus(_) | Op::DiffPath { .. } | Op::DiffUntracked(_) => "diff",
            Op::IsTracked(_) => "ls-files",
            Op::Worktrees => "worktree list",
            Op::CountAheadBehind(_) => "rev-list",
            Op::Fetch { .. } | Op::FetchTags => "fetch",
            Op::FastForward(_) => "merge",
            Op::AddWorktree { .. } => "worktree add",
            Op::RemoveWorktree { .. } => "worktree remove",
            Op::PruneWorktrees => "worktree prune",
            Op::DeleteBranch(_) => "branch -d",
            Op::IsAncestor { .. } | Op::MergeBase { .. } => "merge-base",
            Op::Log(_) | Op::HeadSubject => "log",
            Op::RemoteUrl => "remote get-url",
            Op::ResetHard(_) => "reset --hard",
            Op::CleanUntracked => "clean",
            Op::SetHeadBranch(_) => "symbolic-ref",
            Op::Stage(_) => "add",
            Op::Commit(_) => "commit",
            Op::Push { .. } => "push",
        }
    }
}

/* --------------------------------- results -------------------------------- */

/// A git that ran and succeeded.
#[derive(Debug, Clone)]
pub struct Done {
    /// Stdout with the trailing newline off — the answer, for the operations
    /// that have one.
    ///
    /// Trailing only, never leading, and that is load-bearing: a porcelain
    /// status line's **first column is a space** when the change is unstaged,
    /// so a full `trim()` turns `" M readme.md"` into `"M readme.md"` and the
    /// caller's `line[3..]` reads the path as `"eadme.md"`. Caught by
    /// `files`' first run against a real repo (#26).
    pub out: String,
    /// Sanitized stderr. Not an error channel: git writes progress and its
    /// "From <url> / * branch …" summary there, and for `fetch` that summary
    /// *is* the output the UI shows.
    pub log: String,
}

/// A git that did not.
#[derive(Debug)]
pub enum Failure {
    /// Auth- or access-shaped, so the user's configuration is what has to
    /// change: a missing, wrong or under-scoped credential. Carries the hint
    /// and belongs on a 400, not a 500 that reads like an outage.
    Access(String),
    /// git ran and refused for some other reason.
    Refused(String),
    /// git did not answer inside the handle's timeout and was killed.
    Timeout(String),
    /// git could not be started at all.
    Spawn(String),
}

/// Auth/access-shaped failures are the user's configuration to fix, not a
/// server fault — and the hint is the useful half, because the commonest
/// version of this is a GitHub token that can read packages but not source.
///
/// Matching on stderr text is unlovely and is the only option: git reports
/// every one of these as exit 128.
fn classify(op: &str, output: String) -> Failure {
    const ACCESS_MARKS: &[&str] = &[
        "could not read Username",
        "could not read Password",
        "Authentication failed",
        "Permission denied",
        "Repository not found",
        "Host key verification failed",
        "terminal prompts disabled",
    ];
    if ACCESS_MARKS.iter().any(|mark| output.contains(mark)) {
        return Failure::Access(format!(
            "git {op} was refused access: {output}\nPrivate repositories need a git \
             credential that can read them — for GitHub tokens that means `repo` scope \
             (classic) or Contents read access (fine-grained); a read:packages-only token \
             cannot clone source."
        ));
    }
    Failure::Refused(format!("git {op} failed: {output}"))
}

/* --------------------------------- running -------------------------------- */

/// One git invocation, minus the operation: where it runs, what it
/// authenticates with, how long it may take.
///
/// Curried rather than a single four-argument call because the three halves
/// have different lifetimes at every call site — a handler resolves the
/// directory and the credential once and then runs several operations against
/// them, and `default_branch` alone runs up to eight.
#[derive(Debug, Clone, Copy)]
pub struct Git<'a> {
    dir: &'a Path,
    cred: Cred<'a>,
    timeout: Duration,
}

impl<'a> Git<'a> {
    /// git in `dir` — a checkout, or (for [`Op::Clone`] alone) the directory
    /// the checkout is about to appear in. Ambient credentials, local leash.
    pub fn at(dir: &'a Path) -> Self {
        Git {
            dir,
            cred: Cred::AMBIENT,
            timeout: FAST_TIMEOUT,
        }
    }

    pub fn cred(self, cred: Cred<'a>) -> Self {
        Git { cred, ..self }
    }

    /// Widen (or narrow) the leash — the network ops take the configured
    /// package timeout, which is minutes rather than seconds.
    pub fn timeout(self, timeout: Duration) -> Self {
        Git { timeout, ..self }
    }

    /// Run `op`, and read a non-zero exit as a failure worth classifying.
    /// This is the path every caller wants unless the operation is a
    /// question — see [`Git::probe`].
    pub async fn run(&self, op: Op<'_>) -> Result<Done, Failure> {
        let out = self.output(&op).await?;
        if !out.status.success() {
            // stderr first: it is where git says why, and the two streams are
            // merged because some subcommands report on stdout.
            let mut all = out.stderr;
            all.extend_from_slice(&out.stdout);
            return Err(classify(op.name(), sanitize_cli_output(&all)));
        }
        Ok(Done {
            out: String::from_utf8_lossy(&out.stdout).trim_end().to_string(),
            log: sanitize_cli_output(&out.stderr),
        })
    }

    /// Run `op` as a yes/no question: `Ok(true)` when git exited 0.
    ///
    /// Deliberately *not* the classified path, because for these operations a
    /// non-zero exit is the answer and not a fault — "that ref does not
    /// exist", "that branch is not merged", "that branch would not delete
    /// cleanly, so leave it". Turning those into errors is what would force a
    /// caller back to a raw `Output`, which is how three call sites in
    /// `gitrepo` came to bypass classification in the first place. A git that
    /// could not be started, or that hung, is still an error here.
    pub async fn probe(&self, op: Op<'_>) -> Result<bool, Failure> {
        Ok(self.output(&op).await?.status.success())
    }

    /// [`Git::probe`]'s contract with the *output* kept: the exit code is part
    /// of the answer rather than a fault, and so is what git printed.
    ///
    /// One operation needs both halves and neither of the two readers above
    /// gives them: [`Op::DiffUntracked`] exits 1 **precisely when it found the
    /// difference being asked for**, so `run` would classify the successful
    /// case as a failure and `probe` would throw the diff away. Reserved for
    /// operations whose documentation says they behave that way — for anything
    /// else a non-zero exit is a refusal and wants `run`, which classifies it.
    pub async fn probe_output(&self, op: Op<'_>) -> Result<Done, Failure> {
        let out = self.output(&op).await?;
        Ok(Done {
            out: String::from_utf8_lossy(&out.stdout).trim_end().to_string(),
            log: sanitize_cli_output(&out.stderr),
        })
    }

    async fn output(&self, op: &Op<'_>) -> Result<std::process::Output, Failure> {
        // The seal hands the builder back only inside this closure, so the
        // command is spawned or dropped and never handed on for a late `env`.
        // The `async move` is what keeps it alive across the await: `output`
        // borrows the builder, and a closure returning that future directly
        // would be returning a borrow of its own local.
        let run =
            build(self.dir, op, self.cred).spawn_with(|mut cmd| async move { cmd.output().await });
        match tokio::time::timeout(self.timeout, run).await {
            Ok(out) => out.map_err(|e| Failure::Spawn(format!("run git {}: {e}", op.name()))),
            Err(_) => Err(Failure::Timeout(format!(
                "git {} timed out after {:?}",
                op.name(),
                self.timeout
            ))),
        }
    }
}

/// The whole baseline, in one place, applied to every git the bridge runs.
///
/// - `GIT_TERMINAL_PROMPT=0` — a missing credential must fail in
///   milliseconds. Without it git blocks on a prompt nobody can answer and
///   the caller sits on it until the timeout.
/// - `env_remove(GIT_ASKPASS)` / `env_remove(SSH_ASKPASS)` — whatever the
///   *bridge process* inherited must not answer for a repo it knows nothing
///   about, silently authenticating one workspace's fetch as another
///   identity. Applied before `cred.vars`, so an https credential's own
///   askpass still lands (see [`Cred::env`]).
/// - `stdin(null)` — belt to the prompt-disable braces: nothing git or its
///   transports spawn can consume the bridge's stdin or block reading it.
/// - `kill_on_drop` — the timeout below drops this future, and without it the
///   git behind a hung fetch keeps running (and keeps its lock) for as long
///   as its transport takes to give up.
/// - the guard, **last** — see below. Since #40 that is not an ordering this
///   function has to remember: it returns a *sealed* command, so a caller (or a
///   later line of this function) that wanted to add an environment pair after
///   the guard would not compile.
fn build(
    dir: &Path,
    op: &Op<'_>,
    cred: Cred<'_>,
) -> crate::gitcred::Sealed<tokio::process::Command> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C").arg(dir);
    // git only reads `-c` before the subcommand, so helper-disabling has to
    // go in here rather than anywhere the operation could put it.
    if cred.helpers == Helpers::Disabled {
        cmd.args(["-c", "credential.helper="]);
    }
    cmd.args(op.args())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .kill_on_drop(true)
        .stdin(Stdio::null());
    for (k, v) in cred.vars {
        cmd.env(k, v);
    }
    // Last, after every env pair is on the command, because the guard's
    // subject is the *effective* child environment (inherited ∪ applied) and
    // not the vector any one site built. This is git itself, so a malformed
    // inherited `GIT_CONFIG_*` set costs the bridge its own clone/fetch/pull/
    // push rather than an agent's — and the bridge's `/proc/PID/environ` is
    // root-only, which is exactly why that could never be ruled out
    // (t-51e53d5a3f64). Nothing above clears the set: credential vars carry
    // no `GIT_CONFIG_*` at all (that is `gitrepo::CredEnv::as_env_pairs`, for
    // children that run git themselves), so whatever the bridge inherited
    // reaches git untouched.
    //
    // Which is also why nothing here names an injected set for the log: this
    // site injects none. `cred.vars` used to be passed for that line and could
    // never produce one, since the injection log keys on `GIT_CONFIG_COUNT`
    // (#40).
    crate::gitcred::seal(cmd, &format!("bridge git {}", op.name()))
}

/// Fixture git for the suites that need a real repo to run operations
/// against — this module's, `files`', `gitrepo`'s and `selfupdate`'s.
///
/// Setting a repo up is not a bridge operation: `init`, `checkout -b` and
/// `stash` are things a *test* does, so this deliberately takes an argv rather
/// than an [`Op`] and never grows one. It lives here, beside the runner,
/// because two suites had written the identical helper and a second copy of a
/// fixture is how it drifts from the thing it stands in for (#26).
///
/// That drift is not hypothetical, which is why the last copy is gone rather
/// than merely noted: `gitrepo`'s went unguarded for months and only picked
/// the `GIT_CONFIG_*` guard up in t-51e53d5a3f64, one commit at a time, while
/// this text already claimed every fixture had it.
///
/// The `GIT_CONFIG_*` guard is not belt and braces: these helpers are why a
/// truncated set in the *test runner's own* environment reddened 18 suites and
/// read as a code regression, which is half of what sent t-51e53d5a3f64's
/// triage the wrong way. A test that fails because of the shell it was started
/// from is a test that lies.
#[cfg(test)]
pub(crate) mod fixture {
    use std::path::Path;

    /// Run it and hand back the whole [`Output`](std::process::Output): the
    /// caller decides what a failure means. `gitrepo`'s sweep tests are why
    /// this is the primitive and [`sh_git`] the wrapper — one reads a tip sha
    /// off `rev-parse` stdout, another asserts a `cat-file -e` *fails* to
    /// prove a reaped commit is unreachable — and an assert in here would take
    /// both away.
    pub(crate) async fn sh_git_out(dir: &Path, args: &[&str]) -> std::process::Output {
        let mut cmd = tokio::process::Command::new("git");
        cmd.arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t");
        crate::gitcred::seal(cmd, "fixture git")
            .spawn_with(|mut cmd| async move { cmd.output().await })
            .await
            .unwrap()
    }

    /// The usual form: a fixture step that fails the test with git's own
    /// stderr rather than leaving a later assertion to report the damage.
    pub(crate) async fn sh_git(dir: &Path, args: &[&str]) {
        let out = sh_git_out(dir, args).await;
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repo with one commit on `main`.
    pub(crate) async fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        sh_git(dir, &["init", "-q", "-b", "main"]).await;
        std::fs::write(dir.join("readme.md"), "hello\n").unwrap();
        sh_git(dir, &["add", "."]).await;
        sh_git(dir, &["commit", "-q", "-m", "init"]).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every operation, so the baseline assertion below covers all of them
    /// rather than the three someone thought of. The `match` is the tripwire:
    /// a new variant stops this compiling until it is listed, and the list is
    /// two lines from the vector.
    fn every_op() -> Vec<Op<'static>> {
        let ops = vec![
            Op::Clone {
                url: "https://example.com/r.git",
                into: "r",
            },
            Op::SetOriginHead,
            Op::OriginHead,
            Op::HeadBranch,
            Op::HeadCommit { short: true },
            Op::HeadCommit { short: false },
            Op::HeadSubject,
            Op::RefExists("refs/heads/main"),
            Op::UpstreamRef,
            Op::CommonDir,
            Op::TopLevel,
            Op::Status,
            Op::StatusWithUntracked,
            Op::DiffNameStatus("abc123"),
            Op::DiffPath {
                rev: "HEAD",
                path: "src/main.rs",
            },
            Op::DiffUntracked("fresh.txt"),
            Op::IsTracked("src/main.rs"),
            Op::Worktrees,
            Op::CountAheadBehind("origin/main...HEAD"),
            Op::Fetch { prune: true },
            Op::Fetch { prune: false },
            Op::FetchTags,
            Op::FastForward("@{upstream}"),
            Op::AddWorktree {
                rel: ".tree/x",
                branch: Branch::Existing("x"),
            },
            Op::AddWorktree {
                rel: ".tree/x",
                branch: Branch::New {
                    name: "x",
                    start: "main",
                },
            },
            Op::RemoveWorktree {
                rel: ".tree/x",
                force: false,
            },
            Op::RemoveWorktree {
                rel: ".tree/x",
                force: true,
            },
            Op::PruneWorktrees,
            Op::DeleteBranch("x"),
            Op::IsAncestor {
                branch: "x",
                onto: "refs/heads/main",
            },
            Op::MergeBase {
                of: "HEAD",
                with: "origin/main",
            },
            Op::Log("main..x"),
            Op::RemoteUrl,
            Op::ResetHard("origin/main"),
            Op::CleanUntracked,
            Op::SetHeadBranch("main"),
            Op::Stage("repo.wcl"),
            Op::Commit("init"),
            Op::Push {
                refspec: "HEAD:main",
                set_upstream: true,
                follow_tags: false,
            },
            Op::Push {
                refspec: "HEAD",
                set_upstream: false,
                follow_tags: true,
            },
        ];
        for op in &ops {
            match op {
                Op::Clone { .. }
                | Op::SetOriginHead
                | Op::OriginHead
                | Op::HeadBranch
                | Op::HeadCommit { .. }
                | Op::HeadSubject
                | Op::RefExists(_)
                | Op::UpstreamRef
                | Op::CommonDir
                | Op::TopLevel
                | Op::Status
                | Op::StatusWithUntracked
                | Op::DiffNameStatus(_)
                | Op::DiffPath { .. }
                | Op::DiffUntracked(_)
                | Op::IsTracked(_)
                | Op::Worktrees
                | Op::CountAheadBehind(_)
                | Op::Fetch { .. }
                | Op::FetchTags
                | Op::FastForward(_)
                | Op::AddWorktree { .. }
                | Op::RemoveWorktree { .. }
                | Op::PruneWorktrees
                | Op::DeleteBranch(_)
                | Op::IsAncestor { .. }
                | Op::MergeBase { .. }
                | Op::Log(_)
                | Op::RemoteUrl
                | Op::ResetHard(_)
                | Op::CleanUntracked
                | Op::SetHeadBranch(_)
                | Op::Stage(_)
                | Op::Commit(_)
                | Op::Push { .. } => {}
            }
        }
        ops
    }

    fn argv(cmd: &tokio::process::Command) -> Vec<String> {
        cmd.as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    fn envs(cmd: &tokio::process::Command) -> Vec<(String, Option<String>)> {
        cmd.as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect()
    }

    /// The structural half of the baseline: no operation can be built without
    /// it, and the `-C <dir>` prefix is what confines an operation to the repo
    /// the caller named rather than the bridge's own cwd.
    ///
    /// `stdin` and `kill_on_drop` are not readable back off a `Command` at
    /// all — `std::process::Command` exposes no getter for either — so they
    /// are asserted behaviourally instead, in the two tests below.
    #[test]
    fn every_operation_is_built_from_one_hermetic_baseline() {
        let dir = Path::new("/w/repo");
        for op in every_op() {
            let cmd = build(dir, &op, Cred::AMBIENT);
            let label = op.name();
            assert_eq!(cmd.as_std().get_program(), "git", "{label}");
            let args = argv(&cmd);
            assert_eq!(
                &args[..2],
                &["-C".to_string(), "/w/repo".to_string()],
                "{label}"
            );
            // The operation's own argv, verbatim and complete — nothing here
            // rewrites or drops a word.
            assert_eq!(&args[2..], op.args().as_slice(), "{label}");
            let env = envs(&cmd);
            assert!(
                env.contains(&("GIT_TERMINAL_PROMPT".into(), Some("0".into()))),
                "{label}: {env:?}"
            );
            // `None` is a removal: whatever the bridge inherited must not
            // answer a prompt on this repo's behalf.
            assert!(
                env.contains(&("GIT_ASKPASS".into(), None)),
                "{label}: {env:?}"
            );
            assert!(
                env.contains(&("SSH_ASKPASS".into(), None)),
                "{label}: {env:?}"
            );
        }
    }

    /// Helper-disabling is config, not a secret, so it is the one thing that
    /// rides in argv — and it only works ahead of the subcommand.
    #[test]
    fn disabling_helpers_lands_before_the_subcommand() {
        let dir = Path::new("/w/repo");
        let ambient = argv(&build(dir, &Op::Fetch { prune: true }, Cred::AMBIENT));
        assert_eq!(ambient, ["-C", "/w/repo", "fetch", "--prune", "origin"]);

        let vars = vec![("GIT_ASKPASS".to_string(), "/store/askpass.sh".to_string())];
        let cmd = build(
            dir,
            &Op::Fetch { prune: true },
            Cred::env(&vars).without_helpers(),
        );
        assert_eq!(
            argv(&cmd),
            [
                "-C",
                "/w/repo",
                "-c",
                "credential.helper=",
                "fetch",
                "--prune",
                "origin"
            ]
        );
        // And the credential's own askpass survives the baseline's removal —
        // the removal is about the *inherited* one. Get this order wrong and
        // an https credential can never answer git's prompt.
        assert!(envs(&cmd).contains(&(
            "GIT_ASKPASS".to_string(),
            Some("/store/askpass.sh".to_string())
        )));
        // A credential that does not ask for it leaves helpers alone: an ssh
        // key authenticates through GIT_SSH_COMMAND, which no helper shadows.
        assert!(!argv(&build(dir, &Op::Status, Cred::env(&vars))).contains(&"-c".to_string()));

        // An *operation* may carry `-c` of its own, and it lands in the same
        // pre-subcommand window — which is the whole reason the commit
        // identity can live in `Op::Commit` rather than in a caller's argv.
        assert_eq!(
            argv(&build(
                dir,
                &Op::Commit("m"),
                Cred::env(&vars).without_helpers()
            )),
            [
                "-C",
                "/w/repo",
                "-c",
                "credential.helper=",
                "-c",
                "user.name=Aciddog",
                "-c",
                "user.email=aciddog@localhost",
                "commit",
                "-m",
                "m"
            ]
        );
    }

    /* ----- behavioural: a real git in a temp directory ----- */

    /// A stand-in for `ssh`, installed through the credential's own
    /// `GIT_SSH_COMMAND`, that records what git handed it and then does
    /// `tail`. It is how this suite observes the *effective* child — the
    /// thing the baseline is actually about — without a network, a server or
    /// a fake git.
    ///
    /// `$PPID` is not reliably git (git runs the ssh command through a shell,
    /// which may or may not `exec`), so it walks up the process tree to the
    /// nearest ancestor actually named `git` and reports about that one.
    fn ssh_spy(path: &Path, dump: &Path, tail: &str) -> Vec<(String, String)> {
        let script = format!(
            "#!/bin/sh\n\
             p=$PPID\n\
             n=0\n\
             while [ \"$p\" != \"1\" ] && [ \"$n\" -lt 12 ]; do\n\
             \x20 [ \"$(cat /proc/$p/comm 2>/dev/null)\" = git ] && break\n\
             \x20 p=$(sed -n 's/^PPid:[[:space:]]*//p' /proc/$p/status 2>/dev/null)\n\
             \x20 [ -z \"$p\" ] && break\n\
             \x20 n=$((n+1))\n\
             done\n\
             {{ echo \"GITPID=$p\"\n\
             \x20 echo \"GITSTDIN=$(readlink /proc/$p/fd/0 2>/dev/null)\"\n\
             \x20 env; }} > {dump}\n\
             {tail}\n",
            dump = dump.display(),
        );
        // Written from a child, not from this process: git execs this, and a
        // write handle open here for microseconds is copied into every child
        // another test thread spawns in that window, which is what makes the
        // exec fail ETXTBSY (#22).
        crate::config::testing::write_executable(path, &script);
        vec![("GIT_SSH_COMMAND".to_string(), path.display().to_string())]
    }

    /// The assertion the four hand-kept baselines never had: what git *really*
    /// runs with. Everything above is a `Command` we built and read back;
    /// this is a git process that started, and an environment observed from
    /// inside its own child.
    ///
    /// Hermetic despite the URL: `GIT_SSH_COMMAND` replaces ssh entirely, so
    /// `nowhere.invalid` is never resolved and nothing leaves the machine.
    #[tokio::test]
    async fn the_baseline_reaches_the_real_child() {
        let temp = tempfile::tempdir().unwrap();
        let dump = temp.path().join("dump");
        let vars = ssh_spy(&temp.path().join("spy.sh"), &dump, "exit 1");

        let failed = Git::at(temp.path())
            .cred(Cred::env(&vars))
            .run(Op::Clone {
                url: "ssh://git@nowhere.invalid/x.git",
                into: "c",
            })
            .await;
        assert!(failed.is_err(), "the spy is not a real ssh");

        let dump = std::fs::read_to_string(&dump).expect("git ran the spy");
        let lines: Vec<&str> = dump.lines().collect();
        // Prompts off, so a repo with no usable credential fails in
        // milliseconds instead of blocking on a question nobody can answer.
        assert!(
            lines.contains(&"GIT_TERMINAL_PROMPT=0"),
            "prompts were not disabled: {dump}"
        );
        // Neither askpass reached the child, so nothing the bridge inherited
        // can authenticate a workspace repo as some other identity.
        assert!(
            !lines.iter().any(|l| l.starts_with("GIT_ASKPASS=")),
            "an inherited GIT_ASKPASS reached git: {dump}"
        );
        assert!(
            !lines.iter().any(|l| l.starts_with("SSH_ASKPASS=")),
            "an inherited SSH_ASKPASS reached git: {dump}"
        );
        // And git's own stdin is /dev/null — the only way to see this, since
        // a `Command`'s stdin cannot be read back.
        assert!(
            lines.contains(&"GITSTDIN=/dev/null"),
            "git's stdin was not /dev/null: {dump}"
        );
        // The credential's own env pair did land, or the three assertions
        // above would be vacuous (git would never have run the spy).
        assert!(lines.iter().any(|l| l.starts_with("GIT_SSH_COMMAND=")));
    }

    /// The other two halves of the baseline that a `Command` cannot report:
    /// a git that stops answering is abandoned on a deadline, and the process
    /// behind it is killed rather than left holding the repo.
    #[tokio::test]
    async fn a_wedged_git_is_timed_out_and_killed() {
        let temp = tempfile::tempdir().unwrap();
        let dump = temp.path().join("dump");
        let vars = ssh_spy(&temp.path().join("spy.sh"), &dump, "sleep 5");

        let started = std::time::Instant::now();
        let failure = Git::at(temp.path())
            .cred(Cred::env(&vars))
            .timeout(Duration::from_millis(800))
            .run(Op::Clone {
                url: "ssh://git@nowhere.invalid/x.git",
                into: "c",
            })
            .await
            .unwrap_err();

        assert!(matches!(failure, Failure::Timeout(_)), "{failure:?}");
        // The deadline is the deadline: without one this waits on the ssh
        // transport for as long as it feels like taking.
        assert!(started.elapsed() < Duration::from_secs(4), "{failure:?}");

        // kill_on_drop: dropping the timed-out future must take git with it.
        // The spy is a grandchild and survives — it is git's own pid that
        // has to be gone (or a zombie awaiting tokio's reaper), and without
        // the setting it would still be sitting in `sleep 5`.
        let pid = std::fs::read_to_string(&dump)
            .expect("git ran the spy")
            .lines()
            .find_map(|l| l.strip_prefix("GITPID=").map(str::to_string))
            .expect("the spy found git")
            .trim()
            .to_string();
        let alive = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                // state is the first field after the parenthesised comm
                .and_then(|s| {
                    s.rsplit_once(')')
                        .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_string))
                })
                .is_some_and(|state| state != "Z")
        };
        for _ in 0..30 {
            if !alive() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("git {pid} outlived the dropped future");
    }

    #[tokio::test]
    async fn run_answers_with_output_and_probe_answers_with_a_bool() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("r");
        fixture::repo(&repo).await;
        let git = Git::at(&repo);

        assert_eq!(git.run(Op::HeadBranch).await.unwrap().out, "main");
        // A clean tree is empty output, not an error.
        assert!(git.run(Op::Status).await.unwrap().out.is_empty());

        // The self-update run record's two halves (#28): the abbreviation is
        // a prefix of the full sha, and the subject is the message alone —
        // no sha in front of it, which is what `Op::Log` would have given.
        let full = git.run(Op::HeadCommit { short: false }).await.unwrap().out;
        let short = git.run(Op::HeadCommit { short: true }).await.unwrap().out;
        assert_eq!(full.len(), 40, "{full}");
        assert!(
            short.len() < full.len() && full.starts_with(&short),
            "{short}"
        );
        assert_eq!(git.run(Op::HeadSubject).await.unwrap().out, "init");

        // And a dirty one keeps porcelain's **first column**, which is a
        // space when the change is unstaged. `Done::out` trims the end only
        // for exactly this: a full `trim()` here leaves "M readme.md", and the
        // caller reading `line[3..]` gets a path missing its first letter
        // (#26).
        std::fs::write(repo.join("readme.md"), "changed\n").unwrap();
        assert_eq!(git.run(Op::Status).await.unwrap().out, " M readme.md");

        // A question: both answers are `Ok`, because a non-zero exit here is
        // git telling us "no", not git failing.
        assert!(git.probe(Op::RefExists("refs/heads/main")).await.unwrap());
        assert!(!git.probe(Op::RefExists("refs/heads/nope")).await.unwrap());

        // The same non-answer through `run` is a failure with git's own words
        // in it, classified as an ordinary refusal.
        match git.run(Op::Log("refs/heads/nope")).await.unwrap_err() {
            Failure::Refused(m) => assert!(m.starts_with("git log failed: "), "{m}"),
            other => panic!("expected Refused, got {other:?}"),
        }
    }

    /// The third reader, and the operation that forced it: `--no-index`
    /// implies `--exit-code`, so a diff that *found* something exits 1. `run`
    /// would report the answer as a refusal; `probe` would report `false` and
    /// discard the diff.
    #[tokio::test]
    async fn an_untracked_diff_survives_its_own_non_zero_exit() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("r");
        fixture::repo(&repo).await;
        std::fs::write(repo.join("fresh.txt"), "new\n").unwrap();
        let git = Git::at(&repo);

        // git knows nothing about it yet — the question that picks the reader.
        assert!(!git.probe(Op::IsTracked("fresh.txt")).await.unwrap());
        assert!(git.probe(Op::IsTracked("readme.md")).await.unwrap());

        let diff = git
            .probe_output(Op::DiffUntracked("fresh.txt"))
            .await
            .unwrap();
        assert!(diff.out.contains("+new"), "{}", diff.out);
        // And the same operation through `run` is what this method exists to
        // avoid: the answer, reported as a failure.
        assert!(git.run(Op::DiffUntracked("fresh.txt")).await.is_err());
    }

    #[test]
    fn access_shaped_failures_carry_a_credential_hint() {
        let denied = classify(
            "clone",
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled"
                .into(),
        );
        match denied {
            Failure::Access(m) => {
                assert!(m.contains("refused access"));
                // The hint is the point: the commonest cause is a token that
                // can read packages but not source.
                assert!(m.contains("read:packages-only"));
            }
            other => panic!("expected Access, got {other:?}"),
        }
        for stderr in [
            "remote: Authentication failed",
            "git@github.com: Permission denied (publickey).",
            "ERROR: Repository not found.",
            "Host key verification failed.",
        ] {
            assert!(
                matches!(classify("fetch", stderr.into()), Failure::Access(_)),
                "{stderr}"
            );
        }
        assert!(matches!(
            classify("clone", "fatal: repository corrupted".into()),
            Failure::Refused(_)
        ));
    }
}
