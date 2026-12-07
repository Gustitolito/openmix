# Contributing to OpenMix

Thank you for your interest in contributing to **OpenMix**!

## 1. Clean-Room Requirement (Mandatory)

All contributions must comply with [docs/CLEAN_ROOM_POLICY.md](docs/CLEAN_ROOM_POLICY.md):
- Submit only original Rust code, original assets, and original documentation.
- **Never** submit code copied from decompilers, proprietary binaries, or proprietary shaders/icons/presets.
- **Never** include proprietary binaries (`.exe`, `.dll`, etc.) in commits or PRs.

## 2. Development Workflow

1. Fork or branch from `main` using descriptive names:
   - `feat/<scope>-<short-name>`
   - `fix/<scope>-<short-name>`
   - `spec/<subsystem>`
   - `chore/<topic>`
2. Follow [Conventional Commits](https://www.conventionalcommits.org/) (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `chore:`).
3. Ensure all quality gates pass locally before opening a Pull Request:
   ```bash
   cargo fmt --all
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```

## 3. Code Review Standards

- Every functional change in `crates/*` should map to a clean-room specification in `docs/specs/` (or update one).
- Real-time paths (`openmix-audio`, `openmix-compositor` render loop) must avoid heap allocations and blocking locks on hot threads.
- Keep `unsafe` strictly minimized, isolated, and documented with a `// SAFETY:` invariant comment.
- Add unit tests (and integration/property tests where appropriate) for every new behavior.

## 4. License

By submitting a contribution, you agree that your work is licensed under the [Apache License, Version 2.0](LICENSE).
