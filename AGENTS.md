# Working on Kielbox

Read [README.md](README.md), [Development](docs/DEVELOPMENT.md) and
[Desktop status](docs/STATUS.md) first.

- **Say what a change does on each platform.** A PR description covers Windows,
  macOS, Linux X11 and Linux Wayland: what works, what was verified and how, or why
  a platform is left for later. Update the platform table in
  [docs/STATUS.md](docs/STATUS.md#platform-support) when support changes.
- **Label performance numbers.** Every number is *measured* (with the hardware,
  build profile and command) or *estimated*. Do not present historical
  measurements as results for the current build.
- **Shared files need care.** Root `Cargo.toml`, `Cargo.lock` and
  `docs/STATUS.md` are edited by many changes at once. Keep edits to them small.
  Put dependency additions and bumps in their own commit that says why.
  Never hand-merge `Cargo.lock`: take one side, then let Cargo regenerate it
  (`cargo update -w` or the build itself) and commit the result.
- **Respect the dependency rules** in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md#dependency-rules);
  `scripts/ci/check-dependency-rules.py` enforces them.
