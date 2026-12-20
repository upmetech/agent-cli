# Contributing to Agent CLI

Use stable Rust and keep Cargo.lock under source control. Run `make verify` before submitting a change. Use isolated synthetic repositories and never put private inventory, local configuration or credentials in fixtures.

Keep the approved GitHub addresses in the engine. Resolve release files from a commit, and keep project settings separate from release metadata. New checks belong in Rust. Doctor must never edit working files, remove branches or repair worktrees. Sync must preserve project rules, custom skills and history. Cover collisions, errors, repeat runs and rollback when changing synchronization.

Keep changes to the report contract consistent with schema/verify.schema.json. Document new commands, exit codes and trust assumptions. Publishing binaries and changing release pins require separate maintainer approval.
