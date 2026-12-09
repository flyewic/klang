--!strict
-- Canonical Luau type definitions for Klang Tier 2 automation scripts.
-- Pass this file to `luau-lsp` / `luau-analyze` as a definition file:
--   - VS Code (`luau-lsp.types.definitionFiles`: ["~/.config/klang/scripts/klang.d.luau"])
--   - CLI (`luau-lsp analyze --definitions=~/.config/klang/scripts/klang.d.luau ...`)
-- Export at any time with: `klang script types --out ~/.config/klang/scripts/klang.d.luau`

export type EventTopic =
	"graph"
	| "virtual"
	| "route"
	| "mixer"
	| "dsp"
	| "profile"
	| "status"
	| "midi"
	| "services"

export type EventName = EventTopic

export type ClientSource = "cli" | "agent" | "gui" | "control" | "script" | "internal"

export type ToggleAction = "enable" | "disable" | "toggle"

export type LogLevel = "debug" | "info" | "warn" | "error"

export type KlangEvent = {
	revision: number,
	topic: EventTopic,
	source: ClientSource,
	payload: any,
}

export type KlangApi = {
	--- Register an event callback (must be called at top-level load time).
	--- Runs off the real-time audio thread with a bounded execution budget
	--- (50 ms / 100k VM interrupts per callback, 100 ms total per event).
	on: (event: EventName, callback: (event: KlangEvent) -> ()) -> (),

	--- Queue a gain update (in dB) on a virtual or PipeWire node (inside callbacks only).
	set_gain: (target: string, gain_db: number) -> (),

	--- Queue a mute update (`"enable"`, `"disable"`, or `"toggle"`) on a node.
	set_mute: (target: string, action: ToggleAction) -> (),

	--- Queue a solo update (`"enable"`, `"disable"`, or `"toggle"`) on a virtual node.
	set_solo: (target: string, action: ToggleAction) -> (),

	--- Queue a mono sum update (`"enable"`, `"disable"`, or `"toggle"`) on a virtual node.
	set_mono: (target: string, action: ToggleAction) -> (),

	--- Queue loading a saved Klang topology profile by name.
	load_profile: (name: string) -> (),

	--- Emit a structured log message to `klangd`'s tracing output.
	log: (level: LogLevel, message: string) -> (),
}

declare klang: KlangApi
