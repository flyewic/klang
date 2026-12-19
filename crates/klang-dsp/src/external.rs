//! Tier 3 native real-time DSP plugin discovery (CLAP & LV2) and RT-safe host adapter.
//!
//! Discovery scans standard Linux and NixOS CLAP/LV2 directories in pure Rust without
//! loading untrusted shared libraries into the daemon process. Runtime hosting plugs into
//! [`DspChain`] behind [`AudioEffect`] with a cooperative atomic fault-bypass guard so a
//! backend returning an error is bypassed cleanly on the RT thread (crash/SIGSEGV isolation
//! for native C/C++ plugins requires an out-of-process DSP host).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::buffer::AudioBuffer;
use crate::descriptor::{EffectCategory, EffectDescriptor};
use crate::effect::AudioEffect;
use crate::sanitize_sample;

const MAX_CLAP_SCAN_DEPTH: usize = 6;
const MAX_TTL_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SEE_ALSO_FILES: usize = 16;
const LV2_CORE_NS: &str = "http://lv2plug.in/ns/lv2core#";
const DOAP_NS: &str = "http://usefulinc.com/ns/doap#";
const RDFS_NS: &str = "http://www.w3.org/2000/01/rdf-schema#";

/// Native real-time audio plugin standard supported by Klang Tier 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternalPluginFormat {
    /// CLAP (`*.clap` bundle/shared object).
    Clap,
    /// LV2 (`*.lv2` bundle with `manifest.ttl`).
    Lv2,
}

/// Discovered native CLAP or LV2 plugin metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalPluginDescriptor {
    /// Stable plugin identifier (CLAP bundle identifier `clap:<stem>` or LV2 plugin URI).
    pub id: String,
    /// Human-readable plugin name.
    pub name: String,
    /// Plugin format (`Clap` or `Lv2`).
    pub format: ExternalPluginFormat,
    /// Filesystem path to the `.clap` binary/bundle or `.lv2` bundle directory.
    pub bundle_path: PathBuf,
    /// Optional vendor name if declared in bundle metadata.
    pub vendor: Option<String>,
    /// Optional version string if declared in bundle metadata.
    pub version: Option<String>,
}

/// Serializable state snapshot for a Tier 3 external DSP plugin slot.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalPluginState {
    /// Stable plugin identifier (CLAP bundle identifier or LV2 URI).
    pub plugin_id: String,
    /// Plugin format (`Clap` or `Lv2`).
    pub format: ExternalPluginFormat,
    /// Named parameter overrides (`param_id -> normalized/plain f32`).
    pub parameters: BTreeMap<String, f32>,
    /// Optional opaque plugin state blob encoded as base64 for profile/preset persistence.
    pub state_blob_b64: Option<String>,
}

/// Pluggable RT-safe processor backend for an external CLAP/LV2 plugin instance.
pub trait ExternalAudioProcessor: Send + fmt::Debug {
    /// Prepares the plugin for `sample_rate_hz` and `max_block_size` (off-RT).
    fn prepare(&mut self, sample_rate_hz: f32, max_block_size: usize);

    /// Resets plugin delay lines and state (off-RT or RT-safe).
    fn reset(&mut self);

    /// Processes stereo audio in-place on the real-time thread.
    /// Returns `false` if the backend encountered a cooperative fault and should be bypassed.
    fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) -> bool;

    /// Sets a named parameter on the backend (RT-safe).
    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        let _ = (id, value);
        false
    }

    /// Algorithmic latency in samples.
    fn latency_samples(&self) -> usize {
        0
    }
}

/// Descriptor for a single parameter exposed by an external CLAP or LV2 plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalParamDescriptor {
    /// Stable parameter identifier (CLAP numeric ID string or LV2 control port symbol).
    pub id: String,
    /// Human-readable parameter name.
    pub name: String,
    /// Minimum allowed value.
    pub min: f32,
    /// Maximum allowed value.
    pub max: f32,
    /// Default value reported by the plugin.
    pub default: f32,
    /// Current value reported by the plugin.
    pub current: f32,
    /// Whether the parameter behaves as an on/off toggle.
    pub is_toggle: bool,
    /// Whether the parameter steps in integer increments.
    pub is_stepped: bool,
    /// Optional unit label (e.g. `"dB"`, `"Hz"`, `"ms"`).
    pub unit: Option<String>,
}

/// Typed error returned by [`ExternalPluginHost`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalPluginError {
    /// Requested plugin ID/URI was not found on the host.
    NotFound(String),
    /// Plugin ID or configuration parameter was invalid (e.g. NUL byte or invalid sample rate).
    InvalidId(String),
    /// Plugin bundle failed to load, inspect, or activate.
    LoadFailed(String),
    /// Host actor thread or runtime backend is unavailable.
    HostUnavailable(String),
}

impl fmt::Display for ExternalPluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(msg)
            | Self::InvalidId(msg)
            | Self::LoadFailed(msg)
            | Self::HostUnavailable(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ExternalPluginError {}

/// Factory for discovering, inspecting, and instantiating Tier 3 external DSP plugins.
///
/// The default headless [`PassthroughPluginHost`] performs pure-Rust filesystem discovery and
/// constructs [`PassthroughExternalProcessor`] instances for tests; `klangd` injects the native
/// CLAP/LV2 host from `klang-plugin-host`.
pub trait ExternalPluginHost: Send + Sync + fmt::Debug {
    /// Discovers installed CLAP and LV2 plugins on the host.
    fn discover(&self) -> Vec<ExternalPluginDescriptor>;

    /// Inspects the exposed parameters of a specific plugin off the real-time thread.
    ///
    /// # Errors
    /// Returns [`ExternalPluginError`] if the plugin cannot be found or loaded.
    fn inspect_params(
        &self,
        format: ExternalPluginFormat,
        plugin_id: &str,
    ) -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError>;

    /// Instantiates a live RT-safe [`ExternalAudioProcessor`] for `state`.
    ///
    /// # Errors
    /// Returns [`ExternalPluginError`] if the plugin cannot be found, loaded, or activated.
    fn instantiate(
        &self,
        state: &ExternalPluginState,
        sample_rate_hz: f32,
        max_block_size: usize,
    ) -> Result<Box<dyn ExternalAudioProcessor>, ExternalPluginError>;
}

/// Default headless [`ExternalPluginHost`] using pure-Rust bundle discovery and passthrough
/// processing (used in tests and builds without native plugin hosting).
#[derive(Debug, Default)]
pub struct PassthroughPluginHost;

impl ExternalPluginHost for PassthroughPluginHost {
    fn discover(&self) -> Vec<ExternalPluginDescriptor> {
        discover_external_dsp_plugins()
    }

    fn inspect_params(
        &self,
        _format: ExternalPluginFormat,
        _plugin_id: &str,
    ) -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError> {
        Ok(Vec::new())
    }

    fn instantiate(
        &self,
        _state: &ExternalPluginState,
        _sample_rate_hz: f32,
        _max_block_size: usize,
    ) -> Result<Box<dyn ExternalAudioProcessor>, ExternalPluginError> {
        Ok(Box::new(PassthroughExternalProcessor))
    }
}

/// Safe unity-gain passthrough backend used when a plugin slot is loaded headlessly or
/// before a native CLAP/LV2 host backend is attached.
#[derive(Debug, Default)]
pub struct PassthroughExternalProcessor;

impl ExternalAudioProcessor for PassthroughExternalProcessor {
    fn prepare(&mut self, _sample_rate_hz: f32, _max_block_size: usize) {}

    fn reset(&mut self) {}

    fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) -> bool {
        for s in &mut *left {
            *s = sanitize_sample(*s);
        }
        for s in &mut *right {
            *s = sanitize_sample(*s);
        }
        true
    }
}

static EXTERNAL_DESCRIPTOR: EffectDescriptor = EffectDescriptor {
    id: "external",
    name: "External DSP Plugin",
    category: EffectCategory::Utility,
    parameters: &[],
};

/// RT-safe [`AudioEffect`] bridge hosting an [`ExternalAudioProcessor`] with a cooperative
/// fault-bypass guard and serializable state.
pub struct ExternalPluginBridge {
    state: ExternalPluginState,
    backend: Box<dyn ExternalAudioProcessor>,
    faulted: AtomicBool,
    mono_scratch: Vec<f32>,
}

impl fmt::Debug for ExternalPluginBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalPluginBridge")
            .field("plugin_id", &self.state.plugin_id)
            .field("format", &self.state.format)
            .field("faulted", &self.faulted.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl ExternalPluginBridge {
    /// Creates a new [`ExternalPluginBridge`] backed by `backend`.
    pub fn new(state: ExternalPluginState, backend: Box<dyn ExternalAudioProcessor>) -> Self {
        Self {
            state,
            backend,
            faulted: AtomicBool::new(false),
            mono_scratch: Vec::new(),
        }
    }

    /// Creates a new [`ExternalPluginBridge`] with the safe passthrough fallback backend.
    pub fn passthrough(state: ExternalPluginState) -> Self {
        Self::new(state, Box::new(PassthroughExternalProcessor))
    }

    /// Returns the plugin's serializable state snapshot.
    pub fn state(&self) -> &ExternalPluginState {
        &self.state
    }

    /// Returns `true` if the external processor reported a cooperative fault and is bypassed.
    pub fn is_faulted(&self) -> bool {
        self.faulted.load(Ordering::Acquire)
    }
}

impl AudioEffect for ExternalPluginBridge {
    fn descriptor(&self) -> &'static EffectDescriptor {
        &EXTERNAL_DESCRIPTOR
    }

    fn prepare(&mut self, sample_rate_hz: f32, max_block_size: usize) {
        self.faulted.store(false, Ordering::Release);
        self.mono_scratch.resize(max_block_size.max(1), 0.0);
        self.backend.prepare(sample_rate_hz, max_block_size);
        for (id, value) in &self.state.parameters {
            if value.is_finite() {
                self.backend.set_parameter(id, *value);
            }
        }
    }

    fn reset(&mut self) {
        self.backend.reset();
    }

    fn process(&mut self, buffer: &mut AudioBuffer<'_>) {
        if self.faulted.load(Ordering::Acquire) {
            sanitize_buffer(buffer);
            return;
        }
        // External plugin backends are single stereo instances; process only the main stereo
        // pair (or mono ch0) so stateful filters/delays never cross-contaminate extra channels.
        if let Some((first, tail)) = buffer.channels_mut().split_first_mut() {
            if let Some(second) = tail.first_mut() {
                if !self.backend.process_stereo(first, second) {
                    self.faulted.store(true, Ordering::Release);
                }
            } else {
                self.process_odd_channel(first);
            }
        }
        sanitize_buffer(buffer);
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if !value.is_finite() {
            return false;
        }
        let ok = self.backend.set_parameter(id, value);
        if ok && let Some(slot) = self.state.parameters.get_mut(id) {
            // Update pre-registered parameter slots in-place (zero RT allocations).
            *slot = value;
        }
        ok
    }

    fn parameter(&self, id: &str) -> Option<f32> {
        self.state.parameters.get(id).copied()
    }

    fn latency_samples(&self) -> usize {
        self.backend.latency_samples()
    }
}

impl ExternalPluginBridge {
    fn process_odd_channel(&mut self, channel: &mut [f32]) {
        let Self {
            backend,
            faulted,
            mono_scratch,
            ..
        } = self;
        let scratch_len = mono_scratch.len();
        if scratch_len == 0 {
            return;
        }
        for chunk in channel.chunks_mut(scratch_len) {
            let Some(right) = mono_scratch.get_mut(..chunk.len()) else {
                break;
            };
            right.copy_from_slice(chunk);
            if !backend.process_stereo(chunk, right) {
                faulted.store(true, Ordering::Release);
                break;
            }
        }
    }
}

fn sanitize_buffer(buffer: &mut AudioBuffer<'_>) {
    for channel in buffer.channels_mut() {
        for sample in &mut **channel {
            *sample = sanitize_sample(*sample);
        }
    }
}

/// Returns standard Linux and NixOS CLAP search directories (honoring `$CLAP_PATH`).
pub fn default_clap_paths() -> Vec<PathBuf> {
    let mut dirs = split_env_paths("CLAP_PATH");
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        let home_path = PathBuf::from(home);
        dirs.push(home_path.join(".clap"));
        dirs.push(home_path.join(".nix-profile/lib/clap"));
    }
    dirs.push(PathBuf::from("/usr/local/lib/clap"));
    dirs.push(PathBuf::from("/usr/lib/clap"));
    dirs.push(PathBuf::from("/usr/lib64/clap"));
    dirs.push(PathBuf::from("/run/current-system/sw/lib/clap"));
    dirs
}

/// Returns LV2 search directories per the LV2 specification: if `$LV2_PATH` is set and
/// non-empty it replaces the defaults; otherwise user, local, system, and NixOS paths are
/// returned in priority order.
pub fn default_lv2_paths() -> Vec<PathBuf> {
    let env_paths = split_env_paths("LV2_PATH");
    if !env_paths.is_empty() {
        return env_paths;
    }
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        let home_path = PathBuf::from(home);
        dirs.push(home_path.join(".lv2"));
        dirs.push(home_path.join(".nix-profile/lib/lv2"));
    }
    dirs.push(PathBuf::from("/usr/local/lib/lv2"));
    dirs.push(PathBuf::from("/usr/lib/lv2"));
    dirs.push(PathBuf::from("/usr/lib64/lv2"));
    dirs.push(PathBuf::from("/run/current-system/sw/lib/lv2"));
    dirs
}

fn split_env_paths(key: &str) -> Vec<PathBuf> {
    std::env::var_os(key).map_or_else(Vec::new, |val| {
        std::env::split_paths(&val)
            .filter(|p| !p.as_os_str().is_empty())
            .collect()
    })
}

/// Recursively discovers CLAP bundles/shared libraries under `search_dirs` deterministically
/// (per the CLAP specification, up to `MAX_CLAP_SCAN_DEPTH` subdirectories).
pub fn discover_clap_plugins(search_dirs: &[PathBuf]) -> Vec<ExternalPluginDescriptor> {
    let mut seen_ids = HashSet::new();
    let mut found = Vec::new();
    for root in search_dirs {
        scan_clap_dir(root, 0, &mut seen_ids, &mut found);
    }
    found
}

fn scan_clap_dir(
    dir: &Path,
    depth: usize,
    seen_ids: &mut HashSet<String>,
    found: &mut Vec<ExternalPluginDescriptor>,
) {
    if depth > MAX_CLAP_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.extension().is_some_and(|ext| ext == "clap") {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let id = format!("clap:{stem}");
            if seen_ids.insert(id.clone()) {
                found.push(ExternalPluginDescriptor {
                    id,
                    name: stem.to_owned(),
                    format: ExternalPluginFormat::Clap,
                    bundle_path: path,
                    vendor: None,
                    version: None,
                });
            }
        } else if path.is_dir() && !path.is_symlink() {
            scan_clap_dir(&path, depth + 1, seen_ids, found);
        }
    }
}

/// Discovers LV2 bundles under `search_dirs` by parsing `manifest.ttl` files safely in pure Rust.
pub fn discover_lv2_plugins(search_dirs: &[PathBuf]) -> Vec<ExternalPluginDescriptor> {
    let mut seen_ids = HashSet::new();
    let mut found = Vec::new();
    for root in search_dirs {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                !p.is_symlink() && p.is_dir() && p.extension().is_some_and(|ext| ext == "lv2")
            })
            .collect();
        dirs.sort();
        for bundle_dir in dirs {
            let manifest_path = bundle_dir.join("manifest.ttl");
            let Some(raw) = read_bounded_ttl(&manifest_path, &bundle_dir) else {
                continue;
            };
            for plugin in parse_lv2_manifest(&raw, &bundle_dir) {
                if seen_ids.insert(plugin.id.clone()) {
                    found.push(plugin);
                }
            }
        }
    }
    found
}

/// Discovers all CLAP and LV2 plugins from the default Linux/NixOS search paths.
pub fn discover_external_dsp_plugins() -> Vec<ExternalPluginDescriptor> {
    let mut all = discover_clap_plugins(&default_clap_paths());
    all.extend(discover_lv2_plugins(&default_lv2_paths()));
    all
}

fn read_bounded_ttl(path: &Path, bundle_dir: &Path) -> Option<String> {
    let canon_dir = fs::canonicalize(bundle_dir).ok()?;
    let canon_file = fs::canonicalize(path).ok()?;
    if !canon_file.starts_with(&canon_dir) {
        return None;
    }
    let meta = fs::symlink_metadata(&canon_file).ok()?;
    if !meta.is_file() {
        return None;
    }
    let file = fs::File::open(&canon_file).ok()?;
    let mut limited = file.take(MAX_TTL_FILE_BYTES);
    let mut out = String::new();
    limited.read_to_string(&mut out).ok()?;
    Some(out)
}

/// Prefix-aware pure-Rust Turtle parser extracting LV2 plugin URIs and subject-matched
/// `doap:name` labels from `manifest.ttl` and referenced `rdfs:seeAlso` `.ttl` files.
fn parse_lv2_manifest(manifest_ttl: &str, bundle_dir: &Path) -> Vec<ExternalPluginDescriptor> {
    let cleaned = strip_ttl_comments(manifest_ttl);
    let prefixes = parse_ttl_prefixes(&cleaned);
    let mut plugins = Vec::new();
    let fallback_name = bundle_dir
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("lv2-plugin")
        .to_owned();

    // Cache indexed subject -> doap:name maps per seeAlso file so multi-plugin bundles
    // only read and parse each referenced .ttl once (capped at MAX_SEE_ALSO_FILES).
    let mut see_also_cache: HashMap<String, HashMap<String, String>> = HashMap::new();

    for stmt in split_ttl_statements(&cleaned) {
        if is_ttl_directive(stmt) {
            continue;
        }
        if !statement_is_lv2_plugin(stmt, &prefixes) {
            continue;
        }
        let Some(subject_uri) = extract_statement_subject(stmt, &prefixes) else {
            continue;
        };

        let mut name = extract_doap_name_in_stmt(stmt, &prefixes);
        if name.is_none() {
            for rel_file in extract_see_also_files(stmt, &prefixes) {
                if !see_also_cache.contains_key(&rel_file)
                    && see_also_cache.len() >= MAX_SEE_ALSO_FILES
                {
                    break;
                }
                let index = see_also_cache.entry(rel_file.clone()).or_insert_with(|| {
                    let path = bundle_dir.join(&rel_file);
                    read_bounded_ttl(&path, bundle_dir)
                        .map_or_else(HashMap::new, |raw| index_doap_names(&raw))
                });
                if let Some(found_name) = index.get(&subject_uri) {
                    name = Some(found_name.clone());
                    break;
                }
            }
        }

        plugins.push(ExternalPluginDescriptor {
            id: subject_uri,
            name: name.unwrap_or_else(|| fallback_name.clone()),
            format: ExternalPluginFormat::Lv2,
            bundle_path: bundle_dir.to_path_buf(),
            vendor: None,
            version: None,
        });
    }
    plugins
}

fn is_ttl_directive(stmt: &str) -> bool {
    let trimmed = stmt.trim_start();
    trimmed.starts_with("@prefix")
        || trimmed.starts_with("@base")
        || starts_with_keyword_ci(trimmed, "prefix")
        || starts_with_keyword_ci(trimmed, "base")
}

fn starts_with_keyword_ci(s: &str, kw: &str) -> bool {
    s.get(..kw.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(kw))
        && s.as_bytes()
            .get(kw.len())
            .is_some_and(u8::is_ascii_whitespace)
}

fn parse_ttl_prefixes(cleaned: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for stmt in split_ttl_statements(cleaned) {
        let trimmed = stmt.trim_start();
        let rest = if let Some(r) = trimmed.strip_prefix("@prefix") {
            r
        } else if starts_with_keyword_ci(trimmed, "prefix") {
            trimmed.get(6..).unwrap_or_default()
        } else {
            continue;
        };
        let rest = rest.trim();
        let Some(colon) = rest.find(':') else {
            continue;
        };
        let prefix = rest.get(..colon).unwrap_or_default().trim();
        let after_colon = rest.get(colon + 1..).unwrap_or_default();
        if let Some(iri) = extract_first_angle_uri(after_colon) {
            map.insert(prefix.to_owned(), iri.to_owned());
        }
    }
    map
}

fn index_doap_names(raw_ttl: &str) -> HashMap<String, String> {
    let cleaned = strip_ttl_comments(raw_ttl);
    let prefixes = parse_ttl_prefixes(&cleaned);
    let mut index = HashMap::new();
    for stmt in split_ttl_statements(&cleaned) {
        if is_ttl_directive(stmt) {
            continue;
        }
        if let Some(subject) = extract_statement_subject(stmt, &prefixes)
            && let Some(name) = extract_doap_name_in_stmt(stmt, &prefixes)
        {
            index.entry(subject).or_insert(name);
        }
    }
    index
}

fn statement_is_lv2_plugin(stmt: &str, prefixes: &HashMap<String, String>) -> bool {
    if stmt.contains(&format!("<{LV2_CORE_NS}Plugin>")) {
        return true;
    }
    for (prefix, ns) in prefixes {
        if ns == LV2_CORE_NS && stmt.contains(&format!("{prefix}:Plugin")) {
            return true;
        }
    }
    stmt.contains("lv2:Plugin")
}

fn extract_statement_subject(stmt: &str, prefixes: &HashMap<String, String>) -> Option<String> {
    let trimmed = stmt.trim_start();
    if let Some(after_lt) = trimmed.strip_prefix('<') {
        let end = after_lt.find('>')?;
        let uri = after_lt.get(..end)?.trim();
        return (!uri.is_empty()).then(|| uri.to_owned());
    }
    // Prefixed name subject: `prefix:local`
    let token = trimmed.split_whitespace().next()?;
    let (prefix, local) = token.split_once(':')?;
    let base = prefixes.get(prefix)?;
    Some(format!("{base}{local}"))
}

fn extract_doap_name_in_stmt(stmt: &str, prefixes: &HashMap<String, String>) -> Option<String> {
    let mut keys: Vec<String> = vec![format!("<{DOAP_NS}name>"), "doap:name".to_owned()];
    for (prefix, ns) in prefixes {
        if ns == DOAP_NS {
            keys.push(format!("{prefix}:name"));
        }
    }
    for key in &keys {
        if let Some(idx) = stmt.find(key.as_str()) {
            let rest = stmt.get(idx + key.len()..)?;
            if let Some(val) = extract_ttl_string(rest) {
                return Some(val);
            }
        }
    }
    None
}

fn extract_ttl_string(rest: &str) -> Option<String> {
    let q_idx = rest.find('"')?;
    let from_quote = rest.get(q_idx..)?;
    if let Some(after_triple) = from_quote.strip_prefix("\"\"\"") {
        let mut out = String::new();
        let chars: Vec<char> = after_triple.chars().collect();
        let mut i = 0;
        let mut escaped = false;
        while let Some(&ch) = chars.get(i) {
            if escaped {
                push_ttl_escape(&mut out, ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' && chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"')
            {
                let trimmed = out.trim();
                return (!trimmed.is_empty()).then(|| trimmed.to_owned());
            } else {
                out.push(ch);
            }
            i += 1;
        }
        return None;
    }

    let after = from_quote.get(1..)?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in after.chars() {
        if escaped {
            push_ttl_escape(&mut out, ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            let trimmed = out.trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_owned());
        } else {
            out.push(ch);
        }
    }
    None
}

fn push_ttl_escape(out: &mut String, ch: char) {
    match ch {
        'n' => out.push('\n'),
        'r' => out.push('\r'),
        't' => out.push('\t'),
        other => out.push(other),
    }
}

fn extract_see_also_files(stmt: &str, prefixes: &HashMap<String, String>) -> Vec<String> {
    let mut keys: Vec<String> = vec![format!("<{RDFS_NS}seeAlso>"), "rdfs:seeAlso".to_owned()];
    for (prefix, ns) in prefixes {
        if ns == RDFS_NS {
            keys.push(format!("{prefix}:seeAlso"));
        }
    }
    let mut results = Vec::new();
    for key in &keys {
        let mut search = stmt;
        while let Some(idx) = search.find(key.as_str()) {
            let Some(after) = search.get(idx + key.len()..) else {
                break;
            };
            // Collect comma-separated `<file.ttl>` objects until `;` or end of statement.
            let mut cursor = after;
            while let Some(rel_end) = next_see_also_uri(cursor) {
                let (rel, remaining) = rel_end;
                if !rel.is_empty()
                    && !rel.contains("..")
                    && !Path::new(rel).is_absolute()
                    && !results.iter().any(|r| r == rel)
                {
                    results.push(rel.to_owned());
                }
                let trimmed = remaining.trim_start();
                if let Some(after_comma) = trimmed.strip_prefix(',') {
                    cursor = after_comma;
                } else {
                    break;
                }
            }
            search = after;
        }
    }
    results
}

fn next_see_also_uri(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim_start();
    let after_lt = trimmed.strip_prefix('<')?;
    let end = after_lt.find('>')?;
    let uri = after_lt.get(..end)?.trim();
    let rest = after_lt.get(end + 1..).unwrap_or_default();
    Some((uri, rest))
}

fn strip_ttl_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_quotes = false;
    let mut in_triple_quotes = false;
    let mut in_uri = false;
    let mut in_comment = false;
    let mut escaped = false;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while let Some(&ch) = chars.get(i) {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if !in_quotes && !in_triple_quotes && !in_uri && ch == '#' {
            in_comment = true;
            i += 1;
            continue;
        }
        if !in_uri
            && !escaped
            && ch == '"'
            && chars.get(i + 1) == Some(&'"')
            && chars.get(i + 2) == Some(&'"')
        {
            in_triple_quotes = !in_triple_quotes;
            out.push_str("\"\"\"");
            i += 3;
            continue;
        }
        if !in_triple_quotes && !in_uri && !escaped && ch == '"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && !in_triple_quotes && ch == '<' {
            in_uri = true;
        } else if !in_quotes && !in_triple_quotes && ch == '>' {
            in_uri = false;
        }
        escaped = (in_quotes || in_triple_quotes) && ch == '\\' && !escaped;
        out.push(ch);
        i += 1;
    }
    out
}

fn split_ttl_statements(input: &str) -> Vec<&str> {
    let mut stmts = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut in_triple_quotes = false;
    let mut in_uri = false;
    let mut escaped = false;
    let bytes = input.as_bytes();
    let mut iter = input.char_indices().peekable();

    while let Some((idx, ch)) = iter.next() {
        if !in_uri
            && !escaped
            && ch == '"'
            && bytes.get(idx + 1) == Some(&b'"')
            && bytes.get(idx + 2) == Some(&b'"')
        {
            in_triple_quotes = !in_triple_quotes;
            // Consume the remaining two quotes of `"""`.
            iter.next();
            iter.next();
            continue;
        }
        if ch == '"' && !in_triple_quotes && !in_uri && !escaped {
            in_quotes = !in_quotes;
        } else if ch == '<' && !in_quotes && !in_triple_quotes {
            in_uri = true;
        } else if ch == '>' && !in_quotes && !in_triple_quotes {
            in_uri = false;
        } else if ch == '.' && !in_quotes && !in_triple_quotes && !in_uri {
            // Only treat '.' as statement terminator when followed by whitespace or EOF
            // (so decimals like `0.5` or dotted prefixed names don't split statements).
            let next_byte = bytes.get(idx + 1).copied();
            if next_byte.is_none_or(|b| b.is_ascii_whitespace()) {
                if let Some(slice) = input.get(start..idx) {
                    let trimmed = slice.trim();
                    if !trimmed.is_empty() {
                        stmts.push(trimmed);
                    }
                }
                start = idx + 1;
            }
        }
        escaped = (in_quotes || in_triple_quotes) && ch == '\\' && !escaped;
    }
    if let Some(tail) = input.get(start..) {
        let trimmed = tail.trim();
        if !trimmed.is_empty() {
            stmts.push(trimmed);
        }
    }
    stmts
}

fn extract_first_angle_uri(stmt: &str) -> Option<&str> {
    let start = stmt.find('<')? + 1;
    let rest = stmt.get(start..)?;
    let end = rest.find('>')?;
    let uri = rest.get(..end)?.trim();
    if uri.is_empty() { None } else { Some(uri) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct FaultingProcessor;

    impl ExternalAudioProcessor for FaultingProcessor {
        fn prepare(&mut self, _sample_rate_hz: f32, _max_block_size: usize) {}
        fn reset(&mut self) {}
        fn process_stereo(&mut self, _left: &mut [f32], _right: &mut [f32]) -> bool {
            false
        }
    }

    #[test]
    fn discovers_recursive_clap_and_multi_plugin_lv2_with_prefixes_and_decimals() {
        let dir = tempfile::tempdir().unwrap();
        let clap_vendor = dir.path().join("clap").join("VendorA");
        let lv2_dir = dir.path().join("lv2");
        fs::create_dir_all(&clap_vendor).unwrap();
        fs::write(clap_vendor.join("MySynth.clap"), b"dummy").unwrap();

        let lv2_bundle = lv2_dir.join("multi.lv2");
        fs::create_dir_all(&lv2_bundle).unwrap();
        fs::write(
            lv2_bundle.join("manifest.ttl"),
            r"
@prefix lv2core: <http://lv2plug.in/ns/lv2core#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix ex: <http://example.org/plugins/> .

ex:comp
    a lv2core:Plugin ;
    lv2core:default 0.5 ;
    rdfs:seeAlso <plugins.ttl> .

<http://example.org/plugins/eq>
    a <http://lv2plug.in/ns/lv2core#Plugin> ;
    rdfs:seeAlso <plugins.ttl> .
",
        )
        .unwrap();
        fs::write(
            lv2_bundle.join("plugins.ttl"),
            r#"
@prefix doap: <http://usefulinc.com/ns/doap#> .
@prefix ex: <http://example.org/plugins/> .

ex:comp
    doap:name "Example \"Pro\" Compressor" .

<http://example.org/plugins/eq>
    doap:name "Example EQ" .
"#,
        )
        .unwrap();

        let clap = discover_clap_plugins(&[dir.path().join("clap")]);
        assert_eq!(clap.len(), 1);
        assert_eq!(clap[0].id, "clap:MySynth");
        assert_eq!(clap[0].format, ExternalPluginFormat::Clap);

        let lv2 = discover_lv2_plugins(&[lv2_dir]);
        assert_eq!(lv2.len(), 2);
        assert_eq!(lv2[0].id, "http://example.org/plugins/comp");
        assert_eq!(lv2[0].name, "Example \"Pro\" Compressor");
        assert_eq!(lv2[1].id, "http://example.org/plugins/eq");
        assert_eq!(lv2[1].name, "Example EQ");
    }

    #[test]
    fn external_bridge_fault_guard_bypasses_cleanly() {
        let state = ExternalPluginState {
            plugin_id: "clap:faulty".to_owned(),
            format: ExternalPluginFormat::Clap,
            parameters: BTreeMap::new(),
            state_blob_b64: None,
        };
        let mut bridge = ExternalPluginBridge::new(state, Box::new(FaultingProcessor));
        bridge.prepare(48_000.0, 128);
        assert!(!bridge.is_faulted());

        let mut l = [f32::NAN, 0.5, f32::INFINITY, -0.5];
        let mut r = [-0.5_f32; 4];
        let mut buf = AudioBuffer::new(&mut l, &mut r);
        bridge.process(&mut buf);
        assert!(bridge.is_faulted());
        assert_eq!(l, [0.0, 0.5, 0.0, -0.5]);
    }

    #[test]
    fn lv2_parser_handles_triple_quotes_comma_see_also_and_turtle11_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("modern.lv2");
        fs::create_dir_all(&bundle).unwrap();
        fs::write(
            bundle.join("manifest.ttl"),
            r#"
PREFIX lv2: <http://lv2plug.in/ns/lv2core#> .
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

<http://example.org/modern>
    a lv2:Plugin ;
    rdfs:comment """Line one. Line two.""" ;
    rdfs:seeAlso <empty.ttl>, <names.ttl> .
"#,
        )
        .unwrap();
        fs::write(bundle.join("empty.ttl"), "").unwrap();
        fs::write(
            bundle.join("names.ttl"),
            r#"
PREFIX doap: <http://usefulinc.com/ns/doap#> .

<http://example.org/modern>
    doap:name """Modern Reverb""" .
"#,
        )
        .unwrap();

        let lv2 = discover_lv2_plugins(&[dir.path().to_path_buf()]);
        assert_eq!(lv2.len(), 1);
        assert_eq!(lv2[0].id, "http://example.org/modern");
        assert_eq!(lv2[0].name, "Modern Reverb");
    }

    #[test]
    fn external_bridge_syncs_registered_parameters_in_place() {
        #[derive(Debug)]
        struct ParamProcessor {
            gain: f32,
        }
        impl ExternalAudioProcessor for ParamProcessor {
            fn prepare(&mut self, _sr: f32, _bs: usize) {}
            fn reset(&mut self) {}
            fn process_stereo(&mut self, _l: &mut [f32], _r: &mut [f32]) -> bool {
                true
            }
            fn set_parameter(&mut self, id: &str, value: f32) -> bool {
                if id == "gain" {
                    self.gain = value;
                    true
                } else {
                    false
                }
            }
        }

        let mut params = BTreeMap::new();
        params.insert("gain".to_owned(), 0.25);
        let state = ExternalPluginState {
            plugin_id: "clap:test".to_owned(),
            format: ExternalPluginFormat::Clap,
            parameters: params,
            state_blob_b64: None,
        };
        let mut bridge = ExternalPluginBridge::new(state, Box::new(ParamProcessor { gain: 0.0 }));
        bridge.prepare(48_000.0, 128);
        assert_eq!(bridge.parameter("gain"), Some(0.25));
        assert!(bridge.set_parameter("gain", 0.75));
        assert_eq!(bridge.parameter("gain"), Some(0.75));
        assert!(!bridge.set_parameter("gain", f32::NAN));
        assert_eq!(bridge.parameter("gain"), Some(0.75));
    }

    #[test]
    fn external_bridge_processes_mono_and_multichannel_pairwise() {
        #[derive(Debug)]
        struct ScaleProcessor;
        impl ExternalAudioProcessor for ScaleProcessor {
            fn prepare(&mut self, _sample_rate_hz: f32, _max_block_size: usize) {}
            fn reset(&mut self) {}
            fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) -> bool {
                assert_eq!(left.len(), right.len());
                for s in left {
                    *s = sanitize_sample(*s) * 2.0;
                }
                for s in right {
                    *s = sanitize_sample(*s) * 3.0;
                }
                true
            }
        }

        let state = ExternalPluginState {
            plugin_id: "clap:scale".to_owned(),
            format: ExternalPluginFormat::Clap,
            parameters: BTreeMap::new(),
            state_blob_b64: None,
        };
        let mut bridge = ExternalPluginBridge::new(state, Box::new(ScaleProcessor));
        bridge.prepare(48_000.0, 2);

        let mut mono = [0.5_f32; 5];
        {
            let mut chans = [mono.as_mut_slice()];
            bridge.process(&mut AudioBuffer::from_channels(&mut chans));
        }
        assert!(
            mono.iter().all(|&s| (s - 1.0).abs() < 1e-6),
            "mono external output: {mono:?}"
        );

        let mut c0 = [0.5_f32; 3];
        let mut c1 = [0.5_f32; 3];
        let mut c2 = [0.5_f32; 3];
        {
            let mut chans = [c0.as_mut_slice(), c1.as_mut_slice(), c2.as_mut_slice()];
            bridge.process(&mut AudioBuffer::from_channels(&mut chans));
        }
        assert!(c0.iter().all(|&s| (s - 1.0).abs() < 1e-6));
        assert!(c1.iter().all(|&s| (s - 1.5).abs() < 1e-6));
        // Channels beyond the main stereo pair pass through dry rather than re-entering the
        // stateful stereo backend.
        assert!(c2.iter().all(|&s| (s - 0.5).abs() < 1e-6));
    }
}
