# chonkstore

chonkstore keeps data that is too large for git in a bucket, where every object is named by the
sha256 of its bytes. Git holds small lock files that say which objects a commit needs. It is a
library and a command for any project with such data, such as training corpora.

## Repository layout

<!-- keep this up-to-date and relevant -->

```
chonkstore/
  AGENTS.md            <- you are here
  Makefile             <- every build, test and check; `make help` lists the targets
  Cargo.toml           <- the workspace: shared dependency versions and lints
  crates/              <- the crates of the workspace
  clippy.toml          <- settings for the lints Cargo.toml turns on
  rustfmt.toml         <- how rustfmt formats the Rust
  sgconfig.yml         <- where ast-grep finds the custom lints
  lints/               <- those lints, one rule a file, and the test cases of each
  deny.toml            <- what cargo-deny allows of the dependencies
  .typos.toml          <- what the spell check leaves alone
  .agents/deslag.toml  <- which prose deslag lints, and its limits
  tomlfmt.toml         <- how cargo-sort formats every Cargo.toml
  scripts/             <- build, lint and utility scripts
  docs/design/         <- design docs
  .agents/skills/      <- agent skills, the source of truth; every name starts with chonkstore-
  .claude/skills       <- symlink to .agents/skills
```

## Build

`make help` lists the targets. `make ci` is the gate CI runs: preflight, check, build, test-fast.
`make preflight` reports what must be installed by hand. `make fix` applies the automatic fixes. The
`/chonkstore-build-doctrine` skill governs the Makefile, `scripts/`, CI and dependencies; read it before
changing any of them.

## Skills

- `/chonkstore-build-doctrine`: the build system, Makefile, scripts, CI, dependencies.
- `/chonkstore-rust-doctrine`: the Rust coding philosophy.
- `/chonkstore-test-doctrine`: which tests to write, keep and run.
- `/chonkstore-release`: releasing a version.
- `/chonkstore-comments`: code comments and doc comments.
- `/chonkstore-gh-pr`, `/chonkstore-gh-pr-comment`, `/chonkstore-gh-pr-review`, `/chonkstore-gh-issue`: writing on GitHub.

## Rules

- Run git as `git -C <path>` and gh with `--repo webern/chonkstore`.
- Commits, PRs, issues and comments should not be tagged and attributed by the AI harness. Claude
  code is the worst about this. I do not want Co-Authored by Claude, or Claude Code harness links in
  my GitHub PRs.

Docs that have `llm-edit: false` in their frontmatter, are not to be edited without explicit user
authorization. Inside the doc, sections may be marked like this to turn it on or off:

```markdown
It may be that llm-edit=false here

<llm-edit value="true">

LLMs should edit this part!

</llm-edit>

Now it's llm-edit=false again!
```
