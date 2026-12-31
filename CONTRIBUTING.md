# Contributing

Issues and focused pull requests are welcome. Report sensitive problems through the [security policy](SECURITY.md). For a bug, include your OS, commit or release, a wallet-free reproduction and the expected and actual results. Keep private logs and runtime files off GitHub.

## Check a change

Follow the [source setup](README.md) for Rust, Node and the C toolchain. Use Python 3.11+ (CI uses 3.12), rustfmt and Clippy. Run these from the repository root. The first two commands populate the caches used by the offline checks.

```sh
cargo fetch --locked
npm --prefix web ci
python -B tools/check.py --module strategy --action test
```

Pick the affected [module](docs/architecture.md). `build`, `test-build`, `test` and `check` select the scope. The bridge tests use stand-ins. Never supply signing credentials.

Before a PR, use an isolated Python environment and run the same gate as CI.

```sh
python -m pip install playwright==1.62.0
python -m playwright install chromium
python -B tools/check.py --browser
```

On Linux use `python -m playwright install --with-deps chromium` if system dependencies are missing. `--reference` additionally needs [local historical inputs](docs/run-log.md) and is optional.

## Keep the change reviewable

Name the behavior that changed, add a failing case for the old behavior, and report what you ran. For public interfaces, include evidence that old callers and stored data still work. Describe migration and rollback limits before proposing an incompatible change. The same checks apply to agent-assisted work.

To test packaging locally on Windows x64, build the web assets first, run `cargo build --locked --release --features ui`, then `python -B tools/package.py`. It verifies licenses and runs an extracted demo. Keep the [MIT license](LICENSE), [third-party notices](THIRD_PARTY_NOTICES.txt) and chart attribution. The signer’s Python dependencies are separate. Review licenses again for other distribution targets.

## Publishing

Only upstream `main` can publish. A docs-only push runs `python -B tools/check.py --docs`. For other pushes, the [packaging job](tools/payload.py) builds the latest release tag and the candidate in one Windows checkout with the same toolchain and proposed version.

- Compare the Windows executable, including its embedded dashboard and notices. Ignore linker build IDs and recognized Rust diagnostic positions in memory. The download keeps the original bytes.
- Compare the Python signer's syntax tree and dependency pins without running it. ZIP timestamps, source listings and standalone tests do not enter the comparison.
- Only a changed program that passes all checks can advance Latest. Identical output skips the version commit, tag, upload and publication. An invalid baseline or unsupported binary layout fails the job.

Keep Rust and web versions in sync. Set a higher version before pushing or let CI propose the next patch. For custom notes, start the final commit body with `Release notes` on a line by itself. Verify the tag and downloads after publishing, then fast-forward after any automatic version commit. Never move a published tag.
