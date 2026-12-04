package schemapb

import (
	"maps"
	"slices"
	"strings"

	"google.golang.org/protobuf/proto"
)

type maskSegment struct {
	name   string
	quoted bool
}

func splitMaskPath(path string) ([]maskSegment, bool) {
	var result []maskSegment

	for path != "" {
		var segment maskSegment

		if path[0] == '`' {
			key, rest, ok := readQuotedMaskKey(path[1:])
			if !ok {
				return nil, false
			}

			segment = maskSegment{name: key, quoted: true}
			path = rest
		} else {
			end := strings.IndexByte(path, '.')
			if end < 0 {
				end = len(path)
			}

			segment.name = path[:end]
			path = path[end:]

			if !fieldNameRE.MatchString(segment.name) {
				return nil, false
			}
		}

		const maxDepth = 100
		if len(result) == maxDepth {
			return nil, false
		}

		result = append(result, segment)
		if path == "" {
			return result, true
		}

		if path[0] != '.' || len(path) == 1 {
			return nil, false
		}

		path = path[1:]
	}

	return nil, false
}

func readQuotedMaskKey(path string) (string, string, bool) {
	var key strings.Builder

	for path != "" && path[0] != '`' {
		if path[0] == '\\' {
			path = path[1:]
			if path == "" || (path[0] != '\\' && path[0] != '`') {
				return "", "", false
			}
		}

		key.WriteByte(path[0])
		path = path[1:]
	}

	if path == "" {
		return "", "", false
	}

	return key.String(), path[1:], true
}

type maskNode struct {
	field    *Schema_Field
	whole    bool
	children map[string]*maskNode
}

func fieldMask(target *Schema_Field, value any, defs map[string]*Schema) (*maskNode, bool) {
	paths, isList := value.([]any)
	if !isList || len(paths) == 0 {
		return nil, false
	}

	root := &maskNode{field: target}

	if len(paths) == 1 {
		if path, ok := paths[0].(string); ok && path == "*" {
			root.whole = true
			return root, true
		}
	}

	for _, raw := range paths {
		path, ok := raw.(string)
		if !ok {
			return nil, false
		}

		segments, ok := splitMaskPath(path)
		if !ok || !root.add(segments, defs) {
			return nil, false
		}
	}

	return root, true
}

func objectMaskSchema(f *Schema_Field, defs map[string]*Schema) *Schema {
	if obj := f.GetObject(); obj != nil {
		return obj.GetSchema()
	}

	if ref := f.GetRef(); ref != nil {
		return defs[refDefKey(ref)]
	}

	return nil
}

func (n *maskNode) add(segments []maskSegment, defs map[string]*Schema) bool {
	for _, segment := range segments {
		field := maskChild(n.field, segment, defs)
		if field == nil {
			return false
		}

		if n.children == nil {
			n.children = make(map[string]*maskNode)
		}

		child := n.children[segment.name]
		if child == nil {
			child = &maskNode{field: field}
			n.children[segment.name] = child
		}

		n = child
	}

	n.whole = true

	return true
}

func maskChild(field *Schema_Field, segment maskSegment, defs map[string]*Schema) *Schema_Field {
	if m := field.GetMap(); m != nil {
		return maskMapChild(m, segment.name)
	}

	if s := objectMaskSchema(field, defs); s != nil && !segment.quoted {
		return findField(s.GetFields(), segment.name)
	}

	return nil
}

func maskMapChild(m *Schema_Field_Map, key string) *Schema_Field {
	if keyField := m.GetKeyField(); keyField != nil {
		if _, ok := readMapKey(keyField, key); !ok {
			return nil
		}
	}

	if field := m.GetValueField(); field != nil {
		return field
	}

	if obj := m.GetValueSchema(); obj != nil {
		return projectedObject(key, obj, false)
	}

	return unvalidatedField(key)
}

func projectedObject(name string, s *Schema, required bool) *Schema_Field {
	return &Schema_Field{
		Name: name, Required: required,
		Kind: &Schema_Field_Object_{Object: &Schema_Field_Object{Schema: s}},
	}
}

func unvalidatedField(name string) *Schema_Field {
	return &Schema_Field{Name: name, Nullable: true, Kind: &Schema_Field_Json_{Json: &Schema_Field_Json{}}}
}

// project keeps the existing field pipeline for full subtrees; partial
// objects and individual map entries get a shape with no ancestor rules.
func (n *maskNode) project(
	name, path string, value any, present, resource bool, defs map[string]*Schema, out *[]*ValidationError,
) *Schema_Field {
	if _, isObject := value.(map[string]any); resource && !isObject {
		return projectedObject(name, nil, n.field.GetRequired())
	}

	if n.whole {
		if !present && !resource {
			if n.field.GetRequired() {
				*out = append(*out, verr(path, ErrorCode_ERROR_CODE_REQUIRED_MISSING, "required", nil, nil))
			}

			return unvalidatedField(name)
		}

		if n.field.GetName() == name {
			return n.field
		}

		field := proto.CloneOf(n.field)
		field.Name = name

		return field
	}

	scope, _ := value.(map[string]any)

	fields := make([]*Schema_Field, 0, len(n.children))
	for _, key := range slices.Sorted(maps.Keys(n.children)) {
		cur, exists := scope[key]
		if (!present && resource) || (present && scope == nil) {
			break
		}

		fields = append(fields, n.children[key].project(key, joinPath(path, key), cur, exists, false, defs, out))
	}

	result := projectedObject(name, &Schema{Fields: fields, Coerce: objectMaskSchema(n.field, defs).GetCoerce()},
		resource && n.field.GetRequired())
	result.Secret = n.field.GetSecret()

	return result
}

func maskedFields(
	fields []*Schema_Field, scope map[string]any, prefix string, defs map[string]*Schema,
) ([]*Schema_Field, []*ValidationError) {
	var (
		projected []*Schema_Field
		errors    []*ValidationError
	)

	for i, mask := range fields {
		if mask.GetMaskOf() == "" {
			continue
		}

		if projected == nil {
			projected = slices.Clone(fields)
		}

		for j, target := range fields {
			name := target.GetName()
			if name != mask.GetMaskOf() {
				continue
			}

			node, ok := fieldMask(target, scope[mask.GetName()], defs)
			if !ok {
				failure := verr(joinPath(prefix, mask.GetName()), ErrorCode_ERROR_CODE_INVALID_FIELD_MASK, "mask_of", nil, nil)
				errors = append(errors, failure)
				projected[i], projected[j] = unvalidatedField(mask.GetName()), unvalidatedField(name)

				break
			}

			input, present := scope[name]
			projected[j] = node.project(name, joinPath(prefix, name), input, present, true, defs, &errors)

			break
		}
	}

	if projected == nil {
		return fields, nil
	}

	return projected, errors
}

func checkMaskLinks(fields []*Schema_Field, prefix string) []*ValidationError {
	var (
		errs    []*ValidationError
		targets map[string]bool
	)

	for _, mask := range fields {
		if mask.MaskOf == nil { // optional: explicit empty names are invalid
			continue
		}

		name := mask.GetMaskOf()
		target := findField(fields, name)
		items := mask.GetList().GetItems()

		path := joinPath(prefix, mask.GetName())
		switch {
		case len(items) != 1 || items[0].GetString_() == nil || mutatesMask(mask) || mutatesMask(items[0]):
			errs = append(errs, schemaErr(path, "mask_of requires a stable list of strings"))
		case target == nil || (target.GetObject() == nil && target.GetRef() == nil):
			errs = append(errs, schemaErr(path, "mask_of must name a sibling object"))
		case targets[name]:
			errs = append(errs, schemaErr(path, "only one mask may name a target"))
		default:
			if targets == nil {
				targets = map[string]bool{}
			}

			targets[name] = true
		}
	}

	return errs
}

func mutatesMask(f *Schema_Field) bool {
	return f.GetWhen() != "" || f.GetNormalize() != "" || f.GetComputed() != nil || f.GetImmutable()
}
