"""Exec 节点安装包布局、校验与归档。"""

from __future__ import annotations

import gzip
import hashlib
import json
import platform
import shutil
import stat
import tarfile
import zipfile
from dataclasses import dataclass
from pathlib import Path

LAYOUT_VERSION = 1
METADATA_FILENAME = "nova-package.json"
RESOURCES_DIRNAME = "nova-resources"
PATH_DIRNAME = "nova-path"
CHECKSUMS_FILENAME = "SHA256SUMS"
WINDOWS_INSTALL_FILENAMES = (
    "nova-exec-install.ps1",
    "nova-exec-uninstall.ps1",
    "start-nova-exec-agent.ps1",
    "start-nova-exec-agent.vbs",
)


@dataclass(frozen=True)
class TargetSpec:
    target: str
    is_windows: bool
    is_linux: bool
    dotslash_platform: str

    @property
    def exe_suffix(self) -> str:
        return ".exe" if self.is_windows else ""

    def binary_name(self, stem: str) -> str:
        return f"{stem}{self.exe_suffix}"


@dataclass(frozen=True)
class PackageInputs:
    entrypoint_bin: Path
    rg_bin: Path
    fd_bin: Path
    bwrap_bin: Path | None = None
    command_runner_bin: Path | None = None
    windows_sandbox_setup_bin: Path | None = None


TARGET_SPECS = {
    "aarch64-apple-darwin": TargetSpec(
        "aarch64-apple-darwin", False, False, "macos-aarch64"
    ),
    "x86_64-apple-darwin": TargetSpec(
        "x86_64-apple-darwin", False, False, "macos-x86_64"
    ),
    "aarch64-unknown-linux-gnu": TargetSpec(
        "aarch64-unknown-linux-gnu", False, True, "linux-aarch64"
    ),
    "x86_64-unknown-linux-gnu": TargetSpec(
        "x86_64-unknown-linux-gnu", False, True, "linux-x86_64"
    ),
    "x86_64-unknown-linux-musl": TargetSpec(
        "x86_64-unknown-linux-musl", False, True, "linux-x86_64"
    ),
    "aarch64-pc-windows-msvc": TargetSpec(
        "aarch64-pc-windows-msvc", True, False, "windows-aarch64"
    ),
    "x86_64-pc-windows-msvc": TargetSpec(
        "x86_64-pc-windows-msvc", True, False, "windows-x86_64"
    ),
}

_HOST_TARGETS = {
    ("darwin", "aarch64"): "aarch64-apple-darwin",
    ("darwin", "x86_64"): "x86_64-apple-darwin",
    ("linux", "aarch64"): "aarch64-unknown-linux-gnu",
    ("linux", "x86_64"): "x86_64-unknown-linux-musl",
    ("windows", "aarch64"): "aarch64-pc-windows-msvc",
    ("windows", "x86_64"): "x86_64-pc-windows-msvc",
}


def normalize_machine(machine: str) -> str:
    machine = machine.lower()
    if machine in ("amd64", "x86_64"):
        return "x86_64"
    if machine in ("arm64", "aarch64"):
        return "aarch64"
    return machine


def default_target() -> str:
    key = (platform.system().lower(), normalize_machine(platform.machine()))
    try:
        return _HOST_TARGETS[key]
    except KeyError:
        supported = ", ".join(sorted(TARGET_SPECS))
        raise RuntimeError(
            f"unsupported host {key[0]}/{key[1]}; pass --target explicitly: {supported}"
        ) from None


def target_spec(target: str) -> TargetSpec:
    try:
        return TARGET_SPECS[target]
    except KeyError:
        supported = ", ".join(sorted(TARGET_SPECS))
        raise RuntimeError(
            f"unsupported target {target!r}; expected one of: {supported}"
        ) from None


def packaged_executable_files(target: TargetSpec) -> list[Path]:
    """返回需要执行权限、且在发布时纳入平台签名的相对路径。"""
    relative = [
        Path("bin") / target.binary_name("nova-exec-server"),
        Path(PATH_DIRNAME) / target.binary_name("rg"),
        Path(PATH_DIRNAME) / target.binary_name("fd"),
    ]
    if target.is_linux:
        relative.append(Path(RESOURCES_DIRNAME) / "bwrap")
    if target.is_windows:
        relative.extend(
            [
                Path(RESOURCES_DIRNAME) / "nova-command-runner.exe",
                Path(RESOURCES_DIRNAME) / "nova-windows-sandbox-setup.exe",
            ]
        )
    return relative


def prepare_package_dir(package_dir: Path) -> None:
    """准备全新 staging 目录；拒绝覆盖，避免打包误删用户文件。"""
    if package_dir.exists():
        if not package_dir.is_dir():
            raise RuntimeError(f"package output is not a directory: {package_dir}")
        if any(package_dir.iterdir()):
            raise RuntimeError(f"package output directory is not empty: {package_dir}")
    package_dir.mkdir(parents=True, exist_ok=True)


def build_package_dir(
    package_dir: Path,
    *,
    version: str,
    target: TargetSpec,
    inputs: PackageInputs,
    commit: str | None = None,
) -> None:
    """按固定布局收集二进制和元数据，并生成内容摘要清单。"""
    bin_dir = package_dir / "bin"
    resources_dir = package_dir / RESOURCES_DIRNAME
    path_dir = package_dir / PATH_DIRNAME
    bin_dir.mkdir(parents=True)
    resources_dir.mkdir()
    path_dir.mkdir()

    entrypoint_name = target.binary_name("nova-exec-server")
    copy_executable(inputs.entrypoint_bin, bin_dir / entrypoint_name, target.is_windows)
    copy_executable(
        inputs.rg_bin, path_dir / target.binary_name("rg"), target.is_windows
    )
    copy_executable(
        inputs.fd_bin, path_dir / target.binary_name("fd"), target.is_windows
    )

    if target.is_linux:
        if inputs.bwrap_bin is None:
            raise RuntimeError("Linux package requires bwrap_bin")
        copy_executable(inputs.bwrap_bin, resources_dir / "bwrap", False)

    if target.is_windows:
        if (
            inputs.command_runner_bin is None
            or inputs.windows_sandbox_setup_bin is None
        ):
            raise RuntimeError("Windows package requires both sandbox helpers")
        copy_executable(
            inputs.command_runner_bin,
            resources_dir / "nova-command-runner.exe",
            True,
        )
        copy_executable(
            inputs.windows_sandbox_setup_bin,
            resources_dir / "nova-windows-sandbox-setup.exe",
            True,
        )
        install_dir = package_dir / "install"
        install_dir.mkdir()
        for filename in WINDOWS_INSTALL_FILENAMES:
            shutil.copyfile(
                Path(__file__).resolve().parent / "install" / filename,
                install_dir / filename,
            )

    metadata = {
        "layoutVersion": LAYOUT_VERSION,
        "version": version,
        "target": target.target,
        "entrypoint": f"bin/{entrypoint_name}",
        "resourcesDir": RESOURCES_DIRNAME,
        "pathDir": PATH_DIRNAME,
    }
    if commit is not None:
        metadata["commit"] = commit
    (package_dir / METADATA_FILENAME).write_text(
        json.dumps(metadata, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    write_checksums(package_dir)
    validate_package_dir(package_dir, version=version, target=target)


def validate_package_dir(
    package_dir: Path, *, version: str, target: TargetSpec
) -> None:
    """校验 manifest、必需文件、权限与全部内容摘要。"""
    for dirname in ("bin", RESOURCES_DIRNAME, PATH_DIRNAME):
        if not (package_dir / dirname).is_dir():
            raise RuntimeError(f"missing package directory: {dirname}")

    metadata_path = package_dir / METADATA_FILENAME
    if not metadata_path.is_file():
        raise RuntimeError(f"missing package metadata: {METADATA_FILENAME}")
    metadata = json.loads(metadata_path.read_text(encoding="utf-8"))
    entrypoint_name = target.binary_name("nova-exec-server")
    expected = {
        "layoutVersion": LAYOUT_VERSION,
        "version": version,
        "target": target.target,
        "entrypoint": f"bin/{entrypoint_name}",
        "resourcesDir": RESOURCES_DIRNAME,
        "pathDir": PATH_DIRNAME,
    }
    for key, value in expected.items():
        if metadata.get(key) != value:
            raise RuntimeError(
                f"invalid package metadata {key}: {metadata.get(key)!r} != {value!r}"
            )

    required_files = packaged_executable_files(target)
    executable_files = list(required_files)
    if target.is_windows:
        required_files.extend(
            Path("install") / filename for filename in WINDOWS_INSTALL_FILENAMES
        )
    for relative in required_files:
        if not (package_dir / relative).is_file():
            raise RuntimeError(f"missing package file: {relative}")
    if not target.is_windows:
        for relative in executable_files:
            if not is_executable(package_dir / relative):
                raise RuntimeError(f"package file is not executable: {relative}")

    expected_files = {
        path.relative_to(package_dir).as_posix()
        for path in package_dir.rglob("*")
        if path.is_file() and path.name != CHECKSUMS_FILENAME
    }
    checksums_path = package_dir / CHECKSUMS_FILENAME
    if not checksums_path.is_file():
        raise RuntimeError(f"missing package checksums: {CHECKSUMS_FILENAME}")
    actual_checksums: dict[str, str] = {}
    for line in checksums_path.read_text(encoding="utf-8").splitlines():
        digest, relative = line.split("  ", 1)
        actual_checksums[relative] = digest
    if set(actual_checksums) != expected_files:
        raise RuntimeError("package checksum file set does not match package contents")
    for relative, expected_digest in actual_checksums.items():
        if sha256_file(package_dir / relative) != expected_digest:
            raise RuntimeError(f"package checksum mismatch: {relative}")


def copy_executable(source: Path, destination: Path, is_windows: bool) -> None:
    source = source.resolve()
    if not source.is_file():
        raise RuntimeError(f"binary does not exist: {source}")
    if not is_windows and not is_executable(source):
        raise RuntimeError(f"binary is not executable: {source}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    if not is_windows:
        mode = destination.stat().st_mode
        destination.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def is_executable(path: Path) -> bool:
    return bool(path.stat().st_mode & (stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH))


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_checksums(package_dir: Path) -> None:
    lines = []
    for path in sorted(package_dir.rglob("*")):
        if path.is_file() and path.name != CHECKSUMS_FILENAME:
            relative = path.relative_to(package_dir).as_posix()
            lines.append(f"{sha256_file(path)}  {relative}")
    (package_dir / CHECKSUMS_FILENAME).write_text(
        "\n".join(lines) + "\n", encoding="utf-8"
    )


def create_archive(package_dir: Path, destination: Path) -> Path:
    """确定性生成 tar.gz/zip，同一份目录内容产生同一份归档。"""
    if destination.exists():
        raise RuntimeError(f"archive already exists: {destination}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    paths = sorted(package_dir.rglob("*"))
    if destination.suffix == ".zip":
        with zipfile.ZipFile(
            destination, "w", compression=zipfile.ZIP_DEFLATED
        ) as archive:
            for path in paths:
                relative = path.relative_to(package_dir).as_posix()
                if path.is_dir():
                    info = zipfile.ZipInfo(
                        f"{relative}/", date_time=(1980, 1, 1, 0, 0, 0)
                    )
                    info.external_attr = ((path.stat().st_mode & 0xFFFF) << 16) | 0x10
                    archive.writestr(info, b"")
                    continue
                info = zipfile.ZipInfo(relative, date_time=(1980, 1, 1, 0, 0, 0))
                info.external_attr = (path.stat().st_mode & 0xFFFF) << 16
                info.compress_type = zipfile.ZIP_DEFLATED
                archive.writestr(info, path.read_bytes())
    else:
        with destination.open("wb") as raw:
            with gzip.GzipFile(
                filename="", mode="wb", fileobj=raw, mtime=0
            ) as compressed:
                with tarfile.open(fileobj=compressed, mode="w") as archive:
                    for path in paths:
                        info = archive.gettarinfo(
                            str(path), arcname=path.relative_to(package_dir).as_posix()
                        )
                        info.mtime = 0
                        info.uid = 0
                        info.gid = 0
                        info.uname = ""
                        info.gname = ""
                        if path.is_dir():
                            archive.addfile(info)
                            continue
                        with path.open("rb") as handle:
                            archive.addfile(info, handle)
    return destination
