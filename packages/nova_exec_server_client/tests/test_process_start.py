"""process 管理器行为测试：

- C6：process/start 参数上线形态（metadata 归因字段，对位 Rust
  `ExecParams.metadata`，v1.7 起 executor 遥测归因用）；
- 传输关闭重试臂（对位 Rust Session::read/write 的
  is_transport_closed_error 臂）：read 带原 afterSeq、write 同一 writeId
  重试，控制面终态（failed/disconnected）不重试；
- 活进程登记表（对位 Rust Inner.sessions 会话表）：start 登记
  policyDecisionTimeoutMs、read 见 exited / terminate 移除；
- ProcessOutput 透传 failure/sandbox_denied。
"""

import asyncio

import pytest
from fake_transport import FakeTransport
from nova_async import AbortController, AbortedError, await_with_signal
from nova_exec_protocol import (
    EnvironmentInfo,
    ExecEnvPolicy,
    ExecMetadata,
    FileSystemSandboxContext,
    ShellInfo,
    ShellSnapshotRequest,
)
from nova_exec_server_client import (
    ConnectionError,
    ExecutorClient,
    ProcessError,
    ProtocolError,
)
from nova_exec_server_client.process import ProcessManager, _merge_prepend_path_dirs

INIT_OK = {
    "sessionId": "fake-session",
    "protocolVersion": "2.0",
    "environmentInfo": {"shell": {"name": "zsh", "path": "/bin/zsh"}},
}


def make_process() -> tuple[ProcessManager, FakeTransport]:
    transport = FakeTransport({"process/start": {"processId": "p-1"}})
    return ProcessManager(transport), transport


@pytest.mark.asyncio
async def test_start_metadata_goes_online_camel_case():
    """metadata 上线：{"metadata": {"threadId": ..., "toolCallId": ...}}"""
    process, transport = make_process()

    handle = await process.start(
        ["bash", "-c", "true"],
        "/tmp",
        metadata=ExecMetadata(
            threadId="019d25f0-6728-7ce2-908f-c3c187323e5b", toolCallId="call-9"
        ),
    )

    assert handle.process_id == "p-1"
    _, params, _ = transport.requests[0]
    assert params["metadata"] == {
        "threadId": "019d25f0-6728-7ce2-908f-c3c187323e5b",
        "toolCallId": "call-9",
    }


@pytest.mark.asyncio
async def test_start_metadata_partial_and_default_omitted():
    """部分字段：None 项不进 metadata 载荷；缺省 None：整个 "metadata" 键省略"""
    process, transport = make_process()
    await process.start(
        ["true"],
        "/tmp",
        metadata=ExecMetadata(threadId="019d25f0-6728-7ce2-908f-c3c187323e5c"),
    )
    _, params, _ = transport.requests[0]
    assert params["metadata"] == {"threadId": "019d25f0-6728-7ce2-908f-c3c187323e5c"}

    process, transport = make_process()
    await process.start(["true"], "/tmp")
    _, params, _ = transport.requests[0]
    assert "metadata" not in params


READ_OK = {
    "chunks": [{"seq": 1, "stream": "stdout", "chunk": "aGk="}],
    "nextSeq": 2,
    "exited": True,
    "exitCode": 0,
    "closed": True,
}


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("shell_name", "shell_path"),
    [("bash", "/bin/bash"), ("zsh", "/bin/zsh"), ("sh", "/bin/sh")],
)
async def test_prewarm_shell_snapshot_uses_existing_start_and_read(
    shell_name, shell_path
):
    """三种受支持 shell 都以无害 process/start + process/read 组合预热。"""
    transport = FakeTransport(
        {
            "process/start": {"processId": "p-1"},
            "process/read": READ_OK,
        }
    )
    process = ProcessManager(transport)
    request = ShellSnapshotRequest(
        scopeId="scope-1",
        shell=ShellInfo(name=shell_name, path=shell_path),
    )

    await process.prewarm_shell_snapshot(
        request,
        "/tmp",
        env={"HOME": "/tmp/home"},
        env_policy=ExecEnvPolicy(inherit="all"),
    )

    start_method, start_params, _ = transport.requests[0]
    assert start_method == "process/start"
    assert start_params["argv"] == [shell_path, "-lc", ":"]
    assert start_params["cwd"] == "/tmp"
    assert start_params["env"] == {"HOME": "/tmp/home"}
    assert start_params["envPolicy"]["inherit"] == "all"
    assert start_params["shellSnapshot"] == {
        "scopeId": "scope-1",
        "shell": {"name": shell_name, "path": shell_path},
    }
    assert transport.requests[1][0] == "process/read"


@pytest.mark.asyncio
async def test_prewarm_shell_snapshot_rejects_nonzero_exit():
    """预热命令自身失败时把退出码 surfaced 给调用方。"""
    transport = FakeTransport(
        {
            "process/start": {"processId": "p-1"},
            "process/read": {**READ_OK, "exitCode": 7},
        }
    )
    process = ProcessManager(transport)
    request = ShellSnapshotRequest(
        scopeId="scope-1",
        shell=ShellInfo(name="zsh", path="/bin/zsh"),
    )

    with pytest.raises(ProcessError, match="prewarm exited with 7"):
        await process.prewarm_shell_snapshot(request, "/tmp")


@pytest.mark.asyncio
async def test_prewarm_shell_snapshot_preserves_sandbox():
    """预热必须把后续命令使用的同一沙箱上下文传给 executor。"""
    transport = FakeTransport(
        {
            "process/start": {"processId": "p-1"},
            "process/read": READ_OK,
        }
    )
    process = ProcessManager(transport)
    request = ShellSnapshotRequest(
        scopeId="scope-1",
        shell=ShellInfo(name="bash", path="/bin/bash"),
    )
    sandbox = FileSystemSandboxContext.read_only("file:///tmp")

    await process.prewarm_shell_snapshot(request, "/tmp", sandbox=sandbox)

    _, start_params, _ = transport.requests[0]
    assert start_params["sandbox"] == sandbox.model_dump(
        by_alias=True, exclude_none=True
    )


@pytest.mark.asyncio
async def test_prewarm_shell_snapshot_propagates_start_failure():
    """process/start 失败原样上抛，不继续 read，也不伪装成预热成功。"""
    transport = FakeTransport({"process/start": ProcessError("start failed")})
    process = ProcessManager(transport)
    request = ShellSnapshotRequest(
        scopeId="scope-1",
        shell=ShellInfo(name="bash", path="/bin/bash"),
    )

    with pytest.raises(ProcessError, match="start failed"):
        await process.prewarm_shell_snapshot(request, "/tmp")
    assert [method for method, _, _ in transport.requests] == ["process/start"]


@pytest.mark.asyncio
async def test_prewarm_shell_snapshot_honors_preaborted_signal():
    """预触发取消时不启动任何进程，也不产生线上请求。"""
    transport = FakeTransport()
    process = ProcessManager(transport)
    request = ShellSnapshotRequest(
        scopeId="scope-1",
        shell=ShellInfo(name="bash", path="/bin/bash"),
    )
    controller = AbortController()
    controller.abort()

    with pytest.raises(AbortedError):
        await process.prewarm_shell_snapshot(request, "/tmp", signal=controller.signal)
    assert transport.requests == []


@pytest.mark.asyncio
async def test_prewarm_shell_snapshot_can_repeat_with_distinct_processes():
    """重复预热各自使用独立 processId，避免同名预热进程互相覆盖。"""
    transport = FakeTransport(
        {
            "process/start": {"processId": "p-1"},
            "process/read": READ_OK,
        }
    )
    process = ProcessManager(transport)
    request = ShellSnapshotRequest(
        scopeId="scope-1",
        shell=ShellInfo(name="bash", path="/bin/bash"),
    )

    await process.prewarm_shell_snapshot(request, "/tmp")
    await process.prewarm_shell_snapshot(request, "/tmp")

    start_params = [
        params for method, params, _ in transport.requests if method == "process/start"
    ]
    assert len(start_params) == 2
    assert start_params[0]["processId"] != start_params[1]["processId"]
    assert [method for method, _, _ in transport.requests].count("process/read") == 2


class BlockingPrewarmTransport(FakeTransport):
    """process/read 永久等待，直到调用方 signal 触发。"""

    def __init__(self):
        super().__init__(
            {
                "process/start": {"processId": "p-1"},
                "process/terminate": {"running": False},
            }
        )
        self.read_started = asyncio.Event()
        self.release_read = asyncio.Event()

    async def send_request(
        self, method, params=None, *, channel=None, for_cleanup=False, signal=None
    ):
        if method == "process/read":
            self.requests.append((method, params or {}, channel))
            self.read_started.set()
            await await_with_signal(self.release_read.wait(), signal)
            raise AssertionError("aborted prewarm read must not complete")
        return await super().send_request(
            method, params, channel=channel, for_cleanup=for_cleanup, signal=signal
        )


@pytest.mark.asyncio
async def test_prewarm_shell_snapshot_abort_terminates_child():
    """预热等待期间取消时，必须终止内部子进程并保留 AbortedError。"""
    transport = BlockingPrewarmTransport()
    process = ProcessManager(transport)
    request = ShellSnapshotRequest(
        scopeId="scope-1",
        shell=ShellInfo(name="bash", path="/bin/bash"),
    )
    controller = AbortController()
    pending = asyncio.create_task(
        process.prewarm_shell_snapshot(request, "/tmp", signal=controller.signal)
    )
    await asyncio.wait_for(transport.read_started.wait(), timeout=1)

    controller.abort()
    with pytest.raises(AbortedError):
        await pending
    assert any(method == "process/terminate" for method, _, _ in transport.requests)


# ---------------------------------------------------------------------------
# 传输关闭重试臂（对位 Rust Session::read/write 的 is_transport_closed_error 臂）
# ---------------------------------------------------------------------------


class FlakyReadTransport(FakeTransport):
    """process/read 首发以传输错误判死（断线瞬间在飞 read 的重试测试用）"""

    def __init__(self, responses=None):
        super().__init__(responses)
        self.read_calls = 0
        #: 含失败尝试的全部 read 参数（FakeTransport.requests 只录成功路径）
        self.read_params: list[dict] = []

    async def send_request(
        self, method, params=None, *, channel=None, for_cleanup=False
    ):
        if method == "process/read":
            self.read_calls += 1
            self.read_params.append(params or {})
            if self.read_calls == 1:
                raise ConnectionError("connection closed")
        return await super().send_request(method, params, channel=channel)


@pytest.mark.asyncio
async def test_read_retries_transport_closed_with_same_after_seq():
    """断线瞬间在飞 read 被判死 → 控制面未终态时带原 afterSeq 重试
    （对位 Rust Session::read 的 continue 臂——恢复成功不丢输出）"""
    transport = FlakyReadTransport({"initialize": INIT_OK, "process/read": READ_OK})
    client = ExecutorClient(transport=transport)
    await client.connect()

    output = await client.process.read("p-1", after_seq=41)
    assert output.exited and output.chunks == [b"hi"]
    assert transport.read_calls == 2
    assert [p["afterSeq"] for p in transport.read_params] == [
        41,
        41,
    ]  # 重试带原 afterSeq
    await client.disconnect()


@pytest.mark.asyncio
async def test_handle_read_advances_after_seq_and_returns_only_new_chunks():
    """同一 ProcessHandle 连续轮询必须携带上次 nextSeq，不能重复回放。"""

    class IncrementalReadTransport(FakeTransport):
        def __init__(self):
            super().__init__({"process/start": {"processId": "p-1"}})
            self.after_seqs = []

        async def send_request(
            self, method, params=None, *, channel=None, for_cleanup=False
        ):
            if method == "process/read":
                after_seq = (params or {}).get("afterSeq")
                self.after_seqs.append(after_seq)
                if after_seq is None:
                    return {
                        "chunks": [{"seq": 1, "stream": "stdout", "chunk": "b25l"}],
                        "nextSeq": 2,
                        "exited": False,
                        "closed": False,
                    }
                if after_seq == 1:
                    return {
                        "chunks": [{"seq": 2, "stream": "stdout", "chunk": "dHdv"}],
                        "nextSeq": 3,
                        "exited": True,
                        "exitCode": 0,
                        "closed": True,
                    }
                raise AssertionError(f"unexpected afterSeq: {after_seq}")
            return await super().send_request(method, params, channel=channel)

    transport = IncrementalReadTransport()
    process = ProcessManager(transport)
    handle = await process.start(["cmd"], "/tmp")

    first = await handle.read()
    second = await handle.read()

    assert first.chunks == [b"one"]
    assert second.chunks == [b"two"]
    assert transport.after_seqs == [None, 1]


@pytest.mark.asyncio
async def test_handle_read_default_wait_ms_is_zero():
    """句柄缺省读取与 codex 补拉一致：waitMs=0，立即返回当前保留输出。"""
    transport = FakeTransport(
        {
            "process/start": {"processId": "p-1"},
            "process/read": READ_OK,
        }
    )
    process = ProcessManager(transport)
    handle = await process.start(["cmd"], "/tmp")

    await handle.read()

    method, params, _ = transport.requests[-1]
    assert method == "process/read"
    assert params["waitMs"] == 0


@pytest.mark.asyncio
async def test_read_retries_transport_closed_server_error():
    """服务端 RPC 层传输关闭（-32000 "JSON-RPC transport closed"）同传输类
    重试（判别同恢复层 is_transport_class_error）"""
    calls = 0

    class TransportClosedOnceTransport(FakeTransport):
        async def send_request(
            self, method, params=None, *, channel=None, for_cleanup=False
        ):
            nonlocal calls
            if method == "process/read":
                calls += 1
                if calls == 1:
                    raise ProtocolError(
                        "JSON-RPC error -32000: JSON-RPC transport closed",
                        code=-32000,
                        server_message="JSON-RPC transport closed",
                    )
            return await super().send_request(method, params, channel=channel)

    transport = TransportClosedOnceTransport(
        {"initialize": INIT_OK, "process/read": READ_OK}
    )
    client = ExecutorClient(transport=transport)
    await client.connect()

    output = await client.process.read("p-1")
    assert output.exited
    assert calls == 2
    await client.disconnect()


class DropOnReadTransport(FakeTransport):
    """process/read 模拟断线窗口失败：触发断线回调后以传输错误收尾
    （控制面转 failed 后不重试测试用）"""

    def __init__(self, responses=None):
        super().__init__(responses)
        self.read_calls = 0

    async def send_request(
        self, method, params=None, *, channel=None, for_cleanup=False
    ):
        if method == "process/read":
            self.read_calls += 1
            self.drop("read dropped")
            raise ConnectionError("connection closed")
        return await super().send_request(method, params, channel=channel)


@pytest.mark.asyncio
async def test_read_not_retried_when_control_failed():
    """控制面到 failed 终态：传输错误上抛且不再触碰底层传输（对位 Rust
    is_transport_closed_error && !is_failed() 的否定臂——无恢复手段时
    重试无意义）"""
    transport = DropOnReadTransport({"initialize": INIT_OK, "process/read": READ_OK})
    client = ExecutorClient(transport=transport, reconnect=None)
    await client.connect()

    with pytest.raises(ConnectionError):
        await client.process.read("p-1")
    assert transport.read_calls == 1  # 终态不重试：底层只见一次 read
    assert client._control.state == "failed"
    await client.disconnect()


class FlakyWriteTransport(FakeTransport):
    """process/write 首发以传输错误判死（writeId 固定重试测试用）"""

    def __init__(self, responses=None):
        super().__init__(responses)
        self.write_calls = 0
        #: 含失败尝试的全部 write 参数（FakeTransport.requests 只录成功路径）
        self.write_params: list[dict] = []

    async def send_request(
        self, method, params=None, *, channel=None, for_cleanup=False
    ):
        if method == "process/write":
            self.write_calls += 1
            self.write_params.append(params or {})
            if self.write_calls == 1:
                raise ConnectionError("connection closed")
        return await super().send_request(method, params, channel=channel)


@pytest.mark.asyncio
async def test_write_retries_with_same_write_id():
    """断线瞬间在飞 write 被判死 → 单次逻辑写内固定 writeId 重试（服务端
    writeId 去重保证重试不双写——对位 Rust Session::write 的循环）"""
    transport = FlakyWriteTransport(
        {"initialize": INIT_OK, "process/write": {"status": "accepted"}}
    )
    client = ExecutorClient(transport=transport)
    await client.connect()

    await client.process.write("p-1", b"input")
    assert transport.write_calls == 2
    assert transport.write_params[0]["writeId"] == transport.write_params[1]["writeId"]
    await client.disconnect()


@pytest.mark.asyncio
async def test_iter_output_retries_and_keeps_every_chunk():
    """iter_output 共享重试臂：首块拉取被判死重试后不丢输出，exited 收尾"""
    transport = FlakyReadTransport(
        {
            "initialize": INIT_OK,
            "process/read": {
                "chunks": [{"seq": 1, "stream": "stdout", "chunk": "aGk="}],
                "nextSeq": 2,
                "exited": True,
                "exitCode": 0,
                "closed": True,
            },
        }
    )
    client = ExecutorClient(transport=transport)
    await client.connect()

    chunks = [c async for c in client.process.iter_output("p-1")]
    assert chunks == [b"hi"]
    assert transport.read_calls == 2
    await client.disconnect()


# ---------------------------------------------------------------------------
# 活进程登记表（对位 Rust Inner.sessions 会话表）
# ---------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_live_registry_lifecycle():
    """start 成功登记（含 policyDecisionTimeoutMs 覆盖）；read 见 exited
    或 terminate 后移除"""
    transport = FakeTransport(
        {
            "initialize": INIT_OK,
            "process/start": {"processId": "p-1"},
            "process/read": READ_OK,
            "process/terminate": {"running": False},
        }
    )
    client = ExecutorClient(transport=transport)
    await client.connect()

    handle = await client.process.start(
        ["cat"],
        "/tmp",
        network_proxy={"proxy": {}, "policyDecisionTimeoutMs": 5000},
    )
    assert client.process.live_processes == {"p-1": 5.0}

    await handle.read()
    assert client.process.live_processes == {}  # exited → 移除

    handle2 = await client.process.start(["cat"], "/tmp")
    assert "p-1" in client.process.live_processes
    assert client.process.live_processes["p-1"] is None  # 未声明 → 回退全局
    await handle2.terminate()
    assert client.process.live_processes == {}  # terminate → 移除
    await client.disconnect()


@pytest.mark.asyncio
async def test_process_output_carries_failure_and_sandbox_denied():
    """ProcessOutput 透传 failure/sandbox_denied（协议模型已有字段）"""
    transport = FakeTransport(
        {
            "initialize": INIT_OK,
            "process/read": {
                "chunks": [],
                "nextSeq": 1,
                "exited": True,
                "exitCode": 1,
                "closed": True,
                "failure": "sandbox denied execution",
                "sandboxDenied": True,
            },
        }
    )
    client = ExecutorClient(transport=transport)
    await client.connect()

    output = await client.process.read("p-1")
    assert output.failure == "sandbox denied execution"
    assert output.sandbox_denied is True
    # 缺省回填（旧服务端不带字段）
    transport.responses["process/read"] = READ_OK
    output = await client.process.read("p-1")
    assert output.failure is None and output.sandbox_denied is False
    await client.disconnect()


def _environment_info(platform: str, directories: list[str]) -> EnvironmentInfo:
    return EnvironmentInfo.model_validate(
        {
            "shell": {"name": "zsh", "path": "/bin/zsh"},
            "platformOs": platform,
            "prependPathDirs": directories,
        }
    )


@pytest.mark.asyncio
async def test_start_prepends_executor_path_dirs_and_preserves_env():
    transport = FakeTransport({"process/start": {"processId": "p-1"}})

    async def environment_info():
        return _environment_info(
            "macos", ["file:///opt/nova/bin", "file:///opt/nova/other"]
        )

    process = ProcessManager(transport, environment_info=environment_info)
    await process.start(
        ["true"],
        "/tmp",
        env={"PATH": "/usr/bin:/bin", "NOVA_TEST": "kept"},
    )

    _, params, _ = transport.requests[0]
    assert params["env"] == {
        "PATH": "/opt/nova/bin:/opt/nova/other:/usr/bin:/bin",
        "NOVA_TEST": "kept",
    }


@pytest.mark.asyncio
async def test_start_deduplicates_path_dirs_and_handles_missing_path():
    transport = FakeTransport({"process/start": {"processId": "p-1"}})

    async def environment_info():
        return _environment_info(
            "macos", ["file:///opt/nova/bin", "file:///opt/nova/bin"]
        )

    process = ProcessManager(transport, environment_info=environment_info)
    await process.start(["true"], "/tmp", env={"OTHER": "value"})

    _, params, _ = transport.requests[0]
    assert params["env"] == {"OTHER": "value", "PATH": "/opt/nova/bin"}


def test_prepend_path_dirs_converts_windows_uris_and_separator():
    info = _environment_info(
        "windows", ["file:///C:/nova/bin", "file://server/share/tools"]
    )
    merged = _merge_prepend_path_dirs({"Path": "C:\\Windows\\System32"}, info)
    assert (
        merged["Path"] == "C:\\nova\\bin;\\\\server\\share\\tools;C:\\Windows\\System32"
    )


def test_prepend_path_dirs_preserves_existing_windows_path_key():
    info = _environment_info("windows", ["file:///C:/nova/bin"])
    merged = _merge_prepend_path_dirs({"Path": "C:\\Windows\\System32"}, info)
    assert merged["Path"] == "C:\\nova\\bin;C:\\Windows\\System32"


def test_prepend_path_dirs_windows_missing_path_uses_path_key():
    info = _environment_info("windows", ["file:///C:/nova/bin"])
    merged = _merge_prepend_path_dirs({"OTHER": "value"}, info)
    assert merged == {"OTHER": "value", "Path": "C:\\nova\\bin"}


@pytest.mark.asyncio
async def test_invalid_prepend_path_uri_is_rejected_before_start():
    transport = FakeTransport({"process/start": {"processId": "p-1"}})

    async def environment_info():
        return _environment_info("macos", ["https://example.com/tools"])

    process = ProcessManager(transport, environment_info=environment_info)
    with pytest.raises(ProtocolError, match="not a file URI"):
        await process.start(["true"], "/tmp")
    assert transport.requests == []


@pytest.mark.asyncio
async def test_executor_client_wires_environment_info_to_process_start():
    transport = FakeTransport(
        {
            "initialize": {
                "sessionId": "fake-session",
                "protocolVersion": "2.0",
                "environmentInfo": {
                    "shell": {"name": "zsh", "path": "/bin/zsh"},
                    "platformOs": "macos",
                    "prependPathDirs": ["file:///opt/nova/bin"],
                },
            },
            "process/start": {"processId": "p-1"},
        }
    )
    client = ExecutorClient(transport=transport)
    await client.connect()
    await client.process.start(["true"], "/tmp", env={"PATH": "/usr/bin"})

    _, params, _ = transport.requests[-1]
    assert params["env"]["PATH"] == "/opt/nova/bin:/usr/bin"
    await client.disconnect()


@pytest.mark.asyncio
async def test_start_pre_aborted_does_not_fetch_environment_info():
    transport = FakeTransport({"process/start": {"processId": "p-1"}})
    calls = 0

    async def environment_info():
        nonlocal calls
        calls += 1
        return _environment_info("macos", ["file:///opt/nova/bin"])

    controller = AbortController()
    controller.abort()
    process = ProcessManager(transport, environment_info=environment_info)
    with pytest.raises(AbortedError):
        await process.start(["true"], "/tmp", signal=controller.signal)
    assert calls == 0
    assert transport.requests == []


@pytest.mark.asyncio
async def test_start_abort_during_environment_info_fetch_stops_before_start():
    transport = FakeTransport({"process/start": {"processId": "p-1"}})
    started = asyncio.Event()
    release = asyncio.Event()

    async def environment_info():
        started.set()
        await release.wait()
        return _environment_info("macos", ["file:///opt/nova/bin"])

    controller = AbortController()
    process = ProcessManager(transport, environment_info=environment_info)
    task = asyncio.create_task(
        process.start(["true"], "/tmp", signal=controller.signal)
    )
    await asyncio.wait_for(started.wait(), timeout=1)
    controller.abort()
    with pytest.raises(AbortedError):
        await task
    assert not any(method == "process/start" for method, _, _ in transport.requests)
