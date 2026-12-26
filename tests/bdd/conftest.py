"""只在試點子目錄註冊共用步驟，不影響既有測試。"""
# pytest-bdd 的 decorator 會在來源模組建立 stepdef fixtures，必須一併匯入。
from tools.bdd_steps import *  # noqa: F401,F403
