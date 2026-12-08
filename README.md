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
