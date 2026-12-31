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

The [change classifier](tools/release.py) compares the entire push, including deletions and both sides of renames. PRs and branches other than upstream `main` cannot publish.

| Changes on `main` | Checks | Release |
|---|---|---|
| Only guides, screenshots or community templates | `python -B tools/check.py --docs` checks public files, links and matching README commands | No |
| Standalone tests, examples or development utilities | Module and cross-platform checks | No |
| CI, packaging or release scripts | Full checks plus release builds and Windows package tests | No |
| Engine, UI, signing bridge, build inputs, dependencies or embedded notices | Full checks and verified packages | Yes |

For mixed pushes the last matching row applies. Classification uses file paths. A comment or an inline test in a production file still counts as a runtime change. When adding a runtime input outside the existing paths, extend the classifier and its tests.

Keep Rust and web versions in sync. A runtime push can set a higher version or let CI advance the patch number. Put `Release notes` on the first line of the final commit body for custom notes. After CI, verify the tag, Latest and the published downloads. Fast-forward after an automatic version commit and never move a published tag.
