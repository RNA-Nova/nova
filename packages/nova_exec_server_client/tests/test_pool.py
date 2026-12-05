"""TransportPool 通道路由与 ExecutorClient 多连接装配测试"""

from __future__ import annotations

import asyncio

import pytest
from fake_transport import FakeTransport
from nova_exec_server_client import (
    ExecutorClient,
    StdioTransport,
    TransportPool,
    WebSocketTransport,
)
from nova_exec_server_client.pool import CHANNEL_CONTROL, CHANNEL_DATA
from nova_exec_server_client.transport import Transport


def make_pool() -> tuple[TransportPool, FakeTransport, FakeTransport]:
    control, data = FakeTransport(), FakeTransport()
    pool = TransportPool({CHANNEL_CONTROL: control, CHANNEL_DATA: data})
    return pool, control, data


@pytest.mark.asyncio
async def test_data_plane_methods_route_to_data_channel():
    """块读写与句柄开关走数据面连接。"""
    pool, control, data = make_pool()

    await pool.send_request("fs/open", {"handleId": "h", "path": "file:///x"})
    await pool.send_request("fs/readBlock", {"handleId": "h", "offset": 0, "len": 1})
    await pool.send_request("fs/writeBlock", {"handleId": "h", "offset": 0})
    await pool.send_request("fs/close", {"handleId": "h"})

    assert len(data.requests) == 4
    assert data.notifications == []
    assert control.requests == [] and control.notifications == []


@pytest.mark.asyncio
async def test_control_plane_methods_route_to_control_channel():
    """控制面方法走主连接"""
    pool, control, data = make_pool()

    await pool.send_request("environment/info")
    await pool.send_request("fs/readFile", {"path": "file:///x"})
    await pool.send_request("process/start", {"argv": ["echo"]})
    await pool.send_notification("initialized", {})

    assert len(control.requests) == 3
    assert len(control.notifications) == 1
    assert data.requests == [] and data.notifications == []


@pytest.mark.asyncio
async def test_explicit_channel_overrides_method_route():
    """显式 channel 参数优先于方法名路由表（写流中止的 fs/close 用例）"""
    pool, control, data = make_pool()

    await pool.send_request("fs/close", {"handleId": "w"}, channel=CHANNEL_DATA)
    await pool.send_request("fs/readFile", {"path": "file:///x"})

    # channel 是池级路由参数：落点正确即可，不向下游传输透传
    assert [(m, p) for m, p, _ in data.requests] == [("fs/close", {"handleId": "w"})]
    assert [(m, p) for m, p, _ in control.requests] == [
        ("fs/readFile", {"path": "file:///x"})
    ]


@pytest.mark.asyncio
async def test_single_channel_pool_falls_back_to_default():
    """单连接池：数据面方法回退到默认通道（connections=1 现状行为）"""
    control = FakeTransport()
    pool = TransportPool({CHANNEL_CONTROL: control})

    await pool.send_request("fs/open", {"handleId": "h", "path": "file:///x"})
    await pool.send_request("fs/writeBlock", {"handleId": "h", "offset": 0})

    assert len(control.requests) == 2
    assert control.notifications == []


@pytest.mark.asyncio
async def test_notification_fan_in_from_all_connections():
    """通知注册 fan-in 到底层全部连接（流式通知从数据面连接回流）"""
    pool, control, data = make_pool()
    pool.on_notification(lambda msg: None)

    assert len(control.handlers) == 1
    assert len(data.handlers) == 1


@pytest.mark.asyncio
async def test_connect_disconnect_all_channels():
    """连接/断开覆盖全部通道；is_connected 聚合"""
    pool, control, data = make_pool()
    assert not pool.is_connected

    await pool.connect()
    assert pool.is_connected and control.connected and data.connected

    await pool.disconnect()
    assert not pool.is_connected
    assert not control.connected and not data.connected


@pytest.mark.asyncio
async def test_connect_failure_rolls_back_connected_channels():
    """第二条连接失败时回滚第一条，避免半连接状态"""

    class BrokenTransport(FakeTransport):
        async def connect(self) -> None:
            raise RuntimeError("dial failed")

    control = FakeTransport()
    pool = TransportPool({CHANNEL_CONTROL: control, CHANNEL_DATA: BrokenTransport()})

    with pytest.raises(RuntimeError, match="dial failed"):
        await pool.connect()
    assert not control.connected  # 已回滚


@pytest.mark.asyncio
async def test_custom_method_routes():
    """路由表可自定义（不硬编码数据面方法集）"""
    control, bulk = FakeTransport(), FakeTransport()
    pool = TransportPool(
        {CHANNEL_CONTROL: control, "bulk": bulk},
        method_routes={"fs/walk": "bulk", "fs/copy": "bulk"},
    )

    await pool.send_request("fs/walk", {"path": "file:///x"})
    await pool.send_request("fs/readFile", {"path": "file:///x"})

    assert [m for m, _, _ in bulk.requests] == ["fs/walk"]
    assert [m for m, _, _ in control.requests] == ["fs/readFile"]


def test_pool_requires_default_channel():
    with pytest.raises(ValueError, match="default channel"):
        TransportPool({CHANNEL_DATA: FakeTransport()})


# ---------------------------------------------------------------------------
# ExecutorClient 装配层
# ---------------------------------------------------------------------------


def make_fake_factory(sink: list) -> "callable":
    def factory() -> Transport:
        transport = FakeTransport(
            {
                "initialize": {
                    "sessionId": "fake-session",
                    "protocolVersion": "2.0",
                },
                "environment/info": {
                    "shell": {"name": "zsh", "path": "/bin/zsh"},
                    "capabilities": {"fileWriteStreaming": True},
                },
            }
        )
        sink.append(transport)
        return transport

    return factory


def test_default_client_is_single_websocket_connection():
    """现状行为不变：url 构造 → 单 WebSocketTransport，管理器经池工作"""
    client = ExecutorClient("ws://localhost:8080", token="t")
    assert isinstance(client.transport, WebSocketTransport)
    assert client.transport.url == "ws://localhost:8080"
    assert client.transport.token == "t"
    assert isinstance(client._pool, TransportPool)
    assert len(client._pool.iter_transports()) == 1


def test_client_requires_some_transport_source():
    with pytest.raises(ValueError, match="至少提供一个"):
        ExecutorClient()


def test_transport_instance_forbids_multi_connection():
    with pytest.raises(ValueError, match="connections 只能为 1"):
        ExecutorClient(transport=FakeTransport(), connections=2)


def test_invalid_connections_value():
    with pytest.raises(ValueError, match="connections"):
        ExecutorClient("ws://localhost:8080", connections=3)


def test_from_stdio_builds_stdio_transports():
    """from_stdio：本地默认命令与 SSH 远程命令同一形态"""
    client = ExecutorClient.from_stdio()
    assert isinstance(client.transport, StdioTransport)
    assert client.transport.program == "nova-exec-server"
    assert client.transport.args == ["--listen", "stdio"]

    ssh = ExecutorClient.from_stdio(
        program="ssh",
        args=["user@host", "nova-exec-server", "--listen", "stdio"],
        connections=2,
    )
    transports = ssh._pool.iter_transports()
    assert len(transports) == 2
    assert all(t.program == "ssh" for t in transports)


def test_from_relay_uses_stdio_bridge_and_keeps_token_out_of_argv():
    client = ExecutorClient.from_relay(
        registry_url="https://relay.example.com",
        environment_id="machine-a",
        token="secret-harness-token",
        connections=2,
    )
    transports = client._pool.iter_transports()
    assert len(transports) == 2
    for transport in transports:
        assert isinstance(transport, StdioTransport)
        assert transport.program == "nova-exec-relay-client"
        assert transport.args == [
            "--registry-url",
            "https://relay.example.com",
            "--environment-id",
            "machine-a",
            "--client-name",
            "nova-exec-server-client",
        ]
        assert transport.env["NOVA_EXEC_SERVER_HARNESS_TOKEN"] == "secret-harness-token"
        assert "secret-harness-token" not in transport.args


@pytest.mark.asyncio
async def test_dual_connection_handshakes_each_transport():
    """connections=2：两条连接各自完成 initialize + initialized 握手"""
    sink: list = []
    client = ExecutorClient(transport_factory=make_fake_factory(sink), connections=2)

    await client.connect()
    try:
        assert len(sink) == 2
        for transport in sink:
            methods = [m for m, _, _ in transport.requests]
            notify_methods = [m for m, _, _ in transport.notifications]
            assert methods == ["initialize"]
            assert notify_methods == ["initialized"]
        assert client._pool.is_connected
    finally:
        await client.disconnect()
    assert all(not t.connected for t in sink)


@pytest.mark.asyncio
async def test_dual_connection_fs_streams_use_data_channel():
    """端到端路由：fs.write_stream/read_stream 落数据面，其余落控制面"""
    sink: list = []
    client = ExecutorClient(transport_factory=make_fake_factory(sink), connections=2)
    await client.connect()
    try:
        control, data = sink
        data.responses.update(
            {
                "environment/info": {
                    "shell": {"name": "zsh", "path": "/bin/zsh"},
                    "capabilities": {"fileWriteStreaming": True},
                },
                "fs/open": {"handleId": "h"},
                "fs/writeBlock": {},
                "fs/close": {},
            }
        )

        total = await client.fs.write_stream("file:///tmp/x", [b"ab"])
        assert total == 2
        await client.environment_info()

        data_methods = [m for m, _, _ in data.requests]
        control_methods = [m for m, _, _ in control.requests]
        assert "fs/open" in data_methods
        assert "fs/writeBlock" in data_methods
        assert "fs/close" in data_methods
        assert "environment/info" in control_methods
        assert not any(m.startswith("fs/writeBlock") for m in control_methods)
    finally:
        await client.disconnect()


@pytest.mark.asyncio
async def test_control_request_completes_while_data_request_in_flight():
    """控制面活性（对位 codex keeps_control_requests_live_during_long_reads）：
    数据面请求长时间在途时，控制面请求仍立即完成——双连接存在的意义"""
    control = FakeTransport()
    release = asyncio.Event()

    class _LongReadTransport(FakeTransport):
        """数据面请求挂起直到放行（模拟长读占用数据面连接）"""

        async def send_request(
            self, method, params=None, *, channel=None, for_cleanup=False
        ):
            await super().send_request(method, params, channel=channel)
            if method == "fs/readBlock":
                await release.wait()
            return {}

    data = _LongReadTransport()
    pool = TransportPool({CHANNEL_CONTROL: control, CHANNEL_DATA: data})

    read_task = asyncio.ensure_future(
        pool.send_request("fs/readBlock", {"handleId": "h"})
    )
    await asyncio.sleep(0)
    assert not read_task.done()  # 数据面确实在途

    # 数据面挂死期间，控制面请求照常完成
    result = await asyncio.wait_for(
        pool.send_request("process/terminate", {"processId": "p"}), 2
    )
    assert result == {}
    assert [m for m, _, _ in control.requests] == ["process/terminate"]
    assert [m for m, _, _ in data.requests] == ["fs/readBlock"]

    release.set()
    assert await asyncio.wait_for(read_task, 2) == {}


# ---------------------------------------------------------------------------
# A3 for_cleanup 透传（对位 Rust call_for_cleanup 的收摊保留槽语义）
# ---------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_for_cleanup_passed_through_to_channel_transport():
    """for_cleanup 标记透传到落点传输（收摊调用先抢共享槽、再抢保留槽的
    裁决在传输层）；未标记时按兼容路径不传该参数"""

    class _CleanupRecordingTransport(FakeTransport):
        def __init__(self):
            super().__init__()
            self.cleanup_flags: list[bool] = []

        async def send_request(
            self, method, params=None, *, channel=None, for_cleanup=False
        ):
            self.cleanup_flags.append(for_cleanup)
            return await super().send_request(method, params, channel=channel)

    control = _CleanupRecordingTransport()
    pool = TransportPool({CHANNEL_CONTROL: control})

    await pool.send_request("process/terminate", {"processId": "p"}, for_cleanup=True)
    await pool.send_request("environment/info")

    assert control.cleanup_flags == [True, False]
