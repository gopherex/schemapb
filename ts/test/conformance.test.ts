import { ResolveReportSchema } from "../src/gen/schemapb/runtime_pb.js";
/**
 * The conformance runner: parse the golden kitchen-sink schema, run the two
 * canonical inputs through this implementation, and require results
 * IDENTICAL to the Go reference goldens (proto equality for messages, byte
 * equality for rendered text, map equality for message templates).
 */

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fromJson, type JsonValue } from "@bufbuild/protobuf";
import { describe, expect, it } from "vitest";
import { bake, renderBaked } from "../src/bake.js";
import { checkDescriptor } from "../src/descriptor.js";
import { Engine } from "../src/engine.js";
import { ErrorCode, ValidationResultSchema } from "../src/gen/schemapb/errors_pb.js";
import { SchemaSchema } from "../src/gen/schemapb/schema_pb.js";
import { StructValueSchema } from "../src/gen/schemapb/value_pb.js";
import { messageTemplates } from "../src/messages.js";
import { templateName } from "../src/typed.js";
import { validate } from "../src/validate.js";
import { type NativeStruct, structToNative } from "../src/value.js";

const goldenDir = join(__dirname, "..", "..", "conformance", "golden");

function golden(name: string): string {
  return readFileSync(join(goldenDir, name), "utf8");
}

function goldenEngine(): Engine {
  const schema = fromJson(SchemaSchema, JSON.parse(golden("full-schema.json")));
  return Engine.compile(schema, {
    formats: { "x.nonempty": (v: string) => v !== "" },
  });
}

/** validInput mirrors go/schemapb/golden_test.go exactly. */
function validInput(): NativeStruct {
  return {
    i64: "256", // coerced
    mail: "dba@corp.io",
    token: "s3cret-token",
    magic: new Uint8Array([0xde, 0xad]),
    replica_count: 1n,
    replicas: [{ name: "r1" }],
    tablespaces: {
      main: { location: "/var/lib/ts", ttl: "5m" },
    },
    limits: { cpu: 2n, mem: 4096n },
    ports: { "443": "https" },
    labels: { team: "storage", env: "prod" },
    backup: { type: "s3", bucket: "backups" },
    data_volume: { path: "/data" },
    region: "somewhere-else",
    endpoint_pair: ["db1", 5432n],
  };
}

/** brokenInput mirrors go/schemapb/golden_test.go exactly. */
function brokenInput(): NativeStruct {
  return {
    f32: 0.25,
    f64: Number.NEGATIVE_INFINITY,
    i32: 5n,
    i64: 8n,
    u32: 3n,
    u64: 0n,
    pinned: false,
    name: "Bad Name!",
    mode: "legacy",
    exact: "abcde",
    mail: "not-an-email",
    token: "short",
    license: new TextEncoder().encode("XX"),
    magic: new Uint8Array([0x00]),
    wal_level: "extreme",
    cpu: 3n,
    timeout: "3h",
    not_before: "2020-01-01T00:00:00Z",
    replica_count: 2n,
    replicas: [{ name: "r1" }, { name: "r1" }, { weight: 2n }],
    logging: { collector: true, junk: 1n },
    tablespaces: { bad: {} },
    limits: { cpu: -1n, mem: "lots", Bad: 1n },
    ports: { "0": "", "22": "ssh", x: "web" },
    labels: { bad: "UPPER", nope: "forbidden" },
    backup: { type: "tape" },
    data_volume: { path: "/data", size_gb: 0n },
    garbage: 1n,
    endpoint_pair: ["", "not-a-port"],
  };
}

describe("conformance against Go goldens", () => {
  it("bakes the valid input into full-baked.json", () => {
    const e = goldenEngine();
    const outcome = bake(e, validInput());
    expect(outcome.result.errors.filter((x) => x.code !== ErrorCode.RULE_VIOLATED)).toEqual([]);
    expect(outcome.baked).toBeDefined();
    const want = fromJson(StructValueSchema, JSON.parse(golden("full-baked.json")));
    expect(outcome.baked?.values).toStrictEqual(want);
  });

  it("produces full-errors.json for the broken input", () => {
    const e = goldenEngine();
    const got = validate(e, brokenInput());
    const want = fromJson(ValidationResultSchema, JSON.parse(golden("full-errors.json")));
    expect(got.errors.map(errKey)).toEqual(want.errors.map(errKey));
    expect(got).toStrictEqual(want);
  });

  it("renders full-rendered.txt", () => {
    const e = goldenEngine();
    const outcome = bake(e, validInput());
    expect(outcome.baked).toBeDefined();
    if (outcome.baked === undefined) {
      return;
    }
    const conf = renderBaked(e, outcome.baked, templateName("conf"));
    const report = renderBaked(e, outcome.baked, templateName("report"));
    expect(`${conf}---\n${report}`).toBe(golden("full-rendered.txt"));
  });

  it("message templates match messages.json", () => {
    const want = JSON.parse(golden("messages.json")) as Record<string, string>;
    const got: Record<string, string> = {};
    for (const [code, tpl] of messageTemplates) {
      got[`ERROR_CODE_${ErrorCode[code]}`] = tpl;
    }
    expect(got).toEqual(want);
  });
});

function errKey(e: { path: string; code: ErrorCode }): string {
  return `${e.path}:${ErrorCode[e.code]}`;
}

// All ports consume the same typed inputs; no hand-maintained native mirrors.
const nestedRefCases = JSON.parse(golden("nested-ref-cases.json")) as {
  name: string;
  input: JsonValue;
  result: JsonValue;
  baked?: JsonValue;
}[];

describe("nested ref conformance", () => {
  for (const c of nestedRefCases) {
    it(c.name, () => {
      const e = Engine.compile(
        fromJson(SchemaSchema, JSON.parse(golden("nested-ref-schema.json"))),
      );
      const input = fromJson(StructValueSchema, c.input);
      const outcome = e.bake(structToNative(input));
      expect(outcome.result).toStrictEqual(fromJson(ValidationResultSchema, c.result));
      if (c.baked === undefined) {
        expect(outcome.baked).toBeUndefined();
        return;
      }
      const expected = fromJson(StructValueSchema, c.baked);
      expect(outcome.baked?.values).toStrictEqual(expected);
      const resolved = structToNative(input);
      expect(e.resolve(resolved)).toStrictEqual([]);
      for (const values of [resolved, structToNative(outcome.baked?.values)]) {
        const again = e.bake(values);
        expect(again.result.errors).toStrictEqual([]);
        expect(again.baked?.values).toStrictEqual(expected);
      }
    });
  }
});

const reservedNames = JSON.parse(golden("reserved-names.json")) as {
  schema: JsonValue;
  cases: { name: string; input: JsonValue; result: JsonValue; baked?: JsonValue }[];
};

describe("reserved-name conformance", () => {
  for (const c of reservedNames.cases) {
    it(c.name, () => {
      const e = Engine.compile(fromJson(SchemaSchema, reservedNames.schema));
      const outcome = e.bake(structToNative(fromJson(StructValueSchema, c.input)));
      expect(outcome.result).toStrictEqual(fromJson(ValidationResultSchema, c.result));
      if (c.baked === undefined) expect(outcome.baked).toBeUndefined();
      else expect(outcome.baked?.values).toStrictEqual(fromJson(StructValueSchema, c.baked));
    });
  }
});

const recursiveCases = JSON.parse(golden("recursive-resolve.json")) as {
  name: string;
  schema: JsonValue;
  input: JsonValue;
  result: JsonValue;
  report: JsonValue;
  baked?: JsonValue;
}[];
describe("recursive resolve and report conformance", () => {
  for (const c of recursiveCases)
    it(c.name, () => {
      const e = Engine.compile(fromJson(SchemaSchema, c.schema));
      const input = fromJson(StructValueSchema, c.input);
      const outcome = e.bakeDetailed(structToNative(input));
      const plain = e.bake(structToNative(input));
      expect(plain.baked).toStrictEqual(outcome.baked);
      expect(plain.result).toStrictEqual(outcome.result);
      for (const err of outcome.result.errors) err.message = "";
      expect(outcome.result).toStrictEqual(fromJson(ValidationResultSchema, c.result));
      expect(outcome.report).toStrictEqual(fromJson(ResolveReportSchema, c.report));
      if (c.baked === undefined) expect(outcome.baked).toBeUndefined();
      else expect(outcome.baked?.values).toStrictEqual(fromJson(StructValueSchema, c.baked));
    });
});

for (const c of JSON.parse(golden("object-default-errors.json")) as {
  name: string;
  schema: JsonValue;
}[]) {
  it(`rejects nonempty ${c.name} default`, () =>
    expect(() => Engine.compile(fromJson(SchemaSchema, c.schema))).toThrow());
}

it("empty object defaults own nested byte buffers", () => {
  const schema = fromJson(SchemaSchema, {
    id: { name: "ownership" },
    fields: [
      {
        name: "db",
        object: {
          default: {},
          schema: {
            fields: [
              {
                name: "payload",
                json: { default: { structValue: { fields: { blob: { bytesValue: "AQI=" } } } } },
              },
            ],
          },
        },
      },
    ],
  });
  const engine = Engine.compile(schema);
  const first: NativeStruct = {};
  expect(engine.resolve(first)).toEqual([]);
  const blob = ((first["db"] as NativeStruct)["payload"] as NativeStruct)["blob"] as Uint8Array;
  blob[0] = 9;
  const second: NativeStruct = {};
  expect(engine.resolve(second)).toEqual([]);
  expect(((second["db"] as NativeStruct)["payload"] as NativeStruct)["blob"]).toEqual(
    new Uint8Array([1, 2]),
  );
});

describe("descriptor parity", () => {
  it("reports the descriptor defects of invalid-schema.json like Go", () => {
    const schema = fromJson(SchemaSchema, JSON.parse(golden("invalid-schema.json")));
    const want = fromJson(ValidationResultSchema, JSON.parse(golden("invalid-schema-errors.json")));
    const got = checkDescriptor(schema).map((e) => [e.path, e.message]);
    expect(got).toEqual(want.errors.map((e) => [e.path, e.message]));
  });
});

const fieldMask = JSON.parse(golden("field-mask.json")) as {
  schema: JsonValue;
  cases: { name: string; input: NativeStruct; path?: string; code?: string }[];
};

describe("partial field masks", () => {
  for (const c of fieldMask.cases)
    it(c.name, () => {
      const e = Engine.compile(fromJson(SchemaSchema, fieldMask.schema));
      const values = structuredClone(c.input);
      const out = e.bake(values);
      if (c.path === undefined) {
        expect(out.result.errors).toEqual([]);
        expect(out.baked).toBeDefined();
        expect(values).toEqual(c.input);
      } else {
        expect(out.baked).toBeUndefined();
        expect(
          out.result.errors.map((err) => [err.path, `ERROR_CODE_${ErrorCode[err.code]}`]),
        ).toEqual([[c.path, c.code]]);
      }
    });
});
