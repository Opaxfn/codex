#!/usr/bin/env python3
"""Renames Codex to t3cli in the text the TUI shows. Rerun after merging upstream.

Only string literals and their expected test output change; code, comments, file paths, model
names, commands and text sent to agents keep their names.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCES = ["tui/src", "tui/assets", "tui/tests", "utils/approval-presets/src"]

# Text for agents, names that belong to something else, and messages from other crates.
KEEP = re.compile(
    r"My request for Codex|Codex goal objective|proxy settings for Codex"
    r"|Codex could not update marketplace|chats with Codex|Codex tasks?\b|Codex-optimized"
    r"|OpenAI\.Codex|\\Codex|Codex sidebar|/Codex|Codex/|Codex\.app|Codex Desktop"
)
NAME = re.compile(
    r"(?:(?<![-.\w])|(?<=\\n))(?:OpenAI )?Codex(?: CLI)?(?![-\w])|(?<=then run )codex(?= again)"
    r"|\bcodex(?= (?:to (?:always )?(?:run|apply)|network access|could (?:run|access|apply))\b)"
)
KEEP_FILES = {
    "dynamic_tools.rs",
    "open_in_codex.rs",
    "ide_context/prompt.rs",
    "live_call.rs",
    "__open_in_codex_model.snap",
    "__managed_worktree_model_creation.snap",
}

RUST = re.compile(
    r"""(?P<skip>//[^\n]*|/\*.*?\*/|'(?:\\.[^']*|[^\\'])')"""
    r"""|(?P<raw>\bb?r(?P<h>\#*)".*?"(?P=h))|(?P<str>"(?:\\.|[^"\\])*")""",
    re.S,
)


def rename(text):
    def replace(match):
        start, end = match.span()
        nearby = KEEP.finditer(text, max(0, start - 40), end + 40)
        if any(kept.start() <= start < kept.end() for kept in nearby):
            return match.group()
        return "t3cli"

    return NAME.sub(replace, text)


def rename_rust(source):
    return RUST.sub(lambda m: m.group() if m.group("skip") else rename(m.group()), source)


def main():
    changed = 0
    for path in (p for source in SOURCES for p in sorted((ROOT / source).rglob("*"))):
        if path.suffix not in {".rs", ".snap", ".txt"} or any(
            str(path).endswith(name) for name in KEEP_FILES
        ):
            continue
        before = path.read_text(encoding="utf-8")
        after = rename_rust(before) if path.suffix == ".rs" else rename(before)
        if after != before:
            changed += 1
            path.write_text(after, encoding="utf-8")
    print(f"renamed in {changed} files", file=sys.stderr)


if __name__ == "__main__":
    main()
