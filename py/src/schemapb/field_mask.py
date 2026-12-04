"""Field-mask paths and projected schemas for partial updates."""

from __future__ import annotations

import dataclasses
import re
from dataclasses import dataclass, field
from typing import TYPE_CHECKING

from schemapb._gen.schemapb import (
    ErrorCode,
    Schema,
    SchemaField,
    SchemaFieldJson,
    SchemaFieldObject,
    SchemaFieldRef,
    SchemaFieldSeverity,
    ValidationError,
)
from schemapb.descriptor import join_path

if TYPE_CHECKING:
    from schemapb.value import Native, NativeStruct

_MAX_MASK_DEPTH = 100
_SEGMENT = re.compile(r"(?:([A-Za-z_][A-Za-z0-9_]*)|`((?:[^`\\]|\\[`\\])*)`)(\.|$)")


@dataclass
class _Node:
    field: SchemaField
    whole: bool = False
    children: dict[str, _Node] = field(default_factory=dict)


def _parse_path(path: str) -> list[tuple[str, bool]] | None:
    result: list[tuple[str, bool]] = []
    offset = 0
    while offset < len(path):
        match = _SEGMENT.match(path, offset)
        if match is None:
            return None
        identifier, key, separator = match.groups()
        offset = match.end()
        if separator == "." and offset == len(path):
            return None
        quoted = identifier is None
        if len(result) == _MAX_MASK_DEPTH:
            return None
        result.append((re.sub(r"\\([`\\])", r"\1", key or "") if quoted else identifier, quoted))
    return result or None


def _schema(f: SchemaField, defs: dict[str, Schema]) -> Schema | None:
    if f.object is not None:
        return f.object.schema
    if f.ref is not None:
        return defs.get(ref_def_key(f.ref))
    return None


def _opaque(name: str) -> SchemaField:
    return SchemaField(name=name, json=SchemaFieldJson(), nullable=True)


def _child(f: SchemaField, key: str, quoted: bool, defs: dict[str, Schema]) -> SchemaField | None:
    m = f.map
    if m is not None:
        if m.key_field is not None and not read_map_key(m.key_field, key)[0]:
            return None
        if m.value_field is not None:
            return m.value_field
        if m.value_schema is not None:
            return SchemaField(name=key, object=SchemaFieldObject(schema=m.value_schema))
        return _opaque(key)
    obj = _schema(f, defs)
    if obj is None or quoted:
        return None
    return next((child for child in obj.fields if child.name == key), None)


def _mask_for(f: SchemaField, value: Native, defs: dict[str, Schema]) -> _Node | None:
    if not isinstance(value, list) or not value:
        return None
    root = _Node(f)
    if value == ["*"]:
        root.whole = True
        return root
    for path in value:
        segments = _parse_path(path) if isinstance(path, str) else None
        if segments is None:
            return None
        node = root
        for key, quoted in segments:
            child = _child(node.field, key, quoted, defs)
            if child is None:
                return None
            node = node.children.setdefault(key, _Node(child))
        node.whole = True
    return root


def _failure(path: str, code: ErrorCode, constraint: str) -> ValidationError:
    return ValidationError(
        path=path,
        code=code,
        constraint=constraint,
        severity=SchemaFieldSeverity.ERROR,
    )


@dataclass
class _Projection:
    defs: dict[str, Schema]
    errors: list[ValidationError] = field(default_factory=list)

    def project(
        self, node: _Node, name: str, prefix: str, parent: NativeStruct, *, resource: bool
    ) -> SchemaField:
        f = node.field
        path = join_path(prefix, name)
        present = name in parent
        value = parent.get(name)
        if node.whole:
            if resource and not isinstance(value, dict):
                return SchemaField(
                    name=name, required=f.required, object=SchemaFieldObject(schema=Schema())
                )
            if not present and not resource:
                if f.required:
                    self.errors.append(_failure(path, ErrorCode.REQUIRED_MISSING, "required"))
                return _opaque(name)
            return f if f.name == name else dataclasses.replace(f, name=name)
        scope = value if isinstance(value, dict) else {}
        fields = []
        if isinstance(value, dict) or (not present and not resource):
            fields = [
                self.project(node.children[key], key, path, scope, resource=False)
                for key in sorted(node.children)
            ]
        original = _schema(f, self.defs)
        return SchemaField(
            name=name,
            required=resource and f.required,
            secret=f.secret,
            object=SchemaFieldObject(
                schema=Schema(fields=fields, coerce=bool(original and original.coerce))
            ),
        )


def masked_fields(
    fields: list[SchemaField], scope: NativeStruct, prefix: str, defs: dict[str, Schema]
) -> tuple[list[SchemaField], list[ValidationError]]:
    projected: list[SchemaField] | None = None
    projection = _Projection(defs)
    for i, mask in enumerate(fields):
        if not mask.mask_of:
            continue
        for j, target in enumerate(fields):
            if target.name != mask.mask_of:
                continue
            if projected is None:
                projected = fields.copy()
            node = _mask_for(target, scope.get(mask.name), defs)
            if node is None:
                projection.errors.append(
                    _failure(join_path(prefix, mask.name), ErrorCode.INVALID_FIELD_MASK, "mask_of")
                )
                projected[i], projected[j] = _opaque(mask.name), _opaque(target.name)
            else:
                projected[j] = projection.project(node, target.name, prefix, scope, resource=True)
            break
    return projected if projected is not None else fields, projection.errors


def ref_def_key(ref: SchemaFieldRef) -> str:
    if ref.id is not None:
        return f"{ref.id.namespace}\x00{ref.id.name}\x00{ref.id.version}"
    return ref.name or ""


_MAX_INT_KEY_LEN = 21

_KEY_INT_RANGES = {
    "int32": (-(1 << 31), (1 << 31) - 1),
    "int64": (-(1 << 63), (1 << 63) - 1),
    "uint32": (0, (1 << 32) - 1),
    "uint64": (0, (1 << 64) - 1),
}


def read_map_key(key_field: SchemaField, key: str) -> tuple[bool, Native]:
    """Reads a wire key as key_field's kind (see Map.key_field)."""
    if key_field.string is not None or key_field.choice is not None:
        return True, key
    if key_field.bool is not None:
        if key in ("true", "false"):
            return True, key == "true"
        return False, None
    kind = map_key_kind(key_field)
    bounds = _KEY_INT_RANGES.get(kind)
    if bounds is None:
        return False, None
    # A 64-bit integer has at most 20 digits plus a sign: longer keys never
    # fit, and int() on thousands of digits raises (CPython's digit limit).
    if (
        len(key) > _MAX_INT_KEY_LEN
        or not re.fullmatch(r"[+-]?[0-9]+", key)
        or (kind.startswith("uint") and key.startswith("-"))
    ):
        return False, None
    n = int(key)
    return (bounds[0] <= n <= bounds[1]), n


def map_key_kind(key_field: SchemaField) -> str:
    for kind in ("int32", "int64", "uint32", "uint64", "bool"):
        if getattr(key_field, kind) is not None:
            return kind
    return "string"
