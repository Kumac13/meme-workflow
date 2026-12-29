"""Packaged skill entry points and named guides. Never follow installation links."""
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import tempfile

from . import codex_threads, data, workers
from .store import Error

SKILLS = {"operations": "meme-workflow", "orchestration": "meme-workflow-orchestration"}
GUIDES = ("operations", "delegation", "exploration", "verification", "feedback", "context", "task")
AGENTS = {"claude": ".claude", "codex": ".agents"}
PACKAGE = Path(__file__).resolve().parent
RULES = "rules/meme-workflow.rules"
# The editable package imports this module from the checkout.
BUNDLE = PACKAGE if (PACKAGE / "skills").is_dir() else PACKAGE.parent


def register(groups):
    actions = groups.add_parser("skills").add_subparsers(dest="action", required=True)
    actions.add_parser("list")
    get = actions.add_parser("get")
    get.add_argument("name", choices=SKILLS)
    get.add_argument("--full", action="store_true")
    get.add_argument("--reference", choices=GUIDES)
    get.add_argument("--current-project", action="store_true",
                     help="only return parent instructions in a registered project")
    install = actions.add_parser("install", allow_abbrev=False)
    install.add_argument("--codex-parent", action="store_true",
                         help="also install the parent entry in CODEX_HOME/AGENTS.md, a hook, and, once the hook is trusted, approval rules")
    install.add_argument("--agent", required=True, choices=[*AGENTS, "both"])
    install.add_argument("--dry-run", action="store_true")


def entry(skill):
    return (BUNDLE / "skills" / skill / "SKILL.md").read_bytes()


def digest(content):
    return hashlib.sha256(content).hexdigest()


def inspect(home, directory, content):
    target = directory / "SKILL.md"
    stamp = directory / ".meme-workflow.sha256"
    current = home
    for part in directory.relative_to(home).parts:
        current /= part
        if current.is_symlink() or (current.exists() and not current.is_dir()):
            return "conflict"
    if not directory.exists():
        return "create"
    if target.is_symlink() or stamp.is_symlink() or not target.is_file():
        return "conflict"
    existing = target.read_bytes()
    if existing == content:
        return "unchanged"
    if stamp.is_file() and stamp.read_bytes() == digest(existing).encode():
        return "update"
    return "conflict"


def plan(agent="both"):
    base = os.environ.get("MEME_WORKFLOW_CLAUDE_HOME")
    home = Path(base).expanduser() if base else Path.home()
    for name, folder in AGENTS.items():
        if agent in (name, "both"):
            for skill in SKILLS.values():
                directory = home / folder / "skills" / skill
                try:
                    action = inspect(home, directory, entry(skill))
                except OSError:
                    action = "conflict"
                yield dict(agent=name, skill=skill, path=str(directory), action=action)


def status():
    """doctor に出す。承認の規則があるのに hook が働いていなければ、確認が抜けることを知らせる。"""
    items, rules = list(plan()), codex_threads.home().absolute() / RULES
    if rules.exists():
        state = codex_hook()
        items.append(dict(agent="codex", skill="codex-rules", path=str(rules), action="unguarded" if state else "installed",
                          **({"next": codex_next(state, True)} if state else {})))
    return items


def replace(path, content, mode=None):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        try:
            tmp.write(content)
            tmp.close()
            if mode is not None:
                os.chmod(tmp.name, mode)
            os.replace(tmp.name, path)
        finally:
            Path(tmp.name).unlink(missing_ok=True)


def codex_parent():
    """Only own the marked block. Do not shadow or follow another instructions file."""
    home = codex_threads.home().absolute()
    path = home / "AGENTS.md"
    override = home / "AGENTS.override.md"
    marker = b"<!-- meme-workflow:codex-parent"
    start, end = marker + b" sha256=", marker + b":end -->"
    guide = (PACKAGE / "codex_parent.md").read_bytes()
    block = start + digest(guide).encode() + b" -->\n" + guide + end
    # Linked parents such as /tmp or /home are fine unless broken; mkdir would fail after skill writes.
    if (any(p.is_symlink() for p in (home, path, override))
            or any(p.is_symlink() and not p.exists() for p in home.parents)
            or (home.exists() and not home.is_dir())
            or (path.exists() and not path.is_file())
            or (override.exists() and (not override.is_file() or override.read_bytes().strip()))):
        raise Error("conflict", "Check Codex instructions and symlinks in " + str(home))
    mode = stat.S_IMODE(path.stat().st_mode) if path.exists() else None
    raw = path.read_bytes() if mode is not None else b""
    if marker in raw:
        prefix, _, rest = raw.partition(start)
        stamp, _, rest = rest.partition(b" -->\n")
        old, found, suffix = rest.partition(end)
        if raw.count(marker) != 2 or not found or stamp != digest(old).encode():
            raise Error("conflict", "Preserving edited or duplicate parent instructions in " + str(path))
        after = prefix + block + suffix
        action = "unchanged" if raw == after else "update"
    else:
        if b"\x00" in raw or b"meme-workflow skills get orchestration" in raw:
            raise Error("conflict", "Check existing instructions in " + str(path))
        raw.decode("utf-8")
        action = "create" if mode is None else "update"
        after = raw + (b"\n\n" if raw else b"") + block + b"\n"
    return dict(agent="codex", skill="codex-parent", path=str(path), action=action), mode, after


def codex_file(skill, name, source):
    """CODEX_HOME に置く、meme-workflow だけのファイル。1行目の印で、手で直されたものを見分けて残す。"""
    path = codex_threads.home().absolute() / name
    content = (PACKAGE / source).read_bytes()
    start = b"# meme-workflow:codex-parent sha256="
    after = start + digest(content).encode() + b"\n" + content
    if path.is_symlink() or path.parent.is_symlink() or (path.parent.exists() and not path.parent.is_dir()):
        raise Error("conflict", "Check symlinks in " + str(path.parent))
    raw = path.read_bytes() if path.exists() else None
    if raw is not None:
        head, _, old = raw.partition(b"\n")
        if head != start + digest(old).encode():
            raise Error("conflict", "Preserving an edited or unmanaged file: " + str(path))
    action = "create" if raw is None else "unchanged" if raw == after else "update"
    return dict(agent="codex", skill=skill, path=str(path), action=action), None, after


def codex_rules():
    """承認の規則。hook が働いてから入れる。ほかの rules には触れない。"""
    return codex_file("codex-rules", RULES, "codex_parent.rules")


def codex_guard():
    """規則をすり抜ける書き方を断る hook。登録と信頼は利用者が行う(README)。"""
    return codex_file("codex-guard", "hooks/meme-workflow-guard.py", "parent_guard.py")


def codex_hook():
    """hook の登録と信頼を、Codex の設定の記録から見る。足りないものの名前か、そろっていれば空。

    信頼した後に登録の行を変えたかと、実際に断るかは、ここでは分からない。
    """
    home = codex_threads.home().absolute()

    def text(name):
        try:
            return (home / name).read_text(encoding="utf-8")
        except (OSError, UnicodeError):
            return ""

    config, keys = text("config.toml"), []
    try:
        groups = json.loads(text("hooks.json"))["hooks"]["PreToolUse"]
        keys = ["hooks.json:pre_tool_use:%d:%d" % (g, h) for g, group in enumerate(groups) for h, hook in enumerate(group["hooks"])
                if re.search(r"meme-workflow-guard\.py\S* --codex", str(hook.get("command")))]
    except (ValueError, KeyError, TypeError, AttributeError):
        pass
    if re.search(r"(?m)^[^#\n]*command.*meme-workflow-guard\.py\S* --codex", config):
        keys.append("config.toml:pre_tool_use:")
    if not keys:
        return "register"
    for found in re.finditer(r'(?m)^\[hooks\.state\."([^"\n]+)"\]\n((?:(?!\[).*\n?)*)', config):
        if any(found.group(1).startswith((str(home / key), os.path.realpath(home) + "/" + key)) for key in keys) and \
                "trusted_hash" in found.group(2) and not re.search(r"(?m)^enabled\s*=\s*false", found.group(2)):
            return ""
    return "trust"


def codex_next(state, installed):
    """hook が働くまでにすること。README の「Codex の hook の登録」と同じ順。"""
    todo = ["%s/hooks.json に hook を登録する" % codex_threads.home()] if state == "register" else []
    todo += ["新しく開いた Codex の /hooks で信頼する", "git push origin no-such-branch --delete を実行させ、[meme-workflow] と断られることを確かめる"]
    if not installed:
        todo.append("もう一度 skills install --agent codex --codex-parent を実行する(ここで承認の規則が入る)")
    return "%s README の「Codex の hook の登録」のとおりに: %s" % (
        "承認の規則だけがあり、hook が働いていない。確認の要る操作が承認なしで動くので、終わるまで規則のファイルを外す。" if installed else
        "承認の規則は、まだ入れていない(hook が働く前に入れると、確認が抜ける)。",
        "、".join("%d. %s" % (i, t) for i, t in enumerate(todo, 1)))


def handle(args):
    if args.action == "list":
        return dict(skills=SKILLS, references=GUIDES)
    if args.action == "get":
        if args.current_project:
            if args.name != "orchestration" or args.reference:
                raise ValueError("--current-project requires the orchestration entry")
            if workers.delegated():
                return ""
            projects, warnings = data.load_projects()
            if warnings and not projects:
                raise Error("invalid_config", " ".join(warnings))
            for warning in warnings:
                print("meme-workflow:", warning, file=sys.stderr)
            if not data.match_project(os.getcwd(), projects):
                return ""
        texts = [entry(SKILLS[args.name]).decode()]
        if args.reference:
            texts.clear()
        for name in ([args.reference] if args.reference else GUIDES if args.full else ()):
            texts.append((BUNDLE / "skill-guides" / (name + ".md")).read_text(encoding="utf-8"))
        return "\n".join(texts)

    if args.codex_parent and args.agent == "claude":
        raise ValueError("--codex-parent requires --agent codex or both")
    owned = [(make, make()) for make in ((codex_parent, codex_guard, codex_rules) if args.codex_parent else ())]
    after_hook = args.codex_parent and codex_hook()         # hook が働くまで、規則は入れも更新もしない
    items = list(plan(args.agent))
    conflicts = [item["path"] for item in items if item["action"] == "conflict"]
    if conflicts:
        raise Error("conflict", "Preserving unmanaged or edited skills: " + ", ".join(conflicts))
    if not args.dry_run:
        for item in items:
            if item["action"] == "unchanged":
                continue
            directory = Path(item["path"])
            if item["action"] == "create":
                directory.mkdir(parents=True)
            content = entry(item["skill"])
            replace(directory / "SKILL.md", content)
            replace(directory / ".meme-workflow.sha256", digest(content).encode())
    for make, planned in owned:
        item, mode, after = planned
        items.append(item)
        if make is codex_rules and after_hook:
            item.update(next=codex_next(after_hook, item["action"] != "create"), action="after-hook")
            continue
        if not args.dry_run and item["action"] != "unchanged":
            path = Path(item["path"])
            path.parent.mkdir(parents=True, exist_ok=True)
            if make() != planned:
                raise Error("conflict", "Codex files changed during installation")
            replace(path, after, mode)
    return dict(dry_run=args.dry_run, skills=items)
