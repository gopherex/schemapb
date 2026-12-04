"""Schema DESCRIPTOR validation, mirroring the Go reference descriptor.go."""

from __future__ import annotations

import json
import re

from schemapb._gen.schemapb import (
    ErrorCode,
    Schema,
    SchemaField,
    SchemaFieldSeverity,
    ValidationError,
    ValidationResult,
)


class SchemaError(Exception):
    """A malformed schema descriptor (programmatic failure, principle 5)."""

    def __init__(self, errors: list[ValidationError]) -> None:
        text = "; ".join(e.message if e.path == "" else f"{e.path}: {e.message}" for e in errors)
        super().__init__(f"schemapb: invalid schema; {text}")
        self.result = ValidationResult(errors=errors)


def schema_err(path: str, msg: str) -> ValidationError:
    return ValidationError(
        path=path,
        code=ErrorCode.INVALID_SCHEMA,
        severity=SchemaFieldSeverity.ERROR,
        message=msg,
    )


def join_path(prefix: str, name: str) -> str:
    if name and not any(c in name for c in '.[]"\\'):
        return f"{prefix}.{name}" if prefix else name
    return prefix + "[" + json.dumps(name, ensure_ascii=False) + "]"


def nested_schemas(f: SchemaField) -> list[Schema]:
    out: list[Schema] = []
    if f.object is not None and f.object.schema is not None:
        out.append(f.object.schema)
    if f.one_of is not None:
        out.extend(f.one_of.variants.values())
    if f.map is not None and f.map.value_schema is not None:
        out.append(f.map.value_schema)
    # A map value_field walks as a synthetic one-field schema, so every
    # generic traversal (descriptor checks, expression/pattern/ref walkers)
    # sees inside it.
    if f.map is not None and f.map.value_field is not None:
        out.append(Schema(fields=[f.map.value_field]))
    # The key_field walks the same way: its patterns and rules compile.
    if f.map is not None and f.map.key_field is not None:
        out.append(Schema(fields=[f.map.key_field]))
    if f.list is not None:
        for it in f.list.items:
            out.extend(nested_schemas(it))
    return out


def check_descriptor(s: Schema) -> list[ValidationError]:
    errs: list[ValidationError] = []
    if s.id is None or s.id.name == "":
        errs.append(schema_err("id.name", "schema identity name is required"))
    errs.extend(_check_fields(s.fields, ""))
    for name, def_ in s.defs.items():
        errs.extend(_check_fields(def_.fields, f"$defs.{name}"))
    errs.extend(_check_ref_targets(s.fields, s.defs, ""))
    for name, def_ in s.defs.items():
        errs.extend(_check_ref_targets(def_.fields, s.defs, f"$defs.{name}"))
    return errs


# Field names are referenced by CEL expressions (when/computed/rules) and by
# schema paths (lookup): both require identifier names. A CEL reserved word is
# a valid name: `this` is a map, so an expression reaches the field by index
# (`this["in"]`, `"in" in this`).
_FIELD_NAME_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


def _check_fields(fields: list[SchemaField], prefix: str) -> list[ValidationError]:
    errs = _check_mask_links(fields, prefix)
    seen: set[str] = set()
    for f in fields:
        path = join_path(prefix, f.name)
        object_default = (
            f.object.default
            if f.object is not None
            else f.ref.default
            if f.ref is not None
            else None
        )
        if object_default is not None:
            if object_default.fields:
                errs.append(schema_err(path, "object default must be empty"))
            if f.immutable:
                errs.append(schema_err(path, "object default cannot be immutable"))

        if f.name == "":
            errs.append(schema_err(prefix, "field name is required"))
            continue
        if not _FIELD_NAME_RE.match(f.name):
            errs.append(
                schema_err(path, "field name must be an identifier ([A-Za-z_][A-Za-z0-9_]*)")
            )
        if f.name in seen:
            errs.append(schema_err(path, "duplicate field name"))
        seen.add(f.name)
        if _kind_case(f) is None:
            errs.append(schema_err(path, "field kind is required"))
            continue
        for i, r in enumerate(f.rules):
            if r.expr == "":
                errs.append(schema_err(path, f"rule[{i}]: empty expression"))
        if f.computed is not None and f.computed.expr == "":
            errs.append(schema_err(path, "computed field: empty expression"))
        if f.one_of is not None:
            if f.one_of.discriminator == "":
                errs.append(schema_err(path, "oneof field: discriminator is required"))
            if len(f.one_of.variants) == 0:
                errs.append(schema_err(path, "oneof field: at least one variant is required"))
        if f.ref is not None and f.ref.name is None and f.ref.id is None:
            errs.append(schema_err(path, "ref field: target is required"))
        if f.list is not None:
            if len(f.list.items) == 0:
                errs.append(
                    schema_err(path, "list field: at least one item definition is required")
                )
            if len(f.list.items) > 1 and (
                f.list.min_items is not None
                or f.list.max_items is not None
                or f.list.unique
                or (f.list.count_expr or "") != ""
            ):
                errs.append(
                    schema_err(
                        path,
                        "tuple list (multiple item definitions) cannot combine with"
                        " min_items/max_items/unique/count_expr",
                    ),
                )
        if f.choice is not None:
            ch = f.choice
            if not ch.open and len(ch.options) == 0 and (ch.options_expr or "") == "":
                errs.append(
                    schema_err(
                        path, "choice field: a closed choice requires options or options_expr"
                    ),
                )
            for i, o in enumerate(ch.options):
                if o.value is None:
                    errs.append(schema_err(path, f"choice option[{i}]: value is required"))
        if (
            f.map is not None
            and f.map.min_entries is not None
            and f.map.max_entries is not None
            and f.map.min_entries > f.map.max_entries
        ):
            errs.append(schema_err(path, "map field: min_entries must be <= max_entries"))
        if f.map is not None and f.map.value_schema is not None and f.map.value_field is not None:
            errs.append(
                schema_err(path, "map field: value_schema and value_field are mutually exclusive")
            )
        errs.extend(_check_map_key_kind(f, path))
        for child in nested_schemas(f):
            errs.extend(_check_fields(child.fields, path))
    return errs


def _check_map_key_kind(f: SchemaField, path: str) -> list[ValidationError]:
    if f.map is None or f.map.key_field is None:
        return []
    kinds = ("string", "choice", "int32", "int64", "uint32", "uint64", "bool")
    if any(getattr(f.map.key_field, kind) is not None for kind in kinds):
        return []
    return [
        schema_err(
            path,
            "map field: key_field kind must be string, choice, int32, int64, uint32,"
            " uint64 or bool",
        )
    ]


_KIND_ATTRS = (
    "float",
    "double",
    "int32",
    "int64",
    "uint32",
    "uint64",
    "bool",
    "string",
    "bytes",
    "choice",
    "duration",
    "timestamp",
    "list",
    "object",
    "map",
    "one_of",
    "ref",
    "computed",
    "json",
)


def _kind_case(f: SchemaField) -> str | None:
    for attr in _KIND_ATTRS:
        if getattr(f, attr) is not None:
            return attr
    return None


def _check_ref_targets(
    fields: list[SchemaField],
    root_defs: dict[str, Schema],
    prefix: str,
) -> list[ValidationError]:
    errs: list[ValidationError] = []
    for f in fields:
        path = join_path(prefix, f.name)
        if (
            f.ref is not None
            and f.ref.id is None
            and (f.ref.name or "") != ""
            and f.ref.name not in root_defs
        ):
            errs.append(schema_err(path, f'ref "{f.ref.name}" is not defined in schema defs'))
        if f.list is not None:
            errs.extend(_check_ref_targets(f.list.items, root_defs, f"{path}[]"))
            continue
        for child in nested_schemas(f):
            errs.extend(_check_ref_targets(child.fields, root_defs, path))
    return errs


def _mutates_mask(f: SchemaField) -> bool:
    return bool(f.when or f.normalize or f.computed is not None or f.immutable)


def _check_mask_links(fields: list[SchemaField], prefix: str) -> list[ValidationError]:
    errors: list[ValidationError] = []
    targets: set[str] = set()
    for mask in fields:
        name = mask.mask_of
        if name is None:
            continue
        path = join_path(prefix, mask.name)
        target = next((f for f in fields if f.name == name), None)
        items = mask.list.items if mask.list is not None else []
        if (
            len(items) != 1
            or items[0].string is None
            or _mutates_mask(mask)
            or _mutates_mask(items[0])
        ):
            errors.append(schema_err(path, "mask_of requires a stable list of strings"))
        elif target is None or (target.object is None and target.ref is None):
            errors.append(schema_err(path, "mask_of must name a sibling object"))
        elif name in targets:
            errors.append(schema_err(path, "only one mask may name a target"))
        else:
            targets.add(name)
    return errors
