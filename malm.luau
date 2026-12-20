--!strict
local malm = require("@malm")

local bins = { "klangd", "klang", "klang-control", "klang-gui" }
local units = { "klangd.service", "klang-control.service", "klang-profile-watch.service" }
local desktop_id = "dev.klang.Klang"
local icon_sizes = { "16x16", "24x24", "32x32", "48x48", "64x64", "128x128", "256x256", "512x512" }

local MODE_EXEC = 0x1ed -- 0755
local MODE_FILE = 0x1a4 -- 0644

local function replace_all(text: string, needle: string, replacement: string): string
    local out = ""
    local start_idx = 1
    while true do
        local i, j = string.find(text, needle, start_idx, true)
        if i == nil or j == nil then
            out ..= string.sub(text, start_idx)
            break
        end
        out ..= string.sub(text, start_idx, i - 1) .. replacement
        start_idx = j + 1
    end
    return out
end

local function with_passthrough(base: { string }, passthrough: { string }): { string }
    local cmd: { string } = {}
    for _, arg in base do
        table.insert(cmd, arg)
    end
    for _, arg in passthrough do
        table.insert(cmd, arg)
    end
    return cmd
end

local function has_command(ctx: malm.TaskContext, name: string): boolean
    return ctx.try_capture({ "sh", "-c", 'command -v "$1" >/dev/null 2>&1', "sh", name }).code == 0
end

local function resolve_paths(ctx: malm.TaskContext): {
    bindir: string,
    systemd_user_dir: string,
    applications_dir: string,
    icons_dir: string,
}
    local home = ctx.env("HOME") or ""
    local prefix = ctx.env("PREFIX") or ctx.path.join(home, ".local")
    return {
        bindir = ctx.env("BINDIR") or ctx.path.join(prefix, "bin"),
        systemd_user_dir = ctx.env("SYSTEMD_USER_DIR") or ctx.path.join(home, ".config/systemd/user"),
        applications_dir = ctx.env("APPLICATIONS_DIR") or ctx.path.join(prefix, "share/applications"),
        icons_dir = ctx.env("ICONS_DIR") or ctx.path.join(prefix, "share/icons/hicolor"),
    }
end

malm.task("setup", function(t)
    t.desc("Configure local git hooks and commit template")
    t.run({
        "git config core.hooksPath .githooks",
        "git config commit.template .gitmessage",
    })
end)

malm.task("build", function(t)
    t.desc("Build release binaries for all Klang apps")
    t.run("cargo build --release -p klangd -p klang -p klang-control -p klang-gui")
end)

malm.task("install", function(t)
    t.desc("Build and install binaries, systemd user units, desktop entry, and hicolor icons")
    t.depends("build")
    t.on_run(function(ctx)
        local paths = resolve_paths(ctx)
        ctx.fs.mkdir(paths.bindir)
        ctx.fs.mkdir(paths.systemd_user_dir)
        ctx.fs.mkdir(paths.applications_dir)
        ctx.fs.mkdir(paths.icons_dir)

        for _, bin in bins do
            local src = ctx.path.join("target/release", bin)
            local dst = ctx.path.join(paths.bindir, bin)
            ctx.fs.copy(src, dst)
            ctx.fs.chmod(dst, MODE_EXEC)
        end

        for _, unit in units do
            local src = ctx.path.join("assets/systemd", unit)
            local dst = ctx.path.join(paths.systemd_user_dir, unit)
            local content = ctx.fs.read(src)
            if content == nil then
                error("missing systemd unit template: " .. src)
            end
            ctx.fs.write(dst, replace_all(content, "%h/.local/bin", paths.bindir))
            ctx.fs.chmod(dst, MODE_FILE)
        end

        local has_systemctl = has_command(ctx, "systemctl")
        local desktop_was_enabled = false
        if has_systemctl then
            desktop_was_enabled = ctx.try_capture({
                "systemctl",
                "--user",
                "is-enabled",
                "--quiet",
                "klang-desktop.service",
            }).code == 0
            ctx.try_capture({
                "systemctl",
                "--user",
                "disable",
                "--now",
                "klang-desktop.service",
            })
        end

        ctx.fs.remove(ctx.path.join(paths.applications_dir, "klang.desktop"))
        ctx.fs.remove(ctx.path.join(paths.bindir, "klang-desktop"))
        ctx.fs.remove(ctx.path.join(paths.systemd_user_dir, "klang-desktop.service"))

        local desktop_src = "assets/desktop/klang.desktop"
        local desktop_dst = ctx.path.join(paths.applications_dir, desktop_id .. ".desktop")
        local desktop_content = ctx.fs.read(desktop_src)
        if desktop_content == nil then
            error("missing desktop entry template: " .. desktop_src)
        end
        ctx.fs.write(
            desktop_dst,
            replace_all(desktop_content, "\nExec=klang-gui\n", "\nExec=" .. paths.bindir .. "/klang-gui\n")
        )
        ctx.fs.chmod(desktop_dst, MODE_FILE)

        ctx.exec({ "cp", "-r", "assets/icons/hicolor/.", paths.icons_dir .. "/" })

        if has_command(ctx, "gtk-update-icon-cache") then
            ctx.try_exec({ "gtk-update-icon-cache", "-f", "-t", paths.icons_dir })
        end
        if has_command(ctx, "update-desktop-database") then
            ctx.try_exec({ "update-desktop-database", paths.applications_dir })
        end
        if has_command(ctx, "kbuildsycoca6") then
            ctx.try_exec({ "kbuildsycoca6", "--noincremental" })
        end
        if has_systemctl then
            ctx.try_exec({ "systemctl", "--user", "daemon-reload" })
            if desktop_was_enabled then
                ctx.try_exec({ "systemctl", "--user", "enable", "--now", "klang-profile-watch.service" })
            end
        end

        ctx.print(
            string.format(
                "Installed Klang binaries to %s, systemd units to %s, desktop entry to %s, and icons to %s.",
                paths.bindir,
                paths.systemd_user_dir,
                desktop_dst,
                paths.icons_dir
            )
        )
    end)
end)

malm.task("uninstall", function(t)
    t.desc("Remove installed binaries, systemd user units, desktop entry, and hicolor icons")
    t.on_run(function(ctx)
        local paths = resolve_paths(ctx)
        local has_systemctl = has_command(ctx, "systemctl")
        if has_systemctl then
            ctx.try_capture({
                "systemctl",
                "--user",
                "disable",
                "--now",
                "klang-desktop.service",
            })
        end

        for _, bin in bins do
            ctx.fs.remove(ctx.path.join(paths.bindir, bin))
        end
        for _, unit in units do
            ctx.fs.remove(ctx.path.join(paths.systemd_user_dir, unit))
        end
        ctx.fs.remove(ctx.path.join(paths.applications_dir, desktop_id .. ".desktop"))
        ctx.fs.remove(ctx.path.join(paths.applications_dir, "klang.desktop"))
        ctx.fs.remove(ctx.path.join(paths.bindir, "klang-desktop"))
        ctx.fs.remove(ctx.path.join(paths.systemd_user_dir, "klang-desktop.service"))

        ctx.fs.remove(ctx.path.join(paths.icons_dir, "scalable/apps/" .. desktop_id .. ".svg"))
        ctx.fs.remove(ctx.path.join(paths.icons_dir, "symbolic/apps/" .. desktop_id .. "-symbolic.svg"))
        for _, size in icon_sizes do
            ctx.fs.remove(ctx.path.join(paths.icons_dir, size .. "/apps/" .. desktop_id .. ".png"))
        end

        if has_systemctl then
            ctx.try_exec({ "systemctl", "--user", "daemon-reload" })
        end
    end)
end)

malm.task("check", function(t)
    t.desc("Full workspace gate: fmt, deps, lints, schema, clippy (-D warnings), tests, cargo-shear")
    t.on_run(function(ctx)
        ctx.exec(with_passthrough({ "cargo", "xtask", "check" }, ctx.passthrough))
    end)
end)

malm.task("fmt", function(t)
    t.desc("Format the workspace in place")
    t.run("cargo fmt --all")
end)

malm.task("lint", function(t)
    t.desc("Run workspace convention and doc-sync lints")
    t.run("cargo xtask lint")
end)

malm.task("schema", function(t)
    t.desc("Generate or verify OpenRPC and API reference docs")
    t.on_run(function(ctx)
        ctx.exec(with_passthrough({ "cargo", "xtask", "schema" }, ctx.passthrough))
    end)
end)

malm.task("test", function(t)
    t.desc("Run tests (uses cargo-nextest if installed, otherwise cargo test)")
    t.on_run(function(ctx)
        if has_command(ctx, "cargo-nextest") then
            local cmd: { string } = { "cargo", "nextest", "run" }
            if #ctx.passthrough == 0 then
                table.insert(cmd, "--workspace")
            end
            table.insert(cmd, "--no-tests=pass")
            ctx.exec(with_passthrough(cmd, ctx.passthrough))
        else
            ctx.exec(with_passthrough({ "cargo", "test", "--workspace" }, ctx.passthrough))
        end
    end)
end)

malm.task("deny", function(t)
    t.desc("Check dependency licenses, advisories, and bans")
    t.run("cargo deny check")
end)

malm.task("run", function(t)
    t.desc("Build and run klang-gui, starting klangd temporarily if not already running")
    t.on_run(function(ctx)
        ctx.exec({ "cargo", "build", "-p", "klangd", "--bin", "klangd", "-p", "klang-gui", "--bin", "klang-gui" })
        local script = [[
set -euo pipefail
sock="${KLANG_CONTROL_SOCKET:-${XDG_RUNTIME_DIR:-/tmp}/klang/control.sock}"
daemon_pid=""
cleanup() {
  if [ -n "${daemon_pid}" ]; then
    kill "${daemon_pid}" 2>/dev/null || true
    wait "${daemon_pid}" 2>/dev/null || true
  fi
}
trap cleanup EXIT INT TERM
sock_alive() {
  [ -S "$1" ] || return 1
  if command -v socat >/dev/null 2>&1; then
    socat -T 0.2 - "UNIX-CONNECT:$1" </dev/null >/dev/null 2>&1
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.settimeout(0.2); s.connect(sys.argv[1]); s.close()' "$1" >/dev/null 2>&1
  else
    pgrep -u "${USER:-$(id -un)}" -x klangd >/dev/null 2>&1
  fi
}
if ! sock_alive "${sock}"; then
  target/debug/klangd &
  daemon_pid=$!
  for _ in $(seq 1 40); do
    sock_alive "${sock}" && break
    sleep 0.05
  done
fi
target/debug/klang-gui "$@"
]]
        -- Run with bash -c so cleanup trap runs when klang-gui exits.
        ctx.exec(with_passthrough({ "bash", "-c", script, "klang-run" }, ctx.passthrough))
    end)
end)

malm.task("daemon", function(t)
    t.desc("Run klangd in the foreground for development")
    t.on_run(function(ctx)
        ctx.exec(with_passthrough({ "cargo", "run", "-p", "klangd", "--bin", "klangd", "--" }, ctx.passthrough))
    end)
end)

malm.task("gui", function(t)
    t.desc("Run klang-gui in the foreground for development")
    t.on_run(function(ctx)
        ctx.exec(with_passthrough({ "cargo", "run", "-p", "klang-gui", "--bin", "klang-gui", "--" }, ctx.passthrough))
    end)
end)

malm.task("control", function(t)
    t.desc("Run klang-control (MIDI/OSC/hotkeys) in the foreground for development")
    t.on_run(function(ctx)
        ctx.exec(
            with_passthrough({ "cargo", "run", "-p", "klang-control", "--bin", "klang-control", "--" }, ctx.passthrough)
        )
    end)
end)

malm.task("cli", function(t)
    t.desc("Run the klang CLI")
    t.on_run(function(ctx)
        ctx.exec(with_passthrough({ "cargo", "run", "-p", "klang", "--bin", "klang", "--" }, ctx.passthrough))
    end)
end)
