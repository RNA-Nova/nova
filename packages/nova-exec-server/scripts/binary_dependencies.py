"""按 pin 注册表获取 Exec 随包二进制；下载和缓存均校验 SHA-256。"""

from __future__ import annotations

import hashlib
import json
import shutil
import tarfile
import urllib.request
import zipfile
from pathlib import Path

from scripts.package_layout import TargetSpec


def resolve_binary(
    name: str,
    target: TargetSpec,
    *,
    version: str,
    registry_path: Path,
    cache_dir: Path,
    override: Path | None,
) -> Path:
    if override is not None:
        return override.resolve()
    registry = json.loads(registry_path.read_text(encoding="utf-8"))
    try:
        entry = registry[name]
    except KeyError:
        raise RuntimeError(f"unknown binary dependency: {name}") from None
    try:
        artifact = entry["platforms"][target.target]
    except KeyError:
        supported = ", ".join(sorted(entry["platforms"]))
        raise RuntimeError(
            f"{name} does not support {target.target}; available targets: {supported}"
        ) from None

    cache_dir.mkdir(parents=True, exist_ok=True)
    url = artifact["url"]
    expected_sha256 = artifact["sha256"]
    filename = f"{name}-{version}-{target.target}-{Path(url).name}"
    archive_path = cache_dir / filename
    if not archive_path.is_file():
        partial_path = archive_path.with_suffix(archive_path.suffix + ".part")
        _download(url, partial_path)
        _verify_sha256(partial_path, expected_sha256)
        partial_path.replace(archive_path)
    else:
        _verify_sha256(archive_path, expected_sha256)

    binary_name = target.binary_name(name)
    output_path = cache_dir / f"{name}-{version}-{target.target}-{binary_name}"
    if not output_path.is_file():
        _extract_binary(archive_path, binary_name, output_path)
    return output_path


def _download(url: str, destination: Path) -> None:
    with (
        urllib.request.urlopen(url, timeout=60) as response,
        destination.open("wb") as output,
    ):
        shutil.copyfileobj(response, output, length=1024 * 1024)


def _verify_sha256(path: Path, expected: str) -> None:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    actual = digest.hexdigest()
    if actual != expected:
        raise RuntimeError(
            f"binary checksum mismatch for {path}: {actual} != {expected}"
        )


def _extract_binary(archive_path: Path, binary_name: str, output_path: Path) -> None:
    if archive_path.suffix in (".zip", ".whl"):
        with zipfile.ZipFile(archive_path) as archive:
            member = next(
                (
                    info
                    for info in archive.infolist()
                    if not info.is_dir() and Path(info.filename).name == binary_name
                ),
                None,
            )
            if member is None:
                raise RuntimeError(
                    f"archive {archive_path} does not contain {binary_name}"
                )
            with archive.open(member) as source, output_path.open("wb") as destination:
                shutil.copyfileobj(source, destination)
    elif archive_path.name.endswith((".tar.gz", ".tgz")):
        with tarfile.open(archive_path, "r:gz") as archive:
            member = next(
                (
                    item
                    for item in archive.getmembers()
                    if item.isfile() and Path(item.name).name == binary_name
                ),
                None,
            )
            if member is None:
                raise RuntimeError(
                    f"archive {archive_path} does not contain {binary_name}"
                )
            source = archive.extractfile(member)
            if source is None:
                raise RuntimeError(f"failed to read {binary_name} from {archive_path}")
            with source, output_path.open("wb") as destination:
                shutil.copyfileobj(source, destination)
    else:
        raise RuntimeError(f"unsupported binary archive format: {archive_path}")
    output_path.chmod(0o755)
