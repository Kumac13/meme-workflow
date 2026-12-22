"""Select the manager UI at the existing command-line entry points."""

from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path
import sys


# Keep the original CLI dispatch, including the command used to start or reload
# the manager pane. The source remains a sibling file in the installed wheel.
_spec = spec_from_file_location("meme_workflow._original_cli", Path(__file__).parents[1] / "cli.py")
_original = module_from_spec(_spec)
_spec.loader.exec_module(_original)


def __getattr__(name):
    return getattr(_original, name)


def main(argv=None):
    args = sys.argv[1:] if argv is None else argv
    if args in (["project", "add", "--help"], ["project", "add", "-h"]):
        print("Usage: meme-workflow project add PRIMARY_FOLDER [--name NAME]")
        print("Register the Primary source folder. Use e in PROJECTS to edit")
        print("the project name and manage optional Additional folders.")
        return 0
    if not args or args == ["ui"] or args[:1] == ["reload"]:
        from .project_ui import run
        return run(_original.main, args)
    return _original.main(args)
