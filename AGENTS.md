# HYPE Grid

- Start with the [module map](docs/architecture.md) and [verification commands](CONTRIBUTING.md). Run the affected module in isolation, then the shared check for cross-module changes.
- Preserve published Rust imports, snapshot fields, CLI options and restart behavior. Keep new policy IDs readable by old clients. Test both the changed behavior and unchanged compatibility cases.
- Keep the engine as the only writer. Use temporary simulation data and offline fixtures. Do not access accounts, sign, start or change live trading, or publish without explicit authorization for that task. Read [operations](docs/operations.md) before any authorized deployment.
- On an authorized push to upstream `main`, follow the [publishing rules](CONTRIBUTING.md#publishing). Only changes to the built program or signer can trigger a release. Check the comparison result before reporting publication or a skip. This grants no permission to deploy a trading process.
