//! Thin `mimalloc` wrapper with low-RSS defaults for Klang's long-running daemons.
//!
//! Isolates the narrow `libmimalloc-sys` option FFI so all binary crates keep
//! `unsafe_code = "forbid"`.

pub use mimalloc::MiMalloc;

// Enum indices from `mimalloc/v3/include/mimalloc.h` (`mi_option_e`).
// Guarded at compile time against `mi_option_use_numa_nodes == 16` (immediately following
// `mi_option_purge_delay == 15`) so an upstream renumbering fails to build loudly.
const _: () = assert!(libmimalloc_sys::mi_option_use_numa_nodes == 16);
const MI_OPTION_ARENA_EAGER_COMMIT: libmimalloc_sys::mi_option_t = 4;
const MI_OPTION_PURGE_DELAY: libmimalloc_sys::mi_option_t = 15;

/// Early Linux constructor (runs before `main()` and before Rust `std` initializes its first
/// heap allocation) so mimalloc's very first arena is created with lazy commit enabled.
#[cfg(target_os = "linux")]
extern "C" fn pre_main_tune() {
    tune_for_low_rss();
}

#[cfg(target_os = "linux")]
#[used]
#[expect(
    unsafe_code,
    reason = "ELF .init_array.00101 runs before main() so mimalloc's first arena uses lazy commit"
)]
#[unsafe(link_section = ".init_array.00101")]
static PRE_MAIN_TUNE: extern "C" fn() = pre_main_tune;

/// Configures `mimalloc` for low steady-state RSS on small, long-running Linux daemons:
/// disables eager arena commit and purges unused pages immediately without requiring
/// `MIMALLOC_*` environment variables.
///
/// Uses `mi_option_set_default`, so explicit `MIMALLOC_*` environment overrides still win.
/// Automatically runs before `main()` on Linux via `.init_array.00101`, and may also be
/// called explicitly at the start of `main()`.
pub fn tune_for_low_rss() {
    #[expect(
        unsafe_code,
        reason = "mimalloc option setters and collection are thread-safe C FFI calls"
    )]
    // SAFETY: `mi_option_set_default` and `mi_collect` are thread-safe, accept plain integer
    // option codes/values, and hold no Rust references across the FFI boundary.
    unsafe {
        libmimalloc_sys::mi_option_set_default(MI_OPTION_ARENA_EAGER_COMMIT, 0);
        libmimalloc_sys::mi_option_set_default(MI_OPTION_PURGE_DELAY, 0);
        libmimalloc_sys::mi_collect(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tune_for_low_rss_runs_cleanly() {
        tune_for_low_rss();
    }
}
