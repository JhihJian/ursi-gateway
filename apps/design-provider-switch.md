# Provider 启停控制设计

## 背景与目标

Gateway 的 provider 只能通过增删 `[providers.NAME]` 表来控制是否存在：要暂时停用一个上游（密钥过期、配额耗尽、维护中），只能注释掉配置并重启，路由里引用它的 `to` 也会跟着报错。MCP 服务器已有运行时开关（`PUT /ui/api/mcp/{name}`，内存态），provider 没有对应能力。

目标：

1. Providers 页能直接启动、停用某个 provider，无需手改配置或重启。
2. 停用的语义全局一致：不接流量、不出现在 `/v1/models`、不当默认、不被 `check --online` 探活，但保留在配置与管理 API 中，路由规则仍可引用它。
3. 只改 `apps/`，不改 `crates/`。

## 方案

停用状态放在配置里：`[providers.NAME]` 的 `enabled`（缺省 `true`）。UI 的开关写入配置文件并触发已有的 reload，不新增内存态开关。

这样只需在 compose 阶段区分「配置了的 provider」与「开着的 provider」，其余全部复用已有机制，没有第二套状态要维护。

```toml
[providers.openai]
vendor = "openai"
key = "env:OPENAI_API_KEY"
enabled = false                 # 停用：不注册、不路由、不列模型
```

### 语义

| 场景 | provider 开着 | provider 停用 |
| --- | --- | --- |
| 配置校验（vendor、key、base_url、formats） | 照常 | 照常 |
| 路由规则候选 `to = ["a", "b"]` | a 优先 | a 被跳过，落到 b |
| `provider/model` 显式点名 | 发给 a | `403 provider_off` |
| 某类请求的默认 provider | 可当默认 | 跳过，取下一个开着的 |
| 多个 provider 都列出的模型 | 取配置顺序里的第一个 | 跳过停用的，取下一个 |
| `/v1/models` | 列出 | 不列 |
| `check --online` 探活 | 探 | 不探 |
| `GET /ui/api/providers` | 列出，`enabled: true` | 列出，`enabled: false`，历史统计保留 |

显式点名停用的 provider 返回 403 而不是落到默认 provider：`a/model` 是一个明确的选择，静默换成 `b` 的同名模型（价格、能力都可能不同）不是回退而是替换，与 `/mcp/{name}` 停用时的 `403 tool_server_off` 保持一致。

### 实现要点

- `compose.rs`：`Upstream.enabled`，`Plan::on()` 给出开着的 provider。停用的 provider 仍进 `plan.upstreams`（规则校验、管理 API、报告都要它），但不注册 core provider，不进 `Routes`，不进初始 catalog，不参与默认 serve 格式的推导。
- 路由回退是免费的：`Routes` 不认识停用的 provider，`by_rule` 把它当作「不服务这类请求」跳过，与候选不服务该 kind 走同一条路径。
- `app/built.rs` 的 `switched_off` 门：注册在 routing 之前，只在存在停用 provider 时注册。读请求里的模型名，`provider/` 前缀命中停用 provider 即拒绝。没有它，路由会把 `a/model` 当作一个完整模型名发给默认 provider。
- `admin.rs`：`PUT /ui/api/providers/{name}` `{ "enabled": false }` 写入 `enabled = false`；`{ "enabled": true }` 删掉该键（恢复缺省，文件里不留噪音）。与保存 models 共用 `edit_file`（读、改、原子写回、同一把锁），错误码一致：未知 provider `404`，无配置文件 `409 config_unwritable`，body 不合法 `400`。端点本身不 reload，UI 保存后调 `POST /ui/api/reload`，与 models 保存同一交互。
- `GET /ui/api/providers`、`GET /ui/api/routes` 的候选、`routes/explain` 的 `passed` 都带停用信息；explain 对显式点名停用 provider 的请求同样返回 `403 provider_off`，所见即所答。
- `report.rs` 与启动 banner 把停用的 provider 标为 `(off)`。

### UI

- Providers 页卡片：开关 + `off` 徽标，停用时整卡变淡。配置来源不是文件时开关禁用并说明原因。开关乐观更新，网关拒绝时回滚。
- Overview 的 Providers 卡显示停用数量；Routes 页的候选带 `off` 徽标。

## 边界

- 开关持久化在配置文件里，重启后保留；与 MCP 开关的内存态不同，两者语义不同（一个是配置事实，一个是运行时临时措施）。
- 已打开的实时会话在旧 gateway 上跑完，与任何 reload 一致。
- 停用全部 provider 是允许的：请求得到 404「no provider serves chat requests」。
- 停用唯一的 passthrough provider 会让配置无效（`formats: passthrough needs exactly one provider`），reload 失败并给出原因，这是显式 `formats` 的既有约束。
