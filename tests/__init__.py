"""`python3 -m unittest tests.test_x` で流したときも、テストを読む前に tests/guard を効かせる。"""
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import guard  # noqa: E402,F401
