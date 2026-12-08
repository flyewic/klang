# Developer shortcuts. Each recipe wraps canonical Cargo / xtask commands so CI and humans
# run the exact same gates.

default_jobs := `n=$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4); n=$((n / 2)); [ "$n" -lt 2 ] && n=2; printf '%s' "$n"`
jobs := env("KLANG_CHECK_JOBS", default_jobs)

export CARGO_BUILD_JOBS := jobs
export KLANG_CHECK_JOBS := jobs

default:
    @just --list

# Configure local git hooks and commit template
setup:
    git config core.hooksPath .githooks
    git config commit.template .gitmessage

# Run klangd in the foreground for development
daemon *args:
    cargo run -p klangd --bin klangd -- {{args}}

# Run the klang CLI
cli *args:
    cargo run -p klang --bin klang -- {{args}}

# Run the klang MCP server over stdio
mcp *args:
    cargo run -p klang --bin klang -- mcp {{args}}

# Full workspace gate: fmt, crate layering, clippy (-D warnings), nextest, cargo-shear
check *args:
    cargo xtask check --jobs {{jobs}} {{args}}

# Check dependency licenses, advisories, and bans
deny:
    cargo deny check

# Format the workspace in place
fmt:
    cargo fmt --all

# Run tests via cargo-nextest
test *args:
    cargo nextest run {{ if args == "" { "--workspace" } else { "" } }} --no-tests=pass --build-jobs {{jobs}} --test-threads {{jobs}} {{args}}
