# Run all CI checks (same as the CI workflow)
# This is what developers should run before pushing
ci: fmt-check lint license-audit test build
    @echo "Safe to push - CI will pass."

# Format all crates
fmt:
    cargo fmt --all

# Verify formatting without modifying files
fmt-check:
    cargo fmt --all -- --check

# Run Clippy with warnings as errors (Cargo lints are enforced via workspace manifest)
lint:
    cargo clippy --locked --workspace --all-targets -- -D warnings

# Audit dependency licenses against deny.toml
license-audit:
    cargo deny check licenses

# Run full workspace test suite
test:
    cargo test --locked --workspace --all-targets

# Build release binary
build:
    cargo build --locked --release

# Install the gc binary into ~/.cargo/bin
install:
    cargo install --path crates/gamecode --locked --force

# Remove build artifacts
clean:
    cargo clean

# Quick code stats: LOC, largest files, module tree.
# Requires `scc` (brew install scc · or · cargo install scc) and
# `cargo-modules` (cargo install cargo-modules) — both are dev-only,
# not in Cargo.toml.
stats:
    @echo "=== Workspace LOC ==="
    @scc crates/ --no-cocomo
    @echo ""
    @echo "=== Largest Rust source files (top 15) ==="
    @scc crates/ --by-file --no-cocomo -s lines -i rs | head -20
    @echo ""
    @echo "=== Module tree ==="
    @cargo modules structure -p gamecode-core --lib 2>/dev/null \
      || echo "(install cargo-modules for the module tree: cargo install cargo-modules)"

# Regenerate generated docs (README, examples) from source
gen-docs:
    ./scripts/generate-docs.sh

# Build the mdbook site into ./book/ (what CI publishes)
docs: gen-docs
    @echo "Building documentation..."
    mdbook build
    @echo "✅ Documentation built in book/"

# Serve locally with live reload
docs-serve: gen-docs
    mdbook serve --open
