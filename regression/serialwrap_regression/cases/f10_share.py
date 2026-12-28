"""F10 把單一 COM 分享給遠端（issue 414 的 A2、A3、A4、A5、A8）。

全部需要原生 Windows 與 testbed 的 ``share_bench``；沒有對應環境時由 preflight 歸為「環境不支援」，不算通過。
產品命令由案例自己執行；第二個 NAT、Tera Term、OS 開檔追蹤與 VM 由擁有者的 ``helper_argv`` 操作。
helper 只回報看到的事實，通過與否一律由案例判定；動作與欄位見 ``docs/regression-plugin.md``。
"""
from __future__ import annotations

import json
import re
import secrets
import socket
import subprocess
import threading
import time
from typing import Any, Callable

from realhw.harness import CaseResult

from ..harness import Case, register

_READY_S = 180.0
_WAIT_S = 30.0
_IMAGES = frozenset({"serialwrap.exe", "serialwrap-share.exe", "serialwrapd.exe", "cloudflared.exe"})
_CODE = re.compile(r"sw1:[^\s'\"]+")
# A8 的中斷時點：share 的輸出出現這段文字之後；空字串是行程剛建立時。
_STAGES = ("", "已取得 ", "已從公開入口驗證", "sw1:")
_ENDINGS = ("close-window", "kill", "reboot")


class _BenchError(RuntimeError):
    """測試台或前置條件不成立，與受測行為無關。"""


def _argv(value: Any) -> list[str]:
    return [str(part) for part in value or ()]


def _json(argv: list[str], *, stdin: str = "", timeout: float = _READY_S) -> tuple[int, dict[str, Any]]:
    try:
        done = subprocess.run(argv, input=stdin, capture_output=True, text=True, encoding="utf-8",
                              errors="replace", timeout=timeout, check=False)
        reply = json.loads(done.stdout)
    except (OSError, subprocess.TimeoutExpired, json.JSONDecodeError) as exc:
        raise _BenchError(f"{argv[0]} 沒有回傳 JSON：{type(exc).__name__}") from None
    if not isinstance(reply, dict):
        raise _BenchError(f"{argv[0]} 的回覆不是 JSON 物件")
    return done.returncode, reply


class _Bench:
    """分享測試台；所有觀測都進證據，連線碼一律遮蔽。"""

    def __init__(self, ctx: Any) -> None:
        cfg = ctx.cfg["share_bench"]
        self.ctx = ctx
        self.cli = [str(ctx.cfg["serialwrap_exe"])]
        self.com, self.profile = str(cfg["com"]), str(cfg["profile"])
        self.other_com = str(cfg.get("other_com") or "")
        self.helper, self.guest_argv = _argv(cfg.get("helper_argv")), _argv(cfg.get("guest_argv"))
        self.trail: list[str] = []

    def log(self, kind: str, *what: Any) -> None:
        self.trail.append(_CODE.sub("sw1:<遮蔽>", json.dumps([kind, *what], ensure_ascii=False, default=str)))

    def act(self, *action: str, timeout: float = _READY_S) -> dict[str, Any]:
        rc, reply = _json([*self.helper, *action], timeout=timeout)
        self.log("helper", action, rc, reply)
        if rc != 0 or reply.get("ok") is not True:
            raise _BenchError(f"helper 動作失敗：{' '.join(action[:2])}")
        return reply

    def guest(self, *args: str, stdin: str = "") -> dict[str, Any]:
        rc, reply = _json([*self.guest_argv, *args], stdin=stdin)
        self.log("guest", args, rc, reply)
        return reply

    def share(self) -> "_Share":
        return _Share(self)


class _Share:
    """一場由正式 ``serialwrap share`` 起動的分享；離開 with 時一定停止。"""

    def __init__(self, bench: _Bench) -> None:
        self.bench = bench
        self._text = ""
        self._answer = ""
        self._new = threading.Condition()
        self.proc = subprocess.Popen(
            [*bench.cli, "share", bench.com, "--profile", bench.profile, "--json", "--discard-log"],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", errors="replace")
        self._readers = [threading.Thread(target=self._read, args=(pipe, name), daemon=True)
                         for pipe, name in ((self.proc.stderr, "_text"), (self.proc.stdout, "_answer"))]
        for reader in self._readers:
            reader.start()

    def _read(self, pipe: Any, name: str) -> None:
        for line in pipe:
            with self._new:
                setattr(self, name, getattr(self, name) + line)
                self._new.notify_all()

    def says(self, text: str, timeout: float = _WAIT_S) -> bool:
        """分享端視窗是否出現這段文字。"""
        with self._new:
            return self._new.wait_for(lambda: text in self._text, timeout)

    def published(self) -> bool:
        with self._new:
            return bool(self._answer)

    def invitation(self) -> dict[str, Any]:
        with self._new:
            self._new.wait_for(lambda: self._answer.endswith("\n") or self.proc.poll() is not None, _READY_S)
            answer = self._answer
        try:
            invitation = json.loads(answer)
        except json.JSONDecodeError:
            raise _BenchError("分享沒有在期限內公布連線碼") from None
        if invitation.get("ok") is not True:
            raise _BenchError(f"分享沒有成立：{invitation.get('error_code')}")
        return invitation

    def stop(self) -> None:
        if self.proc.poll() is None:
            rc, reply = _json([*self.bench.cli, "share", "stop", "--discard-log"])
            self.bench.log("share stop", rc, reply)
            try:
                self.proc.wait(_WAIT_S)
            except subprocess.TimeoutExpired:
                raise _BenchError("share stop 之後分享行程沒有結束") from None

    def __enter__(self) -> "_Share":
        return self

    def __exit__(self, *_exc: object) -> None:
        try:
            self.stop()
        finally:
            for reader in self._readers:
                reader.join(5)
            self.bench.log("share stderr", self._text)


class _Console:
    """固定的本機 console；只讀。"""

    def __init__(self, url: str) -> None:
        host, port = url.removeprefix("telnet://").rsplit(":", 1)
        self._socket = socket.create_connection((host, int(port)), timeout=10)

    def sees(self, text: str, timeout: float = _WAIT_S) -> bool:
        seen, deadline = b"", time.monotonic() + timeout
        self._socket.settimeout(0.5)
        while text.encode() not in seen and time.monotonic() < deadline:
            try:
                chunk = self._socket.recv(4096)
            except TimeoutError:
                continue
            if not chunk:
                break
            seen += chunk
        return text.encode() in seen

    def close(self) -> None:
        self._socket.close()


def _sum() -> tuple[str, str]:
    """只有板子真的執行過才會出現的答案；命令本身的回顯不含它。"""
    a, b = secrets.randbelow(80000) + 10000, secrets.randbelow(80000) + 100000
    return f"echo $(({a}+{b}))", str(a + b)


def _until(probe: Callable[[], bool], timeout: float = _WAIT_S) -> bool:
    deadline = time.monotonic() + timeout
    while not probe():
        if time.monotonic() >= deadline:
            return False
        time.sleep(0.5)
    return True


def _fail(reason_code: str, reason: str, category: str = "test") -> CaseResult:
    return CaseResult("FAIL", reason=f"{reason}（#414）", category=category, reason_code=reason_code)


def _case(id: str, title: str, requires: tuple[str, ...], hints: tuple[str, ...] = ()) -> Callable[..., Any]:
    def deco(body: Callable[[_Bench], CaseResult]) -> Callable[[Any], CaseResult]:
        def run(ctx: Any) -> CaseResult:
            bench = _Bench(ctx)
            try:
                result = body(bench)
            except _BenchError as exc:
                result = _fail("share_bench_failed", str(exc), "environment")
            result.evidence["share-bench.jsonl"] = ctx.note("share-bench.jsonl", "\n".join(bench.trail) + "\n")
            return result

        register(Case(id=id, family="F10", title=title, run=run, issues=("#414",),
                      requires=("share_bench", *requires), hints=hints))
        return run
    return deco


@_case("f10-share-two-nat-same-screen", "兩端各在 NAT 後面：遠端命令取得輸出，本機 console 同時看到同一段 RX（A2）",
       requires=("share_guest",))
def two_nat_same_screen(bench: _Bench) -> CaseResult:
    reach = bench.act("nat", "reachability")
    if reach.get("host_to_guest") is not False or reach.get("guest_to_host") is not False:
        raise _BenchError("兩端可以直接互連，不是雙 NAT 環境")
    with bench.share() as share:
        invitation = share.invitation()
        code = _CODE.search(str(invitation.get("connect_command")))
        if code is None:
            raise _BenchError("連線命令沒有連線碼")
        console = _Console(str(invitation["console_url"]))
        alias = None
        try:
            alias = bench.guest("connect", "--code-stdin", stdin=code.group() + "\n").get("code")
            if not alias:
                return _fail("share_connect_failed", "受邀端無法用連線碼連上")
            if not _until(lambda: (bench.guest("--bench", alias, "session", "list").get("sessions") or [{}])[0].get("state") == "READY"):
                return _fail("share_not_ready", "受邀端看到的 COM 沒有進入 READY")
            command, answer = _sum()
            cmd_id = str(bench.guest("--bench", alias, "cmd", "submit", "--selector", bench.com,
                                     "--source", "agent:regression", "--cmd", command).get("cmd_id"))
            remote = _until(lambda: answer in str((bench.guest("--bench", alias, "cmd", "status", "--cmd-id", cmd_id)
                                                  .get("command") or {}).get("stdout")))
            local = console.sees(answer)
        finally:
            console.close()
            if alias:
                bench.guest("connect", str(alias), "--close")
    if not remote:
        return _fail("share_remote_output_missing", "受邀端沒有取得板子的輸出")
    if not local:
        return _fail("share_local_screen_missing", "本機 console 沒有看到受邀端命令的同一段 RX")
    return CaseResult("PASS")


@_case("f10-share-tera-term-opens-url", "桌面開啟輸出的 telnet:// 後，Tera Term 5 收得到 RX、按鍵到得了板子（A3）",
       requires=("share_tera_term",), hints=("telnet:// 要先由使用者選配給 Tera Term 5；案例不修改檔案關聯",))
def tera_term_opens_url(bench: _Bench) -> CaseResult:
    with bench.share() as share:
        opened = bench.act("tera-term", "open-url", str(share.invitation()["console_url"]))
        try:
            handler, version = str(opened.get("handler")).lower(), str(opened.get("version"))
            if "ttermpro" not in handler or not version.startswith("5"):
                raise _BenchError(f"telnet:// 沒有選配給 Tera Term 5（{handler}，版本 {version}）")
            command, answer = _sum()
            bench.act("tera-term", "type", command)
            seen = _until(lambda: answer in str(bench.act("tera-term", "screen").get("text")))
        finally:
            bench.act("tera-term", "close")
    return CaseResult("PASS") if seen else _fail("share_tera_term_no_rx", "Tera Term 開了網址，但鍵入後沒有看到板子的回應")


@_case("f10-share-never-opens-other-com", "OS 開檔追蹤：分享的行程對其他 COM 沒有任何開啟嘗試，含失敗的（A4）",
       requires=("share_io_trace",))
def never_opens_other_com(bench: _Bench) -> CaseResult:
    regular = bench.ctx.sw.run("daemon", "status").get("pid")
    bench.act("io-trace", "start")
    try:
        with bench.share() as share:
            share.invitation()
            # 熱插會讓 daemon 重新列舉；另由 helper 自己開一次，證明追蹤看得到這個埠。
            bench.act("io-trace", "replug", bench.other_com)
            bench.act("io-trace", "touch", bench.other_com)
    finally:
        opens = bench.act("io-trace", "stop").get("opens") or []
    seen = {str(row.get("com")).upper() for row in opens}
    ours = {str(row.get("com")).upper() for row in opens
            if str(row.get("process")).lower() in _IMAGES and row.get("pid") != regular}
    if bench.other_com.upper() not in seen or bench.com.upper() not in ours:
        raise _BenchError("開檔追蹤沒有涵蓋兩個 COM，不能證明沒有開啟")
    strays = sorted(ours - {bench.com.upper()})
    return _fail("share_opened_other_com", f"分享的行程嘗試開啟 {strays}") if strays else CaseResult("PASS")


@_case("f10-share-busy-holder-and-takeover", "COM 被占用時指出占用者，放開後自動接手（A5）",
       requires=("share_tera_term", "share_other_user"),
       hints=("只顯示「持有者未知」時自動接手仍可用，但 A5 不算完整達成",))
def busy_holder_and_takeover(bench: _Bench) -> CaseResult:
    named = True
    for holder, expected in (("tera-term", "ttermpro"), ("other-user", "持有者未知")):
        bench.act(holder, "open-com", bench.com)
        held = True
        try:
            with bench.share() as share:
                if not share.says("尚無法獨占", _READY_S):
                    raise _BenchError("COM 沒有被占用，無法驗證")
                named &= share.says(expected)
                if share.published():
                    return _fail("share_published_while_busy", "COM 仍被占用卻已公布連線碼")
                bench.act(holder, "close")
                held = False
                try:
                    share.invitation()
                except _BenchError as exc:
                    return _fail("share_no_takeover", f"占用解除後沒有自動接手：{exc}")
        finally:
            if held:
                bench.act(holder, "close")
    return CaseResult("PASS") if named else _fail("share_holder_unnamed", "自動接手正常，但沒有正確指出占用者")


def _leftovers(before: dict[str, Any], after: dict[str, Any]) -> list[str]:
    """停止之後與分享之前的差異；空清單才算還原。"""
    found = [f"{name} 已改變" for name in ("user_path", "config") if after.get(name) != before.get(name) or name not in after]
    found += [f"殘留行程 {name}" for name in after.get("processes", ["（未回報）"]) if str(name).lower() in _IMAGES | {"（未回報）"}]
    # 使用者自己放的隧道程式與跨行程鎖檔會留下。
    found += [f"殘留檔案 {name}" for name in after.get("work_root", ["（未回報）"]) if name not in {*before.get("work_root", []), "lock"}]
    return found + ([] if after.get("com_openable") is True else ["COM 不能重新獨占"])


@_case("f10-share-restores-after-any-ending", "每個啟動階段關窗、強制終止或重開 VM 之後，share stop 都能還原（A8）",
       requires=("share_vm",))
def restores_after_any_ending(bench: _Bench) -> CaseResult:
    broken = []
    for stage in _STAGES:
        for ending in _ENDINGS:
            before = bench.act("vm", "snapshot")
            if _leftovers(before, before):
                raise _BenchError(f"分享之前 VM 就不乾淨：{_leftovers(before, before)}")
            bench.act("vm", "share-until", bench.com, bench.profile, stage)
            bench.act("vm", ending, timeout=900.0)
            stopped = bench.act("vm", "share-stop")
            left = _leftovers(before, bench.act("vm", "snapshot"))
            if stopped.get("rc") != 0:
                left.append(f"share stop 結束碼 {stopped.get('rc')}")
            if left:
                broken.append(f"「{stage or '剛啟動'}」後 {ending}：{'、'.join(left)}")
                bench.act("vm", "reset")
    return _fail("share_not_restored", "；".join(broken)) if broken else CaseResult("PASS")
