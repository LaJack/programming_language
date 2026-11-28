"""Independent required-result audit over immutable bootstrap syntax dumps."""

from collections import Counter
from pathlib import Path

from tests.bootstrap_identifier_coverage import FIELDS, assert_complete_classification
from tests.bootstrap_syntax_normalization import read_dump


# Every grammar variant is classified explicitly. Container nodes delegate type
# checks to their children; statement containers still require recorded flow.
GROUPS = {
    "expression": {
        "match_expression", "name_expression", "integer_literal", "floating_literal",
        "string_literal", "formatted_string", "boolean_literal", "null_literal",
        "unary_expression", "binary_expression", "borrow_expression",
        "dereference_expression", "call_expression", "member_expression",
        "index_expression", "slice_expression", "array_literal", "array_repeat", "struct_literal",
        "catch_expression",
        "union_variant_expression", "parenthesized_expression",
    },
    "declaration": {
        "parameter", "field_declaration", "view_field", "variable_declaration",
        "constant_declaration", "catch_clause", "catch_arm", "binding_pattern",
    },
    "signature": {"function_declaration"},
    "flow": {
        "block_statement", "unsafe_block", "comptime_statement", "defer_statement",
        "errdefer_statement", "expression_statement",
        "assignment_statement", "if_statement", "if_branch", "else_branch",
        "while_statement", "for_statement", "try_statement", "return_statement",
        "raise_statement", "rethrow_statement", "print_statement", "match_statement",
        "match_arm",
    },
    "children": {
        "module_declaration", "import_declaration", "import_path", "import_symbol",
        "struct_declaration", "union_declaration", "interface_declaration",
        "implementation_declaration", "implementation_use", "view_declaration",
        "error_set_declaration", "fatal_declaration",
        "extern_type_declaration", "comptime_type_declaration", "union_variant",
        "variant_pattern", "wildcard_pattern", "named_type", "generic_type",
        "array_type", "slice_type", "borrow_type", "raw_pointer_type",
        "nullable_pointer_type", "type_argument", "formatted_text",
        "struct_literal_field", "absent",
    },
    "recovered": {
        "invalid_declaration", "invalid_statement", "invalid_type", "invalid_pattern",
        "invalid_expression",
    },
}


def assert_complete_type_classification(syntax_path):
    assert_complete_classification(syntax_path)
    classifications = Counter(kind for kinds in GROUPS.values() for kind in kinds)
    assert set(classifications) == set(FIELDS), (
        set(FIELDS) - classifications.keys(), classifications.keys() - set(FIELDS))
    assert all(count == 1 for count in classifications.values()), classifications


def assert_type_coverage(path, syntax_dump, type_dump, *, namespace_names=()):
    """Check required records by original UTF-8 spans, never local table IDs.

    Type dumps currently identify nodes by spans. Nodes sharing a span therefore
    cannot be distinguished by this audit; checked in-compiler indexes validate
    their identities separately.
    """
    path = str(path.resolve())
    source = Path(path).read_bytes()
    nodes, _ = read_dump(syntax_dump)
    records = [line.split("\t") for line in type_dump.splitlines()]
    typed = {(int(row[3]), int(row[4])): row
             for row in records if row[0] == "typed" and row[2] == path}
    flows = {(int(row[2]), int(row[3]))
             for row in records if row[0] == "flow" and row[1] == path}
    accesses = {(int(row[2]), int(row[3]))
                for row in records if row[0] == "access" and row[1] == path}
    signatures = {(int(row[3]), int(row[4]))
                  for row in records if row[0] == "signature-source" and row[2] == path}
    counts = Counter()
    missing = []
    for node in nodes.values():
        span = (node.start, node.end)
        kind = node.kind
        counts[kind] += 1
        # A handler declares only the binding it may have, which a handler for a
        # single error type does (D22).
        binding = node.fields.get("name", (0, 0))
        declares = kind not in {"catch_clause", "catch_arm"} or binding[1] > binding[0]
        if kind in GROUPS["declaration"] and declares and span not in typed:
            missing.append((kind, span, "declared type"))
        if kind in GROUPS["signature"] and node.fields.get("name") not in signatures:
            missing.append((kind, span, "signature"))
        if kind in GROUPS["flow"] and span not in flows:
            missing.append((kind, span, "flow"))
        if kind in GROUPS["expression"]:
            namespace = (kind == "name_expression"
                         and source[node.start:node.end].decode("utf-8") in namespace_names)
            if span not in typed and not namespace:
                missing.append((kind, span, "intrinsic result"))
            elif span in typed and typed[span][6] in {"value", "place"} and span not in accesses:
                missing.append((kind, span, "access"))
    assert not missing, (path, missing)
    return counts
