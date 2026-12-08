## Summary

<!-- Briefly describe what this PR changes and why. Link related issues with `Closes #123`. -->

## Checklist

- [ ] `just check` (`cargo xtask check`) passes locally
- [ ] Crate dependency layering (`cargo xtask deps`) is respected
- [ ] Headless unit/integration tests added or updated (using `MockPipeWire` where applicable)
- [ ] Real-time safety rules respected (zero allocations/locks/syscalls/panics in audio callbacks)
- [ ] Docs updated (`docs/protocol.md`, `docs/mcp.md`, `docs/architecture.md`) if public API changed
