#!/usr/bin/env python3
"""組裝 Stage 1／2 bundle 的 ``py/``（v053 E3 P1、P2、P7；mkbundle.sh 與測試共用）。

產生的版面（不建 venv，沒有 pip、activate、include、直譯器複本；僅 yaml 附 unchecked-hash 編譯檔）::

    bin/python3                          啟動檔：scripts/rust/bundle-python3-launcher 的位元組，權限 0755
    pyvenv.cfg                           固定五個鍵；home = /usr/bin，綁定 /usr/bin/python3.12
    lib/python3.<N>/site-packages/       yaml、PyYAML 的 dist-info、sw_core、VERSION
    sw_core/  serialwrapd.py  VERSION

PyYAML（含 C 擴充）取自執行本工具的直譯器，因此必須以 Python 3.12 執行（與啟動檔執行的 /usr/bin/python3.12 同 ABI）。
組好後以啟動檔實際匯入 yaml 與 sw_core，確認 PyYAML 由 bundle 的 site-packages 載入，且 C 擴充可用與否與來源相同。
輸出不含建置路徑與時間：同一份輸入組兩次，內容與權限相同。
"""
from __future__ import annotations

import argparse
import importlib.metadata
import os
import pathlib
import platform
import py_compile
import shutil
import subprocess
import sys

LAUNCHER = pathlib.Path(__file__).resolve().with_name("bundle-python3-launcher")
INTERPRETER = "/usr/bin/python3.12"
PYVENV_COMMAND = "scripts/rust/bundle_python_runtime.py"
_EXCLUDED_NAMES = ("__pycache__",)
_EXCLUDED_SUFFIXES = (".pyc", ".pyo")


class RuntimeBuildError(RuntimeError):
    pass


def _ignore(_directory: str, names: list[str]) -> set[str]:
    return {name for name in names if name in _EXCLUDED_NAMES or name.endswith(_EXCLUDED_SUFFIXES)}


def _reject_symlinks(root: pathlib.Path, label: str) -> None:
    for current, dirs, files in os.walk(root, followlinks=False):
        for name in dirs + files:
            path = pathlib.Path(current) / name
            if path.is_symlink():
                raise RuntimeBuildError(f"{label} 含 symlink，無法建立自含 bundle：{path}")


def _copy_tree(source: pathlib.Path, target: pathlib.Path, label: str) -> None:
    _reject_symlinks(source, label)
    shutil.copytree(source, target, ignore=_ignore, copy_function=shutil.copyfile)


def _normalize_modes(root: pathlib.Path) -> None:
    """目錄 0755；一般檔依來源是否可執行取 0755／0644（不受建置主機 umask 影響）。"""
    for current, dirs, files in os.walk(root):
        os.chmod(current, 0o755)
        for name in files:
            path = pathlib.Path(current) / name
            executable = os.stat(path).st_mode & 0o111
            os.chmod(path, 0o755 if executable else 0o644)
        for name in dirs:
            os.chmod(pathlib.Path(current) / name, 0o755)


def _pyyaml_sources() -> tuple[pathlib.Path, pathlib.Path, bool]:
    try:
        import yaml
    except ImportError as exc:
        raise RuntimeBuildError(f"建置用 Python 沒有 PyYAML：{exc}") from exc
    package = pathlib.Path(yaml.__file__).resolve().parent
    dist = importlib.metadata.distribution("PyYAML")
    dist_path = pathlib.Path(getattr(dist, "_path")).resolve()
    return package, dist_path, bool(getattr(yaml, "__with_libyaml__", False))


def _interpreter_version() -> str:
    """啟動檔執行的主機直譯器版本；pyvenv.cfg 記它（與 manifest runtime.python_version 同源），而非建置用直譯器。"""
    result = subprocess.run(
        [INTERPRETER, "-I", "-c", "import platform, sys; print(platform.python_version(), *sys.version_info[:2])"],
        capture_output=True, text=True, env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"}, check=False,
    )
    fields = result.stdout.split()
    if result.returncode != 0 or len(fields) != 3:
        raise RuntimeBuildError(f"無法取得 {INTERPRETER} 的版本：{result.stderr.strip()}")
    if (int(fields[1]), int(fields[2])) != sys.version_info[:2]:
        raise RuntimeBuildError(f"{INTERPRETER} 是 {fields[0]}，與建置用 Python {platform.python_version()} 的主次版號不同")
    return fields[0]


def _write_pyvenv(py_dir: pathlib.Path, version: str) -> None:
    text = (
        "home = /usr/bin\n"
        "include-system-site-packages = false\n"
        f"version = {version}\n"
        f"executable = {INTERPRETER}\n"
        f"command = {PYVENV_COMMAND}\n"
    )
    (py_dir / "pyvenv.cfg").write_text(text, encoding="ascii", newline="\n")


def _verify_runtime(py_dir: pathlib.Path, site: pathlib.Path, with_libyaml: bool) -> None:
    """以啟動檔實際啟動 bundle runtime：PyYAML 與 sw_core 必須來自 bundle site-packages，C 擴充狀態與來源相同。"""
    probe = (
        "import pathlib, sys, sw_core, yaml\n"
        "site = pathlib.Path(sys.argv[1]).resolve()\n"
        "for module in (yaml, sw_core):\n"
        "    if not pathlib.Path(module.__file__).resolve().is_relative_to(site):\n"
        "        raise SystemExit(f'{module.__name__} 未由 bundle runtime 載入：{module.__file__}')\n"
        "print(yaml.__with_libyaml__)\n"
    )
    result = subprocess.run(
        [str(py_dir / "bin" / "python3"), "-I", "-B", "-c", probe, str(site)],
        capture_output=True, text=True, env={"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8"}, check=False,
    )
    if result.returncode != 0:
        raise RuntimeBuildError(f"bundle runtime 無法啟動或載入了非 bundle 模組：{result.stderr.strip()}")
    if result.stdout.strip() != str(with_libyaml):
        raise RuntimeBuildError(
            f"bundle runtime 的 PyYAML C 擴充狀態（{result.stdout.strip()}）與建置來源（{with_libyaml}）不同"
        )


def assemble(py_dir: pathlib.Path, repo: pathlib.Path, version: str) -> pathlib.Path:
    if sys.version_info[:2] != (3, 12):
        raise RuntimeBuildError(f"必須以 Python 3.12 執行（PyYAML C 擴充需與 {INTERPRETER} 同 ABI），實際 {platform.python_version()}")
    if not os.access(INTERPRETER, os.X_OK):
        raise RuntimeBuildError(f"建置主機缺少 {INTERPRETER}；啟動檔執行它，無法驗證 bundle runtime")
    if py_dir.is_symlink() or (py_dir.exists() and any(py_dir.iterdir())):
        raise RuntimeBuildError(f"輸出目錄已存在且非空，拒絕覆寫：{py_dir}")
    sw_core = repo / "sw_core"
    daemon_script = repo / "serialwrapd.py"
    if not sw_core.is_dir() or not daemon_script.is_file():
        raise RuntimeBuildError(f"repo 缺少 sw_core/ 或 serialwrapd.py：{repo}")
    yaml_package, yaml_dist, with_libyaml = _pyyaml_sources()

    major, minor = sys.version_info[:2]
    site = py_dir / "lib" / f"python{major}.{minor}" / "site-packages"
    site.mkdir(parents=True)
    (py_dir / "bin").mkdir()
    shutil.copyfile(LAUNCHER, py_dir / "bin" / "python3")
    os.chmod(py_dir / "bin" / "python3", 0o755)
    _write_pyvenv(py_dir, _interpreter_version())

    _copy_tree(yaml_package, site / "yaml", "PyYAML")
    # YD3：只預編譯 yaml；固定 co_filename，不把建置目錄或時間寫入編譯檔。
    for source in sorted((site / "yaml").rglob("*.py")):
        py_compile.compile(
            str(source), dfile=source.relative_to(py_dir).as_posix(), doraise=True, optimize=0,
            invalidation_mode=py_compile.PycInvalidationMode.UNCHECKED_HASH,
        )
    _copy_tree(yaml_dist, site / yaml_dist.name, "PyYAML dist-info")
    _copy_tree(sw_core, py_dir / "sw_core", "sw_core")
    _copy_tree(sw_core, site / "sw_core", "sw_core")
    shutil.copyfile(daemon_script, py_dir / "serialwrapd.py")
    for path in (py_dir / "VERSION", site / "VERSION"):
        path.write_text(version + "\n", encoding="utf-8", newline="\n")
    _normalize_modes(py_dir)
    os.chmod(py_dir / "bin" / "python3", 0o755)
    _verify_runtime(py_dir, site, with_libyaml)
    return py_dir


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="組裝 bundle 的 py/（啟動檔＋PyYAML＋兩份 sw_core）")
    parser.add_argument("--py-dir", type=pathlib.Path, required=True, help="輸出的 py/ 目錄（不存在或為空）")
    parser.add_argument("--repo", type=pathlib.Path, required=True, help="提供 sw_core/ 與 serialwrapd.py 的 checkout")
    parser.add_argument("--version", required=True, help="寫入 py/VERSION 與 site-packages/VERSION 的版本")
    args = parser.parse_args(argv)
    try:
        assemble(args.py_dir, args.repo.resolve(), args.version)
    except (RuntimeBuildError, OSError) as exc:
        print(f"bundle_python_runtime: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
