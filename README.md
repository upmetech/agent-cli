# Agent CLI

A Rust command-line tool for keeping development workspaces consistent and checking the health of their Git repositories. The checks run without an AI model. Agents can use the findings and recommendations to investigate problems.

## Getting started

The installer becomes available after this change lands on main and the first
stable Agent CLI release is published. Both `sync` and `doctor` also need an
approved [Agent Workspace release](https://github.com/upmetech/agent-workspace/releases).

On macOS ARM64 or Linux x86_64 with curl and either sha256sum or shasum, run:

```sh
curl -fsSL https://raw.githubusercontent.com/upmetech/agent-cli/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
agent-cli --version
```

The installer selects the native binary from the latest stable
[Agent CLI release](https://github.com/upmetech/agent-cli/releases), checks its
SHA-256 against checksums.txt from that release and replaces
`~/.local/bin/agent-cli` atomically. It needs no sudo, Rust or Python. Add
the export to your shell profile if needed. If a release changes during a
download, retry the installation.

This method trusts the installer on main and the GitHub release publisher.
For independent verification, review the installer before running it or
download the exact binary named by the approved Agent Workspace engine pin,
compare its SHA-256 with that pin and install it manually as `agent-cli`.

Start in an empty project directory.

```sh
agent-cli sync
agent-cli doctor
agent-cli doctor --full --jobs 6 --heavy-jobs 2
```

Sync installs the reference and creates agent.toml. Edit .agents/rules/project.md for project instructions. Add custom skills in their own directories under .agents/skills. Doctor lists those directories without reading their content. Changes to managed files can be overwritten by sync. Back up intentional changes before running it. On a first installation, resolve conflicting files before retrying. Do not edit the installed workspace version by hand.

## Project settings

Keep the workspace version written by sync. This example shows optional settings and their placement.

```toml
[workspace]
version = "0.1.0"
additional_directories = ["design"]
additional_files = ["NOTES.md"]

[project]
name = "demo"
language = "en"

[execution]
jobs = 6
heavy_jobs = 2

[git]
stale_branch_days = 14
stale_worktree_days = 14
```

Languages are en and ru. Technical details and command output can remain in English. Omit execution limits for CPU-based defaults. Command-line values override project settings.

For repository checks, authenticate with `gh auth login`. Add the approved array of `[[repositories]]` entries to the root file, each with a local name under src and a canonical HTTPS GitHub URL. The complete list must match the private upmetech/upme-project registry on its default branch. The current build supports that registry only. An empty workspace needs no private access. Use `agent-cli doctor --repo NAME` to restrict the run to one registered clone.

Each repository has its own agent.toml with a [template] table. Set repository to "upmetech/upme-service-template" and version to the current stable version without the v prefix. Alternatively use enabled = false with a nonempty reason for an approved exception. The local profile must match the default branch.

## What runs

- Doctor checks layout, standard skills, Git worktrees, branches and pull requests. It never cleans up Git state. It runs `make verify-template` for templated repositories. There is no automatic fallback to a full build.
- With `--full`, Doctor runs `make verify` instead. This target must include template checks where applicable. Only these full jobs consume the heavy job budget.
- Each run writes report.html and report.json under tmp/doctor in a unique directory. A full Make run can write optional structured results to AGENT_REPORT_PATH using [the schema](schema/verify.schema.json). A passing JSON document cannot override a failing exit status.
- Exit codes are 0 for no errors, 1 for diagnostic errors and 2 for a critical or invocation failure. Check warnings and NOT RUN entries for incomplete coverage.

## Checking an Agent Workspace candidate

From the root of an Agent Workspace checkout, run `agent-cli check-reference`.
This offline command checks required documents, skill headers, layout, versions
and digest fields. It accepts `UNRELEASED` during development. Before publishing,
run `agent-cli check-reference --release` to require both lowercase SHA-256
digests. Verify the values against the approved binaries independently.
The command reads local files only. It cannot install a candidate or change
the release used by `sync` or `doctor`.

In a registered workspace both Doctor modes use the same candidate checks for
the verified `upmetech/agent-workspace` repository and keep the Git audit.
That repository needs no Makefile. Other repositories follow the Make rules above.

## Trust boundaries

`sync` and `doctor` require a live stable release check. The workspace release pins both engine binaries by SHA-256. A mismatch triggers a verified replacement and a single restart. There is no project override for trusted sources. Protect release tags and default branches and require independent approval before publishing.

The engine compares the Makefile with the approved template or exempt repository before invoking Make. Verification uses a disposable checkout, a reduced environment and no Makefile.project. Symlinks and submodules can prevent verification. **Only run checks on trusted source code.** Build scripts and tests can execute code with your account's permissions. Review local logs before sharing them.

## Development

Use stable Rust with rustfmt and Clippy, Git, Make and a POSIX shell. Run `make verify` for formatting, lint, tests and a debug build. Optionally set REFERENCE_TEST_TREE to the absolute path of an Agent Workspace checkout to exercise the two-project test with its files. The variable is used only by tests.

Run `make package` on macOS ARM64 or Linux x86_64 with shasum installed.
The native binary and its digest are produced locally under the Cargo release
directory. Local packaging never publishes.

## Release process

Pull requests to main and pushes to main run the native checks on macOS
ARM64 and Ubuntu 22.04 x86_64. Download the `distribution` artifact from the
workflow run to inspect both binaries and checksums.txt. Restore executable
permissions with chmod after unzipping. PR artifacts are for testing only.

After independent maintainer approval, push a protected stable tag such as
`v0.1.0` pointing to the approved commit on main. The workflow requires
both native builds to report the tagged Cargo version. It checks the hashes
again before publishing these three files to GitHub Releases:

- `agent-cli-darwin-arm64`
- `agent-cli-linux-amd64`
- `checksums.txt`

Only the tag publication job requests write access. Restrict creation,
movement and deletion of release tags to authorized maintainers. After
publication, verify the binaries independently, pin their hashes and engine
version in Agent Workspace and approve its release separately. Existing
installations follow the approved workspace pin, so coordinate the two
releases to avoid a temporary return to the previous engine version.

Licensed under [Apache-2.0](LICENSE).
