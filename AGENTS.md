# HYPE Grid

- Start with the [module map](docs/architecture.md) and [verification commands](CONTRIBUTING.md). Run the affected module in isolation, then the shared check for cross-module changes.
- Preserve published Rust imports, snapshot fields, CLI options and restart behavior. Keep new policy IDs readable by old clients. Test both the changed behavior and unchanged compatibility cases.
- Keep the engine as the only writer. Use temporary simulation data and offline fixtures. Do not access accounts, sign, start or change live trading, or publish without explicit authorization for that task. Read [operations](docs/operations.md) before any authorized deployment.

- A request to push public changes to upstream `main` includes the automatic GitHub Release. Check the previous tag, include upgrade notes in the commit, then verify CI, the published tag, Latest and downloaded assets. See [publishing](CONTRIBUTING.md#publishing). This grants no permission to deploy a trading process.
