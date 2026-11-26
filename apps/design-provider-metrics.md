# Provider 指标设计：TTFT、TPOT、聚合吞吐与其前提

## 背景与目标

Providers 页现在展示每个 provider 的生命周期计数（requests/errors/平均时延）和两个速率：`input_tps`（首 token 等待期间每秒输入多少 token）和 `output_tps`（首 token 之后每秒输出多少 token），以及缓存命中率。这三个数答不了两个关键问题：第一次出字要等多久，以及这个 provider 现在整体能产出多少 token。`input_tps` 还容易被读成吞吐。

目标：

1. 三个核心指标：TTFT（首 token 延迟）、TPOT（每个输出 token 耗时）、聚合 token 生成速率。
2. 三个前提指标，解释上面三个数是在什么条件下测得的：平均并发、缓存命中率、平均上下文大小。
3. 只改 `apps/`，不改 `crates/`，不引入后台任务，不额外维护一份累计状态。

## 指标定义

窗口 `W = min(5 分钟, 进程运行时长)`；只有当保留的请求已经填满 `request_log.history`（默认 1000 条）时，窗口才收缩到「最早保留请求至今」。样本全部来自 `RequestLog` 内存里的请求。

| 指标 | 公式 | 样本 | 含义 |
| --- | --- | --- | --- |
| TTFT | `mean(ttfb_ms)` | 成功、流式、单次 provider 调用 | 从客户端请求到网关，到第一帧流式数据到达客户端，平均多少毫秒 |
| TPOT | `Σ(duration − ttfb) / Σ(output_tokens − 1)` | 同上，且 `output_tokens ≥ 2` | 首 token 之后，平均每个输出 token 间隔多少毫秒 |
| 吞吐 | `Σ output_tokens / W.seconds` | 所有可归属的成功调用 | 该 provider 在窗口内平均每秒向所有并发请求交付多少输出 token |
| 并发 | `Σ 每次调用耗时 / W.seconds` | 所有可归属调用，含在途与失败 | 窗口内平均有几个调用同时在飞（Little's law，无需区间求并） |
| 缓存命中 | `Σ min(cached_input_tokens, input_tokens) / Σ input_tokens` | 有 usage 的成功调用 | 输入 token 中由 provider 缓存命中的比例 |
| 上下文 | `Σ 每次调用的 input_tokens / 调用次数` | 有 usage 的成功调用 | 每次调用的平均输入规模，tool loop 按步计 |

TTFT 与 TPOT 用同一批样本：一个请求一次 provider 调用，才能把一次调用的首 token 时刻和后续解码窗口对上。吞吐、缓存、上下文只需要 token 数，允许 tool loop 的合并 usage 与失败重试之外的样本。

三者的关系是 `吞吐 ≈ 并发 × 1000 / TPOT`，差额来自 TTFT（prefill）与网关开销。UI 的 tooltip 说明这条关系，不把三者包装成互相独立的三个维度。

## 采样口径

一条请求进入 provider 统计，需要能被归属到唯一一次调用：

- `record.provider` 有值且成功（`error` 为空，`status` 小于 400）。
- `Entry.calls == max(steps.len(), 1)`：`on_provider` 每调用一次 provider 自增一次，tool loop 每次模型调用既是「一次 provider 调用」也是「一个 step」，多出来的次数说明发生了 fallback、hedge 或重试，`record.provider`（最后一次 `on_provider` 写入）可能是输家，整条请求不作为该 provider 的样本，只计入 `unattributed`。
- 缺口由记录本身给出：失败（`status ≥ 400` 或 `error`）只计入 `requests`/`errors`；`101` 实时会话的 TTFT 是会话开始、duration 是会话时长、usage 是各轮合并，全部排除；在途请求只贡献并发（耗时按 `now − started` 计）；转写类响应的 `usage.seconds` 有值时不计 token 指标（`input_tokens` 为 0）。
- tool loop 请求不进 TTFT/TPOT（`StepReport` 没有首 token 时刻，补它要改 `crates/`），但进吞吐、缓存、上下文；并发用各步 `duration` 之和，正好是纯模型时间，不含工具执行。
- 非流式请求没有可信的首 token 时刻，只进并发、吞吐、缓存、上下文。

## 窗口与覆盖

`recent` 是容量 1000（可配）的环形缓冲，不是按时间保留。高流量时窗口会短于 5 分钟，因此 API 返回真实覆盖秒数与是否被保留条数截断：

```json
{ "window": { "seconds": 187, "capped": true }, "providers": [ ... ] }
```

- 未填满时 `seconds = min(300, uptime)`：网关启动后一直保留着全部请求，即使最近 4 分钟没有流量，窗口仍是完整的，吞吐不会被一条刚结束的请求放大。
- 填满时 `seconds = 最早保留请求至今`，且 `capped = true`：更早的请求已被挤出内存，分母必须跟着收缩，否则吞吐会系统性偏低。
- 吞吐与并发都用这个分母。
- 窗口内没有样本时，比率类字段返回 `null`，不是 `0`；计数器返回 `0`。
- 样本按请求开始时刻落窗：一个 20 分钟的长流开始于窗口之外时整体不计，不做跨界截断。

## 局限（写进 UI tooltip）

- 这是网关观测值：TTFT 含入站解析、鉴权、路由、排队、prefill 与编码；TPOT 与吞吐含 SSE 编码、网络与客户端读取背压。慢客户端会让 TPOT 变大。
- SSE 第一帧不一定是内容帧（可能是 `message_start` 或空 delta），TTFT 偏小。
- 不报缓存的 provider 与报 0 的 provider 在缓存命中率上无法区分。
- 失败的调用与 fallback 请求不进入延迟/速率样本，样本数通过 `ttft_samples`/`tpot_samples`/`unattributed` 暴露。

## 时间序列

Overview 页用折线图展示这 6 个指标随时间的变化，替代原来按分钟的请求数/延迟/错误三选一折线图。数据由 `GET /ui/api/providers/series?minutes=30` 提供：

- 复用同一套 `Sample` 与 `Acc`，一条请求按分钟分桶，每分钟一个点，最旧在前，默认 30 分钟、最多 180 分钟；`minutes` 为负数按 1 处理，不是 400。
- 点按墙钟分钟对齐（用「距当前分钟开始的秒数」做偏移），响应里的 `from` 是最旧那个点的分钟起点。因此每 30 秒刷新时整张图不会右移半格，同一个尖峰不会看起来在滑动。
- 每个点自带 `seconds`：网关在该分钟内实际覆盖了多少秒。启动前的分钟为 0；`request_log.history` 填满后，早于最旧请求的分钟也为 0 或只有部分秒数。`seconds == 0` 的比率字段为 `null`，前端断线而不是画成 0 或异常放大；有覆盖但没调用的分钟才是真正的 0。
- 并发按「调用与这一分钟的重叠时长」计入：一条跨分钟的调用只占它真正占用的那部分，因此长流不会把整段时长压在一个点上。
- 请求、令牌与 TTFT/TPOT 样本归属到它**开始**的那一分钟；后续分钟只累加它的占用时长，所以 `concurrency > 0` 而 `throughput_tps == 0` 的分钟是正常的，tooltip 已说明。
- tool loop 的模型时间算在请求开头（各步之和，不含工具执行），不是请求末尾。
- 每分钟的令牌与样本单独求和，因此每分钟的 TPOT/TTFT 是该分钟自身样本的均值，不做滚动平滑。

前端 `apps/ui/src/components/provider-metrics.tsx`：一张卡片内 6 个小折线图（xl 三列、md 两列）。默认只画一个 provider——窗口内调用最多的那个，因为多条线同屏会互相压平、也没法读出量级；顶部一排 provider 按钮可以随时加上或去掉其它线（颜色按配置顺序取固定调色板，超过 8 个改用虚线），最后一个不能关闭，避免空白图表；默认值在首次拿到数据时定下，之后流量转移也不会把线换掉。每分钟一个点，缺样本的分钟断线，孤立的一分钟画成圆点而不是消失。y 轴按当前所画 provider 的最大值，标题右侧标出 `peak`。悬停任一张图会在所有图同一分钟显示竖线，读出该分钟所画各 provider 的值。没有 provider 时给出说明而不是 6 个空框。

## 改动点

1. `apps/gateway/src/requests/metrics.rs`（新增）：`Sample`（从 `Entry` 投影出的纯数据）、`Metrics`/`Stats`（窗口结果）、`summarize()`（纯函数，窗口过滤、归属判定、公式），以及单元测试。
2. `apps/gateway/src/requests/log.rs`：
   - `Entry` 加 `calls: AtomicU32` 与自增方法；`RequestLog` 记 `started: Instant`。
   - `ProviderStats` 删掉 `input_timed_*`、`output_timed_*`、`avg_input_tps`、`avg_output_tps`、`cache_hit_rate`，只保留 MCP 页与概览页用的生命周期计数。
   - 新增 `RequestLog::metrics()` 与 `RequestLog::metrics_series()`：持锁把 `recent` 投影成 `Vec<Sample>`，释放锁后调 `summarize()` / `series()`。
3. `apps/gateway/src/requests/recorder.rs`：`on_provider` 在写 `record.provider` 处调用 `entry.count_call()`（ToolHop 早退之后）。
4. `apps/gateway/src/admin.rs`：`GET /ui/api/providers` 增加顶层 `window` 与每个 provider 的 `window` 对象，删掉 `input_tps`/`output_tps`/`cache_hit_rate` 三个生命周期字段，补齐该端点的 doc comment 与 JSON 示例；新增 `GET /ui/api/providers/series?minutes=30` 返回分钟级序列。`GET /ui/api/mcp` 不变。
5. `apps/ui/src/lib/api.ts`：`Provider.window`、`Providers { window, providers }`。
6. `apps/ui/src/pages/providers.tsx`：卡片分两个区块，以分隔线划分。「All time」一行生命周期计数；下面是窗口区块两行：TTFT / TPOT / Tokens per second，Concurrency / Cache hit / Context，区块末尾一行小字边注写明口径与样本：`Last 5 minutes · 42 requests`（窗口不足 5 分钟时写 `Last 42 seconds`，被 `request_log.history` 截断时 tooltip 说明原因，有被剔除的多调用请求时一并写在这行）。
7. `apps/ui/src/pages/overview.tsx`：概览的 provider 摘要改读 `data.providers`；原 `TrafficChart`（按分钟的请求数/延迟/错误）替换为 `ProviderMetrics` 折线图卡片，`Sparkline`、`series.ts`、`useTraffic` 一并删除。
8. 测试：`metrics.rs` 覆盖正常流、非流式、tool loop、失败、101、fallback、窗口外、空日志、窗口被条数截断、分桶（跨分钟占用的并发、启动前无覆盖、请求归属开始那一刻）；`admin.rs` 覆盖 series 端点（点数、顺序、分钟数上限）；UI 夹具补 `window` 与 series 并断言新数值与 `null` 显示为横线，以及 6 张图与每条 provider 线。

## 不做的事

- 不做 per-attempt 的 provider 侧时延：需要 core 在 provider 边缘暴露每次调用的 usage 与首事件时刻，属于 `crates/` 改动。
- 不做 p50/p95：当前请求日志规模下意义有限，先保证平均值与样本数清晰。
- 不做时间桶或后台采样：窗口聚合直接读保留的请求，读取是纯函数，便于测试。
