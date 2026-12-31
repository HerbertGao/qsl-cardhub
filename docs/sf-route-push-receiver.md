# 顺丰路由推送接收（RoutePushService）

云端查询服务（`web_query_service`）需配置两条回调 URL，供顺丰丰桥分别对接沙箱与正式环境：

| 环境 | 路径 |
|------|------|
| 沙箱 | `POST /api/sf/route-push/sandbox` |
| 正式 | `POST /api/sf/route-push` |

实现须符合顺丰 RoutePushService 规范；官方参考见丰桥文档。

## 请求与响应

- **Content-Type**：`application/json; charset=UTF-8`
- **请求体示例结构**：`{ "Body": { "WaybillRoute": [ { "mailno", "orderid", "acceptTime", "remark", "opCode", "id", ... } ] } }`
- **成功响应**（须在顺丰要求的时限内返回）：`{ "return_code": "0000", "return_msg": "成功" }`
- **失败响应**：`{ "return_code": "1000", "return_msg": "..." }`（解析或内部错误时仍须按时返回，顺丰可能重试）

## 业务行为摘要

1. **去重**：同一运单同一路由节点（如 `id` 或 `mailno+opCode+id`）不重复处理；`sf_route_log` 为全局表（顺丰运单号全局唯一）。
2. **呼号关联**：用 `orderid` 匹配 `sf_orders.order_id`，或 `mailno` 匹配 `sf_orders.waybill_no`，再经 `sf_orders.card_id` 关联 `cards.callsign`；查询须保持 `sf_orders.tenant_id = cards.tenant_id`。
3. **微信推送**（若已配置）：在派生租户下按 `tenant_id` + `callsign` 查 openid 并发送模板消息；**沙箱**路径推送内容须带「【沙箱】」前缀，正式路径不加环境标记。
4. **无匹配订单**：不向微信推送，可向顺丰仍返回 `0000`，路由可写入 `sf_route_log` 并记日志。

部署与环境变量见 [web-query-service-deploy.md](web-query-service-deploy.md) 与 [web_query_service/README.md](../web_query_service/README.md)。