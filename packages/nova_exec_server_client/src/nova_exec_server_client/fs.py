"""文件系统管理"""

from __future__ import annotations

import asyncio
import base64
import uuid
from collections import deque
from collections.abc import AsyncIterable, AsyncIterator, Awaitable, Callable, Iterable
from urllib.parse import quote

from nova_async import AbortedError, AbortSignal, TaskTracker
from nova_exec_protocol import (
    ENVIRONMENT_INFO,
    FS_CANONICALIZE,
    FS_CLOSE,
    FS_COPY,
    FS_CREATE_DIRECTORY,
    FS_GET_METADATA,
    FS_GET_METADATA_BATCH,
    FS_OPEN,
    FS_READ_BLOCK,
    FS_READ_DIRECTORY,
    FS_READ_FILE,
    FS_REMOVE,
    FS_WALK,
    FS_WRITE_BLOCK,
    FS_WRITE_FILE,
    DirEntry,
    EnvironmentInfo,
    FileMetadata,
    JsonRpcError,
    FileSystemSandboxContext,
    FsCanonicalizeParams,
    FsCanonicalizeResponse,
    FsCloseParams,
    FsCopyParams,
    FsCreateDirectoryParams,
    FsGetMetadataBatchParams,
    FsGetMetadataBatchResponse,
    FsGetMetadataParams,
    FsOpenMode,
    FsOpenParams,
    FsOpenResponse,
    FsReadBlockParams,
    FsReadBlockResponse,
    FsReadDirectoryParams,
    FsReadDirectoryResponse,
    FsReadFileParams,
    FsReadFileResponse,
    FsRemoveParams,
    FsWalkParams,
    FsWriteBlockParams,
    FsWriteBlockResponse,
    FsWriteFileParams,
    WalkEntry,
    WalkError,
    WalkOptions,
    WalkOutcome,
)

from .errors import JSON_RPC_METHOD_NOT_FOUND, FileSystemError, ProtocolError
from .notifications import NotificationRouter
from .transport import Transport, _signal_kwarg

#: walk 上限（对位 Rust exec-server-file-system 的 MAX_WALK_* 族与响应字节
#: 预算）——直连 fs/walk 时由服务端执法；-32601 回退原语合成路径本地执法
MAX_WALK_DEPTH = 64
MAX_WALK_DIRECTORIES = 10_000
MAX_WALK_ENTRIES = 50_000
MAX_WALK_RESPONSE_BYTES = 4 * 1024 * 1024
FILE_BLOCK_SIZE = 1024 * 1024
WALK_RESPONSE_ITEM_OVERHEAD_BYTES = 64


def _new_handle_id(prefix: str) -> str:
    """生成 fs 句柄 id：uuid4 随机（取代 id() 对象地址复用 + 时间戳模数的
    碰撞面），截断保持全长 <= 32 字节（服务端 MAX_FILE_HANDLE_ID_BYTES
    上限；120bit 随机量对会话内句柄足够）"""
    return f"{prefix}-{uuid.uuid4().hex[:30]}"


def _sandbox_wire(
    sandbox: FileSystemSandboxContext | None,
) -> FileSystemSandboxContext | None:
    """沙箱模型实例直达最终出货点，不在请求装配中预先 dump。"""
    return sandbox


def _walk_join(directory: str, file_name: str) -> str:
    """walk 回退的路径拼接（对位 Rust `PathUri::join` 的单组件形态）：fileName
    作为单个不透明段 percent-encode 后追加到目录 URI；含 NUL 拒（对位 join 的
    InvalidFileUriPath——walk 回退收编为 WalkError）"""
    if "\x00" in file_name:
        raise ValueError(f"invalid file name containing NUL: {file_name!r}")
    base = directory if directory.endswith("/") else directory + "/"
    return base + quote(file_name, safe="")


class FileSystemManager:
    """文件系统管理器

    `router`：统一通知分发器（notifications.NotificationRouter）——
    client 装配时注入（全局单例，传输层通知统一经它按 handle_id 路由）；
    独立使用时缺省自建并自挂到 transport.on_notification（旧行为兼容）。

    `environment_info`：环境元数据提供方（client 装配时注入
    ExecutorClient.environment_info，共享 initialize 捎带/惰性拉取的缓存）——
    fileWriteStreaming 能力门（对位 codex e7798c9944）经它查询；
    独立使用时缺省为 None，按需经 transport 惰性拉取一次并本地缓存。
    """

    def __init__(
        self,
        transport: Transport,
        router: NotificationRouter | None = None,
        environment_info: Callable[[], Awaitable[EnvironmentInfo]] | None = None,
    ):
        self._transport = transport
        if router is None:
            router = NotificationRouter()
            transport.on_notification(router.dispatch)
        self._router = router
        self._environment_info_provider = environment_info
        self._environment_info_cached: EnvironmentInfo | None = None
        #: 即发即忘的 fs/close 收摊任务台账（持引用防 GC 中途回收，完成
        #: 自摘；异常终结经台账日志强制浮出——best-effort 语义不变）
        self._pending_closes = TaskTracker(name="fs-close")

    def _stream_channel(self, method: str) -> str | None:
        """解析流式方法的落点通道名（池化传输打标签用；裸传输无此概念归 None）"""
        resolve = getattr(self._transport, "resolve_channel", None)
        return resolve(method) if resolve is not None else None

    def _spawn_close(self, handle_id: str, stream_method: str) -> None:
        """即发即忘的 fs/close 收摊（对位 Rust `runtime.spawn`——inline await
        会把消费者的 aclose()/取消路径挂在"连接活着但服务端不答 fs/close"的
        半死窗口上）。落点通道与流注册同一解析（自定义 method_routes 时 close
        不错落连接；裸传输无通道概念归 None）。任务登记 `_pending_closes`
        台账——管理器无收尾路径（台账不落闸），spawn 的 None 返回不可达。"""
        self._pending_closes.spawn(
            self._transport.send_request(
                FS_CLOSE,
                FsCloseParams(handleId=handle_id).model_dump(by_alias=True),
                channel=self._stream_channel(stream_method),
                # 收摊调用（对位 Rust call_for_cleanup 的保留槽语义）
                for_cleanup=True,
            ),
            name=f"fs/close:{handle_id}",
        )

    async def read_file(
        self,
        path: str,
        follow_symlinks: bool | None = None,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> bytes:
        """读取文件（小文件推荐）

        `follow_symlinks=False` 时逐组件拒绝穿越符号链接（no-follow 语义）；
        None 不下发该字段，服务端按默认 true（旧行为）处理。
        `sandbox`：按请求沙箱上下文（对位 Rust RemoteFileSystem 全方法透传）；
        None = 无上下文直开（现状语义）。
        `signal`：取消词汇——响应等待可被打断，AbortedError 直通。
        """
        params = FsReadFileParams(
            path=path, followSymlinks=follow_symlinks, sandbox=_sandbox_wire(sandbox)
        )
        result = await self._transport.send_request(
            FS_READ_FILE,
            params.model_dump(by_alias=True, exclude_none=True),
            **_signal_kwarg(signal),
        )
        response = FsReadFileResponse.model_validate(result)
        return response.data

    async def read_stream(
        self,
        path: str,
        block_size: int = 256 * 1024,
        offset: int = 0,
        length: int | None = None,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> AsyncIterator[bytes]:
        """流式读取文件：线上使用 codex 的 fs/open + fs/readBlock + fs/close。

        每次打开使用唯一 ID，客户端按 offset 逐块拉取；消费节奏即背压。
        中途放弃、读失败或取消时，以注册时同一通道 best-effort 补发 fs/close。
        """
        if not 1 <= block_size <= FILE_BLOCK_SIZE:
            raise ValueError(
                f"block_size 须在 1..{FILE_BLOCK_SIZE} 之间，收到 {block_size}"
            )
        if length == 0:
            return
        handle_id = await self.open(path, sandbox=sandbox, signal=signal)
        received = 0
        close_handled = False
        try:
            while length is None or received < length:
                request_len = (
                    block_size if length is None else min(block_size, length - received)
                )
                chunk, eof = await self.read_block(
                    handle_id,
                    offset + received,
                    request_len,
                    signal=signal,
                )
                if len(chunk) > request_len:
                    raise ProtocolError(
                        "fs/readBlock returned more bytes than requested"
                    )
                if chunk:
                    received += len(chunk)
                terminal = eof or (length is not None and received >= length)
                if terminal:
                    # 对位 Rust：正常 EOF 先等 close 落定再交付末块；close 失败不
                    # 吞掉已读数据，转入 Drop 同款的 best-effort 收摊。
                    try:
                        await self.close(
                            handle_id,
                            channel=self._stream_channel(FS_READ_BLOCK),
                            signal=signal,
                        )
                    except (AbortedError, asyncio.CancelledError):
                        raise
                    except Exception:
                        self._spawn_close(handle_id, FS_READ_BLOCK)
                    close_handled = True
                if chunk:
                    yield chunk
                if terminal:
                    break
                if not chunk:
                    raise ProtocolError(
                        "fs/readBlock returned an empty non-terminal block"
                    )
        finally:
            if not close_handled:
                # 中途放弃、读失败或取消即发即忘，不把取消路径挂在 close 上。
                self._spawn_close(handle_id, FS_READ_BLOCK)

    async def write_file(
        self,
        path: str,
        data: bytes,
        follow_symlinks: bool | None = None,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> None:
        """写入文件；`follow_symlinks` 语义同 `read_file`（None=服务端默认 true）。

        `sandbox`：按请求沙箱上下文，语义同 `read_file`。
        `signal`：取消词汇——响应等待可被打断，AbortedError 直通。
        """
        params = FsWriteFileParams(
            path=path,
            dataBase64=base64.b64encode(data).decode(),
            followSymlinks=follow_symlinks,
            sandbox=_sandbox_wire(sandbox),
        )
        await self._transport.send_request(
            FS_WRITE_FILE,
            params.model_dump(by_alias=True, exclude_none=True),
            **_signal_kwarg(signal),
        )

    async def write_stream(
        self,
        path: str,
        chunks: AsyncIterable[bytes] | Iterable[bytes],
        block_size: int = 256 * 1024,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> int:
        """流式写入文件：线上使用 codex 的 fs/open(replace) + fs/writeBlock。

        客户端逐块等待写盘确认，当前块失败立即中止；返回最终文件游标。
        中止、取消或字节源异常时，best-effort 补发 fs/close。
        """
        if isinstance(chunks, (bytes, bytearray, memoryview)):
            raise TypeError("chunks 需为字节迭代器；整块字节请用 write_file")
        if not 1 <= block_size <= FILE_BLOCK_SIZE:
            raise ValueError(
                f"block_size 须在 1..{FILE_BLOCK_SIZE} 之间，收到 {block_size}"
            )

        handle_id = await self.open(
            path,
            mode=FsOpenMode.REPLACE,
            sandbox=sandbox,
            signal=signal,
        )
        cursor = 0
        completed = False
        try:
            async for piece in _iterate_bytes(chunks):
                for piece_offset in range(0, len(piece), block_size):
                    chunk = piece[piece_offset : piece_offset + block_size]
                    try:
                        await self.write_block(
                            handle_id,
                            cursor,
                            chunk,
                            signal=signal,
                        )
                    except ProtocolError as err:
                        raise FileSystemError(
                            f"write stream `{handle_id}` failed: {err}"
                        ) from err
                    cursor += len(chunk)
            completed = True
        finally:
            if not completed:
                self._spawn_close(handle_id, FS_OPEN)
        try:
            await self.close(
                handle_id,
                channel=self._stream_channel(FS_OPEN),
                signal=signal,
            )
        except (AbortedError, asyncio.CancelledError):
            # close 在飞时被取消同样必须收摊；裸 CancelledError 不得绕过补关。
            self._spawn_close(handle_id, FS_OPEN)
            raise
        return cursor

    async def read_dir(
        self,
        path: str,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> list[DirEntry]:
        """列出目录；`sandbox`：按请求沙箱上下文，语义同 `read_file`；
        `signal`：取消词汇"""
        params = FsReadDirectoryParams(path=path, sandbox=_sandbox_wire(sandbox))
        result = await self._transport.send_request(
            FS_READ_DIRECTORY, params.model_dump(by_alias=True), **_signal_kwarg(signal)
        )
        response = FsReadDirectoryResponse.model_validate(result)
        return response.entries

    async def walk(
        self,
        path: str,
        options: WalkOptions | None = None,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> WalkOutcome:
        """目录遍历（界限经 WalkOptions——深度/目录数/条目数上限）；`sandbox`
        语义同 `read_file`；`signal`：取消词汇（含回退路径逐原语透传）。

        旧服务端无 fs/walk 端点（-32601 MethodNotFound）时回退
        getMetadata/canonicalize/readDirectory 原语合成遍历（对位 Rust
        `RemoteFileSystem::walk` 的 `walk_via_directory_reads` 回退）。
        """
        params = FsWalkParams(
            path=path, options=options or WalkOptions(), sandbox=_sandbox_wire(sandbox)
        )
        try:
            result = await self._transport.send_request(
                FS_WALK, params.model_dump(by_alias=True), **_signal_kwarg(signal)
            )
        except ProtocolError as err:
            if err.code != JSON_RPC_METHOD_NOT_FOUND:
                raise
            return await self._walk_via_directory_reads(
                path, params.options, sandbox, signal=signal
            )
        return WalkOutcome.model_validate(result)

    async def _walk_via_directory_reads(
        self,
        root: str,
        options: WalkOptions,
        sandbox: FileSystemSandboxContext | None,
        *,
        signal: AbortSignal | None = None,
    ) -> WalkOutcome:
        """fs/walk 的原语合成回退（对位 Rust exec-server-file-system 的
        `walk_via_directory_reads` 默认实现）：BFS 按 fileName 排序逐目录展开，
        深度/目录数/条目数/响应字节四帽截断（truncated=True），单目录失败
        收编进 WalkOutcome.errors 而非整请求失败。"""
        if options.max_directories == 0 or options.max_entries == 0:
            raise FileSystemError("filesystem walk limits must be greater than zero")
        if (
            options.max_depth > MAX_WALK_DEPTH
            or options.max_directories > MAX_WALK_DIRECTORIES
            or options.max_entries > MAX_WALK_ENTRIES
        ):
            raise FileSystemError(
                f"filesystem walk limits exceed maximums: depth={MAX_WALK_DEPTH}, "
                f"directories={MAX_WALK_DIRECTORIES}, entries={MAX_WALK_ENTRIES}"
            )

        root_metadata = await self.metadata(root, sandbox=sandbox, signal=signal)
        if not root_metadata.is_directory or (
            root_metadata.is_symlink and not options.follow_directory_symlinks
        ):
            return WalkOutcome()

        root_identity = (
            await self.canonicalize(root, sandbox=sandbox, signal=signal)
            if options.follow_directory_symlinks
            else root
        )
        outcome = WalkOutcome()
        response_bytes = 0

        def reserve(content_bytes: int) -> bool:
            """响应字节预算（对位 reserve_walk_response_bytes）：超帽截断不报错"""
            nonlocal response_bytes
            item_bytes = content_bytes + WALK_RESPONSE_ITEM_OVERHEAD_BYTES
            if response_bytes + item_bytes > MAX_WALK_RESPONSE_BYTES:
                outcome.truncated = True
                return False
            response_bytes += item_bytes
            return True

        def push_error(err_path: str, message: str) -> bool:
            """单点失败收编为 WalkError（对位 push_walk_error）；预算尽即截断"""
            if not reserve(len(err_path) + len(message)):
                return False
            outcome.errors.append(WalkError(path=err_path, message=message))
            return True

        queue: deque[tuple[str, int]] = deque([(root, 0)])
        visited = {root_identity}
        directory_count = 1
        entry_count = 0
        while queue:
            directory, depth = queue.popleft()
            try:
                entries = await self.read_dir(directory, sandbox=sandbox, signal=signal)
            except AbortedError:
                # 取消词汇直通（对位 data-modeling.md §七领域层纪律）——不得
                # 收编成 WalkError 把用户取消误报成单目录失败
                raise
            except Exception as err:
                if not push_error(directory, str(err)):
                    return outcome
                continue
            entries = sorted(entries, key=lambda entry: entry.file_name)

            for entry in entries:
                if entry_count == options.max_entries:
                    outcome.truncated = True
                    return outcome
                entry_count += 1

                try:
                    entry_path = _walk_join(directory, entry.file_name)
                except ValueError as err:
                    if not push_error(directory, str(err)):
                        return outcome
                    continue
                try:
                    metadata = await self.metadata(
                        entry_path, sandbox=sandbox, signal=signal
                    )
                except AbortedError:
                    raise  # 取消词汇直通（同上——不收编成 WalkError）
                except Exception as err:
                    if not push_error(entry_path, str(err)):
                        return outcome
                    continue
                if metadata.is_symlink and (
                    not options.follow_directory_symlinks or not metadata.is_directory
                ):
                    continue

                if metadata.is_directory:
                    kind = "directory"
                elif metadata.is_file:
                    kind = "file"
                else:
                    continue
                if not reserve(len(entry_path)):
                    return outcome
                outcome.entries.append(WalkEntry(path=entry_path, kind=kind))

                if kind == "directory" and depth < options.max_depth:
                    if options.prune_hidden_directories and entry.file_name.startswith(
                        "."
                    ):
                        continue
                    if options.follow_directory_symlinks:
                        try:
                            directory_identity = await self.canonicalize(
                                entry_path, sandbox=sandbox, signal=signal
                            )
                        except AbortedError:
                            raise  # 取消词汇直通（同上——不收编成 WalkError）
                        except Exception as err:
                            if not push_error(entry_path, str(err)):
                                return outcome
                            continue
                    else:
                        directory_identity = entry_path
                    if directory_identity in visited:
                        continue
                    visited.add(directory_identity)
                    if directory_count == options.max_directories:
                        outcome.truncated = True
                    else:
                        directory_count += 1
                        queue.append((entry_path, depth + 1))

        return outcome

    async def create_dir(
        self,
        path: str,
        recursive: bool = True,
        follow_symlinks: bool | None = None,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> None:
        """创建目录；`follow_symlinks` 语义同 `read_file`（None=服务端默认 true）。

        `sandbox`：按请求沙箱上下文，语义同 `read_file`。
        `signal`：取消词汇——响应等待可被打断，AbortedError 直通。
        """
        params = FsCreateDirectoryParams(
            path=path,
            recursive=recursive,
            followSymlinks=follow_symlinks,
            sandbox=_sandbox_wire(sandbox),
        )
        await self._transport.send_request(
            FS_CREATE_DIRECTORY,
            params.model_dump(by_alias=True, exclude_none=True),
            **_signal_kwarg(signal),
        )

    async def remove(
        self,
        path: str,
        recursive: bool = True,
        force: bool = False,
        follow_symlinks: bool | None = None,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> None:
        """删除文件或目录；`follow_symlinks` 语义同 `read_file`（None=服务端默认 true）。

        注意：no-follow（False）不支持递归删除（服务端报 Unsupported）。
        `sandbox`：按请求沙箱上下文，语义同 `read_file`。
        `signal`：取消词汇——响应等待可被打断，AbortedError 直通。
        """
        params = FsRemoveParams(
            path=path,
            recursive=recursive,
            force=force,
            followSymlinks=follow_symlinks,
            sandbox=_sandbox_wire(sandbox),
        )
        await self._transport.send_request(
            FS_REMOVE,
            params.model_dump(by_alias=True, exclude_none=True),
            **_signal_kwarg(signal),
        )

    async def copy(
        self,
        src: str,
        dst: str,
        recursive: bool = False,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> None:
        """复制文件或目录；`sandbox`：按请求沙箱上下文，语义同 `read_file`；
        `signal`：取消词汇"""
        params = FsCopyParams(
            sourcePath=src,
            destinationPath=dst,
            recursive=recursive,
            sandbox=_sandbox_wire(sandbox),
        )
        await self._transport.send_request(
            FS_COPY, params.model_dump(by_alias=True), **_signal_kwarg(signal)
        )

    async def metadata(
        self,
        path: str,
        follow_symlinks: bool | None = None,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> FileMetadata:
        """获取文件元数据；`follow_symlinks` 语义同 `read_file`（None=服务端默认 true）。

        `sandbox`：按请求沙箱上下文，语义同 `read_file`。
        `signal`：取消词汇——响应等待可被打断，AbortedError 直通。
        """
        params = FsGetMetadataParams(
            path=path, followSymlinks=follow_symlinks, sandbox=_sandbox_wire(sandbox)
        )
        result = await self._transport.send_request(
            FS_GET_METADATA,
            params.model_dump(by_alias=True, exclude_none=True),
            **_signal_kwarg(signal),
        )
        return FileMetadata.model_validate(result)

    async def metadata_batch(
        self,
        paths: list[str],
        follow_symlinks: bool | None = None,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> list[FileMetadata | JsonRpcError]:
        """批量读取元数据，按请求顺序保留每个路径的独立成功或错误结果。"""
        params = FsGetMetadataBatchParams(
            paths=paths, followSymlinks=follow_symlinks, sandbox=_sandbox_wire(sandbox)
        )
        result = await self._transport.send_request(
            FS_GET_METADATA_BATCH,
            params.model_dump(by_alias=True, exclude_none=True),
            **_signal_kwarg(signal),
        )
        response = FsGetMetadataBatchResponse.model_validate(result)
        return response.results

    async def canonicalize(
        self,
        path: str,
        *,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> str:
        """规范化路径；`sandbox`：按请求沙箱上下文，语义同 `read_file`；
        `signal`：取消词汇"""
        params = FsCanonicalizeParams(path=path, sandbox=_sandbox_wire(sandbox))
        result = await self._transport.send_request(
            FS_CANONICALIZE, params.model_dump(by_alias=True), **_signal_kwarg(signal)
        )
        response = FsCanonicalizeResponse.model_validate(result)
        return response.path

    # 随机访问句柄 API（fs/open|readBlock|writeBlock|close）
    async def open(
        self,
        path: str,
        handle_id: str | None = None,
        *,
        mode: FsOpenMode = FsOpenMode.READ,
        sandbox: FileSystemSandboxContext | None = None,
        signal: AbortSignal | None = None,
    ) -> str:
        """打开文件句柄用于分块读/写

        `mode=FsOpenMode.REPLACE`：写打开（文件缺失则创建、存在则截断），
        随后用 `write_block` 按显式 offset 定位写。旧 executor 会把 replace
        静默降级为只读句柄——能力门（对位 codex e7798c9944）在
        fileWriteStreaming=false 时本地报错，不发线上请求。
        `signal`：取消词汇——能力门探查与开门请求都可被打断。
        """
        if (
            mode is FsOpenMode.REPLACE
            and not await self._file_write_streaming_supported(signal=signal)
        ):
            raise ProtocolError("exec-server does not support writable file streams")
        handle_id = handle_id or _new_handle_id("b")
        params = FsOpenParams(handleId=handle_id, path=path, mode=mode, sandbox=sandbox)
        result = await self._transport.send_request(
            FS_OPEN, params.model_dump(by_alias=True), **_signal_kwarg(signal)
        )
        response = FsOpenResponse.model_validate(result)
        return response.handle_id

    async def read_block(
        self,
        handle_id: str,
        offset: int,
        length: int,
        *,
        signal: AbortSignal | None = None,
    ) -> tuple[bytes, bool]:
        """分块读取；`signal`：取消词汇"""
        params = FsReadBlockParams(handleId=handle_id, offset=offset, len=length)
        result = await self._transport.send_request(
            FS_READ_BLOCK, params.model_dump(by_alias=True), **_signal_kwarg(signal)
        )
        response = FsReadBlockResponse.model_validate(result)
        return response.chunk, response.eof

    async def write_block(
        self,
        handle_id: str,
        offset: int,
        chunk: bytes,
        *,
        signal: AbortSignal | None = None,
    ) -> None:
        """定位写块（对位 RS `fs_write_block`）：非空块、解码后 ≤1MiB，显式 offset。

        成功返回即确认全部字节落盘；能力门同上（fileWriteStreaming=false 时
        本地报错，不发线上请求）。`signal`：取消词汇——能力门探查与写块
        请求都可被打断。
        """
        if not await self._file_write_streaming_supported(signal=signal):
            raise ProtocolError("exec-server does not support writable file streams")
        params = FsWriteBlockParams(handleId=handle_id, offset=offset, chunk=chunk)
        result = await self._transport.send_request(
            FS_WRITE_BLOCK, params.model_dump(by_alias=True), **_signal_kwarg(signal)
        )
        FsWriteBlockResponse.model_validate(result)

    async def close(
        self,
        handle_id: str,
        *,
        channel: str | None = None,
        signal: AbortSignal | None = None,
    ) -> None:
        """关闭随机访问句柄（读/写通用）

        `channel`：池化传输下显式指定落点通道。句柄状态随连接存活，close 必须
        与 open 落同一连接。流式读写由客户端经 open/readBlock/writeBlock 驱动，
        收摊按块方法解析同一通道。None（默认）走方法路由表兜底；裸传输/单连接
        无通道概念。`signal`：取消词汇。
        """
        params = FsCloseParams(handleId=handle_id)
        await self._transport.send_request(
            FS_CLOSE,
            params.model_dump(by_alias=True),
            channel=channel,
            # 对位 Rust fs_close 恒走 call_for_cleanup（收摊保留槽语义）
            for_cleanup=True,
            **_signal_kwarg(signal),
        )

    async def _file_write_streaming_supported(
        self, *, signal: AbortSignal | None = None
    ) -> bool:
        """fileWriteStreaming 能力位（对位 codex e7798c9944 的客户端门）：
        优先走注入的环境元数据缓存；独立使用时惰性拉取一次并本地缓存。
        capabilities 缺失（旧服务端）按 false 处理。"""
        if self._environment_info_provider is not None:
            # 取消词汇仅在声明时透传给提供方（client 装配注入的
            # ExecutorClient.environment_info 已支持 signal 形参；第三方
            # Callable 保持旧签名兼容——对位 for_cleanup 的声明时透传纪律）
            if signal is None:
                info = await self._environment_info_provider()
            else:
                info = await self._environment_info_provider(signal=signal)
        else:
            if self._environment_info_cached is None:
                result = await self._transport.send_request(
                    ENVIRONMENT_INFO, **_signal_kwarg(signal)
                )
                self._environment_info_cached = EnvironmentInfo.model_validate(result)
            info = self._environment_info_cached
        capabilities = info.capabilities
        return capabilities is not None and capabilities.file_write_streaming


async def _iterate_bytes(
    chunks: AsyncIterable[bytes] | Iterable[bytes],
) -> AsyncIterator[bytes]:
    """统一同步/异步字节源为异步迭代（bytearray/memoryview 归一为 bytes）"""
    if hasattr(chunks, "__aiter__"):
        async for piece in chunks:
            yield bytes(piece)
    else:
        for piece in chunks:
            yield bytes(piece)
