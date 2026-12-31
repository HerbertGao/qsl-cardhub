# AGENTS.md

面向在本仓库中协作的维护者与自动化助手。

## 项目简介

QSL 分卡助手（qsl-cardhub）是业余无线电 QSL 卡片管理桌面应用：Rust + Tauri 2 后端、Vue 3 前端；可选配套云端查询与同步服务见 `web_query_service/`。

详细开发流程、目录结构、构建与 CI 见 [docs/development.md](docs/development.md)。

## 仓库布局

```text
src/                 # Rust 后端（Tauri commands、打印、QRZ、顺丰、同步等）
web/                 # 桌面前端（Vue 3 + Element Plus）
web_query_service/   # Cloudflare Workers 查询与同步服务（独立子项目）
config/              # 打包随带的模板与默认配置
docs/                # 架构、部署与 API 说明
scripts/             # 版本、构建、发布脚本
```

## 约定

- **双栈**：根目录改动主要影响桌面端；`web_query_service/` 独立部署，改一端时注意 CI 路径范围（见 development 文档）。
- **不越界改产品**：未经需求不要改动 QRZ 查询、同步契约等与线上行为相关的逻辑；文档与工具链清理不应改变运行时行为。
- **Rust**：`rustfmt` + `clippy`；错误处理用 `Result` + `anyhow`/`thiserror`。
- **前端**：`web/` 内 TypeScript 严格模式；Rust 模型变更后运行 `cargo test export_bindings --features ts-rs` 并提交 `web/src/types/generated/`。
- **提交信息**：`类型: 中文描述`（`feat` / `fix` / `docs` / `refactor` / `test` / `chore`）。

## 常用命令

```bash
cargo tauri dev          # 桌面开发
cargo test               # Rust 测试
cd web && pnpm run build # 前端生产构建

cd web_query_service && pnpm run dev   # 查询服务本地开发
```

## 文档索引

| 文档 | 说明 |
|------|------|
| [docs/development.md](docs/development.md) | 环境与开发、构建、CI |
| [docs/cloud-sync-api-spec.md](docs/cloud-sync-api-spec.md) | 云端同步 API（自托管） |
| [docs/web-query-service-deploy.md](docs/web-query-service-deploy.md) | 查询服务部署 |
| [docs/multi-tenant-design.md](docs/multi-tenant-design.md) | 多租户设计 |
| [docs/aliyun-cdn-setup.md](docs/aliyun-cdn-setup.md) | 更新 CDN |
| [docs/sf-express-config.md](docs/sf-express-config.md) | 顺丰面单配置 |
| [docs/sf-route-push-receiver.md](docs/sf-route-push-receiver.md) | 顺丰路由推送回调 |

许可证见 [LICENSE](LICENSE)。