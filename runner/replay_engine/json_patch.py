"""Complete RFC 6902 JSON Patch implementation (add, remove, replace, move, copy, test)."""

from __future__ import annotations

import copy
from typing import Any


class JsonPatchError(ValueError):
    """Raised when an RFC 6902 JSON Patch operation fails."""


def _unescape_token(token: str) -> str:
    return token.replace("~1", "/").replace("~0", "~")


def parse_pointer(pointer: str) -> list[str]:
    if pointer == "":
        return []
    if not pointer.startswith("/"):
        raise JsonPatchError(f"Invalid JSON Pointer (must start with '/'): {pointer!r}")
    return [_unescape_token(tok) for tok in pointer.split("/")[1:]]


def _resolve_parent(doc: Any, tokens: list[str]) -> tuple[Any, str]:
    if not tokens:
        raise JsonPatchError("Pointer refers to root document and has no parent")
    cur = doc
    for tok in tokens[:-1]:
        if isinstance(cur, dict):
            if tok not in cur:
                raise JsonPatchError(f"Missing object key {tok!r} along path")
            cur = cur[tok]
        elif isinstance(cur, list):
            try:
                idx = int(tok)
            except ValueError as exc:
                raise JsonPatchError(f"Expected list index, got {tok!r}") from exc
            if idx < 0 or idx >= len(cur):
                raise JsonPatchError(f"List index {idx} out of bounds")
            cur = cur[idx]
        else:
            raise JsonPatchError(f"Cannot traverse into primitive value at {tok!r}")
    return cur, tokens[-1]


def get_by_pointer(doc: Any, pointer: str) -> Any:
    tokens = parse_pointer(pointer)
    cur = doc
    for tok in tokens:
        if isinstance(cur, dict):
            if tok not in cur:
                raise JsonPatchError(f"Path {pointer!r} not found (missing key {tok!r})")
            cur = cur[tok]
        elif isinstance(cur, list):
            idx = int(tok)
            if idx < 0 or idx >= len(cur):
                raise JsonPatchError(f"Path {pointer!r} out of range")
            cur = cur[idx]
        else:
            raise JsonPatchError(f"Cannot traverse non-container at {tok!r}")
    return cur


def _op_add(doc: Any, pointer: str, value: Any) -> Any:
    tokens = parse_pointer(pointer)
    if not tokens:
        return copy.deepcopy(value)
    parent, key = _resolve_parent(doc, tokens)
    if isinstance(parent, dict):
        parent[key] = copy.deepcopy(value)
    elif isinstance(parent, list):
        if key == "-":
            parent.append(copy.deepcopy(value))
        else:
            idx = int(key)
            if idx < 0 or idx > len(parent):
                raise JsonPatchError(f"Add index {idx} out of bounds")
            parent.insert(idx, copy.deepcopy(value))
    else:
        raise JsonPatchError(f"Cannot add to non-container at {pointer!r}")
    return doc


def _op_remove(doc: Any, pointer: str) -> tuple[Any, Any]:
    tokens = parse_pointer(pointer)
    if not tokens:
        raise JsonPatchError("Cannot remove root document")
    parent, key = _resolve_parent(doc, tokens)
    if isinstance(parent, dict):
        if key not in parent:
            raise JsonPatchError(f"Key {key!r} does not exist at {pointer!r}")
        removed = parent.pop(key)
    elif isinstance(parent, list):
        idx = int(key)
        if idx < 0 or idx >= len(parent):
            raise JsonPatchError(f"Remove index {idx} out of bounds")
        removed = parent.pop(idx)
    else:
        raise JsonPatchError(f"Cannot remove from non-container at {pointer!r}")
    return doc, removed


def _op_replace(doc: Any, pointer: str, value: Any) -> Any:
    tokens = parse_pointer(pointer)
    if not tokens:
        return copy.deepcopy(value)
    parent, key = _resolve_parent(doc, tokens)
    if isinstance(parent, dict):
        if key not in parent:
            raise JsonPatchError(f"Cannot replace missing key {key!r} at {pointer!r}")
        parent[key] = copy.deepcopy(value)
    elif isinstance(parent, list):
        idx = int(key)
        if idx < 0 or idx >= len(parent):
            raise JsonPatchError(f"Replace index {idx} out of bounds")
        parent[idx] = copy.deepcopy(value)
    else:
        raise JsonPatchError(f"Cannot replace in non-container at {pointer!r}")
    return doc


def apply_json_patch(document: Any, operations: list[dict[str, Any]]) -> Any:
    """Applies RFC 6902 patch operations atomically to a deep copy of `document`."""
    doc = copy.deepcopy(document)
    for i, op_obj in enumerate(operations):
        if not isinstance(op_obj, dict) or "op" not in op_obj or "path" not in op_obj:
            raise JsonPatchError(f"Operation #{i} must have 'op' and 'path'")
        op = op_obj["op"]
        path = op_obj["path"]

        if op == "add":
            if "value" not in op_obj:
                raise JsonPatchError(f"Operation #{i} 'add' requires 'value'")
            doc = _op_add(doc, path, op_obj["value"])
        elif op == "remove":
            doc, _ = _op_remove(doc, path)
        elif op == "replace":
            if "value" not in op_obj:
                raise JsonPatchError(f"Operation #{i} 'replace' requires 'value'")
            doc = _op_replace(doc, path, op_obj["value"])
        elif op == "move":
            if "from" not in op_obj:
                raise JsonPatchError(f"Operation #{i} 'move' requires 'from'")
            doc, moved = _op_remove(doc, op_obj["from"])
            doc = _op_add(doc, path, moved)
        elif op == "copy":
            if "from" not in op_obj:
                raise JsonPatchError(f"Operation #{i} 'copy' requires 'from'")
            copied = get_by_pointer(doc, op_obj["from"])
            doc = _op_add(doc, path, copied)
        elif op == "test":
            if "value" not in op_obj:
                raise JsonPatchError(f"Operation #{i} 'test' requires 'value'")
            actual = get_by_pointer(doc, path)
            if actual != op_obj["value"]:
                raise JsonPatchError(
                    f"Operation #{i} 'test' failed at {path!r}: expected {op_obj['value']!r}, got {actual!r}"
                )
        else:
            raise JsonPatchError(f"Unsupported RFC 6902 op {op!r} at operation #{i}")
    return doc
