.PHONY: verify package
verify:
	sh tests/install.sh
	cargo fmt --all -- --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked
	cargo build --locked

package: verify
	cargo build --release --locked
	@case "$$(uname -s)-$$(uname -m)" in \
	  Darwin-arm64) asset=agent-cli-darwin-arm64 ;; \
	  Linux-x86_64) asset=agent-cli-linux-amd64 ;; \
	  *) echo "Unsupported platform"; exit 1 ;; \
	esac; \
	cd "$${CARGO_TARGET_DIR:-target}/release" && cp agent-cli "$$asset" && shasum -a 256 "$$asset"
