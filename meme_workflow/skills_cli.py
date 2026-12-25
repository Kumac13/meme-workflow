"""Packaged skill entry points and named guides. Never follow installation links."""
import hashlib
import os
from pathlib import Path
import tempfile

from .store import Error

SKILLS = {"operations": "meme-workflow", "orchestration": "meme-workflow-orchestration"}
GUIDES = ("operations", "delegation", "exploration", "verification", "feedback", "context")
AGENTS = {"claude": ".claude", "codex": ".agents"}
PACKAGE = Path(__file__).resolve().parent
# The editable package imports this module from the checkout.
BUNDLE = PACKAGE if (PACKAGE / "skills").is_dir() else PACKAGE.parent


def register(groups):
    actions = groups.add_parser("skills").add_subparsers(dest="action", required=True)
    actions.add_parser("list")
    get = actions.add_parser("get")
    get.add_argument("name", choices=SKILLS)
    get.add_argument("--full", action="store_true")
    get.add_argument("--reference", choices=GUIDES)
    install = actions.add_parser("install")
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
    return list(plan())


def replace(path, content):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        try:
            tmp.write(content)
            tmp.close()
            os.replace(tmp.name, path)
        finally:
            Path(tmp.name).unlink(missing_ok=True)


def handle(args):
    if args.action == "list":
        return dict(skills=SKILLS, references=GUIDES)
    if args.action == "get":
        texts = [entry(SKILLS[args.name]).decode()]
        if args.reference:
            texts.clear()
        for name in ([args.reference] if args.reference else GUIDES if args.full else ()):
            texts.append((BUNDLE / "skill-guides" / (name + ".md")).read_text(encoding="utf-8"))
        return "\n".join(texts)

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
    return dict(dry_run=args.dry_run, skills=items)
