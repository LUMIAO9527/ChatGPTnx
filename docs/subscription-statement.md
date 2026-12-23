# 订阅账期文件

在订阅账号的用量页选择「导入账期」。文件应只包含该账号同一账期的一种币种。以下示例使用美元，账期从 12 月 1 日开始，次年 1 月 1 日结束，结束日不计入。

```json
{
  "provider": "openai",
  "region": "intl",
  "currency": "USD",
  "start": "2026-12-01",
  "end": "2027-01-01",
  "capture": "sampled",
  "paid": "20.00",
  "usage": [
    {
      "date": "2026-12-22",
      "funding": "subscription",
      "model_provider": "openai",
      "model": "gpt-6.3-astra",
      "market": "intl",
      "tier": "standard_up_to_272k",
      "tokens": {
        "input": 1000000,
        "output": 1000000,
        "cache_read": 0,
        "cache_write": 0,
        "cache_write_5m": 0,
        "cache_write_30m": 0,
        "cache_write_1h": 0,
        "cache_write_12h": 0
      }
    }
  ]
}
```

- `provider` 是订阅厂商，`model_provider` 是实际模型厂商。可用值为 `openai`、`anthropic`、`google`、`deepseek`、`moonshot`、`zhipu` 与 `github`。地区和模型价格市场各填 `cn` 或 `intl`，币种填 `USD` 或 `CNY`。
- `funding` 填 `subscription`、`overage`、`api` 或 `unknown`。只有订阅覆盖的用量参与折算。确认完整覆盖整个账期后才填 `"capture": "complete"`。模型费率档填 `standard`、`standard_up_to_272k`、`standard_above_272k`、`peak` 或 `off_peak`。无法确认的计数填 `null`，确认为零才填 `0`。输入计数需剔除缓存命中及缓存写入。
- `paid` 填账单实付金额，用十进制字符串表示。部分估值只有在提供明确归属于已估值部分的实付金额 `allocated_paid` 时才计算该部分差额。完成一次导入后，账号会显示这份账期的结果。
