"""F1 cwd 回歸案例的隔離模擬，不連線 daemon 或實體裝置。"""
from __future__ import annotations

import shlex
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "regression"))
from serialwrap_regression.cases import f01_prompt_cwd as case  # noqa: E402


class FakeContext:
    cfg = {"boards": [{"com": "COM0"}]}


class CwdRestoreCheck(unittest.TestCase):
    def test_restore_exact_cwd_after_change_success_or_failure(self):
        for suffix in (" ", "\t"):
            for trimmed_exists in (False, True):
                for change_fails in (False, True):
                    with self.subTest(suffix=repr(suffix), trimmed_exists=trimmed_exists,
                                      change_fails=change_fails):
                        original = "/home/bench" + suffix
                        current = original
                        directories = {original, "/"}
                        if trimmed_exists:
                            directories.add(original.rstrip())
                        commands = []

                        def run(_ctx, _com, label, command, evidence):
                            nonlocal current
                            commands.append((label, command))
                            status, stdout = "done", ""
                            if command == "pwd":
                                stdout = current + "\n"
                            elif command.startswith("cd "):
                                destination = shlex.split(command)[1]
                                if destination in directories:
                                    current = destination
                                else:
                                    status = "error"
                                if label == "03-change-cwd" and change_fails:
                                    status = "error"
                            evidence[label] = label
                            return {"status": status, "partial": False, "stdout": stdout}, True, True

                        with patch.object(case, "_run", side_effect=run):
                            result = case.f1_prompt_cwd_change_completes(FakeContext())
                        self.assertEqual(result.verdict, "FAIL" if change_fails else "PASS")
                        self.assertEqual(current, original)
                        self.assertIn(("05-restore-cwd", "cd " + shlex.quote(original)), commands)
                        self.assertIn(("06-verify-restored", "pwd"), commands)

    def test_restore_verification_rejects_trimmed_path(self):
        original = "/home/bench "
        def run(_ctx, _com, label, _command, evidence):
            evidence[label] = label
            stdout = {"01-original-pwd": original, "04-new-pwd": "/",
                      "06-verify-restored": original.rstrip()}.get(label, "")
            return {"status": "done", "partial": False, "stdout": stdout}, True, True
        with patch.object(case, "_run", side_effect=run):
            result = case.f1_prompt_cwd_change_completes(FakeContext())
        self.assertEqual(result.verdict, "FAIL")
        self.assertIn("恢復後 pwd 不符", result.reason)


if __name__ == "__main__":
    unittest.main(verbosity=2)
