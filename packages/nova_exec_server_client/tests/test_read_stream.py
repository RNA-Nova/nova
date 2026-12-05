"""read_stream 的客户端拉取模型测试：open → readBlock 循环 → close。"""

from __future__ import annotations

import asyncio
import base64

import pytest
from fake_transport import FakeTransport
from nova_async import AbortController, AbortedError, await_with_signal

from nova_exec_server_client import ProtocolError
from nova_exec_server_client.fs import FileSystemManager


class PullReadTransport(FakeTransport):
    def __init__(self, blocks: dict[int, tuple[bytes, bool]]):
        super().__init__()
        self.blocks = blocks

    async def send_request(
        self, method, params=None, *, channel=None, for_cleanup=False, signal=None
    ):
        self.requests.append((method, params or {}, channel))
        params = params or {}
        if method == "fs/open":
            return {"handleId": params["handleId"]}
        if method == "fs/readBlock":
            chunk, eof = self.blocks.get(params["offset"], (b"", True))
            return {"chunk": base64.b64encode(chunk).decode(), "eof": eof}
        if method == "fs/close":
            return {}
        raise AssertionError(f"unexpected method: {method}")


async def close_sent(transport: PullReadTransport) -> bool:
    for _ in range(100):
        if any(method == "fs/close" for method, _, _ in transport.requests):
            return True
        await asyncio.sleep(0)
    return False


@pytest.mark.asyncio
async def test_read_stream_pulls_blocks_in_order_and_closes():
    transport = PullReadTransport(
        {
            0: (b"one", False),
            3: (b"two", False),
            6: (b"", True),
        }
    )
    fs = FileSystemManager(transport)

    chunks = [chunk async for chunk in fs.read_stream("file:///tmp/x", block_size=3)]

    assert chunks == [b"one", b"two"]
    reads = [
        params for method, params, _ in transport.requests if method == "fs/readBlock"
    ]
    assert [(params["offset"], params["len"]) for params in reads] == [
        (0, 3),
        (3, 3),
        (6, 3),
    ]
    assert await close_sent(transport)


@pytest.mark.asyncio
async def test_read_stream_honors_offset_and_length():
    transport = PullReadTransport({5: (b"ab", False), 7: (b"c", True)})
    fs = FileSystemManager(transport)

    chunks = [
        chunk
        async for chunk in fs.read_stream(
            "file:///tmp/x", block_size=2, offset=5, length=3
        )
    ]

    assert b"".join(chunks) == b"abc"
    reads = [
        params for method, params, _ in transport.requests if method == "fs/readBlock"
    ]
    assert [(params["offset"], params["len"]) for params in reads] == [(5, 2), (7, 1)]


@pytest.mark.asyncio
async def test_read_stream_rejects_empty_nonterminal_block_and_closes():
    transport = PullReadTransport({0: (b"", False)})
    fs = FileSystemManager(transport)

    with pytest.raises(ProtocolError, match="empty non-terminal"):
        _ = [chunk async for chunk in fs.read_stream("file:///tmp/x")]
    assert await close_sent(transport)


@pytest.mark.asyncio
async def test_read_stream_zero_length_does_not_open():
    transport = PullReadTransport({})
    fs = FileSystemManager(transport)

    assert [chunk async for chunk in fs.read_stream("file:///tmp/x", length=0)] == []
    assert transport.requests == []


class GatedCloseTransport(PullReadTransport):
    """把终态 close 钉在闸门上，验证正常读完后是否真正等待收摊。"""

    def __init__(self, blocks):
        super().__init__(blocks)
        self.close_started = asyncio.Event()
        self.release_close = asyncio.Event()

    async def send_request(
        self, method, params=None, *, channel=None, for_cleanup=False, signal=None
    ):
        if method != "fs/close":
            return await super().send_request(
                method,
                params,
                channel=channel,
                for_cleanup=for_cleanup,
                signal=signal,
            )
        self.requests.append((method, params or {}, channel))
        self.close_started.set()
        await self.release_close.wait()
        return {}


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("blocks", "read_kwargs", "expected"),
    [
        pytest.param({0: (b"end", True)}, {}, [b"end"], id="eof"),
        pytest.param(
            {5: (b"abc", False)},
            {"offset": 5, "length": 3},
            [b"abc"],
            id="length-limit",
        ),
    ],
)
async def test_read_stream_terminal_close_is_awaited(blocks, read_kwargs, expected):
    """EOF 与长度到位都先等 close 再交付末块（对位 Rust 的 EOF 分支）。"""
    transport = GatedCloseTransport(blocks)
    fs = FileSystemManager(transport)

    async def collect():
        return [
            chunk
            async for chunk in fs.read_stream(
                "file:///tmp/x", block_size=3, **read_kwargs
            )
        ]

    task = asyncio.create_task(collect())
    await asyncio.wait_for(transport.close_started.wait(), timeout=1)
    assert not task.done()
    transport.release_close.set()
    assert await asyncio.wait_for(task, timeout=1) == expected


class BlockingReadTransport(PullReadTransport):
    """首块读取挂起，signal 经真实竞速原语打断等待。"""

    def __init__(self):
        super().__init__({})
        self.read_started = asyncio.Event()
        self.release_read = asyncio.Event()

    async def send_request(
        self, method, params=None, *, channel=None, for_cleanup=False, signal=None
    ):
        if method == "fs/readBlock":
            self.requests.append((method, params or {}, channel))
            self.read_started.set()
            await await_with_signal(self.release_read.wait(), signal)
            raise AssertionError("aborted read must not return a block")
        return await super().send_request(
            method,
            params,
            channel=channel,
            for_cleanup=for_cleanup,
            signal=signal,
        )


class FailingCloseTransport(PullReadTransport):
    """首次 close 失败，验证已读数据不受影响并补发一次收摊。"""

    def __init__(self):
        super().__init__({0: (b"end", True)})
        self.close_attempts = 0

    async def send_request(
        self, method, params=None, *, channel=None, for_cleanup=False, signal=None
    ):
        if method != "fs/close":
            return await super().send_request(
                method,
                params,
                channel=channel,
                for_cleanup=for_cleanup,
                signal=signal,
            )
        self.requests.append((method, params or {}, channel))
        self.close_attempts += 1
        if self.close_attempts == 1:
            raise ProtocolError("close failed")
        return {}


@pytest.mark.asyncio
async def test_read_stream_eof_close_failure_preserves_chunk_and_retries():
    transport = FailingCloseTransport()
    fs = FileSystemManager(transport)

    assert [chunk async for chunk in fs.read_stream("file:///tmp/x")] == [b"end"]
    for _ in range(100):
        if transport.close_attempts >= 2:
            break
        await asyncio.sleep(0)
    assert transport.close_attempts == 2
    fs._pending_closes.close()
    await fs._pending_closes.wait()


@pytest.mark.asyncio
async def test_read_stream_abort_during_read_block_closes_handle():
    transport = BlockingReadTransport()
    fs = FileSystemManager(transport)
    controller = AbortController()
    stream = fs.read_stream("file:///tmp/x", signal=controller.signal)
    pending = asyncio.create_task(stream.__anext__())
    await asyncio.wait_for(transport.read_started.wait(), timeout=1)

    controller.abort()
    with pytest.raises(AbortedError):
        await pending
    assert await close_sent(transport)


@pytest.mark.asyncio
async def test_read_stream_early_close_still_cleans_up():
    transport = PullReadTransport({0: (b"one", False)})
    fs = FileSystemManager(transport)
    stream = fs.read_stream("file:///tmp/x", block_size=3)

    assert await stream.__anext__() == b"one"
    await stream.aclose()
    assert await close_sent(transport)
