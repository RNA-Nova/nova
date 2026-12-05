"""Windows 真机 Relay 验收；默认跳过，配置 NOVA_WINDOWS_LIVE_* 后运行。"""

from __future__ import annotations

import asyncio
import hashlib
import json
import os
import random
import unittest
import uuid
from pathlib import Path
from urllib.parse import quote

from nova_exec_protocol import (
    ExecEnvPolicy,
    FileSystemSandboxContext,
    WindowsSandboxLevel,
)
from nova_exec_server_client import (
    ExecutorClient,
    FileSystemError,
    ProcessError,
    ProtocolError,
    TransportError,
)

_REQUIRED = (
    "NOVA_WINDOWS_LIVE_TOKEN_PATH",
    "NOVA_WINDOWS_LIVE_RELAY_CLIENT",
)


def file_uri(path: str) -> str:
    normalized = path.replace("\\", "/")
    if not normalized.startswith("/") and not normalized[1:].startswith(":"):
        raise ValueError(f"Windows 路径须为绝对路径: {path}")
    if normalized[1:].startswith(":"):
        normalized = "/" + normalized
    return "file://" + quote(normalized, safe="/:@-._~!$&'()*+,;=")


@unittest.skipUnless(
    all(os.environ.get(name) for name in _REQUIRED),
    "未配置 NOVA_WINDOWS_LIVE_* Windows 真机环境",
)
class TestWindowsRelayLive(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.token = json.loads(
            Path(os.environ["NOVA_WINDOWS_LIVE_TOKEN_PATH"]).read_text()
        )["harness_token"]
        self.relay_client = os.environ["NOVA_WINDOWS_LIVE_RELAY_CLIENT"]
        self.environment_id = os.environ.get(
            "NOVA_WINDOWS_LIVE_ENVIRONMENT_ID", "windows-dev"
        )
        self.root = os.environ.get(
            "NOVA_WINDOWS_LIVE_ROOT", r"C:\Windows\Temp\nova-relay-live"
        )
        self.root = f"{self.root}-{uuid.uuid4().hex}"
        self.root_uri = file_uri(self.root)
        self.client = self.make_client(self.environment_id, self.token)
        await self.client.connect()
        await self.client.fs.create_dir(self.root_uri)

    async def asyncTearDown(self):
        try:
            await asyncio.wait_for(
                self.client.fs.remove(self.root_uri, recursive=True, force=True),
                timeout=15,
            )
        except Exception:
            pass
        await asyncio.wait_for(self.client.disconnect(), timeout=15)

    def make_client(self, environment_id: str, token: str) -> ExecutorClient:
        return ExecutorClient.from_relay(
            registry_url=os.environ.get(
                "NOVA_WINDOWS_LIVE_REGISTRY_URL", "https://180.184.33.245"
            ),
            environment_id=environment_id,
            token=token,
            relay_client=self.relay_client,
            connections=2,
            stderr_handler=lambda line: print(
                f"windows-bridge: {line.replace(token, '<redacted>')}", flush=True
            ),
        )

    def new_path(self, label: str) -> tuple[str, str]:
        native = f"{self.root}\\{label}-{uuid.uuid4().hex}.bin"
        return native, file_uri(native)

    async def run_process(self, argv, *, tty=False, pipe_stdin=False, timeout=60):
        handle = await self.client.process.start(
            argv=argv,
            cwd=self.root_uri,
            env_policy=ExecEnvPolicy(inherit="all"),
            tty=tty,
            pipe_stdin=pipe_stdin,
        )
        chunks = []
        while True:
            response = await asyncio.wait_for(
                handle.read(wait_ms=1000), timeout=timeout
            )
            chunks.extend(response.chunks)
            if response.exited:
                self.assertEqual(response.exit_code, 0, (response, b"".join(chunks)))
                return b"".join(chunks), handle

    async def read_all(self, path, *, block_size=32 * 1024, sandbox=None):
        chunks = bytearray()
        async for chunk in self.client.fs.read_stream(
            path, block_size=block_size, sandbox=sandbox
        ):
            chunks.extend(chunk)
        return bytes(chunks)

    async def control_probe(self):
        output, _ = await self.run_process(
            ["cmd.exe", "/c", "echo windows-live-control-ok & ver"], timeout=30
        )
        self.assertIn(b"windows-live-control-ok", output)
        self.assertIn(b"Microsoft Windows", output)

    async def test_process_output_environment_and_termination(self):
        output, _ = await self.run_process(
            ["cmd.exe", "/c", "echo windows-process-ok & ver"]
        )
        self.assertIn(b"windows-process-ok", output)
        self.assertIn(b"Microsoft Windows", output)

        output, _ = await self.run_process(
            [
                "cmd.exe",
                "/c",
                "for /L %i in (1,1,200) do @echo windows-output-item-%i",
            ]
        )
        lines = [line for line in output.decode().splitlines() if line]
        expected = [f"windows-output-item-{index}" for index in range(1, 201)]
        self.assertEqual(lines, expected, "Windows 进程输出不得重复或丢失")

        handle = await self.client.process.start(
            argv=["cmd.exe", "/c", "ping -n 60 127.0.0.1"],
            cwd=self.root_uri,
            env_policy=ExecEnvPolicy(inherit="all"),
        )
        await handle.read(wait_ms=1000)
        try:
            await handle.terminate()
        except ProcessError:
            # Windows 的 terminate 回执可能早于实际退出；继续轮询终态。
            pass
        deadline = asyncio.get_running_loop().time() + 20
        while True:
            response = await handle.read(wait_ms=1000)
            if response.exited:
                self.assertIsNotNone(response.exit_code)
                break
            self.assertLess(asyncio.get_running_loop().time(), deadline)
            await asyncio.sleep(0.05)

    async def test_pty_interactive_input_and_exit(self):
        handle = await self.client.process.start(
            argv=["cmd.exe"],
            cwd=self.root_uri,
            env_policy=ExecEnvPolicy(inherit="all"),
            tty=True,
        )
        await handle.write(b"echo windows-pty-interactive-ok\r\n")
        await handle.write(b"exit\r\n")
        chunks = []
        deadline = asyncio.get_running_loop().time() + 30
        while True:
            response = await handle.read(wait_ms=1000)
            chunks.extend(response.chunks)
            if response.exited:
                self.assertEqual(response.exit_code, 0, response)
                break
            self.assertLess(asyncio.get_running_loop().time(), deadline)
        self.assertIn(b"windows-pty-interactive-ok", b"".join(chunks))

    async def test_unicode_paths_streams_ranges_and_copy(self):
        native, path = self.new_path("中文 空格 large")
        payload = random.Random(8101).randbytes(4 * 1024 * 1024 + 17)
        total = await self.client.fs.write_stream(path, [payload], block_size=64 * 1024)
        self.assertEqual(total, len(payload))
        self.assertEqual(await self.read_all(path, block_size=48 * 1024), payload)

        ranged = bytearray()
        async for chunk in self.client.fs.read_stream(
            path, block_size=4096, offset=12345, length=65537
        ):
            ranged.extend(chunk)
        self.assertEqual(bytes(ranged), payload[12345 : 12345 + 65537])

        _, copied = self.new_path("复制 文件")
        await self.client.fs.copy(path, copied)
        self.assertEqual(await self.read_all(copied), payload)

    async def test_empty_and_missing_files(self):
        _, empty = self.new_path("empty")
        self.assertEqual(await self.client.fs.write_stream(empty, []), 0)
        self.assertEqual(await self.read_all(empty), b"")

        _, missing = self.new_path("missing")
        with self.assertRaises((ProtocolError, FileSystemError)):
            async for _ in self.client.fs.read_stream(missing):
                pass

    async def test_write_cancellation_and_early_read_cleanup(self):
        _, path = self.new_path("cancel-write")
        prefix = random.Random(8201).randbytes(64 * 1024)
        replacement = random.Random(8202).randbytes(64 * 1024 + 1)
        started = asyncio.Event()
        gate = asyncio.Event()

        async def stalled_source():
            yield prefix
            started.set()
            await gate.wait()
            yield b"unreachable"

        writer = asyncio.create_task(
            self.client.fs.write_stream(path, stalled_source(), block_size=16 * 1024)
        )
        await asyncio.wait_for(started.wait(), timeout=10)
        writer.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await writer
        deadline = asyncio.get_running_loop().time() + 10
        while (await self.client.fs.metadata(path)).size != len(prefix):
            self.assertLess(asyncio.get_running_loop().time(), deadline)
            await asyncio.sleep(0.05)
        total = await self.client.fs.write_stream(
            path, [replacement], block_size=16 * 1024
        )
        self.assertEqual(total, len(replacement))
        self.assertEqual(await self.read_all(path), replacement)

        for _ in range(40):
            stream = self.client.fs.read_stream(path, block_size=16 * 1024)
            self.assertTrue(await stream.__anext__())
            await stream.aclose()
            await asyncio.sleep(0.01)
        await self.control_probe()

    async def test_sandbox_workspace_outside_and_symlink_escape(self):
        sandbox = FileSystemSandboxContext.workspace_write(self.root).model_copy(
            update={"windows_sandbox_level": WindowsSandboxLevel.RESTRICTED_TOKEN}
        )
        _, inside = self.new_path("sandbox-inside")
        payload = random.Random(8301).randbytes(256 * 1024 + 1)
        total = await self.client.fs.write_stream(
            inside, [payload], block_size=16 * 1024, sandbox=sandbox
        )
        self.assertEqual(total, len(payload))
        self.assertEqual(await self.read_all(inside, sandbox=sandbox), payload)

        outside_native = (
            f"C:\\Windows\\Temp\\nova-sandbox-outside-{uuid.uuid4().hex}.bin"
        )
        outside = file_uri(outside_native)
        try:
            with self.assertRaises((ProtocolError, FileSystemError)):
                await self.client.fs.write_stream(
                    outside, [b"denied"], block_size=2, sandbox=sandbox
                )
            await self.client.fs.write_file(outside, b"original")
            link_native, link = self.new_path("sandbox-link")
            await self.run_process(
                ["cmd.exe", "/c", f"mklink {link_native} {outside_native}"]
            )
            with self.assertRaises((ProtocolError, FileSystemError)):
                await self.client.fs.write_stream(
                    link, [b"escape"], block_size=2, sandbox=sandbox
                )
            self.assertEqual(await self.client.fs.read_file(outside), b"original")
        finally:
            try:
                await self.client.fs.remove(outside, force=True)
            except Exception:
                pass

    async def test_multiple_clients_and_concurrent_stream_isolation(self):
        other = self.make_client(self.environment_id, self.token)
        await other.connect()
        _, own_path = self.new_path("own-client")
        _, other_path = self.new_path("other-client")
        own = random.Random(8401).randbytes(2 * 1024 * 1024 + 1)
        other_payload = random.Random(8402).randbytes(2 * 1024 * 1024 + 2)
        try:
            totals, _ = await asyncio.gather(
                asyncio.gather(
                    self.client.fs.write_stream(own_path, [own], block_size=64 * 1024),
                    other.fs.write_stream(
                        other_path, [other_payload], block_size=64 * 1024
                    ),
                ),
                self.control_probe(),
            )
            self.assertEqual(totals, [len(own), len(other_payload)])
            other_read = bytearray()
            async for chunk in other.fs.read_stream(other_path, block_size=64 * 1024):
                other_read.extend(chunk)
            self.assertEqual(bytes(other_read), other_payload)
            self.assertEqual(await self.read_all(own_path), own)
        finally:
            await asyncio.wait_for(other.disconnect(), timeout=15)

    @unittest.skipUnless(
        os.environ.get("NOVA_WINDOWS_LIVE_LONG") == "1",
        "Windows 长流需 NOVA_WINDOWS_LIVE_LONG=1",
    )
    async def test_long_lived_write_stream_keepalive(self):
        _, path = self.new_path("keepalive")
        block = random.Random(8501).randbytes(64 * 1024)

        async def source():
            for _ in range(12):
                yield block
                await asyncio.sleep(10)

        writer = asyncio.create_task(
            self.client.fs.write_stream(path, source(), block_size=64 * 1024)
        )
        while not writer.done():
            await self.control_probe()
            if not writer.done():
                await asyncio.sleep(10)
        self.assertEqual(await writer, 12 * len(block))
        self.assertEqual(await self.read_all(path), block * 12)

    async def test_relay_restart_process_session_recovery(self):
        self.require_fault()
        handle = await self.client.process.start(
            argv=[
                "powershell.exe",
                "-NoProfile",
                "-Command",
                '0..19 | ForEach-Object { Write-Output "windows-restart-process-$_"; Start-Sleep -Seconds 1 }',
            ],
            cwd=self.root_uri,
            env_policy=ExecEnvPolicy(inherit="all"),
        )
        chunks = []
        first = await handle.read(wait_ms=1000)
        chunks.extend(first.chunks)
        self.assertFalse(first.exited)
        await self.inject_fault()
        while True:
            response = await asyncio.wait_for(handle.read(wait_ms=1000), timeout=45)
            chunks.extend(response.chunks)
            if response.exited:
                self.assertEqual(response.exit_code, 0, response)
                break
        self.assertIn(b"windows-restart-process-19", b"".join(chunks))
        await self.control_probe()

    async def test_relay_restart_read_stream_fails_loudly_then_reopens(self):
        self.require_fault()
        _, path = self.new_path("restart-read")
        payload = random.Random(8602).randbytes(32 * 1024 * 1024 + 17)
        await self.client.fs.write_stream(path, [payload], block_size=64 * 1024)
        stream = self.client.fs.read_stream(path, block_size=64 * 1024)
        self.assertTrue(await stream.__anext__())
        fault = asyncio.create_task(self.inject_fault())
        try:
            with self.assertRaises(FileSystemError) as raised:
                while True:
                    await asyncio.wait_for(stream.__anext__(), timeout=45)
            self.assertRegex(
                str(raised.exception), "disconnected|failed to resume|transport closed"
            )
        finally:
            await fault
        await stream.aclose()
        await self.connect_fresh_client()
        reopened = await asyncio.wait_for(self.read_all(path), timeout=120)
        self.assertEqual(reopened, payload)

    async def connect_fresh_client(self, timeout=90):
        """旧会话超过恢复窗后，用全新会话重开；读流本身不做伪续流。"""
        deadline = asyncio.get_running_loop().time() + timeout
        while True:
            candidate = self.make_client(self.environment_id, self.token)
            try:
                await asyncio.wait_for(candidate.connect(), timeout=15)
            except (TransportError, ProtocolError, asyncio.TimeoutError):
                try:
                    await asyncio.wait_for(candidate.disconnect(), timeout=5)
                except Exception:
                    pass
                if asyncio.get_running_loop().time() >= deadline:
                    raise
                await asyncio.sleep(0.5)
            else:
                old = self.client
                self.client = candidate
                await asyncio.wait_for(old.disconnect(), timeout=15)
                return

    def require_fault(self):
        if not os.environ.get("NOVA_WINDOWS_LIVE_FAULT_COMMAND"):
            self.skipTest("未配置 NOVA_WINDOWS_LIVE_FAULT_COMMAND")

    async def inject_fault(self):
        self.require_fault()
        process = await asyncio.create_subprocess_shell(
            os.environ["NOVA_WINDOWS_LIVE_FAULT_COMMAND"]
        )
        await asyncio.wait_for(process.wait(), timeout=45)
        self.assertEqual(process.returncode, 0)


if __name__ == "__main__":
    unittest.main()
