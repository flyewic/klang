# Git, PR & Release Workflow

## Branching

- `main` is protected. Never commit directly to `main`.
- Branch naming: `feat/<topic>`, `fix/<topic>`, `refactor/<topic>`, `docs/<topic>`, `chore/<topic>`.
- Keep PRs small, focused on one issue/milestone slice, and rebase/squash cleanly.

## Commits

Validated by `.githooks/commit-msg` (`cargo xtask commit-msg`):

```text
<type>(<scope>): <lowercase subject without trailing period>
```

- **Types:** `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `build`, `ci`, `chore`, `revert`
- **Scopes:** `repo`, `workspace`, `tooling`, `deps`, `docs`, `nix`, `xtask`, `protocol`, `client`, `config`, `dsp`, `effects`, `pw`, `engine`, `daemon`, `cli`, `gui`, `control`

## Versioning & Releases

- Klang follows **Semantic Versioning** (`MAJOR.MINOR.PATCH`).
- Protocol compatibility is tracked independently via `klang-protocol::PROTOCOL_VERSION` (`1.0`).
- Releases are **tag-triggered** via `.github/workflows/release.yml`:
  1. Update `version` in `Cargo.toml` (`flake.nix` reads it automatically), refresh `Cargo.lock`, and move `[Unreleased]` entries in `CHANGELOG.md` under `[X.Y.Z] - YYYY-MM-DD`.
  2. Merge the release prep PR into `main`.
  3. Tag `vX.Y.Z` on `main` and push the tag (`git tag -s vX.Y.Z -m "vX.Y.Z" && git push origin vX.Y.Z`).
  4. GitHub Actions builds Linux `x86_64` and `aarch64` release tarballs (`klangd`, `klang`, `klang-gui`, `klang-control`, `klang-desktop`, systemd units, desktop entry, icons, `LICENSE`, `README.md`, `CHANGELOG.md`), runs `nix flake check`, generates `SHA256SUMS.txt`, and publishes the GitHub Release.
