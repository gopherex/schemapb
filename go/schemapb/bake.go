package schemapb

import (
	"errors"
	"fmt"
	"runtime"

	"google.golang.org/protobuf/proto"
)

// Bake validates and resolves values, then seals them with the schema into a
// Baked snapshot (canonical wire values). On a blocking (ERROR) failure baked
// is nil; warnings do not block and are returned alongside the Baked. The
// returned error is programmatic only (schema does not compile, value cannot
// be canonicalized).
func (s *Schema) Bake(values map[string]any) (*Baked, *ValidationResult, error) {
	// The cached engine holds s weakly: keep s alive while e runs.
	defer runtime.KeepAlive(s)

	e, err := s.engine()
	if err != nil {
		return nil, nil, err
	}

	return e.Bake(values)
}

// Bake is the compiled-engine form of (*Schema).Bake.
func (e *Engine) Bake(values map[string]any) (*Baked, *ValidationResult, error) {
	return e.bakeDetailed(values, nil)
}

// BakeDetailed performs the same execution as Bake and records schema operations.
// A failed bake still returns its partial report. Events contain no values.
func (s *Schema) BakeDetailed(values map[string]any) (*Baked, *ValidationResult, *ResolveReport, error) {
	// The cached engine holds s weakly: keep s alive while e runs.
	defer runtime.KeepAlive(s)

	e, err := s.engine()
	if err != nil {
		return nil, nil, nil, err
	}

	return e.BakeDetailed(values)
}

func (e *Engine) BakeDetailed(values map[string]any) (*Baked, *ValidationResult, *ResolveReport, error) {
	report := &ResolveReport{}
	baked, result, err := e.bakeDetailed(values, report)

	return baked, result, report, err
}

func (e *Engine) bakeDetailed(values map[string]any, report *ResolveReport) (*Baked, *ValidationResult, error) {
	if values == nil {
		values = map[string]any{}
	}

	res := e.validateDetailed(values, report)
	if res.Blocking() {
		return nil, res, nil
	}

	st, err := e.canonicalStruct(values)
	if err != nil {
		return nil, res, fmt.Errorf("schemapb: bake: %w", err)
	}

	return &Baked{Schema: e.sch(), Values: st}, res, nil
}

// canonicalStruct projects a resolved native form into the contract's
// canonical wire variants, keyed by the schema's declared fields (unknown
// keys fall back to best-fit conversion).
func (e *Engine) canonicalStruct(values map[string]any) (*StructValue, error) {
	fields := make(map[string]*Value, len(values))

	projected, _ := maskedFields(e.sch().GetFields(), values, "", e.sch().GetDefs())
	for name, val := range values {
		f := findField(projected, name)

		var v *Value

		var err error

		if f == nil {
			v, err = FromGo(val)
		} else {
			v, err = canonicalValue(f, val, e.sch().GetDefs(), func(field *Schema_Field) bool {
				if field.GetWhen() == "" {
					return true
				}

				active, err := e.evalBool(field.GetWhen(), map[string]any{"this": nil, "root": values})

				return err == nil && active
			})
		}

		if err != nil {
			return nil, err
		}

		fields[name] = v
	}

	return &StructValue{Fields: fields}, nil
}

// Merge layers overrides onto a baked form and re-seals against the same
// schema. Nested objects merge recursively; lists append unless replaceLists;
// immutable fields keep their baked values (a changed immutable is rejected).
// It compiles the embedded schema with default options; a schema needing
// custom compile options (format extensions) must merge through its own
// engine — see (*Engine).Merge.
func (b *Baked) Merge(overrides *StructValue, replaceLists bool) (*Baked, *ValidationResult, error) {
	base := b.GetValues().ToGo()
	ov := overrides.ToGo()

	return b.GetSchema().Bake(mergeMaps(base, ov, replaceLists))
}

// Merge is (*Baked).Merge evaluated on this engine (keeping its compile
// options, e.g. WithFormats extensions).
func (e *Engine) Merge(b *Baked, overrides *StructValue, replaceLists bool) (*Baked, *ValidationResult, error) {
	base := b.GetValues().ToGo()
	ov := overrides.ToGo()

	return e.Bake(mergeMaps(base, ov, replaceLists))
}

// Matches reports whether the baked schema is identical in content to s.
func (b *Baked) Matches(s *Schema) bool {
	return proto.Equal(b.GetSchema(), s)
}

// Bake validates and seals an inline Filled into a Baked. It works only for a
// Filled carrying an inline schema; a Filled that references a schema by id
// must be baked where a registry can resolve the id.
func (f *Filled) Bake() (*Baked, *ValidationResult, error) {
	s := f.GetSchema().GetSchema()
	if s == nil {
		return nil, nil, errors.New("schemapb: Filled.Bake requires an inline schema (id refs resolve via a registry)")
	}

	return s.Bake(f.GetValues().ToGo())
}

// mergeMaps deep-merges src over dst (objects recurse; lists append unless
// replaceLists; scalars overwrite). It returns a new map.
func mergeMaps(dst, src map[string]any, replaceLists bool) map[string]any {
	out := make(map[string]any, len(dst))
	for k, v := range dst {
		out[k] = v
	}

	for k, sv := range src {
		if dv, ok := out[k]; ok { //nolint:nestif // merge dispatch: object/list/scalar
			if dm, ok1 := dv.(map[string]any); ok1 {
				if sm, ok2 := sv.(map[string]any); ok2 {
					out[k] = mergeMaps(dm, sm, replaceLists)

					continue
				}
			}

			if !replaceLists {
				if dl, ok1 := dv.([]any); ok1 {
					if sl, ok2 := sv.([]any); ok2 {
						out[k] = append(append([]any{}, dl...), sl...)

						continue
					}
				}
			}
		}

		out[k] = sv
	}

	return out
}
