import { create } from "@bufbuild/protobuf";
import { refDefKey } from "./compute.js";
import { joinPath } from "./descriptor.js";
import type { ValidationError } from "./gen/schemapb/errors_pb.js";
import { ErrorCode, ValidationErrorSchema } from "./gen/schemapb/errors_pb.js";
import type { Schema, Schema_Field } from "./gen/schemapb/schema_pb.js";
import {
  Schema_Field_JsonSchema,
  Schema_Field_ObjectSchema,
  Schema_Field_Severity,
  Schema_FieldSchema,
  SchemaSchema,
} from "./gen/schemapb/schema_pb.js";
import { renderMessage } from "./messages.js";
import { readMapKey } from "./validate.js";
import type { Native, NativeStruct } from "./value.js";
import { isNativeStruct } from "./value.js";

type Segment = { name: string; quoted: boolean };
type Selection = { field: Schema_Field; whole: boolean; children: Map<string, Selection> };

function parsePath(path: string): Segment[] | undefined {
  const result: Segment[] = [];
  const segments = /(?:([A-Za-z_][A-Za-z0-9_]*)|`((?:[^`\\]|\\[`\\])*)`)(\.|$)/y;
  while (segments.lastIndex < path.length) {
    const token = segments.exec(path);
    if (token === null) return undefined;
    const [, identifier, key, separator] = token;
    if (separator === "." && segments.lastIndex === path.length) return undefined;
    if (result.length === 100) return undefined;
    result.push({
      name: identifier ?? (key ?? "").replace(/\\([`\\])/g, "$1"),
      quoted: identifier === undefined,
    });
  }
  return result.length > 0 ? result : undefined;
}

function objectSchema(f: Schema_Field, defs: Record<string, Schema>): Schema | undefined {
  if (f.kind.case === "object") return f.kind.value.schema;
  if (f.kind.case === "ref") {
    const key = refDefKey(f.kind.value);
    if (Object.hasOwn(defs, key)) return defs[key];
  }
  return undefined;
}

function object(
  name: string,
  fields: Schema_Field[],
  required: boolean,
  source?: Schema,
  secret = false,
): Schema_Field {
  const schema = create(SchemaSchema, { fields, coerce: source?.coerce ?? false });
  return create(Schema_FieldSchema, {
    name,
    required,
    secret,
    kind: {
      case: "object",
      value: create(Schema_Field_ObjectSchema, { schema }),
    },
  });
}

function opaque(name: string): Schema_Field {
  return create(Schema_FieldSchema, {
    name,
    nullable: true,
    kind: {
      case: "json",
      value: create(Schema_Field_JsonSchema),
    },
  });
}

function childField(
  field: Schema_Field,
  segment: Segment,
  defs: Record<string, Schema>,
): Schema_Field | undefined {
  if (field.kind.case === "map") {
    const m = field.kind.value;
    if (m.keyField && readMapKey(m.keyField, segment.name) === undefined) return undefined;
    if (m.valueField) return m.valueField;
    if (m.valueSchema)
      return create(Schema_FieldSchema, {
        name: segment.name,
        kind: {
          case: "object",
          value: create(Schema_Field_ObjectSchema, { schema: m.valueSchema }),
        },
      });
    return opaque(segment.name);
  }
  return segment.quoted
    ? undefined
    : objectSchema(field, defs)?.fields.find((x) => x.name === segment.name);
}

function maskFor(
  field: Schema_Field,
  paths: Native | undefined,
  defs: Record<string, Schema>,
): Selection | undefined {
  if (!Array.isArray(paths) || paths.length === 0) return undefined;
  const root: Selection = {
    field,
    whole: paths.length === 1 && paths[0] === "*",
    children: new Map(),
  };
  if (root.whole) return root;
  for (const path of paths) {
    if (typeof path !== "string") return undefined;
    const segments = parsePath(path);
    if (!segments) return undefined;
    let node = root;
    for (const segment of segments) {
      const f = childField(node.field, segment, defs);
      if (!f) return undefined;
      const child = node.children.get(segment.name) ?? {
        field: f,
        whole: false,
        children: new Map(),
      };
      node.children.set(segment.name, child);
      node = child;
    }
    node.whole = true;
  }
  return root;
}

function failure(path: string, code: ErrorCode, constraint: string): ValidationError {
  return create(ValidationErrorSchema, {
    path,
    code,
    constraint,
    message: renderMessage(code, undefined, undefined),
    severity: Schema_Field_Severity.ERROR,
  });
}

function project(
  node: Selection,
  name: string,
  path: string,
  value: Native | undefined,
  resource: boolean,
  defs: Record<string, Schema>,
  errors: ValidationError[],
): Schema_Field {
  const f = node.field;
  if (node.whole) {
    if (resource && (value === undefined || !isNativeStruct(value)))
      return object(name, [], f.required);
    if (value === undefined && !resource) {
      if (f.required) errors.push(failure(path, ErrorCode.REQUIRED_MISSING, "required"));
      return opaque(name);
    }
    return f.name === name ? f : { ...f, name };
  }
  const scope = value !== undefined && isNativeStruct(value) ? value : undefined;
  const fields: Schema_Field[] = [];
  if (scope !== undefined || (!resource && value === undefined)) {
    for (const key of [...node.children.keys()].sort()) {
      const child = node.children.get(key);
      if (child)
        fields.push(
          project(
            child,
            key,
            joinPath(path, key),
            scope && Object.hasOwn(scope, key) ? scope[key] : undefined,
            false,
            defs,
            errors,
          ),
        );
    }
  }
  return object(name, fields, resource && f.required, objectSchema(f, defs), f.secret);
}

export function maskedFields(
  fields: Schema_Field[],
  scope: NativeStruct,
  prefix: string,
  defs: Record<string, Schema>,
): { fields: Schema_Field[]; errors: ValidationError[] } {
  let projected: Schema_Field[] | undefined;
  const errors: ValidationError[] = [];
  fields.forEach((mask, i) => {
    if (!mask.maskOf) return;
    const j = fields.findIndex((field) => field.name === mask.maskOf);
    const target = fields[j];
    if (!target) return;
    projected ??= fields.slice();
    const node = maskFor(
      target,
      Object.hasOwn(scope, mask.name) ? scope[mask.name] : undefined,
      defs,
    );
    if (!node) {
      errors.push(failure(joinPath(prefix, mask.name), ErrorCode.INVALID_FIELD_MASK, "mask_of"));
      projected[i] = opaque(mask.name);
      projected[j] = opaque(target.name);
      return;
    }
    projected[j] = project(
      node,
      target.name,
      joinPath(prefix, target.name),
      Object.hasOwn(scope, target.name) ? scope[target.name] : undefined,
      true,
      defs,
      errors,
    );
  });
  return { fields: projected ?? fields, errors };
}
