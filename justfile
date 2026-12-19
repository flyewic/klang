# Developer and install tasks. Wraps canonical Cargo / xtask commands so CI and humans run the
# exact same gates.

set shell := ["bash", "-euo", "pipefail", "-c"]

prefix := env("PREFIX", env("HOME") + "/.local")
bindir := env("BINDIR", prefix + "/bin")
systemd_user_dir := env("SYSTEMD_USER_DIR", env("HOME") + "/.config/systemd/user")
applications_dir := env("APPLICATIONS_DIR", prefix + "/share/applications")
icons_dir := env("ICONS_DIR", prefix + "/share/icons/hicolor")

bins := "klangd klang klang-control klang-gui"
units := "klangd.service klang-control.service klang-profile-watch.service"
desktop_id := "dev.klang.Klang"

# List available recipes
default:
    @just --list

# Configure local git hooks and commit template
setup:
    git config core.hooksPath .githooks
    git config commit.template .gitmessage

# Build release binaries for all Klang apps
build:
    cargo build --release -p klangd -p klang -p klang-control -p klang-gui

# Build and install all binaries, systemd user units, desktop entry, and hicolor icons
install: build
    #!/usr/bin/env bash
    set -euo pipefail
    install -d "{{ bindir }}" "{{ systemd_user_dir }}" "{{ applications_dir }}" "{{ icons_dir }}"
    for bin in {{ bins }}; do
      install -m 755 "target/release/${bin}" "{{ bindir }}/${bin}"
    done
    for unit in {{ units }}; do
      sed "s|%h/.local/bin|{{ bindir }}|g" "assets/systemd/${unit}" > "{{ systemd_user_dir }}/${unit}"
      chmod 644 "{{ systemd_user_dir }}/${unit}"
    done
    desktop_was_enabled=0
    if command -v systemctl >/dev/null 2>&1; then
      if systemctl --user is-enabled --quiet klang-desktop.service 2>/dev/null; then
        desktop_was_enabled=1
      fi
      systemctl --user disable --now klang-desktop.service 2>/dev/null || true
    fi
    rm -f "{{ applications_dir }}/klang.desktop" \
      "{{ bindir }}/klang-desktop" \
      "{{ systemd_user_dir }}/klang-desktop.service"
    sed "s|^Exec=klang-gui$|Exec={{ bindir }}/klang-gui|" assets/desktop/klang.desktop > "{{ applications_dir }}/{{ desktop_id }}.desktop"
    chmod 644 "{{ applications_dir }}/{{ desktop_id }}.desktop"
    cp -r assets/icons/hicolor/. "{{ icons_dir }}/"
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
      gtk-update-icon-cache -f -t "{{ icons_dir }}" 2>/dev/null || true
    fi
    if command -v update-desktop-database >/dev/null 2>&1; then
      update-desktop-database "{{ applications_dir }}" 2>/dev/null || true
    fi
    if command -v kbuildsycoca6 >/dev/null 2>&1; then
      kbuildsycoca6 --noincremental 2>/dev/null || true
    fi
    if command -v systemctl >/dev/null 2>&1; then
      systemctl --user daemon-reload || true
      if [ "${desktop_was_enabled}" -eq 1 ]; then
        systemctl --user enable --now klang-profile-watch.service || true
      fi
    fi
    printf 'Installed Klang binaries to %s, systemd units to %s, desktop entry to %s/%s.desktop, and icons to %s.\n' \
      "{{ bindir }}" "{{ systemd_user_dir }}" "{{ applications_dir }}" "{{ desktop_id }}" "{{ icons_dir }}"

# Remove installed binaries, systemd user units, desktop entry, and hicolor icons
uninstall:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v systemctl >/dev/null 2>&1; then
      systemctl --user disable --now klang-desktop.service 2>/dev/null || true
    fi
    for bin in {{ bins }}; do
      rm -f "{{ bindir }}/${bin}"
    done
    for unit in {{ units }}; do
      rm -f "{{ systemd_user_dir }}/${unit}"
    done
    rm -f "{{ applications_dir }}/{{ desktop_id }}.desktop" \
      "{{ applications_dir }}/klang.desktop" \
      "{{ bindir }}/klang-desktop" \
      "{{ systemd_user_dir }}/klang-desktop.service"
    rm -f "{{ icons_dir }}/scalable/apps/{{ desktop_id }}.svg" \
      "{{ icons_dir }}/symbolic/apps/{{ desktop_id }}-symbolic.svg" \
      "{{ icons_dir }}"/*/apps/{{ desktop_id }}.png
    if command -v systemctl >/dev/null 2>&1; then
      systemctl --user daemon-reload || true
    fi

# Full workspace gate: fmt, deps, convention lints, schema check, clippy (-D warnings), tests, cargo-shear
check *args:
    cargo xtask check {{ args }}

# Format the workspace in place
fmt:
    cargo fmt --all

# Run workspace convention and doc-sync lints
lint:
    cargo xtask lint

# Generate or verify OpenRPC & API reference docs
schema *args:
    cargo xtask schema {{ args }}

# Run tests (uses cargo-nextest if installed, otherwise cargo test)
test *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v cargo-nextest >/dev/null 2>&1; then
      cargo nextest run {{ if args == "" { "--workspace" } else { "" } }} --no-tests=pass {{ args }}
    else
      cargo test --workspace {{ args }}
    fi

# Check dependency licenses, advisories, and bans
deny:
    cargo deny check

# Run Klang (starts klangd if not already running, launches klang-gui, cleans up on exit)
run *args:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -p klangd --bin klangd -p klang-gui --bin klang-gui
    sock="${KLANG_CONTROL_SOCKET:-${XDG_RUNTIME_DIR:-/tmp}/klang/control.sock}"
    daemon_pid=""
    cleanup() {
      if [ -n "${daemon_pid}" ]; then
        kill "${daemon_pid}" 2>/dev/null || true
        wait "${daemon_pid}" 2>/dev/null || true
      fi
    }
    trap cleanup EXIT INT TERM
    if ! pgrep -u "${USER:-$(id -un)}" -x klangd >/dev/null 2>&1; then
      target/debug/klangd &
      daemon_pid=$!
      for _ in $(seq 1 40); do
        [ -S "${sock}" ] && break
        sleep 0.05
      done
    fi
    target/debug/klang-gui {{ args }}

# Run klangd in the foreground for development
daemon *args:
    cargo run -p klangd --bin klangd -- {{ args }}

# Run klang-gui in the foreground for development
gui *args:
    cargo run -p klang-gui --bin klang-gui -- {{ args }}

# Run klang-control (MIDI/OSC/hotkeys) in the foreground for development
control *args:
    cargo run -p klang-control --bin klang-control -- {{ args }}

# Run the klang CLI
cli *args:
    cargo run -p klang --bin klang -- {{ args }}
