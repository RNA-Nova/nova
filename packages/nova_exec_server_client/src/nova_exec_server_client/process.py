"""进程管理"""

from __future__ import annotations

import time
import uuid
from collections.abc import AsyncIterator, Awaitable, Callable
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Literal
from urllib.parse import unquote, urlparse

from nova_async import AbortSignal, await_with_signal
from nova_exec_protocol import (
    PROCESS_READ,
    PROCESS_SIGNAL,
    PROCESS_START,
    PROCESS_TERMINATE,
    PROCESS_WRITE,
    EnvironmentInfo,
    ExecEnvPolicy,
    ExecMetadata,
    FileSystemSandboxContext,
    ManagedNetworkSandboxContext,
    ProcessReadParams,
    ProcessReadResponse,
    ProcessSignalParams,
    ProcessStartParams,
    ProcessStartResponse,
    ProcessTerminateParams,
    ProcessTerminateResponse,
    ProcessWriteParams,
    ProcessWriteResponse,
    RemoteNetworkProxyLaunchConfig,
    ShellSnapshotRequest,
)

from .errors import ProcessError, ProtocolError
from .recovery import is_transport_class_error
from .transport import Transport, _signal_kwarg

if TYPE_CHECKING:
    from .recovery import ManagedTransport


@dataclass
class ProcessOutput:
    """进程输出"""

    chunks: list[bytes]
    exited: bool
    exit_code: int | None
    closed: bool
    #: 进程级失败原因（服务端输出缓冲随会话终结等场景的回填）
    failure: str | None = None
    #: 退出是否因沙箱拒绝（exited=True 时有意义）
    sandbox_denied: bool = False
    #: 服务端输出的下一游标；句柄轮询用它保证每次只读增量。
    next_seq: int = 0


def _policy_decision_timeout(network_proxy: Any) -> float | None:
    """从 start 的 networkProxy 参数取裁决回调时限（秒；对位 Rust
    start_process 从 params.network_proxy.policy_decision_timeout_ms
    逐进程取 controller.timeout）；未声明/非正数 → None（回退全局时限）"""
    if network_proxy is None:
        return None
    if isinstance(network_proxy, dict):
        raw = network_proxy.get(
            "policyDecisionTimeoutMs", network_proxy.get("policy_decision_timeout_ms")
        )
    else:
        raw = getattr(network_proxy, "policy_decision_timeout_ms", None)
    if not isinstance(raw, (int, float)) or isinstance(raw, bool) or raw <= 0:
        return None
    return raw / 1000.0


def _is_windows_environment(info: EnvironmentInfo) -> bool:
    if info.platform_os == "windows":
        return True
    for directory in info.prepend_path_dirs:
        parsed = urlparse(directory)
        if parsed.netloc:
            return True
        if (
            parsed.path.startswith("/")
            and len(parsed.path) >= 3
            and parsed.path[1].isalpha()
            and parsed.path[2] == ":"
        ):
            return True
    return False


def _native_path_from_uri(directory: str, *, windows: bool) -> str:
    """把 executor 的 file URI 转成执行机 PATH 可接受的原生路径。"""
    parsed = urlparse(directory)
    if parsed.scheme != "file":
        raise ProtocolError(f"prependPathDirs entry is not a file URI: {directory}")
    path = unquote(parsed.path)
    if not path or "\x00" in path:
        raise ProtocolError(f"invalid prependPathDirs entry: {directory}")
    if not windows:
        return path
    if parsed.netloc:
        path = f"//{parsed.netloc}{path}"
    elif (
        path.startswith("/") and len(path) >= 3 and path[1].isalpha() and path[2] == ":"
    ):
        path = path[1:]
    return path.replace("/", "\\")


def _merge_prepend_path_dirs(
    env: dict[str, str], info: EnvironmentInfo
) -> dict[str, str]:
    """按执行端声明顺序去重 prepend，并保留调用方其他环境变量。"""
    if not info.prepend_path_dirs:
        return env
    windows = _is_windows_environment(info)
    native_dirs = [
        _native_path_from_uri(directory, windows=windows)
        for directory in info.prepend_path_dirs
    ]
    separator = ";" if windows else ":"
    path_key = next(
        (key for key in env if key.lower() == "path"),
        "Path" if windows else "PATH",
    )
    current = env.get(path_key, "")
    entries = current.split(separator) if current else []
    prefix: list[str] = []
    for directory in native_dirs:
        if directory not in entries and directory not in prefix:
            prefix.append(directory)
    return {**env, path_key: separator.join([*prefix, *entries])}


@dataclass
class ProcessHandle:
    """进程句柄（各方法的 `signal` 为取消词汇：透传到底层 RPC 的响应等待，
    触发即抛 AbortedError）"""

    process_id: str
    client: ProcessManager
    _after_seq: int | None = None

    async def read(
        self,
        wait_ms: int = 0,
        max_bytes: int | None = None,
        *,
        signal: AbortSignal | None = None,
    ) -> ProcessOutput:
        """读取进程输出的增量；游标随句柄推进，避免重复回放已读内容。

        缺省 `wait_ms=0`：立即返回当前保留输出，与 codex 的即时补拉语义一致。
        """
        response = await self.client.read(
            self.process_id,
            wait_ms=wait_ms,
            max_bytes=max_bytes,
            after_seq=self._after_seq,
            signal=signal,
        )
        # 服务端过滤条件是 chunk.seq > afterSeq；nextSeq 指向下一块，须减一
        # 转成最后已读序号，否则会把紧随其后的新块跳过去。
        self._after_seq = max(0, response.next_seq - 1)
        return response

    async def write(self, data: bytes, *, signal: AbortSignal | None = None) -> None:
        """写入进程 stdin"""
        await self.client.write(self.process_id, data, signal=signal)

    async def terminate(self, *, signal: AbortSignal | None = None) -> None:
        """终止进程"""
        await self.client.terminate(self.process_id, signal=signal)

    async def signal(
        self, sig: Literal["interrupt"], *, signal: AbortSignal | None = None
    ) -> None:
        """发送信号（`sig` 为 POSIX 信号名——取消词汇占用 `signal` 形参名）"""
        await self.client.signal(self.process_id, sig, signal=signal)

    async def wait(
        self, timeout: float | None = None, *, signal: AbortSignal | None = None
    ) -> int:
        """等待进程退出，返回退出码

        轮询粒度自适应单次 read 的阻塞时长（read 最多等 wait_ms 毫秒），
        timeout 计时含阻塞期；None（默认）无限等。`signal` 透传每轮 read
        的响应等待——触发即抛 AbortedError。"""
        start = time.monotonic()
        while True:
            output = await self.read(wait_ms=1000, signal=signal)
            if output.exited and output.exit_code is not None:
                return output.exit_code
            elapsed = time.monotonic() - start
            if timeout is not None and elapsed > timeout:
                raise ProcessError(f"process {self.process_id} wait timed out")

    async def output(
        self, *, signal: AbortSignal | None = None
    ) -> AsyncIterator[bytes]:
        """流式读取进程输出"""
        async for chunk in self.client.iter_output(self.process_id, signal=signal):
            yield chunk

    async def output_with_stream(
        self, *, signal: AbortSignal | None = None
    ) -> AsyncIterator[tuple[str, bytes]]:
        """流式读取进程输出（带流标签——stdout/stderr 分离消费用）"""
        async for item in self.client.iter_output_with_stream(
            self.process_id, signal=signal
        ):
            yield item


class ProcessManager:
    """进程管理器

    `control`：控制面恢复状态源（ExecutorClient 装配时注入；对位 Rust
    `client.inner.is_failed()` 检查）——read/write 的传输关闭重试臂据此
    判终态；缺省（独立使用）无重试能力，传输错误原样上抛。
    """

    def __init__(
        self,
        transport: Transport,
        *,
        control: ManagedTransport | None = None,
        environment_info: Callable[[], Awaitable[EnvironmentInfo]] | None = None,
    ):
        self._transport = transport
        self._control = control
        self._environment_info_provider = environment_info
        #: 活进程登记表（对位 Rust Inner.sessions 会话表——本客户端起的
        #: 活进程）：process_id → 裁决回调时限覆盖（秒，来自 start
        #: networkProxy 的 policyDecisionTimeoutMs；None = 回退全局时限）。
        #: start 成功登记；read/iter 见 exited 或 terminate 后移除；恢复
        #: 跨重连保留（会话随连接恢复，服务端进程表随会话存活）
        self._live_processes: dict[str, float | None] = {}

    @property
    def live_processes(self) -> dict[str, float | None]:
        """活进程登记表（网络裁决的会话表查找用——读 membership/时限覆盖）"""
        return self._live_processes

    async def _with_prepend_path_dirs(
        self, env: dict[str, str], signal: AbortSignal | None
    ) -> dict[str, str]:
        if self._environment_info_provider is None:
            return env
        info = await await_with_signal(self._environment_info_provider(), signal)
        return _merge_prepend_path_dirs(env, info)

    async def start(
        self,
        argv: list[str],
        cwd: str,
        env: dict[str, str] | None = None,
        tty: bool = False,
        process_id: str | None = None,
        pipe_stdin: bool = False,
        *,
        arg0: str | None = None,
        metadata: ExecMetadata | None = None,
        env_policy: ExecEnvPolicy | None = None,
        shell_snapshot: ShellSnapshotRequest | None = None,
        sandbox: FileSystemSandboxContext | None = None,
        enforce_managed_network: bool = False,
        managed_network: ManagedNetworkSandboxContext | None = None,
        network_proxy: RemoteNetworkProxyLaunchConfig | None = None,
        signal: AbortSignal | None = None,
    ) -> ProcessHandle:
        """启动进程（pipe_stdin=True 才可用 write 写 stdin，否则服务端 stdinClosed）

        沙箱与网络策略参数（wire：process/start 的 ExecParams 可选字段）：
        - sandbox：文件系统沙箱上下文（见 protocol.FileSystemSandboxContext，
          可用其 read_only/workspace_write 便捷构造）
        - enforce_managed_network/managed_network：托管网络强制与 loopback
          代理细节（fail-closed：无细节时服务端拒绝放行）
        - env_policy/shell_snapshot/arg0：环境策略、shell 快照、argv[0] 覆盖
        - metadata：可选归因元数据（threadId 仅接受 UUID；toolCallId 为调用标识，
          executor 遥测归因用，非授权依据——v1.7 起；旧客户端省略、旧 executor 忽略）
        - signal：取消词汇——start 等待（含恢复等待与回执等待）可被打断；
          signal 触发抛 AbortedError，后台线 RPC 不受影响（RPC 落定后按
          取消分支调度 terminate 清理——client 装配的门控路径语义）
        """
        if not argv:
            raise ProcessError("argv cannot be empty")
        if signal is not None:
            signal.throw_if_aborted()

        env = await self._with_prepend_path_dirs(env or {}, signal)
        params = ProcessStartParams(
            processId=process_id or f"proc-{uuid.uuid4().hex}",
            metadata=metadata,
            argv=argv,
            cwd=cwd,
            env=env or {},
            tty=tty,
            pipeStdin=pipe_stdin,
            arg0=arg0,
            envPolicy=env_policy,
            shellSnapshot=shell_snapshot,
            sandbox=sandbox,
            enforceManagedNetwork=enforce_managed_network,
            managedNetwork=managed_network,
            networkProxy=network_proxy,
        )
        result = await self._transport.send_request(
            PROCESS_START,
            params.model_dump(by_alias=True, exclude_none=True),
            **_signal_kwarg(signal),
        )
        response = ProcessStartResponse.model_validate(result)
        self._live_processes[response.process_id] = _policy_decision_timeout(
            network_proxy
        )
        return ProcessHandle(process_id=response.process_id, client=self)

    async def prewarm_shell_snapshot(
        self,
        request: ShellSnapshotRequest,
        cwd: str,
        *,
        env: dict[str, str] | None = None,
        env_policy: ExecEnvPolicy | None = None,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> None:
        """用现有 process/start 组合预热 shell 快照，不新增线上协议。

        通过无害的 `<shell> -lc :` 触发常驻 executor 的按需捕获。后续命令须使用
        相同的 request、cwd、envPolicy 和 sandbox，才能命中本次准备的缓存。
        """
        handle = await self.start(
            [request.shell.path, "-lc", ":"],
            cwd,
            env=env,
            env_policy=env_policy,
            shell_snapshot=request,
            sandbox=sandbox,
            signal=signal,
        )
        try:
            exit_code = await handle.wait(signal=signal)
        except BaseException:
            # 预热是内部操作；取消或读取失败时回收无害子进程，原始异常优先。
            try:
                await handle.terminate()
            except Exception:
                pass
            raise
        if exit_code != 0:
            raise ProcessError(
                f"shell snapshot prewarm exited with {exit_code}: {request.shell.path}"
            )

    async def _with_transport_retry(self, send: Callable[[], Awaitable[Any]]) -> Any:
        """传输关闭重试臂（对位 Rust Session::read/write 的
        is_transport_closed_error 臂循环）：传输类错误（连接/超时/服务端
        -32000 传输关闭——判别同 recovery is_transport_class_error）且控制面
        未到 failed/disconnected 终态时重试——断线瞬间在飞请求被旧传输判死，
        Wait 策略恢复成功后重发落到同一会话；其余错误原样上抛"""
        while True:
            try:
                return await send()
            except Exception as e:
                if not is_transport_class_error(e):
                    raise
                if self._control is None or self._control.state in (
                    "failed",
                    "disconnected",
                ):
                    raise

    async def _read_raw(
        self,
        process_id: str,
        *,
        after_seq: int | None,
        max_bytes: int | None = None,
        wait_ms: int,
        signal: AbortSignal | None = None,
    ) -> ProcessReadResponse:
        """单次 process/read（含传输关闭重试臂——重试带原 afterSeq，恢复
        成功后续拉不丢输出：服务端输出缓冲随会话存活，seq 由客户端跟踪）"""
        params = ProcessReadParams(
            processId=process_id,
            afterSeq=after_seq,
            maxBytes=max_bytes,
            waitMs=wait_ms,
        )

        async def send() -> ProcessReadResponse:
            result = await self._transport.send_request(
                PROCESS_READ,
                params.model_dump(by_alias=True),
                **_signal_kwarg(signal),
            )
            return ProcessReadResponse.model_validate(result)

        return await self._with_transport_retry(send)

    async def read(
        self,
        process_id: str,
        wait_ms: int = 0,
        max_bytes: int | None = None,
        after_seq: int | None = None,
        *,
        signal: AbortSignal | None = None,
    ) -> ProcessOutput:
        """读取进程输出（断线瞬间的传输关闭带原 afterSeq 重试，恢复成功不丢输出；
        `signal` 为取消词汇——响应等待可被打断，AbortedError 直通不重试）"""
        response = await self._read_raw(
            process_id,
            after_seq=after_seq,
            max_bytes=max_bytes,
            wait_ms=wait_ms,
            signal=signal,
        )
        if response.exited:
            # 终态即移出活进程登记表（对位 Rust finish_process_event
            # Ok(true) → remove_session_if）
            self._live_processes.pop(process_id, None)
        return ProcessOutput(
            chunks=[c.chunk for c in response.chunks],
            exited=response.exited,
            exit_code=response.exit_code,
            closed=response.closed,
            failure=response.failure,
            sandbox_denied=response.sandbox_denied,
            next_seq=response.next_seq,
        )

    async def iter_output(
        self,
        process_id: str,
        wait_ms: int = 1000,
        *,
        signal: AbortSignal | None = None,
    ) -> AsyncIterator[bytes]:
        """流式读取进程输出（afterSeq 逐块跟踪，exited 收尾）

        断线恢复语义：恢复期间底层调用等待重连（recovery.ManagedTransport
        的 Wait 策略）；断线瞬间在飞 read 被判死时带原 afterSeq 重试，
        resume 成功后续拉不丢输出（服务端输出缓冲随会话存活，afterSeq 由
        客户端跟踪）；恢复失败才向上抛 ConnectionError。

        `signal` 为取消词汇——逐轮 read 的响应等待（含恢复等待）都可被打断，
        AbortedError 直通。
        """
        after_seq = None
        while True:
            response = await self._read_raw(
                process_id, after_seq=after_seq, wait_ms=wait_ms, signal=signal
            )
            for chunk in response.chunks:
                yield chunk.chunk
                after_seq = chunk.seq
            if response.exited:
                self._live_processes.pop(process_id, None)
                break

    async def iter_output_with_stream(
        self,
        process_id: str,
        wait_ms: int = 1000,
        *,
        signal: AbortSignal | None = None,
    ) -> AsyncIterator[tuple[str, bytes]]:
        """流式读取进程输出（带流标签——stdout/stderr 分离消费用；
        断线重试与取消语义同 iter_output）"""
        after_seq = None
        while True:
            response = await self._read_raw(
                process_id, after_seq=after_seq, wait_ms=wait_ms, signal=signal
            )
            for chunk in response.chunks:
                yield chunk.stream, chunk.chunk
                after_seq = chunk.seq
            if response.exited:
                self._live_processes.pop(process_id, None)
                break

    async def write(
        self, process_id: str, data: bytes, *, signal: AbortSignal | None = None
    ) -> None:
        """写入进程 stdin（断线瞬间的传输关闭带同一 writeId 重试——单次
        逻辑写内 writeId 固定，服务端 writeId 去重保证重试不双写；
        对位 Rust Session::write 的 next_write_id + 重试循环）。
        `signal` 为取消词汇——AbortedError 直通不重试。"""
        params = ProcessWriteParams(
            processId=process_id,
            chunk=data,
            writeId=f"w-{uuid.uuid4().hex}",
        )

        async def send() -> ProcessWriteResponse:
            result = await self._transport.send_request(
                PROCESS_WRITE,
                params.model_dump(by_alias=True),
                **_signal_kwarg(signal),
            )
            return ProcessWriteResponse.model_validate(result)

        response = await self._with_transport_retry(send)
        if response.status != "accepted":
            raise ProcessError(
                f"write to process {process_id} failed: {response.status}"
            )

    async def terminate(
        self, process_id: str, *, signal: AbortSignal | None = None
    ) -> None:
        """终止进程

        语义说明（既有行为，有意保持）：terminate 是请求-确认式——服务端
        响应瞬间进程仍 running 即视为"终止未生效"抛 ProcessError。对长驻
        进程（cat / 交互 shell）终止异步生效，响应时大概率仍 running，调用
        方需容忍该错误（或先 signal 再轮询 read）；短进程与已退出进程不受
        影响。会话随连接断开时服务端兜底清理进程。`signal` 为取消词汇。
        """
        params = ProcessTerminateParams(processId=process_id)
        try:
            result = await self._transport.send_request(
                PROCESS_TERMINATE,
                params.model_dump(by_alias=True),
                **_signal_kwarg(signal),
            )
            response = ProcessTerminateResponse.model_validate(result)
            if response.running:
                raise ProcessError(f"failed to terminate process {process_id}")
        finally:
            # 终止已请求即移出活进程登记表（对位 Rust terminate 后
            # cancel_network_policy_decisions——后续裁决请求 fail-closed）
            self._live_processes.pop(process_id, None)

    async def signal(
        self,
        process_id: str,
        sig: Literal["interrupt"],
        *,
        signal: AbortSignal | None = None,
    ) -> None:
        """发送信号（`sig` 当前仅支持 `interrupt`；取消词汇占用本方法的
        `signal` 形参名，与全 SDK 取消面一致）"""
        params = ProcessSignalParams(processId=process_id, signal=sig)
        await self._transport.send_request(
            PROCESS_SIGNAL,
            params.model_dump(by_alias=True),
            **_signal_kwarg(signal),
        )
