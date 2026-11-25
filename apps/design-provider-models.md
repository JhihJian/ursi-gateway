# Provider 模型列表同步与配置设计

## 背景与目标

Gateway 的每个 provider 能提供哪些模型，目前只在后台隐式发生：`Models` 每 10 分钟调各 vendor 的列表接口刷新进 `Catalog`，`/v1/models` 与路由的 `By::Listed` 都消费它，但 UI 上看不到，用户也无法控制"哪些模型对外可见"。

目标：

1. Providers 页能查看每个 provider 实时同步到的模型列表（含元数据与失败原因）。
2. 能把选择结果持久化为配置（include/exclude 过滤），影响 `Catalog`、`/v1/models` 输出与价格目录。
3. 配置文件 `gateway.toml` 仍是唯一真源，UI 保存即写回并 reload。

参考 sub2api 的上游模型同步（`/data/github/sub2api/backend/internal/service/upstream_models.go`）：按平台拉列表、提取元数据、前端勾选配置白名单。本项目的 vendor 列表请求与解析已在 crates 层完成（`respan_gateway_vendors_kit::models`），无需重做；元数据补全（models.dev）暂不做。

## 方案总览

三条改动线，全部落在 `apps/`：

1. 配置层：`ProviderConfig` 新增 `models` 子表（include/exclude glob），compose 阶段构建 `ToolFilter` 挂到 `Upstream`，作为模型过滤的唯一语义来源。
2. Admin API：新增 `GET/PUT /ui/api/providers/{name}/models`，GET 实时同步并返回模型卡片与启用态，PUT 定向编辑配置文件后自动 reload。
3. UI：Providers 页卡片新增 Models 抽屉，同步、浏览、勾选、保存一体。

## 详细设计

### 配置格式

```toml
[providers.openai]
vendor = "openai"
key = "env:OPENAI_API_KEY"

[providers.openai.models]
include = ["gpt-*", "o3*"]   # 空/缺省 = 全部
exclude = ["*-realtime*"]    # 永远赢过 include
```

- `config.rs`：`ProviderConfig` 加 `models: Option<ModelFilter>`，`ModelFilter { include, exclude: Vec<String> }`，`deny_unknown_fields` 保持。与顶层 `[models."provider/id"]`（声明卡片）命名空间互不冲突。
- 语义复用 `respan_gateway_plugin_tool_loop::ToolFilter::new(include, exclude).offers(id)`：wildmatch glob，空 include = 全部，exclude 优先。
- UI 勾选到配置的编码规则：UI 只产 `include`（勾选的精确 id 列表），全部勾选时写空数组（语义 = 跟随上游，vendor 新增模型自动可见）；`exclude` UI 不碰，PUT 时原样透传 GET 返回的现值，保留给手改 glob 的用户。UI 文案告知两种写法的新模型可见性差异（include 精确 id = 新模型隐藏直到重存；exclude = 新模型自动可见）。
- 过滤是目录过滤，不是访问控制：被排除的模型不再出现在 `/v1/models`、不再被 `By::Listed` 自动匹配、失去 pricing 卡片（经显式路由的调用不计费）；但 `provider/model` 显式调用与 routes 规则候选不受影响。此语义写入 rustdoc 与 UI 文案。

### 过滤应用点（完备性）

过滤收口在 `Upstream` 的新字段 `filter: ToolFilter`，两处应用：

1. `compose::catalog()`：config 声明卡片写入 Catalog 前过滤，覆盖启动到首次 listing 之间的窗口。
2. `Models::fetch`：vendor 列表与声明卡片合并（含 unlisted 的 declared 模型）后、写 Catalog 与输出前过滤。声明但未被 vendor 列出的模型同样受过滤。

Admin 的 GET 端点走同一条 `fetch` 路径，不开旁路，保证 Catalog 写入内容一致（后台刷新与手动刷新都是 last-writer-wins 整 provider 替换）。

### GET /ui/api/providers/{name}/models

- `Models` 增加公开的 `collect_one(provider)`，内部复用 `fetch`（含 Catalog 写入与过滤）。
- `Admin` 自建 `Arc<Models>`（`Admin::new` 手里有 `plan.upstreams` 与 `plan.routes`，`VendorProvider` 可 Clone）。两实例共享同一 Catalog Arc，无需改 `built.rs` 构造顺序；`routing.listings = false` 时主实例不后台刷新，admin 实例按需拉取反而合理。
- 不加服务端缓存，每次实时拉取（管理页低频，单次 vendor 调用约 1s 可接受；也不与 PUT 后 reload 产生陈旧状态）。`Models::list` 自身的 60s 合并缓存与本端点无关。
- 响应：

```json
{
  "provider": "openai",
  "models": [
    { "id": "gpt-5", "kind": "chat", "context_window": 400000,
      "max_output_tokens": 128000, "price": { "input": 1.25, "output": 10 },
      "capabilities": ["tools"], "input_modalities": ["text", "image"],
      "included": true }
  ],
  "include": ["gpt-*"], "exclude": ["*-realtime*"],
  "took_ms": 812, "asked_at": "2026-10-13T09:30:00Z"
}
```

- `included` 由后端 ToolFilter 计算，前端不复刻 glob 逻辑。
- 错误：未知 provider `404`；vendor 拉取失败 `502`（与 `mcp_tools` 同构）；provider 的 vendor 不支持列模型（`models()` 为 `None`，如 passthrough）返回 `409 not_listable`，而非空列表或错误堆栈。

### PUT /ui/api/providers/{name}/models

- Body：`{ "include": ["..."], "exclude": ["..."] }`。未知 provider `404`。
- 只负责写文件，reload 复用现有 `POST /ui/api/reload`（UI 保存成功后紧接着调用，Config 页已有同款交互）。PUT 内不嵌 reload，免去写回失败的 422 状态描述与 `--watch` 双 reload 问题。
- 实现：服务端重读配置文件原文 → `toml_edit` 定向编辑 `[providers.NAME.models]`（key API 自动处理引号，不手拼路径）→ temp+rename 原子写回，返回 `204`。
- 纯函数 `edit(text, provider, include, exclude) -> Result<String>` 独立单测：新建表、更新、空 include 写空数组、保留注释与格式、带 `-` 的 provider 名加引号。
- 配置来源非 `file`（environment/proxy/inline）时 `409 config_unwritable`。
- 并发写：Admin 持有一把 `parking_lot::Mutex` 串行化 PUT 的读-改-写。
- 脱敏值不回写：PUT body 只有 include/exclude，编辑基于文件原文，GET 的脱敏展示文本永不参与写回。

### UI（Providers 页）

- `ProviderCard` 加 Models 按钮，打开 Sheet 抽屉：
  - 顶部：同步按钮（重新拉取）、上次同步时间、耗时、当前 include/exclude 摘要。
  - 模型表：ID、kind、context/max output、price、capabilities、勾选（基于 `included` 初始态），按 id 排序，带一个客户端搜索框（OpenAI 等列表上百条）。
  - 保存：勾选按编码规则产出 include（exclude 透传现值），调 PUT，成功后调 `POST /ui/api/reload` 并 toast；非 file 来源时抽屉降级为只读，提供"复制 TOML 片段"按钮。
  - 失败：抽屉内错误横幅（502 的原因文案）。
- `api.ts` 契约先行：`ProviderModels` 类型 + `providerModels` GET/PUT 方法；`queries.ts` 加 `useProviderModels` 与 mutation。
- mock/server.mjs 同步加两个路由，含一个失败样例 provider。

## 边界（明确不做）

- 不改 `crates/`：ToolFilter 直接复用；`By::Named`/`By::Rule` 不加 catalog 硬校验，用文档化语义替代。
- 不做 models.dev 元数据补全、磁盘快照持久化（config 即真源，Catalog 常驻内存）。
- 不做 routes 规则候选的过滤剔除（用户显式配置，语义复杂）。
- 不做手动声明模型（`[models."provider/id"]`）的 UI 编辑入口：配置层已支持声明卡片，第一版只做"从已同步列表中勾选"，后续有需求再补。
- 不做抽屉内 glob 编辑器、分页/虚拟滚动。
- 不改 `docs/`（本分支跟随上游），文档职责由 rustdoc 与 UI 文案承担。

## 实施拆步

| 步骤 | 内容 | 验证 |
| --- | --- | --- |
| 1 | config.rs `ModelFilter` + compose.rs `Upstream.filter` + catalog() 过滤 + models.rs fetch 过滤 | `cargo test -p respan-gateway`（解析、过滤单测） |
| 2 | models.rs `collect_one` + admin.rs GET 端点（404/502/409） | oneshot 测试 + 单测 |
| 3 | admin/config_edit.rs（toml_edit 纯函数）+ PUT 端点 + apps/gateway/Cargo.toml 加依赖 | 编辑函数单测 + oneshot 测 409/404 |
| 4 | 前端 api/queries/providers.tsx 抽屉 | vitest 用例（列表渲染、PUT body 断言、失败横幅）+ tsc |
| 5 | mock server 两个路由 | `pnpm mock` 手动走查 |

步骤 2、3 互相独立，可并行；4、5 可并行。
