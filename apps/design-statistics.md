# 用量统计设计：按 provider × model 的累计用量与价值估算

## 背景与目标

Overview 与 Providers 页回答的是「现在快不快」，回答不了「一段时间用了多少、值多少钱」。本设计在 `apps/` 内新增 statistics 功能：按 provider × model 记录每分钟用量，维护生命周期累计，并用内置价目表估算这些 token 的价值（人民币），以 30m/1h/6h/24h 的粒度供 UI 查询。

约束沿用本分支惯例：只改 `apps/`，不改 `crates/`；不引入后台任务与持久化（进程重启即清零）；不与配置的 `cost_usd` 混算。

## 数据模型

### 采集（requests/record.rs、count.rs）

`Usage` 增加 `cache_write_input_tokens`（缓存写入 token）。它是 `input_tokens` 的一部分而非额外量，OpenAI 的 `prompt_tokens_details.cached_tokens` 只报命中、DeepSeek 报命中加写入，收齐两类后统计才能钳制求和。

### 账本（requests/statistics.rs）

`Statistics` 挂在 `RequestLog` 上，`finish()` 时记账（失败请求也计，`errors` 有值）：

- **分钟桶**：容量 1440（一天）的环形数组，索引 = `epoch_ms / 60000 % 1440`，同槽覆盖。每桶按 provider × model 存 requests/errors/input/output/cached/cache_write。
- **小时桶**：容量 720（30 天）的第二层环形数组，槽 = 整点。`note()` 写分钟桶时同步累加进所属小时槽（整体与各模型行），无独立采集路径；读超过一天时改由小时层出数。
- **生命周期累计**：一份 `total`，随分钟桶一起累加，供「since start」展示。
- **模型键上限**：最多 128 个 provider × model 行，超出按最久未更新驱逐，防异常流量把内存撑爆。正常部署远达不到。
- **时钟回拨**：请求落在它自称的分钟；向前跳变的空档记为 null 点，不做插值。

### 价目估算（requests/pricing.rs）

内置价目表（数据取自 DeepSeek 人民币价格单，来源日期 2026-02-20；结构预留多厂商扩展位）：

| 模型 | 缓存命中输入 | 缓存未命中输入 | 输出 |
| --- | --- | --- | --- |
| deepseek-chat 空闲（00:30–16:30 北京时间） | ¥0.02/M | ¥1/M | ¥4/M |
| deepseek-chat 高峰 | ¥0.04/M | ¥2/M | ¥8/M |
| deepseek-reasoner 空闲 | ¥0.15/M | ¥4.5/M | ¥13.5/M |
| deepseek-reasoner 高峰 | ¥0.30/M | ¥9/M | ¥27/M |

- 时段按北京时间判断，桶的分钟本身就是墙钟分钟，无需额外时间戳。
- 模型名匹配含 `vendor/` 前缀两种形态（`deepseek/deepseek-chat` 与 `deepseek-chat`）。
- 估算在**读取时**按桶 token × 当时费率现算，不存储成本数字：时段切换后报表仍按各请求所在分钟计价。
- 价值口径：`(cached + cache_write).min(input)` 按缓存价、其余输入按未命中价、输出按输出价；写入按命中同价。
- 价目表里没有的模型，`cost_estimated` 为 null。所有成本估算走内置表一条路，与配置 `cost_usd`（美元、用户自配）并存不混合。

## API

`GET /ui/api/statistics?minutes=N`，N 默认 360、钳制 1..=43200（30 天），风格对齐 `/ui/api/providers/series`。窗口 ≤ 1440 分钟返回分钟点，更大窗口返回整点小时点：

```json
{
  "minutes": 360,
  "bucket_seconds": 60,
  "bucket_minutes": 1,
  "from": "RFC3339（最旧点的分钟起点）",
  "seconds": 21600,
  "currency": "cny",
  "total": { "requests": 0, "errors": 0, "input_tokens": 0, "output_tokens": 0,
             "cached_input_tokens": 0, "cache_write_input_tokens": 0, "cost_estimated": null },
  "points": [ null, { ...同 total 的形状 }, null ],
  "models": [ { "provider": "deepseek", "model": "deepseek-reasoner", "...同 total": 0,
                "points": [ null, { ... } ] } ]
}
```

- `points` 最旧在前、最新为当前桶；没有完成请求的桶是 null（缺口），不是零。
- `bucket_minutes` 标明一个点聚合多少分钟：分钟视图为 1、小时视图为 60。
- `seconds` 是真实覆盖秒数：分钟视图为 `min(窗口, 进程运行时长)`，小时视图按整点窗口给出。
- `models` 只列窗口内有请求的行，按请求量升序（busiest last），每行带自己的点序列。
- 无 provider 的请求（如 MCP 调用）计入 `total` 与全局 `points`，不设模型行。

## UI（/statistics，monitor 组）

- 顶部四个汇总卡跟随图表范围：聚合视图显示全部，展开某 provider 或 model 后显示该范围的窗口数字，副行始终给 since start 数字。
- 中部一张曲线图（输入实线、输出同色淡化），默认画所有 provider 的聚合曲线，30s 轮询；悬浮显示桶读数（时钟 + 多久之前）。
- 范围切换：点击底部表格的 model 行、provider 名，或顶部 scope chips（All / 各 provider / 各 model）展开对应曲线；再点一次或点 All 回到聚合视图。表格中选中的 model 行高亮。
- 时间范围档位 30m/1h/6h/24h/7d/30d；超过一天的窗口按小时桶画，超过 400 点时等距抽稀线条，悬浮读数按 `bucket_minutes` 映射回真实桶。
- 底部表格按 provider 分组的树形结构：provider 行显示该厂商窗口汇总，chevron 展开其模型行（默认折叠，只展开有请求的厂商，模型没有请求就不成行）；点 provider 名或模型行同步切换上方图表。未定价模型显示破折号，脚注说明价值是内置表的估算、与请求里配置定价的 `cost_usd` 不是一回事。

## 已知限制

- 进程内存账本，重启清零；重启后的 `seconds` 不会谎报覆盖。
- 失败请求只计入 requests/errors，无 token 归属。
- 记录在请求**结束**的分钟；长会话的 token 全算进结束那一分钟。
- 转写/合成等按秒计费的用量类型不计价。
- provider 归属沿用 `record.provider`（最后一次 `on_provider` 写入），fallback 输家会被记到赢家名下；这与 Provider 页同一口径。
