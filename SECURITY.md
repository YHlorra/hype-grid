# Security

## Report privately

Do not put vulnerabilities, credentials, wallet addresses, logs or ledger files in public issues or pull requests. If GitHub offers **Report a vulnerability** on the [Security tab](https://github.com/YHlorra/hype-grid/security), use it. Otherwise open a [contact request](https://github.com/YHlorra/hype-grid/issues/new?title=Private%20security%20contact%20request) with just that title. Wait for a private channel before sharing details.

Include the affected version, impact and a minimal offline reproduction with synthetic data. Focus reports on the latest release and `main`. Older builds should be checked against a current version in isolation.

## Trust boundary

- The demo and replay use simulated orders. Live operation can spend funds. Test reports must never require a real account, order or signature.
- The local API is read-only. Live monitoring uses Basic authentication over loopback HTTP. Keep the endpoint, discovery files and credentials off public networks and out of browser URLs.
- The signer checks an independent local grant. A process with the same OS privileges can still replace scripts or read sensitive files. Use protected directories and a dedicated identity for isolation.
- Report authorization bypasses, unexpected writes, data exposure, or failures that can duplicate orders or release unverified funds. Market losses, exchange outages and a compromised host alone fall outside this boundary. Reassess this model before adding remote access or writable routes.

If credentials may have leaked, revoke the exchange agent independently, verify open orders at the venue and preserve local evidence privately. Stopping the process or revoking a local grant can leave orders open. See [recovery](docs/operations.md#异常处置).
