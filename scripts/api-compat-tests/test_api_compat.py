"""Independent old-client/new-server contracts for the X12 compatibility guard."""
import copy
import importlib.util
import json
from pathlib import Path
import re
import sys
import tomllib
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / 'api-compat.py'
spec = importlib.util.spec_from_file_location('api_compat', SCRIPT)
api = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = api
spec.loader.exec_module(api)


def document():
    operation = {
        'requestBody': {'content': {'application/json': {'schema': {'$ref': '#/components/schemas/Input'}}}},
        'responses': {
            '200': {'content': {'application/json': {'schema': {'$ref': '#/components/schemas/DatasetInfo'}}}},
            '400': {'description': 'error'},
        },
    }
    return {
        'openapi': '3.1.0', 'info': {'version': '0.0.0'},
        'paths': {'/books': {
            'parameters': [{'in': 'query', 'name': 'limit', 'schema': {'type': 'integer'}}],
            'post': operation,
        }},
        'components': {'schemas': {
            'Input': {'type': 'object', 'properties': {
                'title': {'type': ['string', 'null']}, 'mode': {'enum': ['a', 'b']},
            }},
            'DatasetInfo': {'type': 'object', 'required': ['name'], 'properties': {
                'name': {'type': 'string'}, 'state': {'enum': ['ready', 'closed']},
                'error': {'properties': {'code': {'enum': ['bad-input', 'conflict']}}},
            }},
        }},
    }


def cli():
    return {'schema_version': 1, 'profile': 'standard', 'command': {
        'name': 'sparkles', 'aliases': [], 'flags': {'--cache': {'required': False, 'action': 'Set', 'arity': [1, 1], 'choices': []}}, 'positionals': [],
        'commands': {'query': {'name': 'query', 'aliases': ['q'], 'flags': {'--format': {'required': False, 'action': 'Set', 'arity': [1, 1], 'choices': ['json', 'text']}}, 'positionals': [{'id': 'input', 'index': 1, 'arity': [1, 1], 'required': True}], 'commands': {}}}}}


class HttpContracts(unittest.TestCase):
    def setUp(self):
        self.old = document()
        self.new = copy.deepcopy(self.old)

    def rules(self):
        return {d.rule for d in api.compare_http(self.old, self.new)}

    def request(self):
        return self.new['components']['schemas']['Input']

    def response(self):
        return self.new['components']['schemas']['DatasetInfo']

    def test_same_document_and_prose_order(self):
        self.new['paths']['/books']['post']['summary'] = 'new words'
        self.new['components']['schemas']['DatasetInfo']['description'] = 'words'
        self.new['components']['schemas']['DatasetInfo']['properties'] = dict(reversed(list(self.response()['properties'].items())))
        self.assertEqual(api.compare_http(self.old, self.new), [])

    def test_x12_a11_removed_referenced_dataset_name(self):
        del self.response()['properties']['name']
        ds = api.compare_http(self.old, self.new)
        self.assertTrue(any(d.rule == 'member-removed' and d.identity == 'POST /books' and d.pointer.endswith('/properties/name') and d.severity == 'break' for d in ds), ds)

    def test_operation_removed(self):
        del self.new['paths']['/books']['post']
        self.assertIn('operation-removed', self.rules())

    def test_status_removed(self):
        del self.new['paths']['/books']['post']['responses']['400']
        self.assertIn('status-removed', self.rules())

    def test_inherited_parameter_removed(self):
        self.new['paths']['/books']['parameters'] = []
        self.assertIn('parameter-removed', self.rules())

    def test_referenced_path_item_is_traversed(self):
        for d in (self.old, self.new):
            d['components']['pathItems'] = {'Books': d['paths']['/books']}
            d['paths']['/books'] = {'$ref': '#/components/pathItems/Books'}
        del self.new['components']['pathItems']['Books']['post']['responses']['400']
        self.assertIn('status-removed', self.rules())

    def test_parameter_content_schema_is_traversed(self):
        for d in (self.old, self.new):
            d['paths']['/books']['parameters'] = [{'in': 'query', 'name': 'filter', 'content': {'application/json': {'schema': {'enum': ['a', 'b']}}}}]
        self.new['paths']['/books']['parameters'][0]['content']['application/json']['schema']['enum'] = ['a']
        self.assertIn('enum-incompatible', self.rules())

    def test_parameter_newly_required(self):
        self.new['paths']['/books']['parameters'][0]['required'] = True
        self.assertIn('request-required', self.rules())

    def test_request_member_required(self):
        self.request()['required'] = ['title']
        self.assertIn('request-required', self.rules())

    def test_new_required_parameter(self):
        self.new['paths']['/books']['post']['parameters'] = [{'in': 'query', 'name': 'new', 'required': True, 'schema': {'type': 'string'}}]
        self.assertIn('request-required', self.rules())

    def test_body_newly_required(self):
        self.new['paths']['/books']['post']['requestBody']['required'] = True
        self.assertIn('request-required', self.rules())

    def test_request_type_narrowing(self):
        self.request()['properties']['title']['type'] = 'string'
        self.assertIn('type-incompatible', self.rules())

    def test_request_enum_narrowing(self):
        self.request()['properties']['mode']['enum'] = ['a']
        self.assertIn('enum-incompatible', self.rules())

    def test_request_enum_widening_is_allowed(self):
        self.request()['properties']['mode']['enum'].append('c')
        self.assertEqual(self.rules(), set())

    def test_enum_boolean_is_not_the_number_one(self):
        self.old['components']['schemas']['Input']['properties']['mode']['enum'] = [True]
        self.request()['properties']['mode']['enum'] = [1]
        self.assertIn('enum-incompatible', self.rules())

    def test_response_enum_widening_breaks_old_consumer(self):
        self.response()['properties']['state']['enum'].append('other')
        self.assertIn('enum-incompatible', self.rules())

    def test_response_enum_narrowing_is_covered_value_removal(self):
        self.response()['properties']['state']['enum'] = ['ready']
        self.assertIn('enum-incompatible', self.rules())

    def test_response_error_code_deletion_is_covered(self):
        self.response()['properties']['error']['properties']['code']['enum'] = ['bad-input']
        ds = api.compare_http(self.old, self.new)
        self.assertTrue(any(d.rule == 'enum-incompatible' and d.pointer.endswith('/properties/error/properties/code/enum') for d in ds), ds)

    def test_response_type_narrowing_is_covered(self):
        self.old['components']['schemas']['DatasetInfo']['properties']['name']['type'] = ['string', 'null']
        self.assertIn('type-incompatible', self.rules())

    def test_response_required_member_becomes_optional(self):
        self.response()['required'] = []
        self.assertIn('response-guarantee-removed', self.rules())

    def test_additions_are_allowed(self):
        self.request()['properties']['new'] = {'type': 'string'}
        self.response()['properties']['new'] = {'type': 'string'}
        self.new['paths']['/other'] = copy.deepcopy(self.new['paths']['/books'])
        self.new['paths']['/books']['post']['responses']['201'] = {'description': 'new'}
        self.assertEqual(self.rules(), set())

    def test_array_item_type(self):
        for d in (self.old, self.new):
            d['components']['schemas']['Input']['properties']['list'] = {'type': 'array', 'items': {'type': 'string'}}
        self.request()['properties']['list']['items']['type'] = 'integer'
        self.assertIn('type-incompatible', self.rules())

    def test_ref_sibling_constraint(self):
        for d in (self.old, self.new):
            d['components']['schemas']['Word'] = {'type': 'string'}
            d['components']['schemas']['Input']['properties']['word'] = {'$ref': '#/components/schemas/Word', 'enum': ['x', 'y']}
        self.request()['properties']['word']['enum'] = ['x']
        self.assertIn('enum-incompatible', self.rules())

    def test_json_pointer_escaping(self):
        for d in (self.old, self.new):
            d['components']['schemas']['a/b~c'] = {'type': 'string'}
            d['components']['schemas']['Input']['properties']['word'] = {'$ref': '#/components/schemas/a~1b~0c'}
        self.new['components']['schemas']['a/b~c']['type'] = 'integer'
        self.assertIn('type-incompatible', self.rules())

    def test_recursive_refs_retain_other_changes(self):
        for d in (self.old, self.new):
            d['components']['schemas']['Input']['properties']['child'] = {'$ref': '#/components/schemas/Input'}
        self.request()['properties']['mode']['enum'] = ['a']
        self.assertIn('enum-incompatible', self.rules())
        self.assertLess(len(api.compare_http(self.old, self.new)), 10)

    def test_allof_referenced_object(self):
        for d in (self.old, self.new):
            s = d['components']['schemas']['DatasetInfo']
            d['components']['schemas']['DatasetInfo'] = {'allOf': [s, {'properties': {'extra': {'type': 'integer'}}}]}
        del self.new['components']['schemas']['DatasetInfo']['allOf'][0]['properties']['name']
        self.assertIn('member-removed', self.rules())

    def test_oneof_change_is_not_assumed_safe(self):
        self.old['components']['schemas']['Input']['properties']['union'] = {'oneOf': [{'type': 'string'}, {'type': 'integer'}]}
        self.new['components']['schemas']['Input']['properties']['union'] = {'oneOf': [{'type': 'string'}, {'type': 'number'}]}
        self.assertIn('composition-review', self.rules())
        self.assertTrue(any(d.severity == 'review' for d in api.compare_http(self.old, self.new)))

    def test_anyof_request_addition_is_safe(self):
        self.old['components']['schemas']['Input']['properties']['union'] = {'anyOf': [{'type': 'string'}]}
        self.new['components']['schemas']['Input']['properties']['union'] = {'anyOf': [{'type': 'string'}, {'type': 'integer'}]}
        self.assertEqual(self.rules(), set())

    def test_oneof_ref_target_addition_can_change_exclusivity(self):
        for d in (self.old, self.new):
            d['components']['schemas']['Left'] = {'type': 'object', 'properties': {'a': {'type': 'string'}}, 'additionalProperties': False}
            d['components']['schemas']['Right'] = {'type': 'object', 'properties': {'b': {'type': 'string'}}, 'additionalProperties': False}
            d['components']['schemas']['Input']['properties']['union'] = {'oneOf': [{'$ref': '#/components/schemas/Left'}, {'$ref': '#/components/schemas/Right'}]}
        self.new['components']['schemas']['Left']['properties']['b'] = {'type': 'string'}
        self.assertIn('composition-review', self.rules())

    def test_oneof_fingerprint_keeps_annotation_named_user_properties(self):
        for d in (self.old, self.new):
            d['components']['schemas']['Left'] = {'type': 'object', 'properties': {'a': {'type': 'string'}}, 'additionalProperties': False}
            d['components']['schemas']['Right'] = {'type': 'object', 'properties': {'default': {'type': 'string'}}, 'additionalProperties': False}
            d['components']['schemas']['Input']['properties']['union'] = {'oneOf': [{'$ref': '#/components/schemas/Left'}, {'$ref': '#/components/schemas/Right'}]}
        self.new['components']['schemas']['Left']['properties']['default'] = {'type': 'string'}
        self.assertIn('composition-review', self.rules())

    def test_shape_does_not_strip_enum_object_data_keys(self):
        self.assertNotEqual(api.shape({'enum': [{'description': 'a'}]}), api.shape({'enum': [{'description': 'b'}]}))

    def test_changed_conflicting_allof_is_not_silently_flattened(self):
        for d in (self.old, self.new):
            d['components']['schemas']['Input']['properties']['word'] = {'allOf': [{'type': 'string', 'minLength': 1}, {'minLength': 3}]}
        self.request()['properties']['word']['allOf'][1]['minLength'] = 4
        self.assertIn('composition-review', self.rules())

    def test_removed_experimental_reference_target_is_excluded(self):
        for d in (self.old, self.new):
            d['components']['schemas']['Experimental'] = {'type': 'string', 'x-sparkles-experimental': True}
            d['components']['schemas']['DatasetInfo']['properties']['experimental'] = {'$ref': '#/components/schemas/Experimental'}
        del self.response()['properties']['experimental']
        self.assertEqual(self.rules(), set())

    def test_ref_named_enum_data_is_not_a_schema_reference(self):
        for d in (self.old, self.new):
            d['components']['schemas']['Input']['properties']['data'] = {'enum': [{'$ref': 'literal data'}]}
        self.assertEqual(self.rules(), set())

    def test_schema_property_named_const_still_validates_its_reference(self):
        self.request()['properties']['const'] = {'$ref': 'invalid-reference'}
        with self.assertRaises(api.InputError):
            api.compare_http(self.old, self.new)

    def test_unknown_constraint_change_needs_review(self):
        self.request()['properties']['title']['pattern'] = '^safe$'
        self.assertIn('constraint-review', self.rules())

    def test_request_additional_properties_narrowing(self):
        self.request()['additionalProperties'] = False
        self.assertIn('additional-properties', self.rules())

    def test_only_baseline_experimental_subtree_excluded(self):
        self.old['components']['schemas']['DatasetInfo']['properties']['name']['x-sparkles-experimental'] = True
        del self.response()['properties']['name']
        self.response()['properties']['state']['enum'].append('other')
        ds = api.compare_http(self.old, self.new)
        self.assertFalse(any(d.rule == 'member-removed' for d in ds), ds)
        self.assertTrue(any(d.rule == 'enum-incompatible' for d in ds), ds)

    def test_new_experimental_marker_does_not_hide_break(self):
        self.response()['x-sparkles-experimental'] = True
        del self.response()['properties']['name']
        self.assertIn('member-removed', self.rules())

    def test_security_changes_need_review(self):
        self.new['paths']['/books']['post']['security'] = [{'token': []}]
        self.assertIn('security-review', self.rules())

    def test_invalid_reference_is_configuration_failure(self):
        self.request()['properties']['title'] = {'$ref': 'https://invalid.example/schema'}
        with self.assertRaises(api.InputError):
            api.compare_http(self.old, self.new)

    def test_deterministic_sorted_diagnostics(self):
        del self.response()['properties']['name']
        self.request()['required'] = ['title']
        a = api.compare_http(self.old, self.new)
        b = api.compare_http(json.loads(json.dumps(self.old, sort_keys=True)), json.loads(json.dumps(self.new, sort_keys=True)))
        self.assertEqual(a, b)
        self.assertEqual(a, sorted(a))


class ReviewSchemaRegressions(unittest.TestCase):
    """Concrete valid-before/invalid-after controls, independent of diff internals."""

    def compare(self, before, after, direction='request', form='direct', targets=None):
        old, new = document(), document()
        for doc, schema in ((old, before), (new, after)):
            if form == 'allOf':
                schema = {'allOf': [{k: v} for k, v in schema.items()]}
            elif form == 'ref-sibling':
                doc['components']['schemas']['Finite'] = {'enum': schema['enum']}
                schema = {'$ref': '#/components/schemas/Finite', **{k: v for k, v in schema.items() if k != 'enum'}}
            operation = doc['paths']['/books']['post']
            body = operation['requestBody'] if direction == 'request' else operation['responses']['200']
            body['content']['application/json']['schema'] = schema
        if targets is not None:
            old['components']['schemas'].update(targets[0])
            new['components']['schemas'].update(targets[1])
        return api.compare_http(old, new)

    def assert_enum_break(self, before, after):
        for direction in ('request', 'response'):
            for form in ('direct', 'allOf', 'ref-sibling'):
                with self.subTest(direction=direction, form=form):
                    ds = self.compare(before, after, direction, form)
                    self.assertTrue(any(d.rule == 'enum-incompatible' and d.severity == 'break' for d in ds), ds)

    def test_added_const_alongside_enum_rejects_previously_valid_b(self):
        self.assert_enum_break({'enum': ['a', 'b']}, {'enum': ['a', 'b'], 'const': 'a'})

    def test_changed_const_alongside_enum_rejects_previously_valid_a(self):
        self.assert_enum_break({'enum': ['a', 'b'], 'const': 'a'}, {'enum': ['a', 'b'], 'const': 'b'})

    def test_const_conjunction_preserves_boolean_number_distinction(self):
        self.assert_enum_break({'enum': [True, 1], 'const': True}, {'enum': [True, 1], 'const': 1})

    def test_const_conjunction_preserves_object_data(self):
        a, b = {'description': 'a'}, {'description': 'b'}
        self.assert_enum_break({'enum': [a, b], 'const': a}, {'enum': [a, b], 'const': b})

    def test_removed_const_widens_requests_but_changes_covered_response_values(self):
        before, after = {'enum': ['a', 'b'], 'const': 'a'}, {'enum': ['a', 'b']}
        self.assertEqual(self.compare(before, after), [])
        self.assertTrue(any(d.rule == 'enum-incompatible' for d in self.compare(before, after, 'response')))

    def test_enum_changes_outside_const_leave_same_allowed_value(self):
        for direction in ('request', 'response'):
            self.assertEqual(self.compare({'enum': ['a', 'b'], 'const': 'a'}, {'enum': ['a', 'b', 'c'], 'const': 'a'}, direction), [])

    def test_empty_intersection_is_not_treated_as_unconstrained(self):
        before, after = {'enum': ['a'], 'const': 'a'}, {'enum': ['a'], 'const': 'b'}
        self.assert_enum_break(before, after)

    def test_boolean_numeric_constraints_in_allof_are_not_equal(self):
        ds = self.compare({'allOf': [{'enum': [True, 1]}, {'enum': [True]}]}, {'allOf': [{'enum': [True]}, {'enum': [1]}]})
        self.assertTrue(any(d.rule == 'enum-incompatible' for d in ds), ds)

    def test_conflicting_const_allof_change_requires_review(self):
        ds = self.compare({'allOf': [{'const': 'a'}, {'const': 'b'}]}, {'allOf': [{'const': 'a'}, {'const': 'c'}]})
        self.assertTrue(any(d.rule == 'composition-review' and d.severity == 'review' for d in ds), ds)

    def test_unknown_map_ref_target_narrowing_requires_review(self):
        schema = {'type': 'object', 'patternProperties': {'^x': {'$ref': '#/components/schemas/Word'}}}
        ds = self.compare(schema, schema, targets=({'Word': {'type': 'string'}}, {'Word': {'type': 'integer'}}))
        self.assertTrue(any(d.rule == 'constraint-review' and d.pointer.endswith('/patternProperties') and d.severity == 'review' for d in ds), ds)

    def test_unknown_single_schema_ref_target_narrowing_requires_review(self):
        schema = {'type': 'string', 'not': {'$ref': '#/components/schemas/Word'}}
        ds = self.compare(schema, schema, targets=({'Word': {'const': 'a'}}, {'Word': {'enum': ['a', 'b']}}))
        self.assertTrue(any(d.rule == 'constraint-review' and d.pointer.endswith('/not') and d.severity == 'review' for d in ds), ds)

    def test_unknown_nested_recursive_target_change_requires_review(self):
        schema = {'not': {'$ref': '#/components/schemas/Word'}}
        old = {'Word': {'properties': {'child': {'$ref': '#/components/schemas/Word'}, 'value': {'$ref': '#/components/schemas/Leaf'}}}, 'Leaf': {'enum': ['a', 'b']}}
        new = copy.deepcopy(old)
        new['Leaf']['enum'] = ['a']
        ds = self.compare(schema, schema, targets=(old, new))
        self.assertTrue(any(d.rule == 'constraint-review' for d in ds), ds)
        self.assertLess(len(ds), 5)

    def test_unknown_unchanged_recursive_target_is_quiet(self):
        schema = {'not': {'$ref': '#/components/schemas/Word'}}
        target = {'Word': {'properties': {'child': {'$ref': '#/components/schemas/Word'}}}}
        self.assertEqual(self.compare(schema, schema, targets=(target, copy.deepcopy(target))), [])

    def test_unknown_referenced_annotations_are_quiet(self):
        schema = {'not': {'$ref': '#/components/schemas/Word'}}
        self.assertEqual(self.compare(schema, schema, targets=({'Word': {'type': 'string', 'description': 'old'}}, {'Word': {'type': 'string', 'description': 'new'}})), [])

    def test_unknown_map_preserves_annotation_named_schema_keys(self):
        for name in ('description', 'default', '$ref'):
            with self.subTest(name=name):
                schema = {'patternProperties': {name: {'$ref': '#/components/schemas/Word'}}}
                ds = self.compare(schema, schema, targets=({'Word': {'type': 'string'}}, {'Word': {'type': 'integer'}}))
                self.assertTrue(any(d.rule == 'constraint-review' for d in ds), ds)

    def test_unknown_literal_ref_data_is_not_dereferenced(self):
        schema = {'not': {'const': {'$ref': 'literal', 'description': 'a'}}}
        self.assertEqual(self.compare(schema, copy.deepcopy(schema)), [])
        changed = {'not': {'const': {'$ref': 'literal', 'description': 'b'}}}
        self.assertTrue(any(d.rule == 'constraint-review' for d in self.compare(schema, changed)))

    def test_unknown_changed_user_data_is_not_removed_as_annotation(self):
        self.assertTrue(any(d.rule == 'constraint-review' for d in self.compare({'unknown-validator': {'description': 'a'}}, {'unknown-validator': {'description': 'b'}})))

    def test_unknown_missing_target_fails_input(self):
        with self.assertRaises(api.InputError):
            self.compare({'not': {'$ref': '#/components/schemas/Missing'}}, {})

    def dependent_compare(self, schema, targets, direction='request'):
        try:
            return self.compare(schema, copy.deepcopy(schema), direction, targets=targets)
        except (api.InputError, TypeError) as error:
            self.fail(f'Valid named schema members were interpreted as validator keywords: {error}')

    def test_dependent_schema_narrowing_review_for_reserved_member_names(self):
        # Presence of default activates Word against the object: {default: null,
        # foo: "a"} is accepted before and rejected after foo becomes integer.
        for name in ('default', 'description', 'enum', 'const', '$ref', 'examples'):
            for direction in ('request', 'response'):
                with self.subTest(name=name, direction=direction):
                    schema = {'type': 'object', 'dependentSchemas': {name: {'$ref': '#/components/schemas/Word'}}}
                    ds = self.dependent_compare(schema, ({'Word': {'properties': {'foo': {'type': 'string'}}}}, {'Word': {'properties': {'foo': {'type': 'integer'}}}}), direction)
                    self.assertTrue(any(d.rule == 'constraint-review' and d.pointer.endswith('/dependentSchemas') and d.severity == 'review' for d in ds), ds)

    def test_dependent_schema_unchanged_target_is_quiet_for_reserved_names(self):
        for name in ('default', 'description', 'enum', 'const', '$ref', 'examples'):
            with self.subTest(name=name):
                schema = {'dependentSchemas': {name: {'$ref': '#/components/schemas/Word'}}}
                self.assertEqual(self.dependent_compare(schema, ({'Word': {'type': 'object'}}, {'Word': {'type': 'object'}})), [])

    def test_dependent_schema_missing_ref_is_not_hidden_by_reserved_names(self):
        for name in ('default', 'description', 'enum', 'const', '$ref', 'examples'):
            with self.subTest(name=name):
                schema = {'dependentSchemas': {name: {'$ref': '#/components/schemas/Missing'}}}
                with self.assertRaises(api.InputError):
                    self.compare(schema, copy.deepcopy(schema))

    def test_dependent_schema_recursive_target_change_requires_review(self):
        schema = {'dependentSchemas': {'enum': {'$ref': '#/components/schemas/Word'}}}
        before = {'Word': {'properties': {'next': {'$ref': '#/components/schemas/Word'}, 'foo': {'enum': ['a', 'b']}}}}
        after = copy.deepcopy(before)
        after['Word']['properties']['foo']['enum'] = ['a']
        ds = self.dependent_compare(schema, (before, after))
        self.assertTrue(any(d.rule == 'constraint-review' for d in ds), ds)
        self.assertLess(len(ds), 5)

    def test_nested_dependent_schema_target_change_requires_review(self):
        schema = {'dependentSchemas': {'default': {'dependentSchemas': {'const': {'$ref': '#/components/schemas/Word'}}}}}
        ds = self.dependent_compare(schema, ({'Word': {'required': []}}, {'Word': {'required': ['foo']}}))
        self.assertTrue(any(d.rule == 'constraint-review' for d in ds), ds)

    def test_dependent_schema_recursive_unchanged_target_is_quiet(self):
        schema = {'dependentSchemas': {'const': {'$ref': '#/components/schemas/Word'}}}
        target = {'Word': {'properties': {'next': {'$ref': '#/components/schemas/Word'}}}}
        self.assertEqual(self.dependent_compare(schema, (target, copy.deepcopy(target))), [])

    def test_dependent_schema_annotation_only_target_change_is_quiet(self):
        for name in ('default', 'enum', 'const', '$ref'):
            with self.subTest(name=name):
                schema = {'dependentSchemas': {name: {'$ref': '#/components/schemas/Word'}}}
                self.assertEqual(self.dependent_compare(schema, ({'Word': {'type': 'object', 'description': 'old'}}, {'Word': {'type': 'object', 'description': 'new'}})), [])

    def test_dependent_schema_child_literal_refs_are_data(self):
        for name in ('default', 'enum', 'const', '$ref'):
            for keyword in ('const', 'enum', 'default', 'examples', 'example'):
                with self.subTest(name=name, keyword=keyword):
                    literal = {'$ref': 'literal-data', 'description': 'data', 'enum': 'also data'}
                    schema = {'dependentSchemas': {name: {keyword: [literal] if keyword in ('enum', 'examples') else literal}}}
                    self.assertEqual(self.dependent_compare(schema, ({}, {})), [])

    def test_named_schema_map_shapes_keep_user_names_and_literal_data(self):
        for keyword in ('properties', 'patternProperties', '$defs', 'definitions', 'dependentSchemas'):
            for name in ('default', 'description', 'enum', 'const', '$ref'):
                with self.subTest(keyword=keyword, name=name):
                    literal = {'$ref': 'literal-data', 'description': 'data'}
                    schema = {keyword: {name: {'const': literal, 'description': 'annotation'}}}
                    self.assertEqual(api.shape(schema), {keyword: {name: {'const': literal}}})

    def test_named_schema_map_signatures_follow_targets_under_reserved_names(self):
        for keyword in ('properties', 'patternProperties', '$defs', 'definitions', 'dependentSchemas'):
            for name in ('default', 'description', 'enum', 'const', '$ref'):
                with self.subTest(keyword=keyword, name=name):
                    schema = {keyword: {name: {'$ref': '#/components/schemas/Word'}}}
                    old, new = document(), document()
                    old['components']['schemas']['Word'] = {'type': 'string'}
                    new['components']['schemas']['Word'] = {'type': 'integer'}
                    try:
                        a, b = api.Schemas(old).signature(schema), api.Schemas(new).signature(schema)
                    except (api.InputError, TypeError) as error:
                        self.fail(f'Valid schema-map member was treated as a reference keyword: {error}')
                    self.assertNotEqual(a, b)

    def test_named_schema_map_ref_validation_checks_each_child_schema(self):
        for keyword in ('properties', 'patternProperties', '$defs', 'definitions', 'dependentSchemas'):
            for name in ('default', 'description', 'enum', 'const', '$ref'):
                with self.subTest(keyword=keyword, name=name):
                    schema = {keyword: {name: {'$ref': '#/components/schemas/Missing'}}}
                    with self.assertRaises(api.InputError):
                        api.Schemas(document()).validate_refs(schema)

    def test_dependent_schema_child_literal_change_is_preserved(self):
        old = {'dependentSchemas': {'default': {'const': {'description': 'a'}}}}
        new = {'dependentSchemas': {'default': {'const': {'description': 'b'}}}}
        self.assertTrue(any(d.rule == 'constraint-review' for d in self.compare(old, new)))
        self.assertNotEqual(api.shape(old), api.shape(new))


class TraversalContexts(unittest.TestCase):
    reserved = ('default', 'description', 'title', 'enum', 'const', '$ref')

    def compare(self, before, after=None, targets=None):
        return ReviewSchemaRegressions.compare(self, before, copy.deepcopy(before) if after is None else after, targets=targets)

    def valid_compare(self, before, after=None, targets=None):
        try:
            return self.compare(before, after, targets)
        except (api.InputError, TypeError) as error:
            self.fail(f'Valid literal or named data was treated as a schema: {error}')

    def test_dependent_required_narrowing_behind_unchanged_refs(self):
        # {x: {default: null, a: 1}} loses validity when dependent b is required.
        for outer in ('patternProperties', 'not'):
            for name in self.reserved:
                with self.subTest(outer=outer, name=name):
                    ref = {'$ref': '#/components/schemas/Word'}
                    schema = {outer: {'^x': ref} if outer == 'patternProperties' else ref}
                    ds = self.valid_compare(schema, targets=({'Word': {'dependentRequired': {name: ['a']}}}, {'Word': {'dependentRequired': {name: ['a', 'b']}}}))
                    self.assertTrue(any(d.rule == 'constraint-review' and d.severity == 'review' for d in ds), ds)

    def test_dependent_required_removal_remains_unproven(self):
        schema = {'not': {'$ref': '#/components/schemas/Word'}}
        ds = self.valid_compare(schema, targets=({'Word': {'dependentRequired': {'default': ['a', 'b']}}}, {'Word': {'dependentRequired': {'default': ['a']}}}))
        self.assertTrue(any(d.rule == 'constraint-review' for d in ds), ds)

    def test_identical_named_data_maps_and_reference_looking_strings_are_literal(self):
        for name in self.reserved:
            with self.subTest(name=name):
                data = {'dependentRequired': {name: ['$ref', '#/components/schemas/Missing', 'description']}}
                self.assertEqual(self.valid_compare(data), [])
                self.assertEqual(api.shape(data), data)

    def test_nested_recursive_target_data_map_change_is_not_lost(self):
        schema = {'not': {'$ref': '#/components/schemas/Word'}}
        old = {'Word': {'properties': {'next': {'$ref': '#/components/schemas/Word'}, 'child': {'$ref': '#/components/schemas/Leaf'}}}, 'Leaf': {'dependentRequired': {'description': ['a']}}}
        new = copy.deepcopy(old)
        new['Leaf']['dependentRequired']['description'].append('b')
        ds = self.valid_compare(schema, targets=(old, new))
        self.assertTrue(any(d.rule == 'constraint-review' for d in ds), ds)
        self.assertLess(len(ds), 5)

    def test_recursive_target_annotations_are_ignored_only_in_schema_positions(self):
        schema = {'not': {'$ref': '#/components/schemas/Word'}}
        old = {'Word': {'description': 'old', 'properties': {'next': {'$ref': '#/components/schemas/Word'}}, 'dependentRequired': {'description': ['a']}}}
        new = copy.deepcopy(old)
        new['Word']['description'] = 'new'
        self.assertEqual(self.valid_compare(schema, targets=(old, new)), [])

    def test_mixed_dependency_map_schema_and_literal_values_remain_distinct(self):
        schema = {'not': {'$ref': '#/components/schemas/Word'}}
        old = {'Word': {'dependencies': {'default': {'$ref': '#/components/schemas/Leaf'}, '$ref': ['a']}}, 'Leaf': {'type': 'string'}}
        new = copy.deepcopy(old)
        new['Leaf']['type'] = 'integer'
        ds = self.valid_compare(schema, targets=(old, new))
        self.assertTrue(any(d.rule == 'constraint-review' for d in ds), ds)
        self.assertEqual(self.valid_compare(schema, targets=(old, copy.deepcopy(old))), [])

    def test_missing_ref_in_mixed_dependency_schema_still_fails(self):
        with self.assertRaises(api.InputError):
            self.compare({'dependencies': {'default': {'$ref': '#/components/schemas/Missing'}, '$ref': ['literal']}})

    def test_all_known_single_schema_positions_follow_changed_targets(self):
        for key in ('not', 'if', 'then', 'else', 'contains', 'propertyNames', 'unevaluatedProperties', 'unevaluatedItems', 'contentSchema', 'additionalItems'):
            with self.subTest(key=key):
                schema = {key: {'$ref': '#/components/schemas/Word'}}
                old = {'Word': {'dependentRequired': {'default': ['a']}}}
                new = {'Word': {'dependentRequired': {'default': ['a', 'b']}}}
                ds = self.valid_compare(schema, targets=(old, new))
                self.assertTrue(any(d.rule == 'constraint-review' for d in ds), ds)

    def test_prefix_item_schema_array_context_follows_refs(self):
        schema = {'prefixItems': [{'$ref': '#/components/schemas/Word'}]}
        ds = self.valid_compare(schema, targets=({'Word': {'dependentRequired': {'title': ['a']}}}, {'Word': {'dependentRequired': {'title': ['a', 'b']}}}))
        self.assertTrue(any(d.rule == 'constraint-review' for d in ds), ds)

    def test_unknown_structured_data_preserves_all_annotation_named_members(self):
        schema = {'not': {'$ref': '#/components/schemas/Word'}}
        for name in self.reserved[:-1]:
            with self.subTest(name=name):
                old = {'Word': {'unknown-validator': {name: {'description': 'a'}}}}
                new = {'Word': {'unknown-validator': {name: {'description': 'b'}}}}
                ds = self.valid_compare(schema, targets=(old, new))
                self.assertTrue(any(d.rule == 'constraint-review' for d in ds), ds)

    def test_unknown_reference_shaped_structure_explicitly_refuses_ambiguity(self):
        for value in ({'$ref': '#/components/schemas/Input'}, {'literal': {'$ref': 'data'}}, [{'$dynamicRef': '#word'}]):
            with self.subTest(value=value):
                with self.assertRaisesRegex(api.InputError, 'unsupported.*context'):
                    self.compare({'unknown-validator': value})

    def test_nonlocal_resource_scopes_and_dynamic_refs_are_explicitly_unsupported(self):
        for key, value in (('$id', 'https://example.invalid/resource'), ('$dynamicRef', '#word'), ('$recursiveRef', '#'), ('$schema', 'https://example.invalid/dialect')):
            with self.subTest(key=key):
                with self.assertRaisesRegex(api.InputError, 'unsupported'):
                    self.compare({key: value})

    def test_resource_and_ref_looking_keys_in_literals_are_data(self):
        payload = {'$id': 'literal', '$ref': 'literal', '$dynamicRef': 'literal', 'description': {'default': 'data'}}
        for key in ('enum', 'const', 'default', 'example', 'examples'):
            with self.subTest(key=key):
                schema = {key: [payload] if key in ('enum', 'examples') else payload}
                self.assertEqual(self.valid_compare(schema), [])

    def test_literal_discriminator_mapping_names_are_not_reference_objects(self):
        schema = {'discriminator': {'propertyName': 'kind', 'mapping': {'$ref': '#/components/schemas/Input', 'default': 'literal'}}}
        self.assertEqual(self.valid_compare(schema), [])
        self.assertEqual(api.shape(schema), schema)

    def test_data_map_vocabulary_is_retained_without_schema_interpretation(self):
        schema = {'$vocabulary': {'https://example.invalid/vocab': True}}
        self.assertEqual(self.valid_compare(schema), [])
        self.assertEqual(api.shape(schema), schema)

    def test_named_schema_map_child_with_data_map_is_not_reclassified(self):
        for name in self.reserved:
            with self.subTest(name=name):
                schema = {'dependentSchemas': {name: {'dependentRequired': {'$ref': ['default']}}}}
                self.assertEqual(self.valid_compare(schema), [])
                self.assertEqual(api.shape(schema), schema)

    def test_reference_validation_follows_target_then_terminates_cycles(self):
        d = document()
        d['components']['schemas']['Word'] = {'properties': {'self': {'$ref': '#/components/schemas/Word'}, 'missing': {'$ref': '#/components/schemas/Missing'}}}
        with self.assertRaises(api.InputError):
            api.Schemas(d).validate_refs({'$ref': '#/components/schemas/Word'})
        del d['components']['schemas']['Word']['properties']['missing']
        api.Schemas(d).validate_refs({'$ref': '#/components/schemas/Word'})

    def test_malformed_schema_containers_fail_as_input_errors(self):
        for schema in ({'properties': []}, {'dependentSchemas': {'name': 7}}, {'prefixItems': {}}, {'not': []}):
            with self.subTest(schema=schema):
                with self.assertRaises(api.InputError):
                    self.compare(schema)

    def test_openapi_example_values_and_link_parameters_are_literal(self):
        old = document()
        old['components']['examples'] = {'default': {'value': {'$ref': 'literal data', 'schema': {'$ref': 'also data'}}}}
        old['components']['links'] = {'$ref': {'operationId': 'read', 'parameters': {'$ref': '#/components/schemas/Missing'}, 'requestBody': {'schema': {'$ref': 'literal'}}}}
        media = old['paths']['/books']['post']['responses']['200']['content']['application/json']
        media['examples'] = {'description': {'$ref': '#/components/examples/default'}}
        try:
            self.assertEqual(api.compare_http(old, copy.deepcopy(old)), [])
        except api.InputError as error:
            self.fail(f'OpenAPI literal data was treated as a reference: {error}')

    def test_openapi_true_example_reference_is_validated(self):
        old = document()
        old['components']['examples'] = {'default': {'$ref': '#/components/examples/Missing'}}
        with self.assertRaises(api.InputError):
            api.compare_http(old, copy.deepcopy(old))

    def test_openapi_named_header_data_and_schema_ref_contexts(self):
        old = document()
        old['paths']['/books']['post']['responses']['200']['headers'] = {'$ref': {'schema': {'enum': [{'$ref': 'literal'}]}}}
        try:
            self.assertEqual(api.compare_http(old, copy.deepcopy(old)), [])
        except api.InputError as error:
            self.fail(f'Header map key was treated as a reference: {error}')
        old['paths']['/books']['post']['responses']['200']['headers']['$ref']['schema'] = {'$ref': '#/components/schemas/Missing'}
        with self.assertRaises(api.InputError):
            api.compare_http(old, copy.deepcopy(old))

    def test_openapi_unknown_reference_context_is_explicitly_unsupported(self):
        old = document()
        old['x-custom'] = {'description': {'$ref': '#/components/schemas/Input'}}
        with self.assertRaisesRegex(api.InputError, 'unsupported.*context'):
            api.compare_http(old, copy.deepcopy(old))

    def test_openapi_unknown_dialect_is_not_assumed_to_be_default(self):
        old = document()
        old['jsonSchemaDialect'] = 'https://example.invalid/dialect'
        with self.assertRaisesRegex(api.InputError, 'unsupported'):
            api.compare_http(old, copy.deepcopy(old))

    def test_invalid_reference_and_dialect_types_raise_input_errors(self):
        for value in ([], {}, 1, None):
            with self.subTest(value=value):
                old = document()
                old['components']['responses'] = {'Probe': {'$ref': value}}
                with self.assertRaises(api.InputError):
                    api.compare_http(old, copy.deepcopy(old))
                with self.assertRaises(api.InputError):
                    self.compare({'$schema': value})
                old = document()
                old['jsonSchemaDialect'] = value
                with self.assertRaises(api.InputError):
                    api.compare_http(old, copy.deepcopy(old))

    def test_openapi_reference_only_cycles_and_nonobjects_fail(self):
        for targets in ({'A': {'$ref': '#/components/responses/B'}, 'B': {'$ref': '#/components/responses/A'}}, {'A': False}):
            with self.subTest(targets=targets):
                old = document()
                old['components']['responses'] = {'Probe': {'$ref': '#/components/responses/A'}, **targets}
                with self.assertRaises(api.InputError):
                    api.compare_http(old, copy.deepcopy(old))

    def test_openapi_reference_object_contexts_keep_valid_data_and_check_missing_targets(self):
        targets = {
            'parameters': {'in': 'query', 'name': 'p', 'schema': {'$ref': '#/components/schemas/Input'}},
            'headers': {'schema': {'enum': [{'$ref': 'literal'}]}},
            'requestBodies': {'content': {'application/json': {'schema': {'$ref': '#/components/schemas/Input'}}}},
            'responses': {'description': 'ok'},
            'pathItems': {'get': {'responses': {'200': {'description': 'ok'}}}},
            'callbacks': {'{$request.query.url}': {'get': {'responses': {'200': {'description': 'ok'}}}}},
            'links': {'operationId': 'read', 'parameters': {'$ref': 'literal'}},
            'examples': {'value': {'$ref': 'literal'}},
            'securitySchemes': {'type': 'apiKey', 'name': 'key', 'in': 'header'},
        }
        for category, target in targets.items():
            with self.subTest(category=category):
                old = document()
                old['components'][category] = {'Alias': {'$ref': f'#/components/{category}/Target'}, 'Target': target}
                try:
                    self.assertEqual(api.compare_http(old, copy.deepcopy(old)), [])
                except api.InputError as error:
                    self.fail(f'Valid OpenAPI {category} reference rejected: {error}')
                del old['components'][category]['Target']
                with self.assertRaises(api.InputError):
                    api.compare_http(old, copy.deepcopy(old))

    def test_recursive_openapi_callback_is_finite_and_checks_other_edges(self):
        old = document()
        operation = {'callbacks': {'again': {'$ref': '#/components/callbacks/C'}}, 'responses': {'200': {'description': 'ok'}}}
        old['components']['callbacks'] = {'C': {'{$request.query.url}': {'post': operation}}}
        self.assertEqual(api.compare_http(old, copy.deepcopy(old)), [])
        operation['requestBody'] = {'$ref': '#/components/requestBodies/Missing'}
        with self.assertRaises(api.InputError):
            api.compare_http(old, copy.deepcopy(old))

    def test_openapi_oauth_scope_names_are_literal_data(self):
        old = document()
        old['components']['securitySchemes'] = {'oauth': {'type': 'oauth2', 'flows': {'clientCredentials': {'tokenUrl': 'https://example.invalid/token', 'scopes': {'$ref': 'read', 'default': 'write'}}}}}
        old['security'] = [{'oauth': ['$ref', 'default']}]
        try:
            self.assertEqual(api.compare_http(old, copy.deepcopy(old)), [])
        except api.InputError as error:
            self.fail(f'Valid OAuth scope names were treated as references: {error}')

    def test_callback_reference_descriptions_do_not_become_map_entries(self):
        old = document()
        old['components']['responses'] = {'R': {'description': 'ok'}}
        old['components']['callbacks'] = {
            'Alias': {'$ref': '#/components/callbacks/Inner', 'summary': 'reference metadata', 'description': 'outer'},
            'Inner': {'$ref': '#/components/callbacks/C', 'description': 'inner'},
            'C': {'description': {'post': {'responses': {'200': {'$ref': '#/components/responses/R'}}}}},
        }
        try:
            self.assertEqual(api.compare_http(old, copy.deepcopy(old)), [])
        except api.InputError as error:
            self.fail(f'Reference descriptions were interpreted as callback map entries: {error}')
        del old['components']['responses']['R']
        with self.assertRaises(api.InputError):
            api.compare_http(old, copy.deepcopy(old))


class MapAndExtensionContracts(unittest.TestCase):
    def compare(self, before, after, direction='request', targets=None):
        return ReviewSchemaRegressions.compare(self, before, after, direction, targets=targets)

    def test_equal_additional_properties_refs_follow_request_and_response_targets(self):
        schema = {'type': 'object', 'additionalProperties': {'$ref': '#/components/schemas/Word'}}
        for direction in ('request', 'response'):
            with self.subTest(direction=direction):
                ds = self.compare(schema, copy.deepcopy(schema), direction, ({'Word': {'type': 'string'}}, {'Word': {'type': 'integer'}}))
                self.assertTrue(any(d.rule == 'type-incompatible' and d.identity == 'POST /books' and '/additionalProperties/' in d.pointer for d in ds), ds)

    def test_equal_inline_map_value_schema_follows_nested_refs(self):
        schema = {'additionalProperties': {'properties': {'leaf': {'$ref': '#/components/schemas/Word'}}}}
        for direction in ('request', 'response'):
            with self.subTest(direction=direction):
                ds = self.compare(schema, copy.deepcopy(schema), direction, ({'Word': {'enum': ['a', 'b']}}, {'Word': {'enum': ['a']}}))
                self.assertTrue(any(d.rule == 'enum-incompatible' and d.pointer.endswith('/additionalProperties/properties/leaf/enum') for d in ds), ds)

    def test_map_value_boolean_numeric_enum_difference_is_not_raw_equality(self):
        for direction in ('request', 'response'):
            with self.subTest(direction=direction):
                ds = self.compare({'additionalProperties': {'enum': [True]}}, {'additionalProperties': {'enum': [1]}}, direction)
                self.assertTrue(any(d.rule == 'enum-incompatible' for d in ds), ds)

    def test_recursive_additional_properties_terminates_and_detects_member_deletion(self):
        schema = {'additionalProperties': {'$ref': '#/components/schemas/Word'}}
        old = {'Word': {'properties': {'value': {'type': 'string'}}, 'additionalProperties': {'$ref': '#/components/schemas/Word'}}}
        new = copy.deepcopy(old)
        del new['Word']['properties']['value']
        ds = self.compare(schema, copy.deepcopy(schema), targets=(old, new))
        self.assertTrue(any(d.rule == 'member-removed' and d.pointer.endswith('/properties/value') for d in ds), ds)
        self.assertLess(len(ds), 10)
        self.assertEqual(self.compare(schema, copy.deepcopy(schema), targets=(old, copy.deepcopy(old))), [])

    def test_map_value_experimental_exclusions_still_use_baseline_only(self):
        schema = {'additionalProperties': {'$ref': '#/components/schemas/Word'}}
        old = {'Word': {'type': 'string', 'x-sparkles-experimental': True}}
        self.assertEqual(self.compare(schema, copy.deepcopy(schema), targets=(old, {'Word': {'type': 'integer'}})), [])
        ds = self.compare(schema, copy.deepcopy(schema), targets=({'Word': {'type': 'string'}}, {'Word': {'type': 'integer', 'x-sparkles-experimental': True}}))
        self.assertTrue(any(d.rule == 'type-incompatible' for d in ds), ds)

    def test_existing_boolean_and_schema_map_direction_rules_are_preserved(self):
        word = {'type': 'string'}
        cases = [('request', True, False, True), ('request', True, word, True), ('request', word, False, True), ('request', False, True, False), ('request', False, word, False), ('request', word, True, False), ('response', False, True, True), ('response', False, word, True), ('response', word, True, True), ('response', True, False, False), ('response', True, word, False), ('response', word, False, False)]
        for direction, old, new, incompatible in cases:
            with self.subTest(direction=direction, old=old, new=new):
                ds = self.compare({'additionalProperties': old}, {'additionalProperties': new}, direction)
                self.assertEqual(any(d.rule == 'additional-properties' for d in ds), incompatible, ds)

    def test_recursive_container_raw_equality_does_not_replace_comparison(self):
        ref = {'$ref': '#/components/schemas/Word'}
        for container in ({'properties': {'field': ref}}, {'items': ref}, {'additionalProperties': ref}, {'allOf': [ref]}, {'anyOf': [ref]}, {'oneOf': [ref]}, {'prefixItems': [ref]}, {'not': ref}):
            with self.subTest(container=container):
                ds = self.compare(container, copy.deepcopy(container), targets=({'Word': {'type': 'string'}}, {'Word': {'type': 'integer'}}))
                self.assertTrue(ds, ds)

    def test_genuine_model_schema_chain_under_explicit_test_only_operation(self):
        root = Path(__file__).resolve().parents[2]
        old = api.load_json(root / 'docs/openapi.json')
        # ModelsSettings is a generated component declaration, not referenced by
        # the actual paths. This fixture adds an explicit test-only HTTP root.
        path = '/__compatibility_test_only__/models'
        old['paths'][path] = {'put': {'requestBody': {'content': {'application/json': {'schema': {'$ref': '#/components/schemas/ModelsSettings'}}}}, 'responses': {'200': {'description': 'fixture'}}}}
        new = copy.deepcopy(old)
        del new['components']['schemas']['ModelOptions']['properties']['contextTokens']
        ds = api.compare_http(old, new)
        self.assertTrue(any(d.rule == 'member-removed' and d.pointer.endswith('/properties/contextTokens') and d.identity == 'PUT ' + path for d in ds), ds)

    def test_unused_generated_component_is_not_invented_as_wire_operation(self):
        root = Path(__file__).resolve().parents[2]
        old = api.load_json(root / 'docs/openapi.json')
        new = copy.deepcopy(old)
        del new['components']['schemas']['ModelOptions']['properties']['contextTokens']
        self.assertEqual(api.compare_http(old, new), [])

    def test_actual_settings_kind_map_member_deletion_has_real_operation_context(self):
        root = Path(__file__).resolve().parents[2]
        old = api.load_json(root / 'docs/openapi.json')
        # Exercise map traversal as if this experimental operation were promoted.
        old['paths']['/api/v1/datasets/{ds}/settings']['get'].pop('x-sparkles-experimental', None)
        new = copy.deepcopy(old)
        del new['components']['schemas']['SettingsKind']['properties']['etag']
        ds = api.compare_http(old, new)
        self.assertTrue(any(d.rule == 'member-removed' and d.pointer.endswith('/properties/kinds/additionalProperties/properties/etag') and d.identity == 'GET /api/v1/datasets/{ds}/settings' for d in ds), ds)

    def callback_document(self, extension=None, referenced=False):
        old = document()
        callback = {'{$request.query.url}': {'post': {'responses': {'200': {'description': 'ok'}}}}}
        old['components']['callbacks'] = {'C': callback}
        old['paths']['/books']['post']['callbacks'] = {'x-real-callback-name': {'$ref': '#/components/callbacks/C'} if referenced else callback}
        if extension is not None:
            callback['x-note'] = extension
        return old

    def assert_valid_pair(self, old, new):
        try:
            self.assertEqual(api.compare_http(old, new), [])
        except (api.InputError, TypeError, AttributeError) as error:
            self.fail(f'Valid extension was interpreted as an ordinary entry: {error}')

    def test_direct_and_referenced_callback_extensions_are_opaque(self):
        for value in ('prose', ['prose', {'description': 'data'}], {'post': {'responses': {'200': {'description': 'data'}}}}):
            for referenced in (False, True):
                with self.subTest(value=value, referenced=referenced):
                    old = self.callback_document(referenced=referenced)
                    new = self.callback_document(value, referenced)
                    self.assert_valid_pair(new, copy.deepcopy(new))
                    self.assert_valid_pair(old, new)
                    self.assert_valid_pair(new, old)

    def test_recursive_callback_with_extension_checks_real_missing_edges(self):
        old = self.callback_document('prose', referenced=True)
        operation = old['components']['callbacks']['C']['{$request.query.url}']['post']
        operation['callbacks'] = {'again': {'$ref': '#/components/callbacks/C'}}
        self.assert_valid_pair(old, copy.deepcopy(old))
        operation['requestBody'] = {'$ref': '#/components/requestBodies/Missing'}
        with self.assertRaises(api.InputError):
            api.compare_http(old, copy.deepcopy(old))

    def test_ambiguous_callback_extension_refs_remain_unsupported(self):
        old = self.callback_document({'$ref': '#/components/schemas/Input'})
        with self.assertRaisesRegex(api.InputError, 'unsupported.*context'):
            api.compare_http(old, copy.deepcopy(old))

    def test_paths_and_responses_extensions_are_not_paths_or_statuses(self):
        for kind in ('paths', 'responses'):
            for value in ('prose', ['data'], {'get': {'responses': {'200': {'description': 'data'}}}, 'content': {'application/json': {'schema': {'type': 'string'}}}}):
                with self.subTest(kind=kind, value=value):
                    old = document()
                    container = old['paths'] if kind == 'paths' else old['paths']['/books']['post']['responses']
                    container['x-note'] = value
                    new = copy.deepcopy(old)
                    other = new['paths'] if kind == 'paths' else new['paths']['/books']['post']['responses']
                    del other['x-note']
                    self.assert_valid_pair(old, copy.deepcopy(old))
                    self.assert_valid_pair(old, new)
                    self.assert_valid_pair(new, old)

    def test_extensions_on_fixed_objects_follow_same_opaque_policy(self):
        old = document()
        for obj in (old, old['components'], old['paths']['/books'], old['paths']['/books']['post'], old['paths']['/books']['post']['responses']['200']):
            obj['x-note'] = ['data', {'description': 'text'}]
        self.assert_valid_pair(old, copy.deepcopy(old))

    def test_genuine_x_prefixed_schema_and_property_names_are_compared(self):
        ref = {'$ref': '#/components/schemas/x-word'}
        old = {'x-word': {'properties': {'x-field': {'type': 'string'}}}}
        new = copy.deepcopy(old)
        del new['x-word']['properties']['x-field']
        ds = self.compare(ref, copy.deepcopy(ref), targets=(old, new))
        self.assertTrue(any(d.rule == 'member-removed' and d.pointer.endswith('/properties/x-field') for d in ds), ds)

    def test_genuine_x_prefixed_component_entries_are_not_extensions(self):
        for category in ('parameters', 'headers', 'requestBodies', 'responses', 'pathItems', 'callbacks', 'links', 'examples', 'securitySchemes'):
            with self.subTest(category=category):
                old = document()
                old['components'][category] = {'x-real-name': {'$ref': f'#/components/{category}/Missing'}}
                with self.assertRaises(api.InputError):
                    api.compare_http(old, copy.deepcopy(old))

    def test_genuine_x_prefixed_header_and_webhook_names_keep_reference_validation(self):
        for kind in ('header', 'webhook'):
            with self.subTest(kind=kind):
                old = document()
                if kind == 'header':
                    old['paths']['/books']['post']['responses']['200']['headers'] = {'x-real-header': {'schema': {'$ref': '#/components/schemas/Missing'}}}
                else:
                    old['webhooks'] = {'x-real-webhook': {'post': {'responses': {'200': {'$ref': '#/components/responses/Missing'}}}}}
                with self.assertRaises(api.InputError):
                    api.compare_http(old, copy.deepcopy(old))

    def test_x_prefixed_oauth_scope_is_preserved_as_security_metadata(self):
        old = document()
        old['components']['securitySchemes'] = {'oauth': {'type': 'oauth2', 'flows': {'clientCredentials': {'tokenUrl': 'https://example.invalid/token', 'scopes': {'x-real-scope': 'read'}}}}}
        new = copy.deepcopy(old)
        new['components']['securitySchemes']['oauth']['flows']['clientCredentials']['scopes']['x-real-scope'] = 'write'
        ds = api.compare_http(old, new)
        self.assertTrue(any(d.rule == 'security-review' for d in ds), ds)


class CliContracts(unittest.TestCase):
    def setUp(self):
        self.old = cli()
        self.new = copy.deepcopy(self.old)

    def rules(self):
        return {d.rule for d in api.compare_cli(self.old, self.new)}

    def test_same_and_addition(self):
        self.new['command']['flags']['--new'] = {'required': False}
        self.assertEqual(self.rules(), set())

    def test_root_rename(self):
        self.new['command']['name'] = 'renamed'
        self.assertIn('command-renamed', self.rules())

    def test_removed_global_flag(self):
        del self.new['command']['flags']['--cache']
        self.assertIn('flag-removed', self.rules())

    def test_hidden_flag_still_parses(self):
        self.new['command']['flags']['--cache']['hidden'] = True
        self.assertEqual(self.rules(), set())

    def test_hidden_flag_removed_later(self):
        self.old['command']['flags']['--cache']['hidden'] = True
        del self.new['command']['flags']['--cache']
        self.assertIn('flag-removed', self.rules())

    def test_hidden_flag_contract_change(self):
        self.new['command']['flags']['--cache']['hidden'] = True
        self.new['command']['flags']['--cache']['required'] = True
        self.assertIn('argument-changed', self.rules())

    def test_removed_subcommand(self):
        self.new['command']['commands'] = {}
        self.assertIn('command-removed', self.rules())

    def test_removed_visible_alias(self):
        self.new['command']['commands']['query']['aliases'] = []
        self.assertIn('command-alias-removed', self.rules())

    def test_alias_retains_old_command_spelling(self):
        q = self.new['command']['commands'].pop('query')
        q['name'] = 'select'
        q['aliases'].append('query')
        self.new['command']['commands']['select'] = q
        self.assertEqual(self.rules(), set())

    def test_flag_contract_change(self):
        self.new['command']['flags']['--cache']['arity'] = [0, 1]
        self.assertIn('argument-changed', self.rules())

    def test_positional_order_contract(self):
        self.new['command']['commands']['query']['positionals'][0]['index'] = 2
        self.assertIn('positional-changed', self.rules())

    def test_same_shaped_positional_id_reorder(self):
        first = self.old['command']['commands']['query']['positionals'][0]
        self.old['command']['commands']['query']['positionals'].append({**first, 'id': 'output', 'index': 2})
        self.new = copy.deepcopy(self.old)
        positions = self.new['command']['commands']['query']['positionals']
        positions[0]['id'], positions[1]['id'] = positions[1]['id'], positions[0]['id']
        self.assertIn('positional-changed', self.rules())

    def test_lossy_positional_identity_is_refused(self):
        for tree in (self.old, self.new):
            del tree['command']['commands']['query']['positionals'][0]['id']
        with self.assertRaises(api.InputError):
            self.rules()

    def test_invalid_or_duplicate_positional_identity_is_refused(self):
        for value in ('', 1, 'input'):
            with self.subTest(value=value):
                self.new = copy.deepcopy(self.old)
                positions = self.new['command']['commands']['query']['positionals']
                positions.append({**positions[0], 'id': value, 'index': 2})
                with self.assertRaises(api.InputError):
                    self.rules()

    def test_invalid_or_duplicate_positional_index_is_refused(self):
        for value in (0, True, 1):
            with self.subTest(value=value):
                self.new = copy.deepcopy(self.old)
                positions = self.new['command']['commands']['query']['positionals']
                positions.append({**positions[0], 'id': 'output', 'index': value})
                with self.assertRaises(api.InputError):
                    self.rules()

    def test_feature_profile_mismatch_is_not_removal(self):
        self.new['profile'] = 'stripped'
        with self.assertRaises(api.InputError):
            api.compare_cli(self.old, self.new)

    def test_unknown_tree_version_refused(self):
        self.new['schema_version'] = 99
        with self.assertRaises(api.InputError):
            api.compare_cli(self.old, self.new)


class ExceptionPolicy(unittest.TestCase):
    def setUp(self):
        self.d = api.Diagnostic('http', 'POST /books', '/properties/name', 'member-removed')
        self.data = {'baseline': {'id': 'v0.1.0', 'kind': 'release', 'version': '0.1.0'}}
        self.entry = dict(zip(('surface', 'identity', 'pointer', 'rule', 'severity'), self.d.key()))
        self.entry.update(baseline='v0.1.0', target='0.2.0', reason='Required by the next minor contract', changelog='0.2.0-compatibility', disposition='break')
        self.log = '## 0.2.0\n\n### Compatibility\n\nA documented break.\n'

    def apply(self, target='0.2.0'):
        return api.apply_entries([self.d], self.data, {'schema_version': 1, 'entry': [self.entry]}, target, self.log)

    def test_exact_development_entries_are_scoped_to_the_core_baseline(self):
        log = '## Unreleased\n\n### Compatibility\n'
        for surface in ('http', 'cli', 'rust', 'bindings'):
            d = api.Diagnostic(surface, 'name', '/path', 'removed')
            entry = dict(self.entry, surface=surface, identity='name', pointer='/path', rule='removed',
                         baseline=api.CORE_ID, disposition='development', changelog='unreleased-compatibility')
            breaks = {'schema_version': 1, 'entry': [entry]}
            self.assertFalse(api.review_entries([d], api.CORE_BASELINE, breaks, '0.2.0', log, {surface}))
            self.assertEqual(api.review_entries([d], self.data['baseline'], breaks, '0.2.0', log, {surface}), [d])
            with self.assertRaisesRegex(api.InputError, 'stale'):
                api.review_entries([], api.CORE_BASELINE, breaks, '0.2.0', log, {surface})

    def test_declared_preone_minor_break(self):
        self.assertEqual(self.apply(), [])

    def test_reviewed_uncertain_minor_break_uses_same_version_rules(self):
        self.d = api.Diagnostic('http', 'POST /books', '/properties/name', 'composition-review', 'review')
        self.entry.update(rule=self.d.rule, severity='review')
        self.assertEqual(self.apply(), [])
        self.entry.update(target='0.1.1', changelog='0.1.1-compatibility')
        self.log = self.log.replace('0.2.0', '0.1.1')
        with self.assertRaises(api.InputError):
            self.apply('0.1.1')

    def test_patch_cannot_waive_break(self):
        self.entry.update(target='0.1.1', changelog='0.1.1-compatibility')
        self.log = self.log.replace('0.2.0', '0.1.1')
        with self.assertRaises(api.InputError):
            self.apply('0.1.1')

    def test_stable_minor_cannot_waive_break(self):
        self.data['baseline']['version'] = '1.1.0'
        self.entry.update(target='1.2.0', changelog='1.2.0-compatibility')
        self.log = self.log.replace('0.2.0', '1.2.0')
        with self.assertRaises(api.InputError):
            self.apply('1.2.0')

    def test_proven_break_cannot_be_called_nonbreaking(self):
        self.entry['disposition'] = 'nonbreaking-review'
        with self.assertRaises(api.InputError):
            self.apply()

    def test_stale_wrong_pointer_rule_baseline_target_and_wildcards_fail(self):
        for key, value in [('pointer', '/wrong'), ('rule', 'wrong'), ('baseline', 'v0.0.1'), ('target', '0.3.0'), ('identity', '*')]:
            with self.subTest(key=key):
                old = self.entry[key]
                self.entry[key] = value
                with self.assertRaises(api.InputError):
                    self.apply()
                self.entry[key] = old

    def test_duplicate_entry_fails(self):
        with self.assertRaises(api.InputError):
            api.apply_entries([self.d], self.data, {'schema_version': 1, 'entry': [self.entry, self.entry]}, '0.2.0', self.log)

    def test_changelog_anchor_and_compatibility_heading_are_required(self):
        for log in ('## 0.2.0\n### Changed\nAnything', '## 0.3.0\n### Compatibility\nAnything'):
            with self.subTest(log=log), self.assertRaises(api.InputError):
                api.apply_entries([self.d], self.data, {'schema_version': 1, 'entry': [self.entry]}, '0.2.0', log)

    def test_bootstrap_allows_explicit_equal_version_development_review(self):
        self.data['baseline']['kind'] = 'bootstrap'
        self.entry.update(target='0.1.0', disposition='development', changelog='unreleased-compatibility')
        self.log = '## Unreleased\n\n### Compatibility\n\nA reviewed development change.\n'
        self.assertEqual(self.apply('0.1.0'), [])
        self.data['baseline']['kind'] = 'release'
        with self.assertRaises(api.InputError):
            self.apply('0.1.0')

    def test_invalid_and_downgrade_versions(self):
        for value in (
            '01.2.0',
            '0.2',
            '0.2.0-pre',
            '0.1.0-rc.0',
            '0.1.0-rc.01',
            '0.1.0-alpha.1',
            '0.1.0-beta.1',
            '0.1.0-rc.1+build',
            '0.1.0+build',
            '0.1.0-rc',
            '0.1.0-rc.',
            '0.1.0-rc.1.2',
            'v0.1.0-rc.1',
            '0.0.9',
            '0.0.9-rc.1',
        ):
            with self.subTest(value=value), self.assertRaises(api.InputError):
                self.apply(value)

    def test_rc_version_parsing_and_ordering(self):
        ordered = [
            '0.1.0-rc.1',
            '0.1.0-rc.2',
            '0.1.0-rc.10',
            '0.1.0',
            '0.1.1-rc.1',
            '0.1.1',
            '0.2.0-rc.1',
            '0.2.0',
            '1.0.0-rc.1',
            '1.0.0',
        ]
        parsed = [api.version(value) for value in ordered]
        self.assertEqual(parsed, sorted(parsed))
        for earlier, later in zip(parsed, parsed[1:]):
            self.assertLess(earlier, later)
        for bad in (
            None,
            123,
            '0.1.0-rc.0',
            '0.1.0-rc.01',
            '0.1.0-alpha.1',
            '0.1.0-rc.1+build',
            '0.1.0+build',
            '0.1.0-rc',
            '0.1.0-rc.',
            'v0.1.0-rc.1',
        ):
            with self.subTest(bad=bad), self.assertRaises(api.InputError):
                api.version(bad)

    def test_bootstrap_accepts_target_line_rc_with_release_or_unreleased_anchor(self):
        self.data['baseline']['kind'] = 'bootstrap'
        self.entry.update(target='0.1.0-rc.1', disposition='development', changelog='unreleased-compatibility')
        self.log = '## Unreleased\n\n### Compatibility\n\nReviewed pre-release note.\n'
        self.assertEqual(self.apply('0.1.0-rc.1'), [])

        self.entry['changelog'] = '0.1.0-rc.1-compatibility'
        for heading in (
            '## 0.1.0-rc.1',
            '## [0.1.0-rc.1]',
            '## 0.1.0-rc.1 - 2026-12-29',
            '## [0.1.0-rc.1] - 2026-12-29',
        ):
            with self.subTest(heading=heading):
                self.log = f'## Unreleased\n\n{heading}\n\n### Format\n\nNone.\n\n### Compatibility\n\nRC note.\n'
                self.assertEqual(self.apply('0.1.0-rc.1'), [])

        # An empty Unreleased section above the RC heading must not satisfy unreleased-compatibility.
        self.entry['changelog'] = 'unreleased-compatibility'
        self.log = '## Unreleased\n\n## [0.1.0-rc.1] - 2026-12-29\n\n### Compatibility\n\nRC note.\n'
        with self.assertRaisesRegex(api.InputError, 'Compatibility heading'):
            self.apply('0.1.0-rc.1')

        # Duplicate, malformed, or mismatched release headings fail.
        self.entry['changelog'] = '0.1.0-rc.1-compatibility'
        for bad_log in (
            '## [0.1.0-rc.1\n\n### Compatibility\n',
            '## 0.1.0-rc.1]\n\n### Compatibility\n',
            '## [0.1.0-rc.1] - 2026-12-29\n\n### Compatibility\n\n## 0.1.0-rc.1\n\n### Compatibility\n',
        ):
            with self.subTest(bad_log=bad_log), self.assertRaisesRegex(api.InputError, 'release anchor'):
                api.apply_entries([self.d], self.data, {'schema_version': 1, 'entry': [self.entry]}, '0.1.0-rc.1', bad_log)

        # Bootstrap still requires development disposition and rejects earlier lines.
        self.log = '## [0.1.0-rc.1] - 2026-12-29\n\n### Compatibility\n\nRC note.\n'
        self.entry['disposition'] = 'break'
        with self.assertRaisesRegex(api.InputError, 'development review'):
            self.apply('0.1.0-rc.1')
        self.entry.update(target='0.0.9-rc.1', disposition='development', changelog='unreleased-compatibility')
        with self.assertRaisesRegex(api.InputError, 'precedes baseline'):
            self.apply('0.0.9-rc.1')

    def test_release_baseline_rc_precedence_and_waiver_rules(self):
        # A release candidate for an already-shipped release precedes the release baseline.
        self.entry.update(target='0.1.0-rc.1', changelog='0.1.0-rc.1-compatibility', disposition='break')
        self.log = '## [0.1.0-rc.1] - 2026-12-29\n\n### Compatibility\n\nNote.\n'
        with self.assertRaisesRegex(api.InputError, 'precedes baseline'):
            self.apply('0.1.0-rc.1')

        # Pre-1.0 minor RC may declare a break with a dated bracketed changelog heading.
        self.entry.update(target='0.2.0-rc.1', changelog='0.2.0-rc.1-compatibility', disposition='break')
        self.log = '## [0.2.0-rc.1] - 2026-12-29\n\n### Compatibility\n\nBreaking change.\n'
        self.assertEqual(self.apply('0.2.0-rc.1'), [])

        # Patch RC and stable minor RC cannot waive breaks.
        self.entry.update(target='0.1.1-rc.1', changelog='0.1.1-rc.1-compatibility')
        self.log = '## [0.1.1-rc.1] - 2026-12-29\n\n### Compatibility\n\nNote.\n'
        with self.assertRaisesRegex(api.InputError, 'cannot waive breaks'):
            self.apply('0.1.1-rc.1')

        self.data['baseline']['version'] = '1.1.0'
        self.entry.update(target='1.2.0-rc.1', changelog='1.2.0-rc.1-compatibility')
        self.log = '## [1.2.0-rc.1] - 2026-12-29\n\n### Compatibility\n\nNote.\n'
        with self.assertRaisesRegex(api.InputError, 'cannot waive breaks'):
            self.apply('1.2.0-rc.1')

    def test_unknown_break_schema_refused(self):
        with self.assertRaises(api.InputError):
            api.apply_entries([], self.data, {'schema_version': 99}, '0.2.0', self.log)


class CoreContracts(unittest.TestCase):
    def test_client_default_keeps_blocking_available(self):
        before = {'default': ['blocking'], 'blocking': ['tokio/rt-multi-thread']}
        after = {**before, 'default': []}
        changes = api.compare_library_features('sparkles-client', before, after)
        self.assertIn(api.Diagnostic('rust', 'sparkles-client', '/features/default/blocking',
                                     'feature-activation-removed'), changes)

    def test_library_feature_profiles_follow_aliases_and_dependency_forwarding(self):
        before = {'full': ['backup-s3'], 'backup-s3': ['backup', 'sparkles-backup/s3'],
                  'backup': ['dep:sparkles-backup']}
        # Equivalent indirection, including a cycle, preserves old callers.
        after = {**before, 'full': ['storage'], 'storage': ['full', 'backup-s3']}
        self.assertFalse(api.compare_library_features('sparkles', before, after))
        after['backup-s3'] = ['backup']
        changes = api.compare_library_features('sparkles', before, after)
        self.assertEqual({d.pointer for d in changes},
                         {'/features/full/sparkles-backup~1s3', '/features/backup-s3/sparkles-backup~1s3'})
        after['full'] = []
        changes = api.compare_library_features('sparkles', before, after)
        self.assertIn('/features/full/backup', {d.pointer for d in changes})
        del after['backup-s3']
        changes = api.compare_library_features('sparkles', before, after)
        self.assertIn('feature-removed', {d.rule for d in changes})

    def test_required_dependency_preserves_direct_and_transitive_activation(self):
        before = {'full': ['ontology'], 'ontology': ['dep:sha2']}
        after = {'full': ['ontology'], 'ontology': []}
        for spec in ({'workspace': True}, '0.10'):
            with self.subTest(spec=spec):
                self.assertFalse(api.compare_library_features('sparkles', before, after,
                                                              dependencies={'sha2': spec}))

        for dependencies in ({}, {'sha2': {'workspace': True, 'optional': True}}):
            with self.subTest(dependencies=dependencies):
                changes = api.compare_library_features('sparkles', before, after, dependencies=dependencies)
                self.assertEqual({d.pointer for d in changes},
                                 {'/features/full/dep:sha2', '/features/ontology/dep:sha2'})

    def test_required_dependency_does_not_preserve_forwarded_features(self):
        before = {'hash': ['dep:sha2', 'sha2/std']}
        changes = api.compare_library_features('sparkles', before, {'hash': []},
                                               dependencies={'sha2': {'workspace': True}})
        self.assertEqual([d.pointer for d in changes], ['/features/hash/sha2~1std'])

    def test_jvm_interop_annotations_are_part_of_the_call_signature(self):
        source = '''
public class SparklesCatalog {
    public companion object {
        @JvmStatic
        @Suppress("unused")
        @JvmOverloads @JvmName("openCatalog")
        public fun open(path: Path, options: Options = Options()): SparklesCatalog { TODO() }
    }
}
'''
        def signature(code):
            return api.binding_sources.signatures('jvm', [code], {'SparklesCatalog.open'})['SparklesCatalog.open']

        before = signature(source)
        self.assertTrue(before)
        for annotation in ['@JvmStatic', '@JvmOverloads', '@JvmName("openCatalog")']:
            with self.subTest(annotation=annotation):
                self.assertTrue(before - signature(source.replace(annotation, '')))
        self.assertTrue(before - signature(source.replace('openCatalog', 'renamed')))
        reordered = source.replace('@JvmStatic', '@kotlin.jvm.JvmOverloads').replace('@JvmOverloads', '@JvmStatic')
        self.assertEqual(before, signature(reordered))

    def test_jvm_companion_and_instance_methods_have_distinct_signatures(self):
        method = 'public fun open(path: Path): Catalog = TODO()'
        def signature(body):
            return api.binding_sources.signatures('jvm', ['public class Catalog { ' + body + ' }'],
                                                  {'Catalog.open'})['Catalog.open']
        companion = 'public companion object { ' + method + ' }'
        self.assertTrue(signature(companion) - signature(method))
        self.assertTrue(signature(method) - signature(companion))
        self.assertTrue(signature(companion + '\n' + method) - signature(companion))

    def test_companion_cannot_supply_an_instance_handle_method(self):
        source = """
public class Dataset { public fun jobs(): Jobs = Jobs() }
public class Jobs {
    companion object { @JvmStatic public fun get(name: String): Int = 1 }
}
"""
        names = {'Dataset.jobs.get', 'Jobs.get'}
        resolved = api.binding_sources.signatures('jvm', [source], names)
        self.assertTrue(resolved['Jobs.get'])
        self.assertFalse(resolved['Dataset.jobs.get'])

    def test_nested_binding_handles_do_not_share_leaf_names(self):
        for language, source in [
            ('jvm', '''
public class Dataset { public fun jobs(): Jobs = Jobs() }
public class Jobs { public fun get(name: String): Int = 1 }
public class Other { public fun get(name: String): Int = 2 }
'''),
            ('node', '''
export class Dataset {
  get jobs() {
    return {
      get: (name: string) => 1,
    };
  }
  get other() {
    return {
      get: (name: string) => 2,
    };
  }
}
'''),
        ]:
            with self.subTest(language=language):
                name = 'Dataset.jobs.get'
                def lookup(code):
                    return api.binding_sources.signatures(language, [code], {name})[name]
                self.assertTrue(lookup(source))
                self.assertFalse(lookup(source.replace('get', 'other', 1) if language == 'jvm'
                                        else source.replace('get:', 'other:', 1)))
                self.assertNotEqual(lookup(source), lookup(source.replace('name:', 'identifier:', 1)))

    def test_binding_alternatives_and_external_jena_calls(self):
        paths = api.binding_sources.paths
        self.assertEqual(list(paths('DatasetGraphSparkles.backups(repository).create')),
                         ['DatasetGraphSparkles.backups.create'])
        self.assertEqual(list(paths('Jena UpdateAction.parseExecute / UpdateExec.dataset(ds)')), [])
        self.assertEqual(list(paths('DatasetGraphSparkles.getGraph(graph).find + Jena RDFDataMgr.write')),
                         ['DatasetGraphSparkles.getGraph.find'])
        self.assertEqual(list(paths('Dataset.indexes.vector.embedUntilIdle (bounded waitMs)')),
                         ['Dataset.indexes.vector.embedUntilIdle'])
        self.assertEqual(list(paths('Dataset.branches.rename/protect/note')),
                         ['Dataset.branches.rename', 'Dataset.branches.protect', 'Dataset.branches.note'])
        self.assertEqual(list(paths('Dataset.guard.setShacl / setShex')),
                         ['Dataset.guard.setShacl', 'Dataset.guard.setShex'])

    def test_v1_port_parser_and_exception_share_the_same_identity(self):
        tree = api.core_cli()
        port = tree['command']['commands']['serve']['flags']['--port']
        self.assertEqual(port['parser']['numeric'], 'u16')
        current = copy.deepcopy(tree)
        current['command']['commands']['serve']['flags']['--port']['parser']['numeric'] = 'u8'
        d, = api.compare_cli(tree, current)
        self.assertEqual((d.identity, d.pointer, d.rule), ('sparkles serve', '/flags/--port', 'argument-changed'))
        entry = dict(zip(('surface', 'identity', 'pointer', 'rule', 'severity'), d.key()))
        entry.update(baseline=api.CORE_ID, target='0.1.0', reason='Fixture for exact exception routing',
                     disposition='development', changelog='unreleased-compatibility')
        remaining = api.review_entries([d], api.CORE_BASELINE, {'schema_version': 1, 'entry': [entry]},
                                       '0.1.0', '## Unreleased\n\n### Compatibility\n', {'cli'})
        self.assertEqual(remaining, [])

    def test_public_component_name_survives_rewriting_all_references(self):
        before = document()
        after = json.loads(json.dumps(before).replace('DatasetInfo', 'Renamed'))
        change, = api.compare_http(before, after)
        self.assertEqual((change.pointer, change.rule), ('/components/schemas/DatasetInfo', 'schema-removed'))

    def test_new_feature_gate_loses_the_minimal_profile(self):
        for declaration in ['pub use foo::Dataset;', 'pub mod dataset;']:
            old = api.rust_exports(declaration)
            new = api.rust_exports('#[cfg(feature = "backup")]\n' + declaration)
            self.assertNotEqual(old, new)
            self.assertTrue(api.compare_exports('sparkles', old, new))
            self.assertFalse(api.compare_exports('sparkles', new, old))
        for declaration in ['pub struct Example;', 'pub fn f() {}', 'pub trait T {}']:
            with self.assertRaisesRegex(api.InputError, 'facade'):
                api.rust_exports(declaration)

    def test_parser_constraints_are_protected_when_captured(self):
        old = cli()
        old['command']['flags']['--port'] = {'parser': {'numeric': 'u16', 'equals': False}}
        for field, value in [('numeric', 'u32'), ('equals', True)]:
            new = copy.deepcopy(old)
            new['command']['flags']['--port']['parser'][field] = value
            self.assertEqual(api.compare_cli(old, new)[0].rule, 'argument-changed')

    def test_intermediate_accessors_and_optional_parameters(self):
        source = """
class Dataset:
    @property
    def jobs(self) -> Jobs: ...
class Jobs:
    def run(self, id: int, name: str = ...) -> bool: ...
"""
        def changes(modified):
            names = {'Dataset.jobs.run'}
            return api.python_changes(api.python_signatures(source, names),
                                      api.python_signatures(modified, names))
        for addition in [', *, timeout: float | None = None', ', extra: int = ...']:
            self.assertFalse(changes(source.replace('...)', '...' + addition + ')')))
        for old, new in [('@property', ''), ('jobs(self)', 'jobs(self, arg: int)'),
                         ('id: int', 'id: str'), ('id: int', 'key: int'),
                         ('id: int', '*, id: int'), (' = ...', ''), ('...)', '..., *, extra: int)')]:
            with self.subTest(old=old, new=new):
                self.assertTrue(changes(source.replace(old, new)))

    def test_binding_owners_and_parameter_types(self):
        for language, source in [
            ('node', 'export class Dataset { stats(o: string | number) {} }\nexport class Other { stats() {} }'),
            ('jvm', 'public class Dataset { public fun stats(o: Long): Int = 0 }\npublic class Other { public fun stats(): Int = 1 }'),
        ]:
            with self.subTest(language=language):
                def signatures(code):
                    return api.binding_sources.signatures(language, [code], {'Dataset.stats'})
                before = signatures(source)
                self.assertTrue(before['Dataset.stats'])
                self.assertFalse(signatures(source.replace('stats(', 'old(', 1)).get('Dataset.stats'))
                self.assertNotEqual(before, signatures(source.replace('string | number', 'number').replace('Long', 'Int')))
                with self.assertRaisesRegex(ValueError, 'sources'):
                    signatures('')

    def test_operation_id_is_a_generated_client_contract(self):
        before, after = document(), document()
        before['paths']['/books']['post']['operationId'] = 'createBook'
        after['paths']['/books']['post']['operationId'] = 'insertBook'
        self.assertEqual([d.rule for d in api.compare_http(before, after)], ['operation-id-changed'])

    def test_public_facade_exports_include_aliases_and_grouped_reexports(self):
        source = '''pub mod query;
pub use foo::{Dataset, Summary as Report,};
pub use another::thing as Thing;
// pub use hidden::Private;
pub(crate) use foo::NotPublic;
'''
        self.assertEqual(set(api.rust_exports(source)), {'query', 'Dataset', 'Report', 'Thing'})

    def test_parity_macros_include_feature_gated_and_library_only_keys(self):
        source = '''
        op!("get", "dataset.get", |ds| ds.get()),
        op_if!("geo", "places", "geo.places", |ds| ds.places()),
        server_only!("login", Credentials),
        const EXTRA_KEYS: &[&str] = &["catalog.open"];
        '''
        operations, keys = api.parity_keys(source)
        self.assertEqual(operations, {'get': 'dataset.get', 'places': 'geo.places', 'login': None})
        self.assertEqual(keys, {'dataset.get', 'geo.places', 'catalog.open'})
        with self.assertRaisesRegex(api.InputError, 'duplicate.*get'):
            api.parity_keys(source + 'server_only!("get", Process),')

    def test_shipped_names_cannot_be_renamed_or_return_to_planned(self):
        before = {'dataset.query': {'python': 'Dataset.query', 'node': 'Dataset.query', 'jvm': 'planned: later'}}
        after = copy.deepcopy(before)
        after['dataset.query']['jvm'] = 'Dataset.query'
        self.assertFalse(api.compare_bindings(before, after))
        for language in ('python', 'node'):
            for name in ('Dataset.queryV2', 'planned: later', 'skip: later'):
                changed = copy.deepcopy(after)
                changed['dataset.query'][language] = name
                diagnostic, = api.compare_bindings(before, changed)
                self.assertEqual(diagnostic.pointer, '/' + language)
                self.assertIn('Dataset.query', diagnostic.rule)
        self.assertEqual(api.compare_bindings(before, {})[0].rule, 'surface-key-removed')

    def test_python_signature_follows_properties_to_the_named_handle(self):
        stub = '''
class Dataset:
    @property
    def jobs(self) -> "Jobs": ...
class Jobs:
    def run(self, name: str) -> int: ...
class Other:
    def run(self, name: str) -> int: ...
'''
        names = {'Dataset.jobs.run'}
        original = api.python_signatures(stub, names)
        changed = api.python_signatures(stub.replace('name: str', 'id: int', 1), names)
        self.assertNotEqual(original, changed)
        with self.assertRaisesRegex(api.InputError, 'Dataset.jobs.run'):
            api.python_signatures(stub.replace('def run', 'def runV2', 1), names)
        with self.assertRaisesRegex(api.InputError, 'handle return'):
            api.python_signatures(stub.replace('"Jobs"', 'Unknown'), names)


class InventoryIntegrity(unittest.TestCase):
    def setUp(self):
        import tempfile
        import hashlib
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / 'docs').mkdir()
        self.path = self.root / 'docs/api-compatibility.toml'
        for surface, value in [('http', document()), ('cli', cli())]:
            (self.root / f'docs/{surface}.json').write_text(json.dumps(value))
        self.text = '''schema_version = 1
enforced = ["http", "cli", "rust-source", "binding-source", "cli-json-exit"]
pending = ["mcp", "metrics", "deprecation", "release-install", "rust-semver", "published-pyi", "published-dts", "jvm-binary"]
[baseline]
id = "bootstrap-abcdef"
kind = "bootstrap"
source = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
version = "0.1.0"
released = false
profile = "standard"
features = ["auth", "mcp"]
'''
        for surface in ('http', 'cli'):
            digest = hashlib.sha256((self.root / f'docs/{surface}.json').read_bytes()).hexdigest()
            self.text += f'\n[{surface}]\npath = "docs/{surface}.json"\nsha256 = "{digest}"\n'
        capture = self.root / api.CORE_CLI
        capture.parent.mkdir(parents=True)
        capture.write_bytes((api.ROOT / api.CORE_CLI).read_bytes())
        self.text += f'\n[core]\nsource = "{api.CORE_SOURCE}"\ncli_path = "{api.CORE_CLI}"\ncli_sha256 = "{api.CORE_SHA}"\n'
        self.path.write_text(self.text)

    def check(self):
        return api.inventory(self.path, self.root)

    def test_inventory_valid(self):
        self.assertEqual(self.check()['baseline']['kind'], 'bootstrap')

    def test_v1_source_and_capture_cannot_be_substituted(self):
        for replacement in [self.text.replace(api.CORE_SOURCE, 'b' * 40),
                            self.text.replace('cli_sha256 = "', 'cli_sha256 = "00')]:
            self.path.write_text(replacement)
            with self.assertRaisesRegex(api.InputError, 'v1'):
                self.check()

    def test_substituted_capture_and_matching_manifest_digest_are_refused(self):
        import hashlib
        payload = json.dumps(cli()).encode()
        path = self.root / 'docs/substitute.json'
        path.write_bytes(payload)
        self.path.write_text(self.text.replace(api.CORE_CLI, 'docs/substitute.json').replace(
            api.CORE_SHA, hashlib.sha256(payload).hexdigest()))
        with self.assertRaisesRegex(api.InputError, 'v1'):
            self.check()
        path = self.root / api.CORE_CLI
        path.write_bytes(payload)
        self.path.write_text(self.text.replace(api.CORE_SHA, hashlib.sha256(payload).hexdigest()))
        with self.assertRaisesRegex(api.InputError, 'v1'):
            self.check()

    def test_inventory_missing_digest_or_file_fails(self):
        (self.root / 'docs/http.json').unlink()
        with self.assertRaises(OSError):
            self.check()

    def test_inventory_damage_fails(self):
        (self.root / 'docs/http.json').write_text('{}')
        with self.assertRaises(api.InputError):
            self.check()

    def test_inventory_refuses_lossy_cli_even_with_matching_digest(self):
        import hashlib
        path = self.root / 'docs/cli.json'
        previous_digest = hashlib.sha256(path.read_bytes()).hexdigest()
        tree = json.loads(path.read_text())
        del tree['command']['commands']['query']['positionals'][0]['id']
        path.write_text(json.dumps(tree))
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        self.path.write_text(self.text.replace(previous_digest, digest))
        with self.assertRaisesRegex(api.InputError, 'argument IDs'):
            self.check()

    def test_path_traversal_and_unknown_schema_and_no_surface_fail(self):
        for old, new in [('docs/http.json', '../http.json'), ('schema_version = 1', 'schema_version = 9'), ('["http", "cli", "rust-source", "binding-source", "cli-json-exit"]', '[]')]:
            with self.subTest(new=new):
                self.path.write_text(self.text.replace(old, new))
                with self.assertRaises(api.InputError):
                    self.check()

    def test_bootstrap_cannot_pretend_it_shipped(self):
        self.path.write_text(self.text.replace('released = false', 'released = true'))
        with self.assertRaises(api.InputError):
            self.check()

    def test_duplicate_toml_identity_fails(self):
        self.path.write_text(self.text + '\n[baseline]\nid = "other"\n')
        with self.assertRaises(ValueError):
            self.check()

    def test_released_http_version_must_match(self):
        self.path.write_text(self.text.replace('kind = "bootstrap"', 'kind = "release"').replace('released = false', 'released = true'))
        with self.assertRaises(api.InputError):
            self.check()

    def test_duplicate_json_keys_fail(self):
        file = self.root / 'duplicate.json'
        file.write_text('{"a":1,"a":2}')
        with self.assertRaises(api.InputError):
            api.load_json(file)

    def test_symlink_escape_fails(self):
        (self.root / 'docs/escape').symlink_to(self.root.parent, target_is_directory=True)
        with self.assertRaises(api.InputError):
            api.safe_path(self.root, 'docs/escape/outside.json')

    def test_trusted_base_prevents_silent_baseline_replacement(self):
        import subprocess
        def git(*args):
            return subprocess.check_output(['git', '-C', str(self.root), *args], stderr=subprocess.DEVNULL).decode().strip()
        git('init', '-q')
        git('add', 'docs')
        git('-c', 'commit.gpgsign=false', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', 'baseline')
        base = git('rev-parse', 'HEAD')
        data = self.check()
        api.check_base_inventory(data, base, self.root)
        data['baseline']['kind'] = 'release'
        with self.assertRaises(api.InputError):
            api.check_base_inventory(data, base, self.root)


class LegacyRenameContract(unittest.TestCase):
    def setUp(self):
        root = Path(__file__).resolve().parents[2]
        self.old = api.load_json(root / 'docs/openapi-bootstrap-7c533eaa9042.json')
        self.data = {
            'baseline': {'kind': 'bootstrap', 'source': api.LEGACY_RENAME_SOURCE},
            'http': {'sha256': api.LEGACY_RENAME_SHA, 'legacy_rename_content': api.legacy_rename_record()},
        }

    def test_exact_old_rule_preserves_members_requiredness_and_other_document_fields(self):
        new = api.normalize_baseline_http(self.old, self.data)
        old_schema = self.old['paths']['/$/datasets/{ds}/rename']['post']['responses']['200']['content']
        new_schema = new['paths']['/$/datasets/{ds}/rename']['post']['responses']['200']['content']['application/json']['schema']
        self.assertEqual(old_schema, new_schema)
        restored = copy.deepcopy(new)
        restored['paths']['/$/datasets/{ds}/rename']['post']['responses']['200']['content'] = old_schema
        self.assertEqual(self.old, restored)
        self.assertEqual(api.compare_http(new, copy.deepcopy(new)), [])

    def test_current_malformed_content_never_uses_old_rule(self):
        normalized = api.normalize_baseline_http(self.old, self.data)
        with self.assertRaises(api.InputError):
            api.compare_http(normalized, self.old)

    def test_extra_old_annotation_or_different_shape_cannot_use_rule(self):
        for key, value in [('description', 'unregistered annotation'), ('type', 'array')]:
            old = copy.deepcopy(self.old)
            old['paths']['/$/datasets/{ds}/rename']['post']['responses']['200']['content'][key] = value
            with self.subTest(key=key), self.assertRaises(api.InputError):
                api.normalize_baseline_http(old, self.data)

    def test_source_digest_pointer_and_shape_registration_are_exact(self):
        for key in ('source', 'baseline_sha256', 'pointer', 'expected_shape_sha256'):
            data = copy.deepcopy(self.data)
            data['http']['legacy_rename_content'][key] = 'unregistered'
            with self.subTest(key=key), self.assertRaises(api.InputError):
                api.normalize_baseline_http(self.old, data)

    def test_another_malformed_location_is_refused(self):
        new = api.normalize_baseline_http(self.old, self.data)
        new['paths']['/other'] = {'get': {'responses': {'200': {'content': {'type': 'string'}}}}}
        with self.assertRaises(api.InputError):
            api.compare_http(api.normalize_baseline_http(self.old, self.data), new)

    def test_corrected_response_members_still_cannot_disappear(self):
        old = api.normalize_baseline_http(self.old, self.data)
        new = copy.deepcopy(old)
        del new['paths']['/$/datasets/{ds}/rename']['post']['responses']['200']['content']['application/json']['schema']['properties']['renamedFrom']
        ds = api.compare_http(old, new)
        self.assertTrue(any(d.identity == 'POST /$/datasets/{ds}/rename' and d.rule == 'member-removed' and d.pointer.endswith('/properties/renamedFrom') for d in ds), ds)


class SurfaceCutover(unittest.TestCase):
    base = '25049b59af4d48e79a68e6f7c74fd9aa2d623bfe'
    tip = 'cc955dc25032e0e1a6c32f9202e62730678f7dbf'

    def setUp(self):
        self.data = api.read_toml(api.ROOT / 'docs/api-compatibility.toml')

    def test_inventory_names_the_landed_source(self):
        source = '5c3e749f4c315c7899eaa9e8024982f66bae2bf8'
        self.assertEqual(self.data['baseline']['source'], source)
        self.assertEqual(self.data['core']['source'], source)
        self.assertEqual(api.CORE_SOURCE, source)

    def test_approved_transition_from_either_trusted_inventory(self):
        for base in (self.base, self.tip):
            with self.subTest(base=base):
                api.check_base_inventory(self.data, base)

    def test_rejects_modified_inventory(self):
        for section, key, value in [
            ('baseline', 'released', True), ('baseline', 'features', ['reasoning']),
            ('http', 'sha256', '0' * 64), ('cli', 'sha256', '0' * 64),
            ('core', 'cli_sha256', '0' * 64),
        ]:
            changed = copy.deepcopy(self.data)
            changed[section][key] = value
            for base in (self.base, self.tip):
                with self.subTest(base=base, section=section, key=key), self.assertRaises(api.InputError):
                    api.check_base_inventory(changed, base)

    def test_rejects_changed_prior_capture(self):
        from unittest.mock import patch
        git = api.git_run

        def untrusted(root, *args, **kwargs):
            result = git(root, *args, **kwargs)
            if args[0] == 'show' and args[1].endswith(':docs/api-compatibility.toml'):
                digest = api.LEGACY_RENAME_SHA if args[1].startswith(self.base + ':') else api.CORE_SHA
                result.stdout = result.stdout.replace(digest.encode(), b'0' * 64)
            return result

        with patch.object(api, 'git_run', untrusted):
            for base in (self.base, self.tip):
                with self.subTest(base=base), self.assertRaises(api.InputError):
                    api.check_base_inventory(self.data, base)

    def test_rejects_head_without_cutover(self):
        from unittest.mock import patch
        git = api.git_run

        def before_cutover(root, *args, **kwargs):
            if args[0] == 'merge-base' and args[-1] == 'HEAD':
                args = (*args[:-1], self.base)
            return git(root, *args, **kwargs)

        with patch.object(api, 'git_run', before_cutover):
            for base in (self.base, self.tip):
                with self.subTest(base=base), self.assertRaises(api.InputError):
                    api.check_base_inventory(self.data, base)


class BootstrapTrust(unittest.TestCase):
    def setUp(self):
        import tempfile
        import subprocess
        from unittest.mock import patch
        self.subprocess = subprocess
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name) / 'origin'
        self.root.mkdir()
        self.git('init', '-q')
        self.base = self.commit('base')
        self.source = self.commit('approved source')
        self.tip = self.commit('current source')
        self.data = {'baseline': {'kind': 'bootstrap', 'source': self.source}, 'http': {'sha256': api.LEGACY_RENAME_SHA}}
        self.data['core'] = api.CORE_CAPTURE.copy()
        self.patch = patch.object(api, 'BOOTSTRAP_SOURCE', self.source)
        self.patch.start()
        self.addCleanup(self.patch.stop)

    def git(self, *args, root=None):
        return self.subprocess.check_output(['git', '-C', str(root or self.root), *args], stderr=self.subprocess.DEVNULL).decode().strip()

    def commit(self, text):
        (self.root / 'marker').write_text(text)
        self.git('add', 'marker')
        self.git('-c', 'core.hooksPath=/dev/null', '-c', 'commit.gpgsign=false', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', text)
        return self.git('rev-parse', 'HEAD')

    def test_untrusted_initial_core_capture_is_rejected_before_comparing_inventories(self):
        for field, value in [('cli_path', 'new.json'), ('cli_sha256', 'a' * 64)]:
            changed = copy.deepcopy(self.data)
            changed['core'][field] = value
            with self.assertRaisesRegex(api.InputError, 'v1 core enrollment'):
                api.check_base_inventory(changed, self.base, self.root)

    def test_initial_batch_base_can_precede_approved_source(self):
        api.check_base_inventory(self.data, self.base, self.root)

    def test_initial_merge_base_can_follow_approved_source(self):
        api.check_base_inventory(self.data, self.tip, self.root)

    def test_initial_anchor_cannot_move_to_pr_selected_commit(self):
        self.data['baseline']['source'] = self.tip
        with self.assertRaises(api.InputError):
            api.check_base_inventory(self.data, self.base, self.root)

    def test_initial_digest_cannot_change_with_anchor(self):
        self.data['http']['sha256'] = 'b' * 64
        with self.assertRaises(api.InputError):
            api.check_base_inventory(self.data, self.base, self.root)

    def test_approved_source_must_be_in_current_history(self):
        self.git('checkout', '-q', '--detach', self.base)
        with self.assertRaises(api.InputError):
            api.check_base_inventory(self.data, self.base, self.root)

    def test_diverged_trusted_base_fails(self):
        self.git('checkout', '-q', '--detach', self.base)
        other = self.commit('diverged')
        self.git('checkout', '-q', '--detach', self.tip)
        with self.assertRaises(api.InputError):
            api.check_base_inventory(self.data, other, self.root)

    def test_missing_history_fails(self):
        with self.assertRaises(api.InputError):
            api.check_base_inventory(self.data, 'b' * 40, self.root)

    def test_shallow_history_is_not_successful_proof(self):
        shallow = self.root.parent / 'shallow'
        self.subprocess.run(['git', 'clone', '-q', '--depth=1', self.root.as_uri(), str(shallow)], check=True, stderr=self.subprocess.DEVNULL)
        self.assertEqual(self.git('rev-parse', '--is-shallow-repository', root=shallow), 'true')
        with self.assertRaises(api.InputError):
            api.check_base_inventory(self.data, self.tip, shallow)


class CliBaselineSeparation(unittest.TestCase):
    def setUp(self):
        import io
        import tempfile
        from contextlib import redirect_stderr, redirect_stdout
        self.io = io
        self.redirect_stdout = redirect_stdout
        self.redirect_stderr = redirect_stderr
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.dir = Path(self.temp.name)
        self.real_breaks = (api.ROOT / 'docs/api-breaks.toml').read_text()

    def run_main(self, argv):
        out, err = self.io.StringIO(), self.io.StringIO()
        with self.redirect_stdout(out), self.redirect_stderr(err):
            code = api.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_check_manifest_rejects_replaced_cli_digest(self):
        path = self.dir / 'inventory.toml'
        original = (api.ROOT / 'docs/api-compatibility.toml').read_text()
        path.write_text(original.replace(api.CORE_SHA, '0' * 64, 1))
        code, _, err = self.run_main(['--check-manifest', '--manifest', str(path)])
        self.assertEqual(code, 2)
        self.assertIn('unapproved 0.1.0 baseline', err)

    def test_pinned_cli_keeps_variant_inputs_optional(self):
        commands = api.core_cli()['command']['commands']
        archive = commands['dataset']['commands']['archive']['commands']['import']
        self.assertFalse(archive['flags']['--file']['required'])
        self.assertTrue(archive['flags']['--to']['required'])
        validators = commands['graph']['commands']['validate']['commands']
        for kind, flags in [('shacl', ['--shapes']), ('shex', ['--schema', '--shapes', '-s'])]:
            for flag in flags:
                self.assertFalse(validators[kind]['flags'][flag]['required'])

    def test_live_cli_detects_removal_and_rejects_stale_exception(self):
        live = copy.deepcopy(api.core_cli())
        flags = live['command']['commands']['index']['commands']['vector']['commands']['create']['flags']
        del flags['--store']
        live_path = self.dir / 'live.json'
        live_path.write_text(json.dumps(live))
        args = ['--surface', 'cli', '--current', str(live_path)]
        code, out, err = self.run_main(args)
        self.assertEqual(code, 1, err)
        self.assertIn('sparkles index vector create', out)
        self.assertIn('/flags/--store', out)

        current_version = tomllib.loads((api.ROOT / 'Cargo.toml').read_text())['workspace']['package']['version']
        changelog = (api.ROOT / 'CHANGELOG.md').read_text()
        unreleased = re.search(r'^## Unreleased$', changelog, flags=re.M)
        unreleased_block = ''
        if unreleased:
            tail = changelog[unreleased.end():]
            next_section = re.search(r'^## ', tail, flags=re.M)
            unreleased_block = tail[:next_section.start()] if next_section else tail
        anchor = 'unreleased-compatibility' if re.search(r'^### Compatibility$', unreleased_block, flags=re.M) else f'{current_version}-compatibility'

        breaks = self.dir / 'reviewed.toml'
        breaks.write_text(self.real_breaks + f"""
[[entry]]
baseline = "0.1.0"
target = "{current_version}"
surface = "cli"
identity = "sparkles index vector create"
pointer = "/flags/--store"
rule = "flag-removed"
severity = "break"
reason = "Synthetic removal of the local store selector."
changelog = "{anchor}"
disposition = "development"
""")
        args.extend(['--breaks', str(breaks)])
        code, out, err = self.run_main(args)
        self.assertEqual(code, 0, out + err)
        live_path.write_text(json.dumps(api.core_cli()))
        code, _, err = self.run_main(args)
        self.assertEqual(code, 2)
        self.assertIn('stale or unmatched compatibility entry', err)

    def test_check_manifest_accepts_rc_workspace_version(self):
        cargo_path = (api.ROOT / 'Cargo.toml').resolve()
        changelog_path = (api.ROOT / 'CHANGELOG.md').resolve()
        cargo_text = re.sub(
            r'(\[workspace\.package\][^\[]*?\bversion\s*=\s*")[^"]+(")',
            r'\g<1>0.1.0-rc.1\g<2>',
            cargo_path.read_text(),
            count=1,
            flags=re.S,
        )
        rc_breaks_base = re.sub(r'(?m)^target = "[^"]+"$', 'target = "0.1.0-rc.1"', self.real_breaks)
        real_read_text = Path.read_text

        for anchor, log_text in (
            ('0.1.0-rc.1-compatibility', '# Changelog\n\n## Unreleased\n\n## [0.1.0-rc.1] - 2026-12-29\n\n### Format\n\nNone.\n\n### Compatibility\n\nRC notes.\n'),
            ('unreleased-compatibility', '# Changelog\n\n## Unreleased\n\n### Compatibility\n\nUnreleased notes.\n'),
        ):
            with self.subTest(anchor=anchor):
                breaks = self.dir / f'breaks-{anchor}.toml'
                breaks.write_text(re.sub(r'(?m)^changelog = "[^"]+"$', f'changelog = "{anchor}"', rc_breaks_base))

                def fake_read_text(path_self, *args, **kwargs):
                    resolved = path_self.resolve()
                    if resolved == cargo_path:
                        return cargo_text
                    if resolved == changelog_path:
                        return log_text
                    return real_read_text(path_self, *args, **kwargs)

                with patch.object(Path, 'read_text', fake_read_text):
                    code, out, err = self.run_main(['--check-manifest', '--breaks', str(breaks)])
                self.assertEqual(code, 0, out + err)
                self.assertIn('API compatibility passed against 0.1.0', out)


if __name__ == "__main__":
    unittest.main()
