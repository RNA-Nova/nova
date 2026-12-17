"""打包入口的二进制解析策略测试。"""

from __future__ import annotations

import scripts.build_package as build_package
from scripts.package_layout import target_spec


def test_fd_x86_64_macos_falls_back_to_pinned_source_build(monkeypatch, tmp_path):
    def fake_fetch(*args, **kwargs):
        assert kwargs["missing_ok"] is True
        return None

    built = tmp_path / "fd"
    built.write_bytes(b"fd")

    def fake_build(spec, cache_dir):
        assert spec.target == "x86_64-apple-darwin"
        assert cache_dir == tmp_path / "cache" / "source-build"
        return built

    monkeypatch.setattr(build_package, "fetch_dotslash_executable", fake_fetch)
    monkeypatch.setattr(build_package, "build_fd_from_source", fake_build)

    resolved = build_package.resolve_packaged_binary(
        "fd",
        target_spec("x86_64-apple-darwin"),
        None,
        tmp_path / "cache",
    )

    assert resolved == built


def test_missing_non_fd_binary_does_not_use_source_build(monkeypatch, tmp_path):
    monkeypatch.setattr(
        build_package,
        "fetch_dotslash_executable",
        lambda *args, **kwargs: None,
    )

    try:
        build_package.resolve_packaged_binary(
            "rg",
            target_spec("x86_64-apple-darwin"),
            None,
            tmp_path / "cache",
        )
    except RuntimeError as exc:
        assert "rg is required" in str(exc)
    else:
        raise AssertionError("missing rg should fail")


def test_cargo_target_dir_matches_cargo_resolution(monkeypatch, tmp_path):
    monkeypatch.delenv("CARGO_TARGET_DIR", raising=False)
    assert build_package.cargo_target_dir() == build_package.WORKSPACE_ROOT / "target"

    monkeypatch.setenv("CARGO_TARGET_DIR", "custom-target")
    assert (
        build_package.cargo_target_dir()
        == build_package.WORKSPACE_ROOT / "custom-target"
    )

    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path))
    assert build_package.cargo_target_dir() == tmp_path
