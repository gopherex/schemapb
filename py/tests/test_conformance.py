"""The conformance runner: identical results to the Go reference goldens."""

from __future__ import annotations

import json
from copy import deepcopy
from pathlib import Path
from typing import cast

import pytest

import schemapb as spb
from schemapb._gen.schemapb import (
    ErrorCode,
    ResolveReport,
    Schema,
    StructValue,
    ValidationError,
    ValidationResult,
)
from schemapb.value import NativeStruct

GOLDEN = Path(__file__).parent.parent.parent / "conformance" / "golden"


def golden(name: str) -> str:
    return (GOLDEN / name).read_text()


@pytest.fixture(scope="module")
def engine() -> spb.Engine:
    schema = Schema().from_json(golden("full-schema.json"))
    return spb.compile_schema(schema, formats={"x.nonempty": lambda v: v != ""})


def valid_input() -> spb.NativeStruct:
    return {
        "i64": "256",  # coerced
        "mail": "dba@corp.io",
        "token": "s3cret-token",
        "magic": b"\xde\xad",
        "replica_count": 1,
        "replicas": [{"name": "r1"}],
        "tablespaces": {"main": {"location": "/var/lib/ts", "ttl": "5m"}},
        "limits": {"cpu": 2, "mem": 4096},
        "ports": {"443": "https"},
        "labels": {"team": "storage", "env": "prod"},
        "backup": {"type": "s3", "bucket": "backups"},
        "data_volume": {"path": "/data"},
        "region": "somewhere-else",
        "endpoint_pair": ["db1", 5432],
    }


def broken_input() -> spb.NativeStruct:
    return {
        "f32": 0.25,
        "f64": float("-inf"),
        "i32": 5,
        "i64": 8,
        "u32": 3,
        "u64": 0,
        "pinned": False,
        "name": "Bad Name!",
        "mode": "legacy",
        "exact": "abcde",
        "mail": "not-an-email",
        "token": "short",
        "license": b"XX",
        "magic": b"\x00",
        "wal_level": "extreme",
        "cpu": 3,
        "timeout": "3h",
        "not_before": "2020-01-01T00:00:00Z",
        "replica_count": 2,
        "replicas": [{"name": "r1"}, {"name": "r1"}, {"weight": 2}],
        "logging": {"collector": True, "junk": 1},
        "tablespaces": {"bad": {}},
        "limits": {"cpu": -1, "mem": "lots", "Bad": 1},
        "ports": {"0": "", "22": "ssh", "x": "web"},
        "labels": {"bad": "UPPER", "nope": "forbidden"},
        "backup": {"type": "tape"},
        "data_volume": {"path": "/data", "size_gb": 0},
        "garbage": 1,
        "endpoint_pair": ["", "not-a-port"],
    }


def test_bakes_valid_input(engine: spb.Engine) -> None:
    outcome = spb.bake(engine, valid_input())
    hard = [e for e in outcome.result.errors if e.code != ErrorCode.RULE_VIOLATED]
    assert hard == []
    assert outcome.baked is not None
    want = StructValue().from_json(golden("full-baked.json"))
    got = outcome.baked.values
    assert got is not None
    assert sorted(got.fields) == sorted(want.fields)
    for name in want.fields:
        assert got.fields[name] == want.fields[name], name


def test_broken_input_errors(engine: spb.Engine) -> None:
    got = spb.validate(engine, broken_input())
    want = ValidationResult().from_json(golden("full-errors.json"))

    def key(e: spb.ValidationError) -> str:
        return f"{e.path}:{e.code!r}"

    assert [key(e) for e in got.errors] == [key(e) for e in want.errors]
    for g, w in zip(got.errors, want.errors, strict=True):
        assert g == w, f"{g.path}:{g.code!r}"


def test_rendered(engine: spb.Engine) -> None:
    outcome = spb.bake(engine, valid_input())
    assert outcome.baked is not None
    conf = spb.render_baked(engine, outcome.baked, "conf")
    report = spb.render_baked(engine, outcome.baked, "report")
    assert f"{conf}---\n{report}" == golden("full-rendered.txt")


def test_message_templates() -> None:
    want = json.loads(golden("messages.json"))
    got = {f"ERROR_CODE_{code.name}": tpl for code, tpl in spb.MESSAGE_TEMPLATES.items()}
    assert got == want


@pytest.mark.parametrize(
    "case", json.loads(golden("nested-ref-cases.json")), ids=lambda c: c["name"]
)
def test_nested_ref_conformance(case: dict[str, object]) -> None:
    e = spb.compile_schema(Schema().from_json(golden("nested-ref-schema.json")))
    wire_input = StructValue().from_json(json.dumps(case["input"]))
    outcome = e.bake(spb.struct_to_native(wire_input))
    assert outcome.result == ValidationResult().from_json(json.dumps(case["result"]))
    if "baked" not in case:
        assert outcome.baked is None
        return
    expected = StructValue().from_json(json.dumps(case["baked"]))
    assert outcome.baked is not None
    assert outcome.baked.values == expected
    resolved = spb.struct_to_native(wire_input)
    assert e.resolve(resolved) == []
    for values in (resolved, spb.struct_to_native(outcome.baked.values)):
        again = e.bake(values)
        assert again.result.errors == []
        assert again.baked is not None
        assert again.baked.values == expected


@pytest.mark.parametrize(
    "case", json.loads(golden("reserved-names.json"))["cases"], ids=lambda c: c["name"]
)
def test_reserved_names_conformance(case: dict[str, object]) -> None:
    doc = json.loads(golden("reserved-names.json"))
    e = spb.compile_schema(Schema().from_json(json.dumps(doc["schema"])))
    outcome = e.bake(spb.struct_to_native(StructValue().from_json(json.dumps(case["input"]))))
    assert outcome.result == ValidationResult().from_json(json.dumps(case["result"]))
    if "baked" not in case:
        assert outcome.baked is None
    else:
        assert outcome.baked is not None
        assert outcome.baked.values == StructValue().from_json(json.dumps(case["baked"]))


@pytest.mark.parametrize(
    "case", json.loads(golden("recursive-resolve.json")), ids=lambda c: c["name"]
)
def test_recursive_resolve_conformance(case: dict[str, object]) -> None:
    e = spb.compile_schema(Schema().from_json(json.dumps(case["schema"])))
    wire_input = StructValue().from_json(json.dumps(case["input"]))
    outcome = e.bake_detailed(spb.struct_to_native(wire_input))
    plain = e.bake(spb.struct_to_native(wire_input))
    assert plain.baked == outcome.baked
    assert plain.result == outcome.result
    for err in outcome.result.errors:
        err.message = ""
    assert outcome.result == ValidationResult().from_json(json.dumps(case["result"]))
    assert outcome.report == ResolveReport().from_json(json.dumps(case["report"]))
    if "baked" not in case:
        assert outcome.baked is None
    else:
        assert outcome.baked is not None
        assert outcome.baked.values == StructValue().from_json(json.dumps(case["baked"]))


@pytest.mark.parametrize(
    "case", json.loads(golden("object-default-errors.json")), ids=lambda c: c["name"]
)
def test_nonempty_object_default(case: dict[str, object]) -> None:
    with pytest.raises(spb.SchemaError):
        spb.compile_schema(Schema().from_json(json.dumps(case["schema"])))


def test_catalog_golden() -> None:
    doc = json.loads(golden("catalog.json"))
    catalog = doc["catalog"]
    for case in doc["cases"]:
        err = ValidationError().from_json(json.dumps(case["error"]))
        assert spb.message_key(err) == case["key"]
        assert spb.format_message(err, catalog) == case["message"]


def test_invalid_schema_golden() -> None:
    schema = Schema().from_json(golden("invalid-schema.json"))
    want = ValidationResult().from_json(golden("invalid-schema-errors.json"))
    got = spb.check_descriptor(schema)
    assert [(e.path, e.message) for e in got] == [(e.path, e.message) for e in want.errors]


@pytest.mark.parametrize(
    "case", json.loads(golden("field-mask.json"))["cases"], ids=lambda c: c["name"]
)
def test_partial_field_masks(case: dict[str, object]) -> None:
    schema = Schema().from_json(json.dumps(json.loads(golden("field-mask.json"))["schema"]))
    values = cast("NativeStruct", deepcopy(case["input"]))
    outcome = spb.compile_schema(schema).bake(values)
    if "path" not in case:
        assert outcome.baked is not None
        assert not outcome.result.errors
        assert values == case["input"]
    else:
        assert outcome.baked is None
        assert [(e.path, f"ERROR_CODE_{e.code.name}") for e in outcome.result.errors] == [
            (case["path"], case["code"])
        ]
