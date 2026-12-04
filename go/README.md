# schemapb (Go)

Go **reference implementation** of the schemapb contract: a runtime,
proto-defined form/config schema descriptor with validation, CEL-computed
values and Mustache rendering. This implementation writes the cross-language
conformance goldens (`conformance/golden` in the repository root) that the
TypeScript, Python and Rust implementations must reproduce.

## Install

```sh
go get github.com/gopherex/schemapb/go@latest
```

Requires Go ≥ the version in `go.mod`. Runtime dependencies:
`google.golang.org/protobuf`, `github.com/google/cel-go`,
`github.com/cbroglie/mustache`, `golang.org/x/mod/semver`.

## Quickstart

```go
import spb "github.com/gopherex/schemapb/go/schemapb"

// Identity is declared once and reused (typed domains, opaque semver).
id := spb.ID("shared", "service", spb.Ver(1, 0, 0))

schema := spb.NewSchema(id).
	Fields(
		spb.Str("name").Required().MinLen(1),
		spb.Int64("replicas").Default(1).Gte(1).Lte(9),
		spb.Computed("memory_mb", "root.replicas * 256"),
	).
	Template("conf", "{{values.name}}: {{values.memory_mb}}MB").
	MustBuild()

engine, err := spb.Compile(schema,
	spb.WithFormats(myFormats),   // extend the core format registry
	spb.WithCostLimit(1_000_000), // cap CEL evaluation cost
)

res := engine.Validate(values)             // *ValidationResult — errors as data
values, res = engine.Resolve(values)       // defaults, coercion, computed
baked, res, err := engine.Bake(values)     // canonical *Baked snapshot
text, err := engine.Render("conf", values) // Mustache from the schema
```

`Reflect` / `ReflectType[T]` turn an existing Go type into a Schema (json
tags for names, the go-playground/validator vocabulary for constraints,
`WithType` for domain-type overrides) — see the package docs.

Struct sections are optional by default. A value (non-pointer) struct field
reflects as an Object with an implicit empty default, exactly as if tagged
`schemapb:"default={}"`: an absent section is materialized and its inner
defaults apply, and a missing required inner field is reported at its own
path (`db.host`), not at the section. This makes validation more permissive
than before, when every value struct section was required. Add
`validate:"required"` to require the section itself; an explicit `schemapb`
tag still overrides the implicit default (an `immutable` section keeps the
old required, default-less shape). Pointer sections (`*T`) are unchanged:
optional, nullable, not materialized.

`example_test.go` walks the entire public API (builders, registry + `Link`,
`Choice`, `OneOf`, `Ref`, tuples, secrets, merge) in one runnable example.

## Protobuf enums

Collection tags follow the validator's grammar. Keys before `dive` constrain the
list or map itself, keys after it each item or map value, and a
`dive,keys,...,endkeys` group each map key:

```go
Tags     []string        `json:"tags" validate:"unique"`                    // List.unique
Modes    []string        `json:"modes" validate:"min=1,dive,oneof=fast safe"` // 1+ items, each a Choice
Features map[Feature]bool `json:"features" validate:"dive,keys,oneof=calls chat,endkeys"`
```

`min`/`max` count items or map entries. `unique` compares whole items, so a
list of structs is unique only when entire items repeat. For "each key once"
model a map: its `keys` group becomes `Map.key_field`, and `oneof` there closes
the key set, refused at validation. `unique=Field` and `unique` on a map have no
schema equivalent and fail reflection.

Generated protobuf enum types reflect as integer `Choice` fields automatically,
including `[]MyEnum`, `[N]MyEnum`, pointers and `map[string]MyEnum`. Each option
contains the enum number and the value name from its protobuf descriptor as its
label. Numeric aliases use the first declared name. Unknown numbers are rejected;
use `WithType` to choose a different schema or application-specific labels.

For hand-built schemas, `Enum("mode", pb.Mode(0).Descriptor())` returns a Choice
builder. Reflection preserves numeric `validate:"oneof=1 2"` restrictions and
accepts `schemapb:"default=2"` for a declared integer option. Elements of an enum
list need no tags: their options come from their type's descriptor.

With coercion enabled (`Reflect` enables it), `"2"` selects integer option `2`;
an explicit string option `"2"` takes priority. Enum names/labels are for display,
not input aliases. The same behavior applies to collection elements. Integer
choices bake with the matching option's wire type. Dynamic `options_expr` choices
do not infer conversion targets from static options.

## Reflection attributes

The `schemapb` struct tag applies protobuf attributes to the reflected field:

```go
type Config struct {
    Token   string        `json:"token" schemapb:"secret=true;default=token"`
    Workers int32         `json:"workers" schemapb:"default=4;gte=1;lte=64"`
    Timeout time.Duration `json:"timeout" schemapb:"default=30s"`
    Enabled bool          `json:"enabled" schemapb:"default=false"`
    Rate    float64       `json:"rate" schemapb:"default=50;gt=0;finite=true"`
}
```

`finite=true` (builder: `schemapb.Double("rate").Finite()`) rejects NaN and
the infinities on a float/double field; bounds (`gt`, `lte`, ...) always
reject NaN, an infinity only the bound on its side.

A field's kind follows how `encoding/json` writes its type: `time.Time` is a
timestamp and `time.Duration` a duration; any other `json.Marshaler` is JSON;
otherwise an `encoding.TextMarshaler` (value or pointer receiver) is a string,
so a `uuid.UUID` is a string, not 16 bytes. The rule holds for list and map
items and for the root type. `WithType` and a `SchemaWrapper`'s inner type
take precedence; `SchemaFieldConfigurer` decorates the resulting field.

Attributes are discovered from protobuf descriptors. Common attributes such
as `secret`, `required`, `description`, `normalize` and `rules` address the
field; attributes such as `default`, `gte`, `pattern` and `min_len` address
its active kind. Both protobuf snake_case and JSON lowerCamelCase names are
accepted. Unknown attributes, duplicate names, invalid values, and attempts
to change `name` or the field kind fail reflection. List/Map defaults
remain unsupported. Object/Ref accept only `default={}` to create an absent
active section and apply child defaults. Nonempty object defaults are rejected.

Assignments are separated by `;`. Strings can be bare (`default=` is a
present empty string) or JSON quoted. Quote strings containing separators or
unbalanced brackets: `schemapb:"default=\"a;b\""`. Bytes use base64; enums use
protobuf names. Duration attributes accept Go durations such as `1m30s` or
protobuf duration strings; timestamps use RFC 3339. Repeated fields, maps
and message attributes use protoJSON, for example:

```go
Mode string `json:"mode" validate:"oneof=fast safe" schemapb:"default={\"stringValue\":\"safe\"}"`
Name string `json:"name" schemapb:"rules=[{\"expr\":\"this != ''\",\"message\":\"required\"}]"`
```

Precedence is type inference / `WithType`, existing `json` / `validate` /
`desc` / `pattern` tags, the `schemapb` tag, then `WithFieldTags` callbacks in
option order. Callbacks receive the original `reflect.StructField` and an
owned mutable `*Schema_Field`, including for nested struct fields. Skipped
fields and flattened embedded wrappers do not invoke callbacks. Type
override templates are cloned before decoration.

Project tag conventions can be added without changing this library:

```go
spb.WithFieldTags(func(sf reflect.StructField, field *spb.Schema_Field) error {
    if value, present := sf.Tag.Lookup("default"); present {
        return spb.SetFieldAttribute(field, "default", value)
    }
    return nil
})
```

`SetFieldAttribute` uses the same descriptor-driven conversion as the tag.
Setting one attribute replaces it and preserves sibling attributes; failure
leaves the field unchanged. Defaults apply to absent keys, not explicit
zero/false/empty values. Preserve key presence while merging input layers.

## Resolution and reports

Coercion and normalization apply recursively to scalar and container values
in lists, tuples and maps, including Ref and OneOf. Object and Ref builders
support `DefaultEmpty()`; the equivalent reflection tag is
`schemapb:"default={}"`, which reflection also applies implicitly to value
struct fields. Explicit null is preserved and checked against nullable.

```go
baked, validation, report, err := schema.BakeDetailed(input)
// report.Events carries Path, PathSegments and Operation, without values.
```

BakeDetailed executes normalize once, like Bake, and returns a partial
report even when validation fails. Validation errors also expose
`PathSegments`; map keys containing dots use quoted display paths such as
`tenants["customer.a"].timeout`.

Numeric fields accept `json.Number` without enabling Coerce, including
nested collection entries. Use `json.Decoder.UseNumber()` to retain JSON
integer precision. Integer conversion is exact and range checked; float
parsing rounds directly to the target precision and rejects overflow.

See [the resolution contract](../docs/RESOLUTION.md) for presence, reports,
path escaping and numeric conversion details.

## Decoding typed snapshots

```go
var cfg Config
if err := baked.Decode(&cfg); err != nil {
    return err
}
// A standalone *StructValue has the same Decode method.
```

Decode reads typed protobuf values directly into structs, string-keyed maps
or empty interfaces. It follows Reflect's JSON names and embedded-field
mapping, supports pointers, named scalars, nested lists/maps, fixed arrays,
bytes, `time.Duration`, and `time.Time`. Integers remain exact; numeric
conversions follow the shared `value-as.json` contract. Strings are not
implicitly parsed. Unknown or ambiguous destination fields, wrong kinds,
wrong array lengths, overflow, and precision loss return `*DecodeError`
with a field/index path. Null requires a pointer, map, slice or interface.

The target must be a non-nil pointer. Decode builds a fresh value and replaces
the target only on success, without aliasing wire buffers or existing target
containers. Missing fields become zero; defaults and validation belong to
Resolve/Bake. Nil snapshots are errors. Custom `json.Unmarshaler` and
`encoding.TextUnmarshaler` implementations run on fresh destination values
(text hooks require a wire string). Only explicit JSON hooks/RawMessage use
JSON for their subtree. Native time types are handled before custom hooks.
Decode errors omit source values and custom-hook error payloads.

`List(Ref(...))` resolves each present element before its validation rules:
defaults, inherited coercion, normalization and computed fields apply inside
the referenced schema. Bake preserves declared wire kinds throughout nested
refs, including when re-baking a snapshot.

The native Go types for duration and timestamp are `time.Duration` and
`time.Time`. Validation accepts duration strings in `time.ParseDuration`
syntax and RFC3339 timestamps. Bake seals those strings as typed protobuf
values even without `Coerce`; this does not change what Resolve writes back.
`StructValue.ToGo()` decodes the typed values to native Go types. Format
durations at the DTO boundary when exposing a plain JSON map:
`encoding/json` encodes a native `time.Duration` as nanoseconds.

## Typed proto messages

`github.com/gopherex/schemapb/go/protomsg` validates generated protobuf
messages; it is the runtime of `protoc-gen-go-schemapb`. A message is
presented to the engine by proto field names, with proto presence (implicit
fields always present, explicit ones only when set), enums by value name and
well-known types as their natural values; see the package documentation.

```go
v := protomsg.New(rawSchema)     // generated code embeds the schema
res, err := v.Check(msg)         // every failure; err is programmatic only
err = v.Validate(msg)            // nil, or the *schemapb.ValidationResult
st, ok := protomsg.Status(err)   // google.rpc.Status for gRPC/Connect
res, err = v.Resolve(msg)        // validate, then write defaults/normalize/computed back
```

Any fields unpack only the types passed with `protomsg.WithAnyTypes`; any
other Any presents just its `"@type"`.

Error paths carry proto field numbers and the result carries the schema
identity. Translation and the error contract: [docs/ERRORS.md](../docs/ERRORS.md).

## Development

From the repository root: `make configure` once, then `make lint-go` /
`make test-go`. Regenerate goldens after intentional behaviour changes with
`go test ./schemapb -run Golden -update` (run from `go/`) — every other
language's conformance suite depends on them.

## Masked display values

`baked.Masked()` returns an independent `*StructValue` with present secret
fields replaced by the string `***`. It descends through objects, collections,
Ref and OneOf without rerunning resolution or CEL; the original snapshot stays
intact. Secret containers are hidden as a whole, and inactive secrets are also
masked. Public values retain their wire types and precision.

```go
visible := baked.Masked() // values for instance state or UI cards
```

The result is for display and may no longer conform to the execution schema.
See [the masking contract](../docs/MASKING.md) for edge cases and other languages.

## Application type wrappers

Reflect discovers `SchemaWrapper` (`SchemaInner() reflect.Type`) and optional
`SchemaFieldConfigurer` (`SchemaField(*Schema_Field) error`) automatically,
including generic instantiations and collection values. Type decorators run
after field tags, from inner to outer. `WithType` remains an explicit override.

Decode recognizes `SchemaDecodeTarget() any`: return a pointer to the fresh
wrapper's inner storage, of exactly the type reported by `SchemaInner`.
This uses the typed decoder directly, preserving duration, numeric precision,
null semantics and atomic destination replacement. JSON/Text unmarshaler hooks
remain supported.

Field `Annotations map[string]*Value` stores application metadata such as
`backplate.live`; the engine preserves it without interpreting it. See
[the wrapper and annotations contract](../docs/GO_WRAPPERS.md) for examples,
precedence, ownership rules and root/embedded-type behavior.
