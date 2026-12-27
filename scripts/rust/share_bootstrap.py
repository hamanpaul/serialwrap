"""由 Windows 安裝包產生免安裝分享的 PowerShell 腳本與一行命令（issue 414，Z16）。

內容只由「安裝包 bytes＋tag＋樣板」決定：腳本釘住安裝包、三支執行檔與 cloudflared 的 SHA-256 和固定版本位址，
一行命令再釘住腳本自己的 SHA-256。因此 `release_assets.py validate-assets` 可以重新產生並逐位元組比對。
正式產物沒有可改變下載來源的參數或環境變數；`mirror`、`platform`、`patience` 只供測試以 Python 呼叫。
"""
from __future__ import annotations

import hashlib
import io
import json
import re
import zipfile
from pathlib import Path

TEMPLATE = Path(__file__).resolve().parents[2] / "tools" / "share" / "bootstrap.ps1"
RELEASES = "https://github.com/hamanpaul/serialwrap/releases/download"
GUIDE = "https://github.com/hamanpaul/serialwrap/blob/{tag}/docs/share.md"
HELPER = "bin/serialwrap-share.exe"
PROGRAMS = {"CLI_SHA256": "serialwrap.exe", "DAEMON_SHA256": "serialwrapd.exe", "HELPER_SHA256": "serialwrap-share.exe"}
BOM = b"\xef\xbb\xbf"
_PLATFORM = re.compile(r"(?<=\n)#region 平台\n.*?\n#endregion\n", re.S)
# 寫進單引號字串的值只接受這些形式，不需要跳脫。
_SHAPES = {
    "TAG": r"v[0-9]+\.[0-9]+\.[0-9]+(?:-rc\.[1-9][0-9]*)?",
    "VERSION": r"[0-9]+\.[0-9]+\.[0-9]+",
    "NAME": r"[A-Za-z0-9][A-Za-z0-9._-]*",
    "URL": r"https?://[A-Za-z0-9.:-]+(?:/[A-Za-z0-9._-]+)+",
    "SHA256": r"[0-9a-f]{64}",
}


def _checked(kind: str, value: object) -> str:
    if not isinstance(value, str) or re.fullmatch(_SHAPES[kind], value) is None:
        raise ValueError(f"分享 bootstrap 的 {kind} 不合法：{value!r}")
    return value


def asset_name(version: str) -> str:
    return f"serialwrap-share-{version}.ps1"


def url(tag: str, name: str) -> str:
    return f"{RELEASES}/{_checked('TAG', tag)}/{_checked('NAME', name)}"


def render(bundle: bytes, *, tag: str, mirror: str | None = None, platform: str | None = None, patience: int = 300) -> bytes:
    """回傳帶 BOM 的腳本；安裝包的分享記錄缺漏或與實際執行檔不符時丟 ValueError。"""
    _checked("TAG", tag)
    with zipfile.ZipFile(io.BytesIO(bundle)) as zipped:
        manifests = [n for n in zipped.namelist() if re.fullmatch(r"[^/]+/versions/[^/]+/release-manifest\.json", n)]
        if len(manifests) != 1:
            raise ValueError("Windows 安裝包缺少唯一的 release-manifest.json")
        manifest = json.loads(zipped.read(manifests[0]).decode("utf-8"))
        version = _checked("VERSION", manifest.get("bundle_version"))
        if tag.removeprefix("v").split("-", 1)[0] != version:
            raise ValueError(f"tag {tag} 與安裝包版本 {version} 不符")
        root = f"serialwrap-{version}-windows-x86_64/versions/{version}"
        try:
            digests = {token: hashlib.sha256(zipped.read(f"{root}/bin/{name}")).hexdigest() for token, name in PROGRAMS.items()}
        except KeyError as exc:
            raise ValueError(f"Windows 安裝包缺少分享需要的執行檔：{exc}") from exc
    share = manifest.get("components", {}).get("share", {})
    helper, provider = share.get("helper", {}), share.get("provider", {})
    if helper != {"path": HELPER, "sha256": digests["HELPER_SHA256"]}:
        raise ValueError("components.share.helper 與安裝包內的執行檔不符")
    source = _checked("URL", provider.get("url"))
    if not source.startswith("https://"):
        raise ValueError(f"隧道程式的下載位址必須是 https：{source}")
    zip_name = f"serialwrap-{version}-windows-x86_64.zip"
    # manifest 不記下載檔名（schema 也不允許）；固定版本位址的最後一段就是它。
    provider_name = _checked("NAME", source.rsplit("/", 1)[-1])
    values = {
        **digests,
        "VERSION": version,
        "BIN": f"{root}/bin",
        "ZIP_NAME": zip_name,
        "ZIP_URL": url(tag, zip_name),
        "ZIP_SHA256": hashlib.sha256(bundle).hexdigest(),
        "PROVIDER_NAME": provider_name,
        "PROVIDER_URL": source,
        "PROVIDER_SHA256": _checked("SHA256", provider.get("sha256")),
        "PATIENCE": str(int(patience)),
    }
    if mirror is not None:
        values["ZIP_URL"] = _checked("URL", f"{mirror}/{zip_name}")
        values["PROVIDER_URL"] = _checked("URL", f"{mirror}/{provider_name}")
    text = TEMPLATE.read_bytes().decode("utf-8-sig").replace("\r\n", "\n")
    text = re.sub(r"@@([A-Z0-9_]+)@@", lambda m: values[m.group(1)], text)
    if platform is not None:
        text, count = _PLATFORM.subn(lambda _: platform + "\n", text)
        if count != 1:
            raise ValueError("樣板必須恰有一個平台區段")
    return BOM + text.encode("utf-8")


def command(script: bytes, source: str) -> str:
    """使用者貼上的一行：下載到記憶體、核對摘要，再執行同一份 bytes；不受執行原則影響，也沒有可替換的檔案。

    較舊的 .NET 預設只有 TLS 1.0，連不上 GitHub：只在這個 PowerShell 行程補上 1.2；由系統決定（0）時不改。
    """
    if not script.startswith(BOM):
        raise ValueError("腳本必須帶 UTF-8 BOM")
    digest = hashlib.sha256(script).hexdigest()
    return (
        "&{$ErrorActionPreference='Stop';"
        "$p=[Net.ServicePointManager];if([int]$p::SecurityProtocol){$p::SecurityProtocol=$p::SecurityProtocol -bor 3072};"
        f"$b=(New-Object Net.WebClient).DownloadData('{_checked('URL', source)}');"
        "$h=[BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($b)).Replace('-','');"
        f"if($h -ne '{digest}'){{throw 'SHA-256 不符，沒有執行任何內容'}};"
        f"&([scriptblock]::Create([Text.Encoding]::UTF8.GetString($b,{len(BOM)},$b.Length-{len(BOM)}))) COM5}}"
    )


def notes(script: bytes, tag: str) -> str:
    """附在 Release 頁面的 Markdown：可直接複製的一行與停止方式。"""
    version = _checked("TAG", tag).removeprefix("v").split("-", 1)[0]
    line = command(script, url(tag, asset_name(version)))
    return (
        "\n## Windows 免安裝分享一條 UART\n\n"
        "在接著 UART 的 Windows 開 PowerShell，貼上這一行；把最後的 `COM5` 換成你的埠，後面可接 `--profile`、`--baud`。"
        "只會分享這一個埠，不需要管理員權限，也不安裝任何東西。\n\n"
        f"```powershell\n{line}\n```\n\n"
        "按 Ctrl+C 結束。視窗被關掉、當機或重開機之後，用這一行停止並清掉殘留：\n\n"
        f"```powershell\n{line.replace(' COM5}', ' -Stop}')}\n```\n\n"
        f"受邀者能做什麼、RX 紀錄如何保留，見[使用說明]({GUIDE.format(tag=tag)})。\n"
    )
