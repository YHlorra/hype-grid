# HYPE Grid

- 从 `python -B tools/check.py --help` 选择检查。原模型与外部协议的取舍见[复核记录](docs/run-log.md)。
- 研究和模拟不授予签名、资金操作、实盘或对外发布权限。按账户和用途分别取得明确授权，操作前读[运行指南](docs/operations.md)。
- 应用与 Agent 可通过[只读接口](docs/api.md)和[标准库适配器](examples/workbench/client.py)接入。内置界面为可选功能，接入示例默认使用本机离线模拟，不自动启动实盘或读取凭据。
