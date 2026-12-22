# Project folders

Run `meme-workflow` inside tmux after installing the package. Press **N** to
register a project or **e** on a project in the list to edit it. If Project name
is blank, it defaults to the Primary folder’s name.

Under **Source folders**, enter one **Primary** folder. You can add multiple
**Additional folders**, one per row. Use paths relative to Primary or specify
absolute paths. Use **Tab** to complete folder paths.

Press **Enter** on the blank Add folder row to move to Description. Press
**Enter** on Model or **Ctrl-G** anywhere in the form to save. Use **J** and **K**
to scroll the project details.

To register a Primary folder from the command line, run
`meme-workflow project add PRIMARY_FOLDER [--name NAME]`.

## Verify

Run both checks from the repository root.

```sh
python3 -m unittest discover -s tests
bash tests/e2e_source_folders.sh
```

The script also accepts the absolute path to an installed command.

```sh
bash tests/e2e_source_folders.sh /absolute/path/to/meme-workflow
```

The supplied `tests/e2e.sh` and other original UI snapshots expect the earlier
project form.
