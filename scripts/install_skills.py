#!/usr/bin/env python3
"""Install G-Earth-Rust agent skills into your coding agents (stdlib only).

Follows the open Agent Skills format (agentskills.io):
    agents   ~/.agents/skills   Codex, Gemini CLI, Antigravity, Cursor
    claude   ~/.claude/skills   Claude Code (and Cursor)
    gemini   ~/.gemini/skills   Gemini CLI / Antigravity user folder
    cursor   ~/.cursor/skills   Cursor user folder

Defaults to ``agents`` + ``claude``. Uses symlinks where supported and falls back
automatically to copying on Windows if symlink creation is not permitted.

Usage:
    python scripts/install_skills.py
    python scripts/install_skills.py --target agents --target claude
    python scripts/install_skills.py --dest ./my-project/.agents/skills
    python scripts/install_skills.py --copy
    python scripts/install_skills.py --uninstall
    python scripts/install_skills.py --dry-run
"""

from __future__ import annotations

import argparse
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SKILLS = ROOT / "skills"
TARGETS = {
    "agents": "~/.agents/skills",
    "claude": "~/.claude/skills",
    "gemini": "~/.gemini/skills",
    "cursor": "~/.cursor/skills",
}
DEFAULT_TARGETS = ("agents", "claude")


def is_our_link(path: Path) -> bool:
    try:
        return path.is_symlink() and path.resolve().parent == SKILLS.resolve()
    except OSError:
        return False


def install_one(skill: Path, dest_dir: Path, copy: bool, force: bool, dry: bool) -> str:
    target = dest_dir / skill.name
    if target.exists() or target.is_symlink():
        if is_our_link(target) and not copy:
            return f"ok       {target} (already linked)"
        if not (force or is_our_link(target)):
            return f"skipped  {target} already exists (pass --force to overwrite)"
        if not dry:
            if target.is_symlink() or target.is_file():
                target.unlink()
            else:
                shutil.rmtree(target)

    if dry:
        verb = "would copy" if copy else "would link"
        return f"{verb:10} {target} -> {skill}"

    dest_dir.mkdir(parents=True, exist_ok=True)
    if not copy:
        try:
            target.symlink_to(skill, target_is_directory=True)
            return f"linked     {target} -> {skill}"
        except OSError:
            # Windows without Developer Mode / admin privileges falls back cleanly to copy.
            copy = True

    shutil.copytree(
        skill,
        target,
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc", ".DS_Store"),
    )
    return f"copied     {target} -> {skill}"


def uninstall_one(skill: Path, dest_dir: Path, force: bool, dry: bool) -> str | None:
    target = dest_dir / skill.name
    if not (target.exists() or target.is_symlink()):
        return None
    if not (is_our_link(target) or force):
        return f"skipped  {target} is not a symlink to this repo (pass --force to remove)"
    if not dry:
        if target.is_symlink() or target.is_file():
            target.unlink()
        else:
            shutil.rmtree(target)
    verb = "would remove" if dry else "removed"
    return f"{verb:12} {target}"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--target", action="append", choices=sorted(TARGETS))
    parser.add_argument("--dest", action="append", type=Path)
    parser.add_argument("--skill", action="append")
    parser.add_argument("--copy", action="store_true", help="Copy files instead of symlinking")
    parser.add_argument("--force", action="store_true", help="Replace existing non-symlink folders")
    parser.add_argument("--uninstall", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)

    if not SKILLS.is_dir():
        print(f"error: skills directory not found at {SKILLS}", file=sys.stderr)
        return 1

    skills = sorted(p for p in SKILLS.iterdir() if (p / "SKILL.md").is_file())
    if args.skill:
        unknown = set(args.skill) - {s.name for s in skills}
        if unknown:
            parser.error(f"unknown skill(s): {', '.join(sorted(unknown))}")
        skills = [s for s in skills if s.name in args.skill]

    dests = [Path(TARGETS[t]).expanduser() for t in (args.target or [])]
    dests += [d.expanduser().resolve() for d in (args.dest or [])]
    if not dests:
        dests = [Path(TARGETS[t]).expanduser() for t in DEFAULT_TARGETS]

    for dest in dests:
        for skill in skills:
            if args.uninstall:
                msg = uninstall_one(skill, dest, force=args.force, dry=args.dry_run)
            else:
                msg = install_one(skill, dest, copy=args.copy, force=args.force, dry=args.dry_run)
            if msg:
                print(msg)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
