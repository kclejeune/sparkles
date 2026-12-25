#!/usr/bin/env python3
"""Deterministic unit checks for the bounded Rust admin model generator."""
import importlib.util
from pathlib import Path
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location("client_types", Path(__file__).with_name("client-types.py"))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class GeneratorTests(unittest.TestCase):
    def setUp(self):
        self.generator = module.Generator({})

    def test_null_and_optional_shapes(self):
        self.assertEqual(self.generator.rust_type({"type": ["null", "integer"]}, "Count"), "Option<i128>")
        self.assertEqual(self.generator.rust_type({"oneOf": [{"type": "null"}, {"type": "string"}]}, "Name"), "Option<String>")

    def test_scalar_unions_are_bounded_and_use_integer_decoder(self):
        self.assertEqual(self.generator.rust_type({"type": ["string", "integer"]}, "At"), "At")
        self.assertIn('Integer(#[serde(deserialize_with = "deserialize_integer")] i128)', self.generator.definitions["At"])
        self.assertEqual(self.generator.rust_type({"type": ["boolean", "string"]}, "Warm"), "Warm")
        self.assertIn("Boolean(bool)", self.generator.definitions["Warm"])

    def test_extensible_maps_and_strings(self):
        self.assertEqual(self.generator.rust_type({"type": "string", "enum": ["one"]}, "Kind"), "String")
        self.assertEqual(self.generator.rust_type({"type": "object"}, "Open"), "serde_json::Map<String, serde_json::Value>")
        self.assertEqual(self.generator.rust_type({"type": "object", "additionalProperties": {"type": "boolean"}}, "Map"), "std::collections::BTreeMap<String, bool>")

    def test_unsupported_shapes_fail_closed(self):
        for schema in [{}, {"type": ["string", "number"]}, {"allOf": []}, {"type": "string", "dependentSchemas": {}}]:
            with self.subTest(schema=schema), self.assertRaises(ValueError):
                self.generator.rust_type(schema, "Unsupported")
        with self.assertRaises(ValueError):
            self.generator.model("Unsupported", {"type": "object", "properties": {"name": {"type": "string"}}, "not": {}})

    def test_field_collisions_fail_closed(self):
        with self.assertRaises(ValueError):
            self.generator.model("Collision", {"type": "object", "properties": {"fooBar": {"type": "string"}, "foo_bar": {"type": "integer"}}})

    def test_specific_union_variant_is_tried_first(self):
        base = {"type": "object", "properties": {"items": {"type": "array", "items": {"type": "string"}}}, "required": ["items"]}
        specific = {"type": "object", "properties": dict(base["properties"], dataset={"type": "string"}), "required": ["items", "dataset"]}
        self.generator.model("Listing", {"anyOf": [base, specific]})
        output = self.generator.definitions["Listing"]
        self.assertLess(output.index("Alternative2("), output.index("Alternative1("))

    def test_union_references_count_their_required_members(self):
        generator = module.Generator({
            "Term": {"type": "object", "properties": {"type": {"type": "string"}, "value": {"type": "string"}}, "required": ["type", "value"]},
        })
        start = {"type": "object", "additionalProperties": False, "properties": {"type": {"const": "start"}}, "required": ["type"]}
        for choices, term, other in (
            ([{"$ref": "#/components/schemas/Term"}, start], 1, 2),
            ([start, {"$ref": "#/components/schemas/Term"}], 2, 1),
        ):
            name = f"Shape{term}"
            generator.model(name, {"anyOf": choices})
            output = generator.definitions[name]
            self.assertLess(output.index(f"Alternative{term}("), output.index(f"Alternative{other}("))
            self.assertIn('deserialize_with = "deserialize_const_start"', generator.definitions[f"{name}Alternative{other}"])
        self.assertEqual(generator.constants, {("start", "deserialize_const_start")})

    def test_constants_outside_unions_stay_open(self):
        self.generator.model("Open", {"type": "object", "properties": {"kind": {"const": "one"}}, "required": ["kind"]})
        self.assertNotIn("deserialize_const", self.generator.definitions["Open"])

    def test_integer_fields_use_untagged_compatible_decoders(self):
        self.generator.model("Counts", {"type": "object", "properties": {"count": {"type": "integer"}, "optional": {"type": "integer"}}, "required": ["count"]})
        output = self.generator.definitions["Counts"]
        self.assertIn('deserialize_with = "deserialize_integer"', output)
        self.assertIn('deserialize_with = "deserialize_optional_integer"', output)
        self.assertIn('default, skip_serializing_if = "Option::is_none"', output)

    def test_required_nullable_members_cannot_disappear_into_union_extras(self):
        self.generator.model("RequiredNullable", {"type": "object", "properties": {
            "class": {"type": ["string", "null"]},
            "optional": {"type": ["string", "null"]},
        }, "required": ["class"]})
        output = self.generator.definitions["RequiredNullable"]
        self.assertIn('    #[serde(deserialize_with = "deserialize_required_nullable")]\n    pub class: Option<String>,', output)
        self.assertIn('    #[serde(default, skip_serializing_if = "Option::is_none")]\n    pub optional: Option<String>,', output)

    def test_recursive_models_are_boxed_only_outside_collections(self):
        generator = module.Generator({
            "Term": {"type": "object", "properties": {
                "triple": {"$ref": "#/components/schemas/Triple"},
                "parts": {"type": "array", "items": {"$ref": "#/components/schemas/Term"}},
                "named": {"type": "object", "additionalProperties": {"$ref": "#/components/schemas/Term"}},
            }},
            "Triple": {"type": "object", "properties": {"subject": {"$ref": "#/components/schemas/Term"}}, "required": ["subject"]},
        })
        self.assertEqual(generator.rust_type({"$ref": "#/components/schemas/Term"}, "Root"), "Term")
        self.assertIn("pub subject: Box<Term>,", generator.definitions["Triple"])
        self.assertIn("pub parts: Option<Vec<Term>>,", generator.definitions["Term"])
        self.assertIn("pub named: Option<std::collections::BTreeMap<String, Term>>,", generator.definitions["Term"])

    def test_described_references_and_uniform_tuples(self):
        generator = module.Generator({
            "Term": {"type": "object", "properties": {"value": {"type": "string"}}},
            "Terms": {"type": "array", "minItems": 3, "maxItems": 3, "prefixItems": [{"$ref": "#/components/schemas/Term"}] * 3},
        })
        self.assertEqual(generator.rust_type({"$ref": "#/components/schemas/Term", "description": "A term."}, "Root"), "Term")
        self.assertEqual(generator.rust_type({"$ref": "#/components/schemas/Terms"}, "Root"), "[Term; 3]")
        self.assertEqual(generator.aliases, {"Terms"})
        self.assertEqual(generator.rust_type({"description": "Any JSON value."}, "Root"), "serde_json::Value")
        for schema in [
            {"$ref": "#/components/schemas/Term", "deprecated": True},
            {"type": "array", "minItems": 2, "maxItems": 2, "prefixItems": [{"type": "string"}, {"type": "integer"}]},
            {"type": "array", "minItems": 1, "maxItems": 2, "prefixItems": [{"type": "string"}] * 2},
        ]:
            with self.subTest(schema=schema), self.assertRaises(ValueError):
                generator.rust_type(schema, "Unsupported")

    def test_only_models_without_required_members_have_a_default(self):
        self.generator.model("Optional", {"type": "object", "properties": {"name": {"type": "string"}}})
        self.generator.model("Required", {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]})
        self.assertIn("Default", self.generator.definitions["Optional"].splitlines()[1])
        self.assertNotIn("Default", self.generator.definitions["Required"].splitlines()[1])

    def test_constructors_take_only_required_members(self):
        with mock.patch.object(module, "CONSTRUCTORS", {"Request"}):
            self.generator.model("Request", {"type": "object", "required": ["on", "name"], "properties": {
                "name": {"type": "string"}, "on": {"type": "boolean"}, "note": {"type": "string"},
            }})
        output = self.generator.definitions["Request"]
        self.assertIn("pub fn new(on: bool, name: impl Into<String>) -> Self", output)
        self.assertIn("Self { name: name.into(), note: None, on, extra: Default::default() }", output)

    def test_keyword_names_are_valid_identifiers(self):
        self.assertEqual(module.snake("type"), "r#type")
        self.assertEqual(module.snake("datasetId"), "dataset_id")
        self.assertEqual(module.snake("self"), "self_")


if __name__ == "__main__":
    unittest.main()
