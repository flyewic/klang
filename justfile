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

# Generate docs/api/openrpc.json and docs/api/reference.md from klang-protocol
schema *args:
    cargo xtask schema {{args}}

# Full workspace gate: fmt, crate layering, schema check, clippy (-D warnings), nextest, cargo-shear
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

# Build optimized release binaries and install klangd, klang, and systemd --user unit
install prefix=(env("HOME") + "/.local"):
    #!/usr/bin/env bash
    set -euo pipefail
    bin_dir="{{prefix}}/bin"
    systemd_dir="${HOME}/.config/systemd/user"
    cargo build --locked --release -p klangd --bin klangd -p klang --bin klang
    install -Dm755 target/release/klangd "${bin_dir}/klangd"
    install -Dm755 target/release/klang  "${bin_dir}/klang"
    sed "s|%h/.local/bin/klangd|${bin_dir}/klangd|" assets/systemd/klangd.service \
      | install -Dm644 /dev/stdin "${systemd_dir}/klangd.service"
    printf 'Installed klangd & klang to %s\n' "${bin_dir}"
    printf 'Enable daemon: systemctl --user enable --now klangd.service\n'

# Remove installed klangd, klang, and systemd --user unit
uninstall prefix=(env("HOME") + "/.local"):
    rm -f "{{prefix}}/bin/klangd" "{{prefix}}/bin/klang" "${HOME}/.config/systemd/user/klangd.service"

# Bump workspace version in Cargo.toml and flake.nix (e.g. `just bump 0.1.0`)
bump version:
    #!/usr/bin/env bash
    set -euo pipefail
    sed -i 's/^version = ".*"/version = "{{version}}"/' Cargo.toml
    sed -i 's/version = ".*";/version = "{{version}}";/' flake.nix
    sed -i 's/name = "klang-.*";/name = "klang-{{version}}";/' flake.nix
    cargo check --workspace >/dev/null
    printf 'Bumped version to %s. Update CHANGELOG.md, merge PR to main, then tag v%s.\n' "{{version}}" "{{version}}"
