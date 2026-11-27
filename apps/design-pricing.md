# 设计：配置驱动的价格表（`[pricing]`）

## 背景与目标

网关原本有两套互不相干的计价：

1. **按调用计费（USD）**：`crates/plugins/pricing` 插件读内置模型目录（catalog 卡片价），
   把每次调用的成本累加到 `RequestRecord.cost_usd`。价格来自上游厂商页面，是美元，
   改不了，也不含本分支部署实际使用的模型（如 GLM 系列）。
2. **按桶估算（元）**：`apps/gateway/src/requests/pricing.rs` 里硬编码的 DeepSeek 内部价格表，
   供 `/ui/api/statistics` 的 `cost_estimated` 用；货币在响应里硬编码为 `"cny"`。

问题：实际部署的模型无法正确计价；两套货币并存（一个字段叫 `cost_usd` 却可能不是美元）；
价格改动需要改代码重新编译。

目标：**一张配置驱动的全局价格表**。所有厂商的同名模型共用一个价格（按一个账单的口径：
模型名即计价单位，不区分流量去了哪家）；配置里写什么货币就是什么货币；未配置时不出成本数字。
不改 `crates/`（保持与上游一致），不做兼容层，不加 UI 页面。

## 配置

```toml
# gateway.toml（示例，正式示例文件 gateway.example.toml 属上游，不在本分支维护）
[pricing]
currency = "cny"      # 表内价格的货币；缺省 cny
utc_offset = 8.0      # 非高峰时段所在时钟的固定 UTC 偏移（小时），±14 以内

[pricing.models."glm-5.3"]
input = 8.0           # 每百万输入 token（未命中缓存）
output = 28.0         # 每百万输出 token
cached_input = 2.0    # 每百万缓存读；缺省同 input
cache_write = 0.0     # 每百万缓存写；缺省同 input（0 = 限时免费存储）

[pricing.models."glm-5.3-flash"]
input = 0.8
output = 2.8
cached_input = 0.23

[pricing.models."deepseek-chat"]
input = 2.0
output = 8.0
cached_input = 0.04
cache_write = 0.04

# 可选：非高峰时段（表内时钟的 [from, to)，可多段；节假日按平日算）
off_peak_rates = { input = 1.0, output = 4.0, cached_input = 0.02, cache_write = 0.02 }
[[pricing.models.deepseek-chat.off_peak]]
from = "0:30"
to = "16:30"
```

规则：

- 未配置 `[pricing]` 或表为空：不产生任何成本数字，`cost` 字段不出现，
  统计的 `cost_estimated` 为 `null`，`currency` 缺省 `"cny"`。
- 校验（启动与重载时拒绝错误配置）：所有费率必须是有限且 ≥ 0 的数字；
  `utc_offset` 在 ±14 小时内；货币非空；模型名非空且不含空段（`zai/`、`/glm`
  这类拒绝，带或不带 `vendor/` 前缀均可）；`off_peak_rates` 必须伴随 `off_peak`；
  每段 `from < to`。
- 模型按名匹配，双向容错：配置写 `glm-5.3` 时，`glm-5.3` 与 `zai/glm-5.3` 都按它计价；
  配置写 `zai/glm-5.3` 时两者亦然。
- 偏移是固定的（不支持夏令时）；时段是表内时钟的分钟区间。

## 数据流

```
gateway.toml ──► Config.pricing: PricingConfig        （config.rs：纯数据 + 校验）
                    │ PriceTable::of_config
                    ▼
              PriceTable（pricing.rs）                （货币、时区偏移、模型→费率）
                │ Arc，随 RequestLog::configure 换新
                ├─► Charger 插件（charger.rs）        ：按调用计费 → record.cost
                └─► Statistics::report（statistics.rs）：按桶估算 → cost_estimated
```

- **构建与重载**：`Built::new`（built.rs）从当前配置取 `RequestLog::prices()`
  （`Option<Arc<PriceTable>>`），交给 `Charger`。重载时 `RequestLog::configure`
  换掉 `Kept.prices`，下一次构建自然用新表；已记录请求保留旧成本不动。
  插件每次构建新建（上游 reload 语义即如此），无需共享交换。
- **计费入口**：`RequestLog::charge(&Extensions, worth)` 把一次调用的成本累加进对应
  `record.cost`（`pub fn` 在 log.rs，语义：worth 是表内货币的数值，不再是 USD 专名）。
- **统计读出**：`Statistics::report(minutes, prices)` 在读出时逐桶估算
  （分钟桶用桶所在分钟、小时桶用桶起始分钟定价），`currency` 取自表，空表缺省 `"cny"`。

## 为什么按调用、在 provider 边沿计费

一个请求可能产生多次调用：工具循环每步一次、重试一次、双路竞速的败者也算一次
（usage 已经花掉）。crates 的 pricing 插件在 provider 边沿逐份 usage 报告回调
（`on_usage`），本分支的 `Charger` 复用其公开 API
（`model_sent` / `on_usage` / `Used::Usage` / `Used::Seconds`），逐份把成本加到请求上。
竞速败者的成本照计，符合“账单会怎么开”的口径。会话（realtime）的模型来自
`SessionModel` 扩展，音频按秒计费的模型不在表内（`Used::Seconds` 不计价），
其用量只进统计不出成本。

## 字段重命名：`cost_usd` → `cost`

货币由配置决定后，`cost_usd` 的名字成了谎言。全栈重命名：

- Rust：`RequestRecord.cost`、`Totals.cost`、`history.rs` CSV 表头、stderr 行详情；
- API/UI：`api.ts`（`Totals.cost`、`RequestRecord.cost`）、overview、requests 表格、
  请求详情；mock server 同步；
- `formatCost(cost, currency = "cny")`：元为缺省（本分支部署的主要货币），美元走
  `$` 前缀，其它货币显示 `code 数值`；
- python 测试 `test_lifecycle.py` 的字段与配置键同步（该测试需 maturin 在线构建，
  本环境未跑，改动为纯重命名）。

catalog 卡片价（`/v1/models`、模型页、`cheapest` 路由）保持不动：那是展示与路由用价，
不再是计费来源；`crates/plugins/pricing` 不再注册进网关。

## 版本

`apps/gateway` 版本 `0.0.2` → `0.0.3`（`VERSION = "0.0.3U0.4.0"`）。

## 部署

配置写进 `/etc/respan-gateway/gateway.toml` 的 `[pricing]` 段（GLM-5.3、GLM-5.3-Flash、
deepseek 迁移），`apps/deploy.sh` 发布，记录入 `~/deploy`。
