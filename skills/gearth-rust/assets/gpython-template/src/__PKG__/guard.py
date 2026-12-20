"""Verify required packet names exist on the active hotel build at connection_start."""

from __future__ import annotations

from typing import Iterable


def find_missing_packets(
    available_names: Iterable[str],
    required_names: Iterable[str],
) -> list[str]:
    known = set(available_names)
    return sorted(name for name in required_names if name not in known)
