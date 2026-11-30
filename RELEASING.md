# Releasing

Releases are built and published by `.github/workflows/release.yml` when a
`vX.Y.Z` tag is pushed.

## Cut a release

1. Update `version` under `[workspace.package]` in `Cargo.toml` and run
   `cargo check` so `Cargo.lock` follows.
2. Add a `## X.Y.Z — YYYY-MM-DD` section at the top of `CHANGELOG.md`. Its
   text becomes the GitHub Release notes.
3. Check locally: `scripts/release.sh check-tag vX.Y.Z`.
4. Commit, push to `main`, wait for CI to pass, then tag and push:

   ```bash
   git tag -a vX.Y.Z -m "agent-terminal X.Y.Z"
   git push origin vX.Y.Z
   ```

A tag with a suffix (`v0.4.0-rc.1`) is published as a GitHub pre-release and
does not update Homebrew.

## What the workflow does

| Job | |
|---|---|
| Prepare | Fails unless the tag, `Cargo.toml` version and a `CHANGELOG.md` section agree; extracts the release notes. |
| CI | Runs the full CI workflow (fmt, clippy, tests on Linux and macOS, ANSI round-trip) on the tag. |
| Build | `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` (static), `aarch64-apple-darwin`, `x86_64-apple-darwin`; smoke-tests native binaries; packages `agent-terminal-<target>.tar.gz` (binary, completions, LICENSE, README, CHANGELOG). |
| Publish | Adds `agent-terminal-completions.tar.gz` and `SHA256SUMS`, attests build provenance, creates (or updates) the GitHub Release. |
| Homebrew | Writes `Formula/agent-terminal.rb` in `cavanaug/homebrew-tap` and pushes it. |

## Re-running and dry runs

Actions → Release → *Run workflow*:

- `publish: false` (default) is a dry run: `tag` can be any ref (e.g.
  `main`). Everything is built and kept as run artifacts; nothing is
  published.
- `publish: true` with an existing tag (re)creates that release, re-uploading
  the assets (`--clobber`), and updates Homebrew.

## One-time setup

- **`HOMEBREW_TAP_TOKEN`** repository secret: a fine-grained personal access
  token with *Contents: read and write* on `cavanaug/homebrew-tap` only.
  Without it the Homebrew job is skipped with a warning.
- Settings → Actions → General → *Workflow permissions* can stay read-only;
  the publish job asks for `contents: write` itself.

## Local helpers

```bash
scripts/release.sh version                    # 0.3.0
scripts/release.sh notes 0.3.0                # the CHANGELOG section
scripts/release.sh package TARGET BIN COMPLETIONS_DIR OUT_DIR
scripts/release.sh formula 0.3.0 SHA256SUMS   # the Homebrew formula
```
