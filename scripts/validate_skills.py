#!/usr/bin/env python3
"""Validate skills under skills/ against agentskills.io rules and run tool self-tests."""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SKILLS = ROOT / "skills"
ALLOWED_KEYS = {"name", "description", "license", "compatibility", "metadata", "allowed-tools"}
NAME_RE = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
JUNK_NAMES = {".DS_Store", "Thumbs.db", ".env"}
SECRET_RE = re.compile(
    r"(?:ghp_[A-Za-z0-9]{36}|sk-[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|-----BEGIN (?:RSA |EC )?PRIVATE KEY-----)"
)
SELFTESTS = [
    ("gearth-rust", ["scripts/packet_tool.py", "selftest"], "OK"),
    ("gearth-rust", ["scripts/fake_gearth.py", "--selftest"], "OK"),
    ("gearth-rust", ["scripts/scaffold.py", "--selftest"], "OK"),
]


def parse_frontmatter(text: str) -> tuple[dict[str, str], list[str]]:
    text = text.replace("\r\n", "\n")
    if not text.startswith("---\n"):
        return {}, ["SKILL.md must start with '---' frontmatter"]
    end = text.find("\n---", 4)
    if end == -1:
        return {}, ["frontmatter is not closed with '---'"]
    keys: dict[str, str] = {}
    errors: list[str] = []
    block = text[4:end].splitlines()
    current_block_key: str | None = None
    for line in block:
        if current_block_key is not None:
            if line.startswith((" ", "\t")):
                prev = keys.get(current_block_key, "")
                piece = line.strip()
                keys[current_block_key] = f"{prev} {piece}".strip() if prev else piece
                continue
            current_block_key = None
        if not line.strip() or line.startswith((" ", "\t", "#")):
            continue
        key, sep, value = line.partition(":")
        if not sep:
            errors.append(f"invalid frontmatter line: {line[:60]}")
            continue
        key = key.strip()
        value = value.strip()
        if value in (">", ">-", "|", "|-"):
            keys[key] = ""
            current_block_key = key
            continue
        if value and not value.startswith(("'", '"')) and ": " in value:
            errors.append(f"{key}: unquoted ': ' breaks strict YAML")
        keys[key] = value.strip("'\"")
    return keys, errors


def check_metadata(text: str) -> list[str]:
    text = text.replace("\r\n", "\n")
    end = text.find("\n---", 4)
    if end == -1:
        return []
    problems: list[str] = []
    inside = False
    for line in text[4:end].splitlines():
        if line.startswith("metadata:"):
            inside = True
            continue
        if inside and line and not line.startswith((" ", "\t")):
            inside = False
        if inside and line.strip():
            key, _, value = line.strip().partition(":")
            value = value.strip()
            if not value:
                problems.append(f"metadata.{key} must be a string value")
            elif re.fullmatch(r"-?\d+(\.\d+)?|true|false|null|\d{4}-\d{2}-\d{2}", value):
                problems.append(f"metadata.{key}: quote {value!r} so it stays a string")
    return problems


def check_skill(path: Path, run_tests: bool) -> list[str]:
    errors: list[str] = []
    skill_md = path / "SKILL.md"
    if not skill_md.is_file():
        return [f"{path.name}: missing SKILL.md"]
    text = skill_md.read_text("utf-8")
    keys, fm_errors = parse_frontmatter(text)
    errors += [f"{path.name}: {e}" for e in fm_errors]
    for extra in sorted(set(keys) - ALLOWED_KEYS):
        errors.append(f"{path.name}: frontmatter key {extra!r} is not allowed")

    name = keys.get("name", "")
    desc = keys.get("description", "")
    if name != path.name:
        errors.append(f"{path.name}: name {name!r} must match folder name")
    if not NAME_RE.match(name) or len(name) > 64:
        errors.append(f"{path.name}: name must be lowercase-hyphenated (<= 64 chars)")
    if not desc or len(desc) > 1024 or "<" in desc or ">" in desc:
        errors.append(f"{path.name}: description must be 1-1024 chars without angle brackets")
    compat = keys.get("compatibility")
    if compat is not None and not (1 <= len(compat) <= 500):
        errors.append(f"{path.name}: compatibility must be 1-500 chars")
    errors += [f"{path.name}: {e}" for e in check_metadata(text)]

    line_count = text.count("\n")
    if line_count > 500:
        errors.append(f"{path.name}: SKILL.md has {line_count} lines (keep under 500)")

    for ref in sorted(set(re.findall(r"`((?:references|scripts|assets)/[^`\s*]+?)`", text))):
        rel = ref.split(" ")[0]
        if not (path / rel).exists():
            errors.append(f"{path.name}: SKILL.md references missing path {rel}")

    for item in path.rglob("*"):
        if item.name in JUNK_NAMES:
            errors.append(f"{path.name}: remove junk file {item.relative_to(path)}")
        elif item.is_file() and item.suffix in {".md", ".py", ".ts", ".toml", ".json", ".rs"}:
            if SECRET_RE.search(item.read_text("utf-8", errors="replace")):
                errors.append(f"{path.name}: possible secret detected in {item.relative_to(path)}")

    if run_tests:
        for skill_name, cmd_args, expected in SELFTESTS:
            if skill_name != path.name:
                continue
            proc = subprocess.run(
                [sys.executable, *cmd_args],
                cwd=path,
                capture_output=True,
                text=True,
                timeout=120,
            )
            if proc.returncode != 0 or expected not in proc.stdout:
                errors.append(
                    f"{path.name}: {' '.join(cmd_args)} failed (rc={proc.returncode}):\n"
                    f"{proc.stdout}{proc.stderr}"
                )
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--no-run", action="store_true", help="Skip running script self-tests")
    args = parser.parse_args(argv)

    skills = sorted(p for p in SKILLS.iterdir() if p.is_dir() and not p.name.startswith("."))
    all_errors: list[str] = []
    for skill in skills:
        errs = check_skill(skill, run_tests=not args.no_run)
        print(f"{'ok  ' if not errs else 'FAIL'} {skill.name}")
        for err in errs:
            print(f"  - {err}")
        all_errors.extend(errs)
    print(f"{len(skills)} skill(s), {len(all_errors)} problem(s)")
    return 1 if all_errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
