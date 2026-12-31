#!/usr/bin/env python3
"""セッションの Note(session-notes/<session_id>.md)を Claude や Codex と同期する hook。

Claude Code と Codex(CLI と Desktop)の両方で同じものを使う。標準入力の項目の名前は同じ。
UserPromptSubmit と PostToolUse の両方に登録する。標準入力の JSON の hook_event_name で動きを分ける。

UserPromptSubmit(ユーザの発言のたび):
- Note が無い       : cwd が分かれば雛形(cwd: 付き)を作り、パスと記入の指示を出す。
                        cwd が分からなければ、作成の指示を出す(作られるまで毎回)
- Note が未記入     : 記入の指示を出す(記入されるまで毎回)。人間が冒頭の項目だけを書いていれば、全文も出す
- Note が変わっていた: 全文を出す(人間が外から書き換えたとき)
- 変わっていない    : 何も出さない
PostToolUse(Write / Edit / MultiEdit の後。Codex では apply_patch の後。Bash を matcher に足してもよい):
- Claude か Codex が自分の Note を書き換えたら、何も出さずに、渡し済みの印(.state/<session_id>)だけを最新にする。
    これで、自分で書いた Note が次の発言で送り返されない。`meme-workflow note` で書いたときは、CLI が印を最新にする。

Worker(環境変数 MEME_WORKFLOW_DISPATCH のある実行)では何もしない。Note を作らず、指示も出さない。

標準出力は Claude や Codex のコンテクストに入る。出す文は短く保つ。
"""
import hashlib
import json
import os
import re
import sys
from pathlib import Path

# meme_workflow/data.py の NOTE_TEMPLATE と同じ内容(この hook は単体で動かすので、ここにも持つ)
NOTE_TEMPLATE = """---
task:
status:
---
# 目的

# やらないこと

# いまの状況
"""

# 作成・記入の指示。1行目(Note のパスと状態)の下に続ける
GUIDE = (
    "- `meme-workflow note write --task 番号 --status 段階 --file - <<'EOF'` の標準入力に、本文の全体を渡す"
    "(Codex では、承認にならない `--text '本文'` で渡す。Edit や apply_patch では書かない)。項目だけなら `meme-workflow note set`\n"
    "- 段階は 検討 / 計画 / 実装 / 修正。`--task` は meme-gtd の Task があるときだけ、`--worktree` は worktree で作業するときだけ付ける\n"
    "- 本文: `# 目的`(依頼から1〜3行)`# やらないこと` `# いまの状況`\n"
    "段階が変わったとき・指摘を受けたとき・区切りがついたときに、段階と `# いまの状況` を書き直す"
    "(指摘は項目にし、済んだら印を付ける)。作業別に条件・期限・報告条件を別々に保持し、再開時も引き継ぐ。\n"
    "Note に経緯は積まない。20〜30 行以内の、現在のスナップショットに保つ。"
)

# meme-workflow が起動時に --append-system-prompt-file で渡すものと同じファイル
PACKAGE = Path(__file__).resolve().parent.parent
PARENT_GUIDE = PACKAGE / "meme_workflow" / "parent_guide.md"

# 手で開いた会話には、親の権限の設定(meme_workflow/parent_guard.py)が付いていない
UNGUARDED = ("- この会話は meme-workflow から開かれていないので、範囲の外を止める仕組みと、許可が要る操作の確認画面が無い。"
             "上の範囲を自分で守り、許可が要る操作は、会話で対象と、何が消えるか・変わるかを示し、明示の承認を待ってから実行する。"
             "main に入れるときは、何をどこに入れ、何が変わるか、確認済みと未確認、戻し方、版を示す。説明無しに承認だけを求めない。")


def notes_dir() -> Path:
    # Note は ~/.claude の外に置く(中に置くと、Claude Code が書くたびに利用者へ確認が出る)
    home = os.environ.get("MEME_WORKFLOW_CLAUDE_HOME")
    if home:
        return Path(home).expanduser() / "session-notes"
    return Path(__file__).resolve().parent.parent / "session-notes"


def digest_of(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def read_text(path: Path):
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, ValueError):
        return None


def remember(seen: Path, digest: str) -> None:
    try:
        seen.parent.mkdir(parents=True, exist_ok=True)
        seen.write_text(digest, encoding="utf-8")
    except OSError:
        pass


def template_for(cwd: str) -> str:
    """雛形。cwd が分かっていれば冒頭の項目に `cwd:` を入れる(終了後に Project へ振り分けるため)。"""
    if not cwd:
        return NOTE_TEMPLATE
    return NOTE_TEMPLATE.replace("status:\n", "status:\ncwd: %s\n" % cwd, 1)


def is_unfilled(text: str) -> bool:
    """本文に、雛形の見出しと空行のほかに何も書かれていない。# で始まる行でも、雛形に無ければ人間が書いたもの。"""
    lines = text.splitlines()
    if lines and lines[0].strip() == "---":
        end = next((i for i in range(1, len(lines)) if lines[i].strip() == "---"), None)
        if end is not None:
            lines = lines[end + 1:]
    return not any(l.strip() and l.strip() not in NOTE_TEMPLATE.splitlines() for l in lines)


def has_fields(text: str) -> bool:
    """冒頭に、cwd: のほかの項目の値がある。"""
    head = text.split("---")[1] if text.startswith("---") and text.count("---") > 1 else ""
    return any(l.partition(":")[2].strip() and not l.startswith("cwd:") for l in head.splitlines())


def same_file(a: str, b: Path, cwd: str = "") -> bool:
    """パス a が b と同じファイルを指すか。~ を展開し、相対パスは cwd から見て、シンボリックリンクを解決して比べる。"""
    try:
        a = os.path.expanduser(a)
        if not os.path.isabs(a) and cwd:
            a = os.path.join(cwd, a)
        return os.path.realpath(a) == os.path.realpath(str(b))
    except (OSError, ValueError):
        return False


def touches_note(payload: dict, note: Path) -> bool:
    """この tool の呼び出しが、このセッション自身の Note を書き換えるものか。

    Write / Edit / MultiEdit は tool_input.file_path で判定する。
    Bash(matcher に入れたとき)と Codex の apply_patch は、コマンドに Note のファイル名(<session_id>.md)が出てくるかで判定する。
    Note を触っていない呼び出しでは印を動かさない(Claude の作業中に人間が外から書き換えた分を、
    次の発言で渡せなくなるため)。
    """
    tool_input = payload.get("tool_input")
    if not isinstance(tool_input, dict):
        return False
    cwd = payload.get("cwd") if isinstance(payload.get("cwd"), str) else ""
    path = tool_input.get("file_path")
    if isinstance(path, str) and path:
        return same_file(path, note, cwd)
    command = tool_input.get("command")
    return isinstance(command, str) and note.name in command


def post_tool_use(payload: dict, note: Path, seen: Path) -> None:
    """Claude が自分の Note を書き換えた後。何も出さず、渡し済みの印だけを最新にする。"""
    if not touches_note(payload, note):
        return
    text = read_text(note)
    if text is not None:
        remember(seen, digest_of(text))


def from_codex(payload: dict) -> bool:
    """Codex から呼ばれたか。Codex は、どの hook にも turn_id を渡す。Claude Code には無い。"""
    return "turn_id" in payload


def user_prompt_submit(payload: dict, note: Path, seen: Path) -> None:
    text = read_text(note)
    if text is None:
        cwd = payload.get("cwd")
        cwd = cwd.strip() if isinstance(cwd, str) and "\n" not in cwd else ""
        if cwd and not note.exists():
            try:
                note.parent.mkdir(parents=True, exist_ok=True)
                note.write_text(template_for(cwd), encoding="utf-8")
                text = template_for(cwd)
            except OSError:
                text = None
        if text is None:
            # 作れなかった。作られるまで毎回この指示を出す(印は付けない)
            print("このセッションの Note: %s (未作成)\n"
                  "依頼に取りかかる前に、次のコマンドで作る。\n%s" % (note, GUIDE))
            return
    if is_unfilled(text):
        # 雛形のまま。記入されるまで毎回この指示を出す
        print("このセッションの Note: %s (雛形のみ・未記入)\n"
              "依頼に取りかかる前に、次のコマンドで記入する。\n%s" % (note, GUIDE))
        if has_fields(text) and (read_text(seen) or "").strip() != digest_of(text):
            print("いまの内容:\n%s" % text)
        remember(seen, digest_of(text))
        return
    digest = digest_of(text)
    previous = read_text(seen)
    if previous is not None and previous.strip() == digest:
        return
    print("このセッションの Note %s の現在の内容。ユーザが直接編集していることがある。この内容を正として扱う。"
          "段階が変わったとき、指摘を受けたとき、作業の区切りがついたときは、段階と `# いまの状況` を "
          "`meme-workflow note write --status 段階 --file - <<'EOF'`(Codex では `--text '本文'`)で書き直す(本文の全体を渡す。20〜30 行以内の現在のスナップショットに保つ)。\n\n%s" % (note, text))
    remember(seen, digest)


def projects_path() -> Path:
    home = os.environ.get("MEME_WORKFLOW_CLAUDE_HOME")
    if home:
        return Path(home).expanduser() / "projects.json"
    return Path("~/.config/meme-workflow/projects.json").expanduser()


def in_project(cwd: str) -> bool:
    """cwd が、登録済みの Project のメインフォルダか、メインの外にあるサブフォルダの中にあるか。"""
    if not cwd:
        return False
    try:
        entries = json.loads(projects_path().read_text(encoding="utf-8")).get("projects")
        here = os.path.realpath(os.path.expanduser(cwd))
    except (OSError, ValueError, AttributeError):
        return False
    for e in entries if isinstance(entries, list) else []:
        if not isinstance(e, dict) or not isinstance(e.get("root"), str):
            continue
        subdirs = e.get("subdirs") if isinstance(e.get("subdirs"), list) else []
        outer = [s for s in subdirs if isinstance(s, str) and s.startswith(("/", "~"))]
        for folder in [e["root"]] + outer:
            base = os.path.realpath(os.path.expanduser(folder))
            if here == base or here.startswith(base.rstrip(os.sep) + os.sep):
                return True
    return False


def parent_guide(payload: dict, told: Path) -> None:
    """親として動く指示がまだ届いていないセッションに、1回だけ渡す。

    meme-workflow が新しく開いたセッションには、起動時に渡してある(MEME_WORKFLOW_GUIDE がその中身のハッシュ)。
    ここで渡すのは、手で起動したものと、再開したもの(再開では、引数で渡した指示が会話に届かない)。
    対象は、親として開かれたセッション(MEME_WORKFLOW_PARENT_ID)と、登録済みの Project の中で動いているセッション。
    印は中身のハッシュで持ち、指示を書き換えたときは新しいものをもう1回渡す。
    親の権限の設定が無い会話(MEME_WORKFLOW_GUARD が無い)には、そのことも伝える。設定の有無が変わったときも渡し直す。
    """
    text = read_text(PARENT_GUIDE)
    if not text:
        return
    guarded = bool(os.environ.get("MEME_WORKFLOW_GUARD"))
    digest = digest_of(text)[:16] + ("" if guarded else "-unguarded")
    known = (read_text(told) or os.environ.get("MEME_WORKFLOW_GUIDE") or "").strip()
    if known == digest:
        if not told.exists():
            remember(told, digest)
        return
    cwd = payload.get("cwd") if isinstance(payload.get("cwd"), str) else ""
    if not (os.environ.get("MEME_WORKFLOW_PARENT_ID") or in_project(cwd)):
        return
    print(text.strip() + ("" if guarded else "\n" + UNGUARDED))
    remember(told, digest)


def pending_notices(payload: dict, sid: str) -> None:
    """担当の知らせを扱う。この発言が送られてきた知らせなら、伝わったことを記録する。送れなかった分は、ここで渡す。

    発言を待たせないよう、DB が無い・壊れている・使用中のときは何も出さない。次の発言でまた試す。
    """
    home = os.environ.get("MEME_WORKFLOW_CLAUDE_HOME")
    folder = os.environ.get("MEME_WORKFLOW_STATE_DIR") or (
        os.path.join(home, "state") if home else "~/.local/state/meme-workflow")
    path = Path(folder).expanduser() / "workflow.db"
    if not path.is_file():
        return
    import sqlite3
    sys.path.insert(0, str(PACKAGE))
    from meme_workflow import notice
    db = sqlite3.connect(str(path), isolation_level=None, timeout=0.3)
    try:
        text = notice.take(db, sid, str(payload.get("prompt") or ""), "" if from_codex(payload)
                           else os.environ.get("CLAUDE_CODE_MESSAGING_SOCKET") or "")
    finally:
        db.close()
    if text:
        print(text)


def quietly(action, *args) -> None:
    """1つが失敗しても、ほかの同期とユーザの発言を止めない。"""
    try:
        action(*args)
    except Exception:
        pass


def main() -> int:
    if os.environ.get("MEME_WORKFLOW_DISPATCH"):
        return 0
    try:
        payload = json.load(sys.stdin)
    except ValueError:
        return 0
    if not isinstance(payload, dict):
        return 0
    sid = str(payload.get("session_id") or "")
    if not re.match(r"^[0-9a-fA-F-]{8,}$", sid):
        return 0
    notes = notes_dir()
    note = notes / (sid + ".md")
    seen = notes / ".state" / sid
    event = str(payload.get("hook_event_name") or "")
    if event == "PostToolUse" or (not event and "tool_name" in payload):
        post_tool_use(payload, note, seen)
    else:
        if not from_codex(payload):     # Codex には Claude Code 用の指示を渡さない
            quietly(parent_guide, payload, notes / ".state" / (sid + ".parent"))
        quietly(pending_notices, payload, sid)
        user_prompt_submit(payload, note, seen)
    return 0


if __name__ == "__main__":
    sys.exit(main())
