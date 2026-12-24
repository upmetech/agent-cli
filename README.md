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

## Local architecture graph

Run from the workspace root. `agent-cli graph build --json` reads the local
agent.toml inventory, or an explicit `--registry src/registry/agent.toml`.
If both are present their repositories must match. This command trusts
the local project owner and checks selected local origins. It does not
contact a registry, download a release or execute the indexed projects.
Use `--config` for a graph.toml outside the registry directory but within
this workspace. Example configuration:

```toml
[[services]]
key = "sales"
repo = "sales"
contracts = ["api.yaml"]
generator = "clients.yaml"
clients = { stock = "inventory" }

[[services]]
key = "inventory"
repo = "warehouse"
contracts = ["swagger.json"]
```

The generator file maps client names to repository-relative contract paths
under `clients`. An unused contract produces DECLARES_CLIENT only. To record
a reviewed server call use a `[[calls]]` block with from (operation ID),
target (service key), method, path, reason and sources (array of repo,
file, 1-based line and SHA-256 hash objects). A changed source invalidates
the call. Use an `[excluded]` map of repository names to reasons for projects
outside scope. Only listed files and local references are considered.

Use `graph status` for freshness, `graph show ID --depth 2` for outgoing
links, `graph show ID --view services` for service counts, `graph callers ID`
for inbound calls and `graph coverage` for diagnostics. Queries refresh the
index. `graph verify` compares incremental and clean reconstruction in memory
without publishing. Supply `--checkout NAME=src/worktrees/PATH` for each
linked checkout and repeat the same options on each command. Keep
`.agent/graph/` private and untracked. Cache entries are derived from
local working files, including uncommitted changes. A full result covers
only supported constructs in the selected files. Exit 0 means success,
1 means partial, truncated, stale, missing status or verification mismatch,
2 means invalid input or failure. Use `--json` for machine-readable evidence.

### Offline screen waterfall

Run `agent-cli graph visualize --screen ItemScreen` with the same registry,
config and checkout options as a graph build. Pass an exact class name or
a full screen ID from the build if multiple apps use the same name.
Open the printed path in a browser. Each run refreshes the index and
atomically replaces that screen's HTML in the private `.agent/graph/`
directory. Reload the page after rerunning the command.

Choose an action and expand rows for source locations, API contracts and
local table columns. Bars show depth along shared evidence paths. They
carry no runtime timing or execution order. The scope includes two hops from the screen,
then recorded database accesses from called operations, with a 100-node cap. An action without resolved edges
may still make calls. Project diagnostics can include unrelated screens.

Exit 1 still produces a page for partial coverage. Exit 2 leaves any
previous page unchanged. With `--json`, stdout carries the graph response
and stderr carries the path. Keep these files private. They contain local
paths relative to repositories, revisions, schema and diagnostic details.
The viewer runs offline using inline JavaScript and needs no server.

### Flutter client paths

Each `[[applications]]` block declares key, repo, provider (a service key),
contract (client OpenAPI JSON/YAML) and files (explicit Dart paths including
routes, screen, BLoC, repository, provider and generated Chopper class).
A screen can have multiple routes. Use `show SCREEN_ID` for actions and
`callers OPERATION_ID` for the reverse path. The Dart adapter follows
named handlers, typed fields, direct method calls and Chopper annotations
in the listed files. It does not evaluate arbitrary Dart expressions or
guarantee that a branch executes. Duplicate class names are ambiguous.

### Local data

In `[databases]`, map an application key to a Drift database class. Include
the registration, Table declarations and DAO source files in the application's
file list. `graph show MODEL_ID --view data` follows actions back to their
screens. `graph show MODEL_ID --view schema` reports declared fields and keys.
Direct select/get, watch, insert, upsert, write and delete operations are
classified from source. No database or emulator is opened. Generated queries,
dynamic dispatch and arbitrary raw SQL are outside the current analysis.

### TypeORM metadata

Add an optional block to a service in graph.toml. Include only local TypeScript
files that belong to this service. The database key names a logical database.

```toml
[services.typeorm]
database = "store"
schema = "public"
naming = "default"
files = ["src/Item.ts", "src/ItemLink.ts"]
operations = []
```

Use `graph show model:postgres:store:public:item_link --view schema`.
A model describes the mapping declared by TypeORM. Each REFERENCES proof
records a join column, its property and target column. Only named imports,
literal options and selected source files are in scope. Include the explicit
entity for a join table and its primary key. This does not inspect a live
database or apply migrations. Keep the default naming strategy only when
the application uses it.

Set `operations = ["ItemController.load"]` to follow selected OpenAPI
operations into the corresponding routing-controllers methods. Include
controllers, constructor-injected services, entity classes and the database
wrapper sources in `files`. Use `graph callers MODEL_ID --depth 3` for screens,
or `graph visualize --screen ItemScreen` for a forward view.

The analyzer follows a bounded subset of TypeScript. It recognizes relative
named imports, direct calls, callbacks through exported withReadEm and
AppDataSource.transaction, typed EntityManager parameters, literal findOne
relations, count, save, and inline query builders ending in getMany with
explicit selected joins. The decorator route matches the contract route
before its server prefix. Each proof describes a possible source path.
The local schema view includes REFERENCES. Ordinary traversal stops at a
model instead of inferring reads from its foreign keys.

The analysis cannot establish runtime coverage. Dynamic dispatch, code
outside the selection, ambient middleware, raw SQL, implicit cascades and
arbitrary wrapper or callback patterns can hide effects. Inspect diagnostics
and source locations before drawing conclusions about writes.

### Automatic discovery (opt in)

Use a graph.toml containing only `[discovery]` and `mode = "auto"`.
Keep existing explicit profiles unchanged. The registry comes from
`--registry`, the workspace agent.toml, or src/<workspace-name>/agent.toml
if that registry lists its own clone and its origin matches. The neighboring
graph.toml is the default unless `--config` is set. No sibling search is
performed. Select a linked checkout with `--checkout repo=src/worktrees/name`.

Graph coverage lists registered repositories and the names of unregistered
directories. Only registered checkouts are indexed. Sources are local Git
files including untracked, non-ignored edits. Limits are 16 MiB per file,
256 MiB per checkout and 48 path components. Keep credentials outside API
and source directories. Declare non-application repositories in
`[discovery.roles]` using template, infrastructure or tooling.

### Automatic graph queries

From the workspace root run agent-cli graph build for a summary, or use
--json for the whole graph. The screens --json subcommand lists routed
widgets, paths, unique reachable targets and diagnostic IDs. Use
graph coverage --json for the inventory, supported analyzer counts,
unregistered directories, proof chains in uses and missing providers.
A declaration alone never confirms an operation call.

Use graph show ID --depth 3 or graph callers ID --depth 3. Repeat the
same command with --cursor TOKEN from nextCursor to continue beyond 100
nodes. The token is specific to the snapshot, direction, view and depth.
The visualize --screen CLASS_OR_ID command writes the selected offline trace.
A missing provider is an open end in the trace. Local selection completeness
controls exit status for scoped auto queries. Project completeness remains
visible even when that selection succeeds. Exit 1 means partial, stale or
missing, exit 2 means an error.

Discovery uses .agent/graph/graph-auto.db separately from the legacy graph.
Each query checks the inputs again. Status does not rebuild. Verify compares
a fresh in-memory extraction with the incremental result. A changed module is
relinked conservatively. TypeScript and documents with external references
may require module-wide parsing. Counters track distinct processed inputs,
including manifests. Static analysis cannot establish runtime order or prove
that a screen without discovered calls has no side effects.

If the server mounts controllers under a deployment prefix, set route_prefix
in its discovery.postgres binding (for example "/api"). The default prefix
is empty. An incompatible contract prefix prevents controller linking.
