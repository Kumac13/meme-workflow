"""Project editing and details for the manager."""

import curses
import os

from .. import data, tui
from ..tui import F_DESC, F_DIRS, F_MODEL, F_NAME, F_PATH, put


MAIN_FOLDER = "Primary (one required)"
SUBFOLDERS = "Additional folders (optional)"


def project_lines(project, children=(), width=None):
    """Show shortened folder paths first and include full paths below."""
    if project is None:
        return _original_project_lines(project, children, width)

    sessions = [c.row for c in children if c.kind != "sub" and c.row is not None]
    active = sum(row.state != "ended" for row in sessions)
    full_paths = []

    def folder(label, path, prefix, suffix=""):
        if width and data.text_width(prefix + path + suffix) > width:
            full_paths.extend(["# " + label, path + suffix])
            path = data.tail(path, max(1, width - data.text_width(prefix + suffix)))
        return prefix + path + suffix

    main = folder("Primary folder", data.short_path(project.root), "    ",
                  "" if os.path.isdir(project.root) else " (missing)")
    subdirs = [folder("Additional folder %d" % i, subdir, "    %d  " % i)
               for i, subdir in enumerate(project.subdirs, 1)]
    return [
        "# Project name",
        "  " + project.name,
        "# Source folders",
        "  " + MAIN_FOLDER,
        main,
        "  " + SUBFOLDERS,
        *(subdirs or ["    None"]),
        "",
        "Description: " + (project.description or "None"),
        "Model: " + (project.default_model or "Default"),
        "sessions: %d active, %d ended shown" % (active, len(sessions) - active),
        "",
        "e: edit settings   N: new project",
        *full_paths,
    ]


_original_project_lines = data.project_lines


class Screen(tui.Screen):
    def start_add(self, item):
        super().start_add(item)
        self.adder["field"] = F_NAME
        self.adder["values"][F_NAME] = ""
        if self.adder["values"][F_PATH] == "~/":
            self.adder["values"][F_PATH] = ""

    def field_order(self):
        return [F_NAME, F_PATH, *range(F_DIRS, len(self.adder["values"])), F_DESC, F_MODEL]

    def draw_adder(self, height, width):
        field, values = self.adder["field"], self.adder["values"]
        title = "Create project" if self.adder["edit"] is None else "Edit project"
        put(self.scr, 0, 1, data.pad(title, width), curses.A_REVERSE | curses.A_BOLD)
        rows = []

        def heading(text):
            rows.append((None, text, curses.A_BOLD))

        def hint(text):
            rows.append((None, text, curses.A_DIM))

        def entry(i, prefix, placeholder):
            active = i == field
            room = max(1, width - data.text_width(prefix) - 1)
            text = data.tail(values[i], room) if values[i] else placeholder
            if active:
                text = text + "_" if values[i] else "_ " + placeholder
            attr = curses.A_REVERSE | curses.A_BOLD if active else (0 if values[i] else curses.A_DIM)
            rows.append((i, data.pad(prefix + text, width), attr))

        heading("Project name")
        entry(F_NAME, "  ", "Defaults to the primary folder name")
        hint("")
        heading("Source folders")
        heading("  " + MAIN_FOLDER)
        entry(F_PATH, "    ", "Folder path")
        heading("  " + SUBFOLDERS)
        for i in range(F_DIRS, len(values)):
            if i == len(values) - 1:
                entry(i, "    + ", "Add folder")
            else:
                entry(i, "   %2d  " % (i - F_DIRS + 1), "Clear to remove")
        hint("  Absolute or relative to Primary")
        hint("  One path per row")
        hint("")
        heading("Description")
        entry(F_DESC, "  ", "Optional")
        heading("Model")
        entry(F_MODEL, "  ", "Optional, used by n")

        start = 2 if height >= 18 else 1
        action = "Save" if field == F_MODEL else "Next"
        hints = ["Enter: " + action + "   Esc: Cancel"]
        if height >= 15:
            hints[:0] = ["Arrows: Move  Tab: Complete",
                         "Ctrl-U: Clear  Ctrl-G: Save"]
        end = height - len(hints) - 1
        focus = next(i for i, row in enumerate(rows) if row[0] == field)
        top = max(0, focus - (end - start) + 1)
        for y, (_, text, attr) in enumerate(rows[top:top + end - start], start):
            put(self.scr, y, 1, text, attr)
        put(self.scr, end, 1, self.message, curses.A_BOLD)
        for y, text in enumerate(hints, end + 1):
            put(self.scr, y, 1, text, curses.A_BOLD if y == end + 1 else 0)

    def handle_adder(self, ch):
        field = self.adder["field"]
        enter = ch in ("\n", "\r", curses.KEY_ENTER)
        if ch == "\x07" or (enter and field == F_MODEL):
            self.submit_add()
        elif enter or ch in (curses.KEY_UP, curses.KEY_DOWN):
            order = self.field_order()
            step = -1 if ch == curses.KEY_UP else 1
            self.adder["field"] = order[max(0, min(len(order) - 1, order.index(field) + step))]
            self.message = ""
        elif ch == "\t" and field >= F_DIRS:
            root = data.input_path(self.adder["values"][F_PATH])
            if not root or not os.path.isdir(root):
                self.message = "Set the Primary folder first"
            else:
                super().handle_adder(ch)
        else:
            super().handle_adder(ch)

    def submit_add(self):
        if not self.adder["values"][F_PATH].strip():
            self.adder["field"] = F_PATH
            self.message = "Primary folder is required"
            return
        super().submit_add()
        if self.adder is not None and self.message.startswith("Not a directory: "):
            field = self.adder["field"]
            label = "Primary" if field == F_PATH else "Additional folder %d" % (field - F_DIRS + 1)
            path = self.message[len("Not a directory: "):]
            prefix = label + " not found: "
            room = max(1, self.scr.getmaxyx()[1] - 2 - data.text_width(prefix))
            self.message = prefix + data.tail(path, room)


LAYOUT = "17"


def folder_picker_parts(dirs):
    parts = _original_picker_parts(dirs)
    if parts and parts[0] == "[1] . (root)":
        parts[0] = "[1] Primary"
    return parts


_original_picker_parts = data.picker_parts


def pack(parts, width):
    if parts and parts[0] == "Dir:":
        parts = ["Source folder:"] + parts[1:]
    return _original_pack(parts, width)


_original_pack = data.pack


def run(main, args):
    """Retain the original restart and detached reload safety checks."""
    prior_layout = tui.LAYOUT
    if args[:1] == ["reload"]:
        legacy = tui.option("@mw_layout") == prior_layout
        if legacy:
            result = main(args)
            if result == 0:
                tui.set_option("@mw_layout", LAYOUT)
            return result
    originals = tui.Screen, data.project_lines, data.picker_parts, data.pack
    tui.Screen, data.project_lines, data.picker_parts, data.pack = (
        Screen, project_lines, folder_picker_parts, pack,
    )
    tui.LAYOUT = LAYOUT
    try:
        return main(args)
    finally:
        tui.LAYOUT = prior_layout
        tui.Screen, data.project_lines, data.picker_parts, data.pack = originals
