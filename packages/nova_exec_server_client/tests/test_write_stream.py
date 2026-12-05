"""write_stream 的客户端拉式写模型测试：replace 打开 → writeBlock → close。"""

from __future__ import annotations

import asyncio

import pytest
from fake_transport import FakeTransport

from nova_exec_server_client import ProtocolError
from nova_exec_server_client.fs import FileSystemManager


class PullWriteTransport(FakeTransport):
    async def send_request(
        self, method, params=None, *, channel=None, for_cleanup=False, signal=None
    ):
        self.requests.append((method, params or {}, channel))
        params = params or {}
        if method == "environment/info":
            return {
                "shell": {"name": "zsh", "path": "/bin/zsh"},
                "capabilities": {"fileWriteStreaming": True},
            }
        if method == "fs/open":
            return {"handleId": params["handleId"]}
        if method in ("fs/writeBlock", "fs/close"):
            return {}
        raise AssertionError(f"unexpected method: {method}")


@pytest.mark.asyncio
async def test_write_stream_waits_each_block_and_closes():
    transport = PullWriteTransport()
    fs = FileSystemManager(transport)

    total = await fs.write_stream(
        "file:///tmp/out", [b"ab", b"cd", b"ef"], block_size=2
    )

    assert total == 6
    writes = [
        params for method, params, _ in transport.requests if method == "fs/writeBlock"
    ]
    assert [(params["offset"], params["chunk"]) for params in writes] == [
        (0, "YWI="),
        (2, "Y2Q="),
        (4, "ZWY="),
    ]
    assert any(method == "fs/close" for method, _, _ in transport.requests)


@pytest.mark.asyncio
async def test_write_stream_empty_source_creates_empty_file():
    transport = PullWriteTransport()
    fs = FileSystemManager(transport)

    assert await fs.write_stream("file:///tmp/out", []) == 0
    assert any(method == "fs/open" for method, _, _ in transport.requests)
    assert not any(method == "fs/writeBlock" for method, _, _ in transport.requests)
    assert any(method == "fs/close" for method, _, _ in transport.requests)


@pytest.mark.asyncio
async def test_write_stream_surfaces_current_block_error_and_cleans_up():
    class FailingWriteTransport(PullWriteTransport):
        async def send_request(self, method, params=None, **kwargs):
            if method == "fs/writeBlock":
                self.requests.append((method, params or {}, kwargs.get("channel")))
                raise ProtocolError("disk full", code=-32603)
            return await super().send_request(method, params, **kwargs)

    transport = FailingWriteTransport()
    fs = FileSystemManager(transport)

    with pytest.raises(Exception, match="disk full"):
        await fs.write_stream("file:///tmp/out", [b"data"])
    for _ in range(100):
        if any(method == "fs/close" for method, _, _ in transport.requests):
            break
        await asyncio.sleep(0)
    assert any(method == "fs/close" for method, _, _ in transport.requests)


class HangingCloseTransport(PullWriteTransport):
    """首个 close 挂起，用于验证取消发生在收摊阶段的清理语义。"""

    def __init__(self):
        super().__init__()
        self.close_started = asyncio.Event()
        self.release_close = asyncio.Event()
        self.close_attempts = 0

    async def send_request(self, method, params=None, **kwargs):
        if method != "fs/close":
            return await super().send_request(method, params, **kwargs)
        self.requests.append((method, params or {}, kwargs.get("channel")))
        self.close_attempts += 1
        if self.close_attempts == 1:
            self.close_started.set()
        await self.release_close.wait()
        return {}


@pytest.mark.asyncio
async def test_write_stream_cancelled_while_closing_retries_cleanup():
    """裸 CancelledError 落在 close 等待上时，也要补发 best-effort close。"""
    transport = HangingCloseTransport()
    fs = FileSystemManager(transport)
    task = asyncio.create_task(fs.write_stream("file:///tmp/out", [b"data"]))
    await asyncio.wait_for(transport.close_started.wait(), timeout=1)

    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    transport.release_close.set()
    for _ in range(100):
        if transport.close_attempts >= 2:
            break
        await asyncio.sleep(0)
    assert transport.close_attempts == 2
    fs._pending_closes.close()
    await fs._pending_closes.wait()
