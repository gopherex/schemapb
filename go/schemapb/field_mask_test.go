package schemapb_test

import (
	"encoding/json"
	"os"
	"reflect"
	"testing"

	"google.golang.org/protobuf/encoding/protojson"

	sp "github.com/gopherex/schemapb/go/schemapb"
)

func TestFieldMaskValidation(t *testing.T) {
	t.Parallel()

	raw, err := os.ReadFile("../../conformance/golden/field-mask.json")
	if err != nil {
		t.Fatal(err)
	}

	var fixture struct {
		Schema json.RawMessage `json:"schema"`
		Cases  []struct {
			Name  string          `json:"name"`
			Path  string          `json:"path"`
			Code  string          `json:"code"`
			Input json.RawMessage `json:"input"`
		} `json:"cases"`
	}
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}

	for _, tc := range fixture.Cases {
		t.Run(tc.Name, func(t *testing.T) {
			t.Parallel()

			schema := &sp.Schema{}
			if err := protojson.Unmarshal(fixture.Schema, schema); err != nil {
				t.Fatal(err)
			}

			var values, original map[string]any
			if err := json.Unmarshal(tc.Input, &values); err != nil {
				t.Fatal(err)
			}

			if err := json.Unmarshal(tc.Input, &original); err != nil {
				t.Fatal(err)
			}

			baked, result, err := schema.Bake(values)
			if err != nil {
				t.Fatal(err)
			}

			if tc.Path == "" {
				if result.Blocking() || baked == nil || !reflect.DeepEqual(original, values) {
					t.Fatalf("partial update failed or mutated: %v %v", result, values)
				}
			} else if errs := result.GetErrors(); baked != nil || len(errs) != 1 || errs[0].GetPath() != tc.Path || errs[0].GetCode().String() != tc.Code {
				t.Fatalf("want %s at %s; got %v", tc.Code, tc.Path, errs)
			}
		})
	}
}
