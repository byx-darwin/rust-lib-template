# Rust Library Template

[![CI](https://github.com/byx-darwin/rust-lib-template/actions/workflows/build.yml/badge.svg)](https://github.com/byx-darwin/rust-lib-template/actions/workflows/build.yml)

Rust 项目模板，支持生成 CLI、Laravel + Volo-HTTP 服务器或两者。

最低支持 Rust 1.99.0。

## 快速开始

### 1. 生成新项目

```bash
cargo generate --git https://github.com/byx-darwin/rust-lib-template
```

按提示输入项目名称、作者信息和项目描述，再选择 `cli`、`server` 或 `both`。默认值是 `cli`。非交互生成时可用 `--define project_kind=server` 或 `--define project_kind=both` 指定模式。

### 2. 进入项目目录

```bash
cd {{ project-name }}
```

### 3. 安装开发工具

```bash
make install-tools
```

这会安装 `cargo-edit`, `cargo-watch`, `cargo-audit` 等常用工具。

### 4. 构建和测试

```bash
# 构建项目
make build

# 运行测试
make test

# 代码检查和格式化
make lint
```

### 5. 运行项目

生成 CLI 时，可以运行以下命令：

```bash
# 查看帮助
cargo run -- --help

# 运行主命令
cargo run -- run

# 生成 shell 自动补全脚本
cargo run -- completions bash > ~/.bash_completion.d/{{ project-name }}
```

## Laravel + Volo-HTTP 服务器

选择 `server` 或 `both` 时，服务器使用 Volo-HTTP 接收请求，再交给 Laravel 的 Router 和中间件。可分别选择以下模块。

| 生成参数 | 可选值 | 默认 |
| --- | --- | --- |
| `laravel_session` | `off`、`memory`、`redis` | `off` |
| `laravel_database` | `none`、`sqlite`、`postgres`、`mysql` | `none` |
| `laravel_redis` | Redis 缓存开关 `true`、`false` | `false` |
| `laravel_queue` | `sync`、`redis` | `sync` |
| `laravel_views` | MiniJinja 页面开关 `true`、`false` | `false` |
| `traceway` | Traceway 日志、链路追踪和基础指标 `true`、`false` | `false` |
| `server_http_client` | Volo-HTTP 出站客户端，支持 JSON 和 Protobuf `true`、`false` | `false` |
| `server_protobuf` | Protobuf over HTTP `true`、`false` | `false` |
| `server_rate_limit` | 双层限流和应用自管计数接口 `true`、`false` | `false` |
{%- if project_kind != "cli" %}

生成后的应用装配在 `apps/server/src/app.rs`，路由和处理器分别在 `apps/server/src/routes/` 和 `apps/server/src/http/handlers/`。[服务端架构和扩展位置](docs/architecture.md#server-layout)
{%- endif %}

例如，同时生成 CLI 和服务器，并选用内存会话与 SQLite。

```bash
cargo generate --git https://github.com/byx-darwin/rust-lib-template \
  --name my-service --define project_kind=both \
  --define laravel_session=memory --define laravel_database=sqlite
cd my-service
cargo generate-lockfile
cargo run --locked -p my-service-server -- key:generate
make run-server
```

首次普通构建也会解析所选依赖并生成 `Cargo.lock`。提交生成后的锁文件即可在之后使用 `--locked`。服务默认监听 `127.0.0.1:8080`，可用 `SERVER_ADDR` 和 `RUST_LOG` 调整监听地址和日志级别。服务器的 `serve` 命令也支持用 `--host` 和 `--port` 覆盖监听地址。客户端使用的主机名或端口与 `SERVER_ADDR` 不同时，可设置 `APP_URL` 为客户端访问的 URL，供 Laravel 生成链接和校验请求 Host。运行 `curl --fail http://127.0.0.1:8080/health` 会返回 `ok`。

- **会话**。选择内存或 Redis 会话后启用 `/session` 示例路由。使用 `key:generate` 初始化 `.env`，在部署环境提供持久的 `APP_KEY`。
- **数据库**。SQLite 默认使用本地 `database.sqlite`。PostgreSQL 或 MySQL 通过 `DATABASE_URL` 配置连接。数据库选项会注册项目根目录的 `database/migrations`。在项目根目录用服务器的 `make:migration` 创建迁移，再用 `migrate` 执行。
- **Redis**。Redis 缓存、会话和队列任意一项选中都会启用 Redis 依赖。通过 `REDIS_URL` 配置实例。共用一个 Redis 实例时，URL 省略末尾的库号，例如 `redis://127.0.0.1:6379`，并设置 `REDIS_DB=0` 和 `REDIS_CACHE_DB=1`。这样清理缓存时可以保留会话与队列。Redis 队列通过 `cargo run -p <项目名>-server -- queue:work` 启动 worker。若同时选择数据库，先执行 `migrate` 创建失败任务表。只选 Redis 队列时，失败任务记入日志后丢弃。
- **视图**。启用 MiniJinja 后访问 `/preview` 可以查看示例页面。
- **本地验收**。生成服务器后运行 `cargo build --workspace`，再执行 `python3 apps/server/tests/smoke.py target/debug/<项目名>-server`。流式关停用例使用 Unix SIGTERM。

Laravel 和 Volo-HTTP 直接使用 crates.io 发布版本。升级时更新 `apps/server/Cargo.toml` 中的版本约束和生成项目的锁文件，再运行验收。

### 部署环境和服务版本

生成的服务器用 `APP_ENV` 指定 Laravel 环境，例如本机 `local`、测试 `testing`、预发布 `staging` 或生产 `production`。可以用同一份二进制部署到多个环境。用 `APP_VERSION` 设置该次部署的版本，支持标签（`v1.0.0`）、Git 提交 SHA 和组合值（`v1.0.0+gabc1234`）。访问 `GET /api/version` 会直接返回版本字符串。

未指定运行时版本时，服务使用编译时的 `APP_BUILD_VERSION`，再回退到 Cargo 包版本。生成项目的 GitHub Actions 在 tag 构建时写入 tag，在其他构建时写入本次构建的提交 SHA。本地也可以在编译时写入版本，例如 `APP_BUILD_VERSION="$(git rev-parse --short=12 HEAD)" cargo build --release`。

### 服务器日志

Laravel 统一管理日志，默认写 stderr。选择 `LOG_FORMAT=json` 后可以逐行读取 JSON。用 `RUST_LOG` 或 `LOG_LEVEL` 设置本地过滤条件，前者优先。本机 `APP_ENV=local` 的普通访问日志为 INFO，其他环境为 DEBUG。

要让服务自行保存日志，设置 `APP_LOG_BOUNDED_FILE=true`。默认在 `storage/logs/bounded/default/` 写脱敏 JSONL，单文件 100 MiB，所有受管日志合计 1 GiB。单文件满后轮转，总额度不足时回收最旧归档。可用 `APP_LOG_FILE_MAX_BYTES`、`APP_LOG_FILE_TOTAL_BYTES`、`APP_LOG_FILE_LEVEL` 调整容量与过滤级别。共用目录的进程各设不同的 `APP_LOG_FILE_INSTANCE`。实例目录及父目录只授予服务账号和运维写权限。从旧版迁移时，移除 `LOG_CHANNEL` 中的 `daily` 及 `LOG_DAILY_*`，已有文件可另行归档。

每个受管文件按行写 JSON。下列字段可供采集器使用。

| 字段 | 内容 |
| --- | --- |
| `timestamp`、`level`、`target`、`message` | UTC RFC 3339 时间、日志级别、审核过的来源、脱敏正文 |
| `trace_id`、`span_id` | 有有效链路上下文时写入，方便与 Traceway 关联 |
| `route`、`status`、`duration_ms` | 已识别的请求完成日志可包含路由模板、HTTP 状态和毫秒耗时 |
| `redaction.policy_version`、`redaction.applied` | 字段策略版本及是否发生替换。为满足字节上限而缩短的记录仅保留基本字段和可用的关联 ID |
| `truncated` | 布尔值 `true` 表示记录因字段数量、层数或字节上限而缩短 |

CLI 的 `run` 结果写 stdout，日志和诊断写 stderr。无效的生效过滤器会报错并退出 1。`CLI_VERBOSE` 接受 `true`、`false`、`1`、`0`；帮助、版本和补全可独立于配置使用。[CLI 过滤优先级](docs/config.md#cli-logging)

### Traceway 日志、链路与指标

生成服务器或组合项目时加上 `--define traceway=true`。在生成项目的 `.env` 中设置以下变量，启动服务器后即可通过 OTLP/HTTP 导出。自托管实例将基础地址替换为自己的 `https://主机/api/otel`。未设置端点时服务可独立运行。

```dotenv
APP_ENV=staging
APP_VERSION=v1.0.0
OTEL_SERVICE_NAME=my-service
OTEL_EXPORTER_OTLP_ENDPOINT=https://cloud.tracewayapp.com/api/otel
OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer YOUR_PROJECT_TOKEN"
# 启用独立 Logs，上报 TRACE 至 ERROR 全部五级
OTEL_LOGS_EXPORTER=otlp
OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE=delta
```

Laravel 延续入站 `traceparent`，记录匹配的路由和请求内的框架操作。HTTP 指标独立于链路采样，记录 Laravel 请求直至响应体结束或释放；Laravel 内置的静默探活与开发热更新流除外。请求维度包括规范化方法、匹配的路由模板和响应状态码。

在 Traceway 的 Logs 中按服务、环境、版本查找请求，使用 trace ID 打开对应的已采样链路。本地 `RUST_LOG` 可单独设为 `warn`。`OTEL_LOGS_EXPORTER=none` 关闭独立日志，`OTEL_SDK_DISABLED=true` 关闭远端遥测。日志专用的 `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` 需要包含完整路径，`OTEL_EXPORTER_OTLP_LOGS_HEADERS` 可覆盖通用凭据。有界队列满或投递失败时，本机 stderr 输出分类计数。

云端只保留审核过的字段和 SQL 结构；陌生正文为 `[UNCLASSIFIED]`，未知查询为 `[SQL_REDACTED]`。联系方式与凭据遮蔽。订单号默认遮蔽。确需云端按订单号排障时，在业务订单类型上实现 `order_logging::OrderForLogging`，仅在订单创建成功后用该对象调用 `order_logging::created` 并显式选择 `Reference::IncludeInCloudLog`。订单号只进入这一条 Logs 的结构化属性；普通日志的同名字段、文件和 span 仍受脱敏策略约束。

链路资源和下列六项指标都携带环境 `deployment.environment.name` 和版本 `service.version`。多个环境可共用同一 Traceway 项目和服务名。在指标图表编辑器用这两个标签筛选，或用 Group By 比较不同部署。回读链路的原始 OTLP 数据时，两个值位于 Resource 属性中。若部署平台通过 `OTEL_RESOURCE_ATTRIBUTES` 显式提供这两个属性，对应属性各自优先。`service.version` 也会成为 `/api/version` 返回的值。

| 观测项 | 在 Traceway 中使用的指标 |
| --- | --- |
| QPS | 对 `http.server.request.duration` 选择 `rate`，Traceway 按窗口秒数折算请求次数 |
| 5xx 错误率 | 将 `http.server.request.count` 按 `http.response.status_code` 分组求和，取 500–599 的合计除以同一窗口的总数 |
| P95、P99 延迟 | 对 `http.server.request.duration` 直方图取分位数，单位为秒 |
| 并发请求 | `http.server.active_requests`，含正在发送响应体的请求 |
| 进程 CPU | `process.cpu.utilization`，占进程可用 CPU 容量的比例 |
| 进程 RSS | `process.memory.usage`，常驻内存字节数 |

本地验收可在 Python 虚拟环境安装 `opentelemetry-proto`，构建后执行 `python apps/server/tests/traceway.py target/debug/<项目名>-server`。测试会启动回环 OTLP 接收端并检查收到的 Protobuf 数据。

## 项目结构

```
.
├── apps/
│   ├── cli/          # CLI 应用入口，按生成模式包含
│   └── server/       # HTTP 服务端，按生成模式包含
├── crates/
│   └── core/         # 核心业务逻辑库
├── docs/             # 项目文档
├── specs/            # 功能规格说明
├── Makefile          # 常用命令集合
└── Cargo.toml        # 工作区配置
```

## 开发工作流

```bash
# 监听文件变化自动测试
make test-watch

# 检查工作区所有目标和特性
make check

# 运行格式检查、Clippy、测试和依赖审计
make ci

# 生成 API 文档
make docs
```

## 配置

生成的项目支持从多个位置读取配置：

1. 内置默认值
2. 配置文件：`$XDG_CONFIG_HOME/<project-name>/config.toml`
3. 环境变量：`<PROJECT_NAME>_` 前缀
4. 命令行参数（最高优先级）

## 特性

- ✅ Rust 2024 Edition
- ✅ 严格的 lint 配置（clippy pedantic）
- ✅ 完整的测试框架（rstest, proptest）
- ✅ 自动 CI/CD（GitHub Actions）
- ✅ 依赖安全检查（cargo-audit, cargo-deny）
- ✅ Shell 自动补全生成
- ✅ 配置文件支持
- ✅ 结构化日志（tracing）
- ✅ 错误处理最佳实践（thiserror, miette）

## 许可证

MIT — 详见 [LICENSE.md](LICENSE.md)。
