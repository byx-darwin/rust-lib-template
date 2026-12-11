# 服务端 HTTP 状态码与错误响应

## 契约

`server` 和 `both` 生成 JSON 错误处理。启用 Protobuf 时使用同一份错误定义输出 PB 响应。CLI 无需选择该功能。HTTP 状态供客户端、代理和监控通用处理，业务错误码供客户端决定具体动作。成功响应保留端点原有状态和结构。

| HTTP | 业务错误码 | Protobuf `google.rpc.Code` |
| --- | --- | --- |
| 400 | `INVALID_REQUEST_BODY` | `INVALID_ARGUMENT` (3) |
| 401 | `UNAUTHENTICATED` | `UNAUTHENTICATED` (16) |
| 403 | `PERMISSION_DENIED` | `PERMISSION_DENIED` (7) |
| 404 | `ROUTE_NOT_FOUND` 或 `RESOURCE_NOT_FOUND` | `NOT_FOUND` (5) |
| 405 | `METHOD_NOT_ALLOWED` | `UNIMPLEMENTED` (12) |
| 409 | `ALREADY_EXISTS` 或 `STATE_CONFLICT` | `ALREADY_EXISTS` (6) 或 `ABORTED` (10) |
| 412 | `PRECONDITION_FAILED` | `FAILED_PRECONDITION` (9) |
| 413 | `REQUEST_BODY_TOO_LARGE` | `RESOURCE_EXHAUSTED` (8) |
| 415 | `UNSUPPORTED_MEDIA_TYPE` | `INVALID_ARGUMENT` (3) |
| 422 | `VALIDATION_FAILED` | `INVALID_ARGUMENT` (3) |
| 429 | `RATE_LIMITED` | `RESOURCE_EXHAUSTED` (8) |
| 500 | `INTERNAL_ERROR` | `INTERNAL` (13) |
| 502/503 | `BAD_GATEWAY` / `SERVICE_UNAVAILABLE` | `UNAVAILABLE` (14) |
| 504 | `GATEWAY_TIMEOUT` | `DEADLINE_EXCEEDED` (4) |

未列出的 4xx/5xx 保留 HTTP 状态，提供通用错误码。应用可用类型化错误指定业务码和分类。未知异常只公开固定提示。验证错误可提供已筛选的字段路径和稳定规则码。

JSON 采用 Problem Details 对象，字段为 `type`、`title`、`status`、`code`、`requestId`，以及有公开字段错误时的 `violations`。默认媒体类型为 `application/problem+json`。客户端优先接受 `application/json` 时，以该媒体类型发送同一对象。其他 Accept 值使用默认错误表示，保留原始失败状态。JSON 错误响应包含 `Vary: Accept`。

PB 继续使用 `application/x-protobuf` 和 `google.rpc.Status` 的三个字段，追加 `ErrorInfo`、`RequestInfo` 和可选 `BadRequest` 详情。模板的通用错误域为 `rust-lib-template`。客户端按 Any 的类型 URL 读取详情。状态映射保持 400/415 为 3，413/429 为 8，503 为 14。

## 接入顺序和边界

- 在 Laravel 路由器外层根据路径前缀识别 `/api` 与可选的 `/pb`，包含各自的根路径。这样未匹配的请求也能选择正确编码。错误钩子和全局中间件在 Laravel 完成日志及流式封装前编码。外层处理其他应用中间件的直接拒绝，限量回收被替换的错误响应体以完成日志记录。用响应扩展传递类型化错误，并保留 Laravel 产生的响应状态与协议头。真正的路由未命中和业务资源未命中分别返回各自的业务码。
- 对 PB 路由上同时触发媒体类型和请求体大小限制的请求，应用统一返回 415。格式正确的请求仍沿用现有默认 2 MiB 和按路由配置的上限。网关或服务器在应用中间件外提前终止的请求，遵循各自的错误协议。
- API 入口使用 Laravel RequestId 生成唯一 ID 送入 Laravel 内核，覆盖客户端自填的 `X-Request-Id`。响应头和 JSON/PB 错误详情使用同一个 ID。应用如需延续网关的请求 ID，须在入口实现明确的可信来源判断。浏览器会话、探针及流式端点保留本身的协议行为。
- 所有统一 API 错误设置 `Cache-Control: no-store`，保留 `Allow`、鉴权 challenge、`Retry-After`、Cookie 和 CORS 等协议头。替换响应体时清理旧实体头。401 的鉴权 challenge 由实际鉴权模块提供。框架登录跳转只有在取得适用的 challenge 后才转换为 401。416 保留描述目标资源长度的 Content-Range。HEAD 无响应体，保留头和状态。流式响应发送头之后的错误沿用流的行为。

## 兼容与实施计划

1. 在生成项目的真实 HTTP smoke 中固定响应契约，先确认基线失败。覆盖未命中、请求 ID、媒体类型优先级和可选 PB。
2. 在 `apps/server/src/http/errors.rs` 集中定义映射、路由边界和两种编码。在 Laravel 错误回调中为验证错误保留结构化信息。复用当前 PB codec 和限流决策。
3. 验证生成的 server、both 及 CLI 回归，包含 PB 开关、限流开关、HTTP smoke、构建、测试、格式、Clippy、MSRV 和适用的依赖检查。

WearBase 现有端点保持数字 `code`、`msg` 和既有 PB `BusinessError` 位置。它采用新合同需要单独进行版本化迁移并通过原有客户端回归。本次只维护通用模板。
