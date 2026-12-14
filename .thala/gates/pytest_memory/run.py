"""Thala worktree-exec gate 入口：只匯入 gate 模組，並以它的回傳碼結束。

所有邏輯在 serialwrap_thala_gate.py；本檔刻意保持極簡（入口檔內容於執行前後須不變）。
"""
import sys

import serialwrap_thala_gate

if __name__ == "__main__":
    sys.exit(serialwrap_thala_gate.main(sys.argv[1:]))
