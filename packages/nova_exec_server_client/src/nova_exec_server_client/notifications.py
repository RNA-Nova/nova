"""连接级通知统一分发：HTTP 流式响应体与按方法订阅的通用事件。

底层传输收到的通知统一经 NotificationRouter.dispatch 进入；HTTP 按 requestId
精确路由，通用事件按方法名扇出。连接恢复或刷新时 fail_channel 给挂起消费者
发终态失败，保证消费者不会干等。
"""

from __future__ import annotations

import asyncio
import logging
from dataclasses import dataclass, field
from typing import Any, Literal

from nova_exec_protocol import HTTP_REQUEST_BODY_DELTA, HttpRequestBodyDeltaNotification

logger = logging.getLogger(__name__)

#: http 流式响应体的每流队列容量（对位 Rust `http_response_body_stream.rs`
#: 的 256 格）；字节预算 16MB——超任一即终态失败（响亮错误进队列），
#: 不静默丢帧（丢帧会把截断 body 当成功返回，曾是 S 级 bug）。
HTTP_BODY_STREAM_QUEUE_CAPACITY = 256
HTTP_BODY_STREAM_BYTE_BUDGET = 16 * 1024 * 1024

#: 单条 bodyDelta 的解码后上限（对位 Rust `MAX_HTTP_BODY_DELTA_BYTES`）与
#: base64 编码串上限（对位 `MAX_ENCODED_HTTP_BODY_DELTA_BYTES`）——双检，
#: 超即协议错误（SDK 从宽为 fail 对应流，不炸接收循环）
MAX_HTTP_BODY_DELTA_BYTES = 1024 * 1024
MAX_ENCODED_HTTP_BODY_DELTA_BYTES = -(-MAX_HTTP_BODY_DELTA_BYTES // 3) * 4


@dataclass
class _HttpByteBudget:
    """连接级 http 在队字节预算（对位 Rust `Inner.http_body_stream_byte_budget`
    单一信号量：全部并发流共享 16MB——超限时只杀抢不到预算的那条流，其余流
    不受影响）。在队字节随取扣账：排空够快任意大 body 都能流完。"""

    in_flight_bytes: int = 0


@dataclass
class _HttpStreamRegistration:
    """一条已注册的 http 流式响应体通道：消费队列 + 连接级共享预算的引用
    （预算记账在路由器级——对位 Rust 连接级"在队字节"信号量：消费即释放）"""

    budget: _HttpByteBudget
    queue: "_HttpBodyQueue" = field(init=False)

    def __post_init__(self) -> None:
        # 队列与预算互相引用（队列出队即扣连接级预算的在队字节），故队列由
        # 注册项自建
        self.queue = _HttpBodyQueue(HTTP_BODY_STREAM_QUEUE_CAPACITY, self.budget)


class _HttpBodyQueue(asyncio.Queue[dict[str, Any]]):
    """按在队字节记账的队列：投递加、消费减（对位 Rust 的 Semaphore 语义）。
    块大小记在事件包封的 `_n` 键（内部包封，不上线）。

    只覆写 `get_nowait`：asyncio.Queue.get() 的收尾就是 `self.get_nowait()`
    （空队等待被唤醒后同路径），两处都覆写会每条事件双重扣账。"""

    def __init__(self, maxsize: int, budget: _HttpByteBudget) -> None:
        super().__init__(maxsize=maxsize)
        self._budget = budget

    def get_nowait(self) -> dict[str, Any]:
        event = super().get_nowait()
        self._budget.in_flight_bytes -= event.get("_n", 0)
        return event

    def release_queued_bytes(self) -> None:
        """路由注销时释放仍压队的在队字节：消费者已走，残留事件的占账必须
        归还连接级预算——否则幽灵字节耗尽预算、误杀无关流（按流各自记账时
        该泄漏随注册项一起被丢弃，连接级共享后必须显式清账）"""
        while True:
            try:
                self.get_nowait()
            except asyncio.QueueEmpty:
                return


def _http_error_event(request_id: str, reason: str) -> dict[str, Any]:
    """http 流式响应体的合成错误终态事件（done+error——消费者先查 error 转
    ProtocolError；seq 占位 1，对位 Rust fail_all_http_body_streams 的合成
    delta）"""
    return {
        "requestId": request_id,
        "seq": 1,
        "deltaBase64": "",
        "done": True,
        "error": reason,
    }


class NotificationRouter:
    """连接级通知统一分发器（注册表 + dispatch 入口）

    - `register_http_body_stream`：发 `http/request`（stream_response）之前注册，
      按 requestId 精确路由（对位 Rust http_response_body_stream：每请求一条
      独立通道——广播到所有方法队列会让并发双流互串，曾是 S 级 bug）
    - `dispatch`：传输层 on_notification 的唯一入口（异常留痕不传播——
      通知分发不许炸掉接收循环）
    - `fail_channel`：恢复开始/恢复失败/刷新退役时清扫通道在途推送工作
      （http 流式响应体 + 方法订阅队列）
    """

    def __init__(self) -> None:
        #: 按方法名订阅的通用队列（networkPolicyDecision 等无请求 id 的通知）
        self._method_queues: dict[str, list[asyncio.Queue[dict[str, Any]]]] = {}
        #: http 流式响应体的按 requestId 键控队列（每请求一条，对位 Rust）
        self._http_streams: dict[str, _HttpStreamRegistration] = {}
        #: http 在队字节的连接级共享预算（跨全部并发 http 流——对位 Rust
        #: `Inner.http_body_stream_byte_budget` 单一信号量）
        self._http_byte_budget = _HttpByteBudget()

    def register_method(self, method: str) -> asyncio.Queue[dict[str, Any]]:
        """按方法名注册通用通知订阅（返回消费队列；重复注册追加新队列）"""
        queue: asyncio.Queue[dict[str, Any]] = asyncio.Queue(maxsize=64)
        self._method_queues.setdefault(method, []).append(queue)
        return queue

    def unregister_method_queue(self, method: str, queue: asyncio.Queue) -> None:
        queues = self._method_queues.get(method, [])
        if queue in queues:
            queues.remove(queue)
            if not queues:
                self._method_queues.pop(method, None)

    def register_http_body_stream(
        self, request_id: str
    ) -> asyncio.Queue[dict[str, Any]]:
        """注册 http 流式响应体通道（按 requestId 键控），返回消费队列"""
        if request_id in self._http_streams:
            raise ValueError(f"http body stream already registered: {request_id}")
        registration = _HttpStreamRegistration(self._http_byte_budget)
        self._http_streams[request_id] = registration
        return registration.queue

    def unregister_http_body_stream(self, request_id: str) -> None:
        """注销 http 流式通道（流结束/放弃时调用，幂等）；仍压队的在队字节
        归还连接级预算（消费者已走，残留占账不得漏成幽灵字节）"""
        registration = self._http_streams.pop(request_id, None)
        if registration is not None:
            registration.queue.release_queued_bytes()

    async def dispatch(self, message: dict[str, Any]) -> None:
        """传输层通知入口：按方法分流、按 handle_id 路由（对位 handle_server_notification）"""
        method = message.get("method")
        try:
            if method == HTTP_REQUEST_BODY_DELTA:
                raw_params = message.get("params") or {}
                # per-delta 双检之一：编码串长帽（对位 Rust
                # handle_http_body_delta_notification 的 MAX_ENCODED 预检——
                # 先量串长再解码，超大载荷不付解码代价）
                encoded = (
                    raw_params.get("deltaBase64")
                    if isinstance(raw_params, dict)
                    else None
                )
                if (
                    isinstance(encoded, str)
                    and len(encoded) > MAX_ENCODED_HTTP_BODY_DELTA_BYTES
                ):
                    raise ValueError(
                        f"http response body delta exceeds "
                        f"{MAX_HTTP_BODY_DELTA_BYTES} bytes"
                    )
                params = HttpRequestBodyDeltaNotification.model_validate(raw_params)
                # per-delta 双检之二：解码后 1MB 帽（编码帽取等放行的边界载荷
                # 由此兜底，对位 Rust 的 MAX_HTTP_BODY_DELTA_BYTES 复检）
                if len(params.delta.data) > MAX_HTTP_BODY_DELTA_BYTES:
                    raise ValueError(
                        f"http response body delta exceeds "
                        f"{MAX_HTTP_BODY_DELTA_BYTES} bytes"
                    )
                self._deliver_http_body_delta(params)
            else:
                queues = self._method_queues.get(method or "")
                if queues:
                    event = {"method": method, "params": message.get("params") or {}}
                    for q in queues:
                        q.put_nowait(event)
                else:
                    logger.debug("ignoring unknown executor notification: %s", method)
        except Exception:
            # 通知载荷畸形不许炸掉传输接收循环——留痕后按可提取的句柄/请求 id
            # 合成终态 fail 对应流（不再整条静默丢弃——旧行为下路由永不摘除、
            # 消费者干等）；对位 Rust 分发失败即断开连接的严格姿态，SDK 从宽
            logger.warning(
                "failed to dispatch executor notification %s", method, exc_info=True
            )
            if method == HTTP_REQUEST_BODY_DELTA:
                self._fail_http_streams_after_malformed(message)

    def _fail_http_streams_after_malformed(self, message: dict[str, Any]) -> None:
        """畸形/超限 bodyDelta 的兜底终态（含 per-delta 帽触发的协议错误——
        对位 Rust 判连接级致命的同一路径，SDK 从宽为 fail 对应流）：能提出
        requestId 只 fail 该流，提不出则 fail 全表。终态经 error 事件进队列，
        消费者转 ProtocolError，绝不静默丢帧让消费者干等或收截断 body。"""
        reason = "malformed http/request/bodyDelta notification"
        params = message.get("params")
        request_id = params.get("requestId") if isinstance(params, dict) else None
        if isinstance(request_id, str):
            registration = self._http_streams.pop(request_id, None)
            if registration is not None:
                self._push_http_terminal(
                    registration,
                    _http_error_event(request_id, reason),
                )
            return
        for rid, registration in list(self._http_streams.items()):
            self._http_streams.pop(rid, None)
            self._push_http_terminal(registration, _http_error_event(rid, reason))

    def fail_channel(self, channel: str | None, message: str) -> None:
        """清扫通道在途推送工作（恢复开始/恢复失败/刷新退役时调用；消费者收
        终态失败而非干等）。

        对位 Rust `fail_all_http_body_streams`：

        - http 流式响应体：逐流推 done+error 终态（对位 Rust
          `fail_all_http_body_streams` 的合成 delta——seq 占位 1，消费者
          先查 error 不受影响）
        - 方法订阅队列：逐队列推终态事件（`error` 键携带原因；Rust 无对应
          物——policy 审计订阅为 SDK 糖 API，断线响亮收尾优于干等）

        http 流与方法队列注册入口不见池路由、不打通道标签，任一通道清扫时
        一律随清（这些流量本就走控制面连接；保守全清好过漏清干等）。
        """
        for request_id, registration in list(self._http_streams.items()):
            self._http_streams.pop(request_id, None)
            self._push_http_terminal(
                registration,
                _http_error_event(request_id, message),
            )
        for method, queues in list(self._method_queues.items()):
            self._method_queues.pop(method, None)
            event = {"method": method, "params": {}, "error": message}
            for queue in queues:
                self._push_method_terminal(queue, event)

    def _deliver_http_body_delta(
        self, params: "HttpRequestBodyDeltaNotification"
    ) -> None:
        """按 requestId 精确路由 bodyDelta（对位 Rust http_response_body_stream）。

        队列满或连接级在队字节抢不到预算 → 摘除路由 + 响亮终态（合成 error
        事件进队列，消费者经 delta.error 抛 ProtocolError）——绝不静默丢帧。
        预算是**连接级共享**的"在队字节"（跨全部并发 http 流，消费即释放，
        对位 Rust 的单一信号量）：超限只杀抢不到预算的这一条流。
        """
        registration = self._http_streams.get(params.request_id)
        if registration is None:
            # 未知请求 id（流已结束/已放弃）——丢弃，不算错误
            logger.debug(
                "ignoring http body delta for unknown request %s", params.request_id
            )
            return
        budget = registration.budget
        # 在队字节计解码块长 + error 串长（对位 Rust `queued_bytes` 口径）
        queued_bytes = len(params.delta.data) + len(params.error or "")
        over_budget = (
            budget.in_flight_bytes + queued_bytes > HTTP_BODY_STREAM_BYTE_BUDGET
        )
        event = {
            "method": HTTP_REQUEST_BODY_DELTA,
            "params": params.model_dump(by_alias=True),
            "_n": queued_bytes,
        }
        if over_budget:
            # 未入队不占账；只杀抢不到预算的这一条流（其余流不受影响）
            self._http_streams.pop(params.request_id, None)
            self._push_http_terminal(
                registration,
                _http_error_event(
                    params.request_id,
                    f"http body stream exceeded the "
                    f"{HTTP_BODY_STREAM_BYTE_BUDGET}-byte budget",
                ),
            )
            return
        budget.in_flight_bytes += queued_bytes
        try:
            registration.queue.put_nowait(event)
        except asyncio.QueueFull:
            # 未入队即还账，再按 QueueFull 终态路径杀流
            budget.in_flight_bytes -= queued_bytes
            self._http_streams.pop(params.request_id, None)
            self._push_http_terminal(
                registration,
                _http_error_event(
                    params.request_id,
                    "http body stream consumer too slow: queue is full",
                ),
            )

    @staticmethod
    def _push_http_terminal(
        registration: _HttpStreamRegistration, params: dict[str, Any]
    ) -> None:
        """http 终态事件必须可达：队列满时丢弃最老增量腾位（随后跟的 error
        事件会让消费者抛错——不静默截断）"""
        event = {"method": HTTP_REQUEST_BODY_DELTA, "params": params}
        try:
            registration.queue.put_nowait(event)
        except asyncio.QueueFull:
            try:
                registration.queue.get_nowait()
            except asyncio.QueueEmpty:
                pass
            try:
                registration.queue.put_nowait(event)
            except asyncio.QueueFull:  # 理论不可达；防御
                pass

    @staticmethod
    def _push_method_terminal(
        queue: asyncio.Queue[dict[str, Any]], event: dict[str, Any]
    ) -> None:
        """方法订阅队列的终态事件必须可达：满队列丢最老事件腾位（审计事件
        可丢——丢只影响完整性；终态唤醒不能丢，否则消费者干等）"""
        try:
            queue.put_nowait(event)
        except asyncio.QueueFull:
            try:
                queue.get_nowait()
            except asyncio.QueueEmpty:
                pass
            try:
                queue.put_nowait(event)
            except asyncio.QueueFull:  # 理论不可达；防御
                pass
