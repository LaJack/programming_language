"""Stage-0 concrete type projection, independent of bootstrap checker results.

SemanticPass validates concrete expression fixtures directly. Signature projection
reads declarations, including symbolic type parameters, without validating or
executing their bodies. Neither path invokes specialization or host bindings.
"""

from jack import ast_nodes as ast
from jack.builtin_types import BUILTIN_TYPE_SPECS
from jack.semantic_pass import SemanticPass
from jack.module_loader import load_source_graph
from jack.source_model import TypeReference
from tests.bootstrap_binding_normalization import Source


def stage0_declaration_targets(path):
    """Capture concrete source targets from stage 0, without comptime execution."""
    source = Source(path)
    targets = {}

    def record(span, declaration):
        if span is None:
            return
        after = getattr(getattr(declaration, "type", None), "span", None)
        if after is None:
            after = getattr(getattr(declaration, "return_type", None), "span", None)
        target = (source.path, *source.name_range(
            declaration.span, declaration.name,
            after=after.end_offset if after is not None else None))
        targets[(source.path, *source.byte_range(span))] = target

    class TargetChecker(SemanticPass):
        def _match_type(self, statement, scope, allow_return):
            result = super()._match_type(statement, scope, allow_return)
            scrutinee = self.expression_types[id(statement.scrutinee)][1]
            declaration = self.types[self._type_name(self._element_type(scrutinee))]
            for arm in statement.arms:
                if arm.variant_name is None:
                    continue
                variant = next(item for item in declaration.variants if item.name == arm.variant_name)
                start, end = source.byte_range(arm.span)
                tokens = [token for token in source.tokens
                          if start <= source.byte_offsets[token.span.start_offset]
                          and source.byte_offsets[token.span.end_offset] <= end]
                boundary = next(index for index, token in enumerate(tokens)
                                if token.value in {"=>", "{"})
                pattern_end = source.byte_offsets[tokens[boundary - 1].span.end_offset]
                targets[(source.path, start, pattern_end)] = (
                    source.path, *source.name_range(variant.span, variant.name))
            return result

        def _function_call_type(self, call, scope):
            result = super()._function_call_type(call, scope)
            declaration = self.functions.get(call.function_name)
            if declaration is not None:
                record(call.callee.span, declaration)
            return result

        def _validate_method_call(self, call, scope):
            result = super()._validate_method_call(call, scope)
            if call.function_name:
                receiver, method = call.function_name.rsplit(".", 1)
                owner_type = self._resolve_name_type(receiver, scope)
            else:
                method = call.callee.member
                owner_type = self.expression_types[id(call.callee.target)][1]
            owner = self._type_declaration_for(owner_type)
            record(call.callee.span, self._visible_method_for_call(owner, method, call.interface_name))
            return result

        def _expression_type(self, expression, scope, check_reads=True):
            result = super()._expression_type(expression, scope, check_reads)
            if isinstance(expression, ast.MemberExpression):
                owner_type = self.expression_types[id(expression.target)][1]
                owner = self.views.get(owner_type.name) or self._type_declaration_for(owner_type)
                record(expression.span, next(field for field in owner.fields
                                             if field.name == expression.member))
            elif isinstance(expression, ast.VariableExpression) and "." in expression.name:
                # Stage 0 still packs simple field paths into one expression.
                # Reconstruct intermediate projection spans from original tokens.
                parts = expression.name.split(".")
                root = scope.get(parts[0])
                if root is not None and root.type_ref is not None:
                    owner_type = root.type_ref
                    start, end = source.byte_range(expression.span)
                    names = [(name, source.byte_offsets[left], source.byte_offsets[right])
                             for name, left, right in source.identifier_tokens
                             if start <= source.byte_offsets[left] and source.byte_offsets[right] <= end]
                    if [name for name, _, _ in names] != parts:
                        raise AssertionError(f"Cannot reconstruct field path: {expression}")
                    for name, _, right in names[1:]:
                        owner = self.views.get(owner_type.name) or self._type_declaration_for(owner_type)
                        field = next(field for field in owner.fields if field.name == name)
                        target = (source.path, *source.name_range(
                            field.span, field.name, after=field.type.span.end_offset))
                        targets[(source.path, start, right)] = target
                        owner_type = field.type
            return result

    TargetChecker().validate(source.nodes)
    return targets


def bootstrap_declaration_targets(dump):
    return {
        (row[1], int(row[2]), int(row[3])): (row[5], int(row[6]), int(row[7]))
        for row in (line.split("\t") for line in dump.splitlines())
        if row[0] == "target" and row[5] != "builtin"
    }


def stage0_expression_types(path):
    source = Source(path)
    checker = SemanticPass()
    checker.validate(source.nodes)

    return {
        (source.path, *source.byte_range(expression.span)): _concrete_identity(source, checker, type_ref)
        for expression, type_ref in checker.expression_types.values()
        if expression.span is not None
    }


def _concrete_identity(source, checker, type_ref):
    if type_ref.arguments:
        raise AssertionError("Generic projections require symbolic substitution support.")
    declaration = checker.types.get(type_ref.name) or checker.views.get(type_ref.name)
    if declaration is None:
        result = ("primitive", type_ref.name)
    else:
        start, end = source.name_range(declaration.span, declaration.name)
        result = ("nominal", source.path, start, end)
    if type_ref.array_size is not None:
        extent = type_ref.array_size
        if isinstance(extent, ast.LiteralExpression):
            extent = extent.value
        result = ("array", result, int(extent))
    if type_ref.is_slice:
        result = ("slice", result)
    if type_ref.pointer_mode:
        result = ("pointer", result, type_ref.pointer_mode, type_ref.nullable)
    if type_ref.borrow:
        result = ("borrow", result, type_ref.borrow)
    return result


def stage0_contextual_conversions(path):
    """Observe non-identity contextual conversions, retaining intrinsic types."""
    source = Source(path)
    conversions = {}

    class ConversionChecker(SemanticPass):
        def _expect_assignable(self, target_type, source_type, source_expression, context):
            super()._expect_assignable(target_type, source_type, source_expression, context)
            if source_expression is None or source_expression.span is None:
                return
            if context.startswith("initializer for") or context.startswith("field "):
                kind = "initializer"
            elif context == "assignment":
                kind = "assignment"
            elif context == "return value":
                kind = "return"
            elif context.startswith("parameter "):
                kind = "call"
            else:
                raise AssertionError(f"Unclassified contextual check: {context}")
            intrinsic = self.expression_types[id(source_expression)][1]
            original = _concrete_identity(source, self, intrinsic)
            destination = _concrete_identity(source, self, target_type)
            # Equal canonical types need no conversion record in either model.
            if original != destination:
                conversions[(source.path, *source.byte_range(source_expression.span), kind)] = (
                    original, destination,
                )

    ConversionChecker().validate(source.nodes)
    return conversions


def bootstrap_contextual_conversions(dump):
    identity = bootstrap_type_identity(dump)
    return {
        (row[1], int(row[2]), int(row[3]), row[6]): (identity(int(row[4])), identity(int(row[5])))
        for row in (line.split("\t") for line in dump.splitlines())
        if row[0] == "conversion"
    }


def bootstrap_expression_types(dump):
    identity = bootstrap_type_identity(dump)
    records = [line.split("\t") for line in dump.splitlines()]
    return {
        (row[2], int(row[3]), int(row[4])): identity(int(row[8]))
        for row in records if row[0] == "typed" and row[5] == "known"
        and row[6] in {"place", "value"}
    }


def bootstrap_type_identity(dump):
    records = [line.split("\t") for line in dump.splitlines()]
    shapes = {int(row[1]): row[2:] for row in records if row[0] == "type"}
    terms = {int(row[1]): row[2:-1] for row in records if row[0] == "term"}
    arguments = {}
    for row in records:
        if row[0] == "type-argument":
            arguments.setdefault(int(row[1]), []).append(row[3:])

    def identity(index):
        shape = shapes[index]
        kind = shape[0]
        if kind == "primitive":
            return (kind, shape[1])
        if kind == "nominal":
            if shape[1] == "builtin":
                base = ("primitive", shape[2]) if shape[-1] == "0" else (kind, "builtin", shape[2])
            else:
                base = (kind, shape[1], int(shape[2]), int(shape[3]))
            if shape[-1] == "0":
                return base
            resolved = []
            for argument in arguments.get(index, []):
                if argument[0] == "type":
                    resolved.append(("type", identity(int(argument[1]))))
                elif argument[0] == "value":
                    resolved.append(term_identity(int(argument[1])))
                else:
                    raise AssertionError(f"Unsupported symbolic value argument: {argument}")
            if len(resolved) != int(shape[-1]):
                raise AssertionError(f"Missing nominal arguments: {shape}")
            return (*base, tuple(resolved))
        if kind in {"parameter", "self", "computed"}:
            return (kind, shape[1], int(shape[2]), int(shape[3]))
        if kind == "array":
            return (kind, identity(int(shape[1])), int(shape[2]))
        if kind == "symbolic_array":
            return (kind, identity(int(shape[1])), term_identity(int(shape[2])))
        if kind == "slice":
            return (kind, identity(int(shape[1])))
        if kind == "borrow":
            return (kind, identity(int(shape[1])), shape[2])
        if kind == "pointer":
            return (kind, identity(int(shape[1])), shape[2], shape[3] == "nullable")
        raise AssertionError(f"Unexpected non-concrete type shape: {shape}")

    def term_identity(index):
        term = terms[index]
        kind = term[0]
        if kind == "integer":
            return (kind, int(term[1]))
        if kind == "boolean":
            return (kind, term[1] == "true")
        if kind in {"floating", "text"}:
            return (kind, term[1])
        if kind == "binding":
            if term[1] == "builtin":
                return (kind, "builtin", term[2])
            return (kind, term[1], int(term[2]), int(term[3]))
        if kind == "type":
            return (kind, identity(int(term[1])))
        if kind == "unary":
            return (kind, term[1], term_identity(int(term[2])))
        if kind == "binary":
            return (kind, term[1], term_identity(int(term[2])), term_identity(int(term[3])))
        if kind == "conversion":
            return (kind, identity(int(term[1])), term_identity(int(term[2])))
        if kind == "aggregate":
            count = int(term[2])
            return (kind, term[1], tuple(term_identity(int(item)) for item in term[3:3 + count]))
        if kind == "member":
            return (kind, term_identity(int(term[1])), term[2])
        if kind == "index":
            return (kind, term_identity(int(term[1])), term_identity(int(term[2])))
        if kind == "slice":
            return (kind, term_identity(int(term[1])), *(
                None if item == "absent" else term_identity(int(item)) for item in term[2:]))
        raise AssertionError(f"Unsupported symbolic computation in source projection: {term}")

    return identity


def stage0_signatures(path):
    """Project source signatures without specialization or body execution."""
    source = Source(path)
    nominals = {
        node.name: ("nominal", source.path, *source.name_range(node.span, node.name))
        for node in source.nodes
        if isinstance(node, (ast.TypeDeclaration, ast.EnumDeclaration, ast.ViewDeclaration))
    }
    interface_self = {
        node.name: ("self", source.path, *source.name_range(node.span, node.name))
        for node in source.nodes if isinstance(node, ast.InterfaceDeclaration)
    }

    def value_identity(expression, parameters):
        if isinstance(expression, ast.LiteralExpression):
            if type(expression.value) is int:
                return ("integer", expression.value)
            if type(expression.value) is bool:
                return ("boolean", expression.value)
        if isinstance(expression, ast.VariableExpression):
            binding = parameters.get(expression.name)
            if binding is not None and binding[0] == "binding":
                return binding
        if isinstance(expression, ast.UnaryExpression):
            return ("unary", expression.operator, value_identity(expression.expr, parameters))
        if isinstance(expression, ast.CompositeExpression):
            return ("binary", expression.operator, value_identity(expression.left, parameters),
                    value_identity(expression.right, parameters))
        if isinstance(expression, ast.FunctionCall):
            name = expression.function_name
            if name in BUILTIN_TYPE_SPECS and len(expression.parameters) == 1:
                return ("conversion", ("primitive", name),
                        value_identity(expression.parameters[0], parameters))
        if isinstance(expression, ast.StructLiteralExpression):
            declaration = nominals.get(expression.type_ref.name)
            if declaration is not None and not expression.type_ref.arguments:
                fields = tuple(("aggregate", "struct_literal_field", (
                    ("text", field.name), value_identity(field.expr, parameters)))
                    for field in expression.fields)
                return ("aggregate", "struct_literal", (("binding", *declaration[1:]), *fields))
        raise AssertionError(f"Unsupported symbolic source value: {expression}")

    def identity(ref, owner, parameters):
        is_self = ref.name in {"Self", "self"}
        if is_self and owner is None:
            raise AssertionError("Self outside a declaration owner")
        name = owner.name if is_self else ref.name
        result = (interface_self[name] if is_self and name in interface_self else
                  parameters.get(name, nominals.get(name, ("primitive", name))))
        arguments = list(ref.arguments)
        if is_self:
            arguments = owner.arguments
        if arguments:
            if name not in nominals:
                result = ("nominal", "builtin", name)
            resolved = []
            for argument in arguments:
                if isinstance(argument, ast.TypeExpression):
                    argument = argument.type_ref
                if isinstance(argument, ast.VariableExpression) and (
                        parameters.get(argument.name, (None,))[0] == "parameter"
                        or argument.name in nominals or argument.name in BUILTIN_TYPE_SPECS
                        or argument.name in {"str", "void", "type", "c_char", "c_void"}):
                    argument = TypeReference(argument.name, span=argument.span)
                if isinstance(argument, TypeReference):
                    resolved.append(("type", identity(argument, owner, parameters)))
                else:
                    resolved.append(value_identity(argument, parameters))
            result = (*result, tuple(resolved))
        if ref.array_size is not None:
            extent = ref.array_size
            if type(extent) is int:
                result = ("array", result, extent)
            elif isinstance(extent, ast.LiteralExpression) and type(extent.value) is int:
                result = ("array", result, extent.value)
            else:
                result = ("symbolic_array", result, value_identity(extent, parameters))
        if ref.is_slice:
            result = ("slice", result)
        if ref.pointer_mode:
            result = ("pointer", result, ref.pointer_mode, ref.nullable)
        if ref.borrow:
            result = ("borrow", result, ref.borrow)
        return result

    signatures = {}
    for declaration in source.nodes:
        owner_parameters = getattr(declaration, "parameters", [])
        owner = None
        if not isinstance(declaration, ast.FunctionDeclaration) and getattr(declaration, "methods", []):
            owner_name = (declaration.type_name if isinstance(declaration, ast.ImplementationDeclaration)
                          else declaration.name)
            owner = TypeReference(owner_name, [
                TypeReference(parameter.name)
                if parameter.comptime and parameter.type.name == "type"
                else ast.VariableExpression(parameter.name)
                for parameter in owner_parameters
            ])
        functions = ([declaration] if isinstance(declaration, ast.FunctionDeclaration)
                     else getattr(declaration, "methods", []))
        for function in functions:
            parameters = ([function.self_parameter] if function.self_parameter else []) + function.parameters
            type_parameters = {
                parameter.name: ("parameter" if parameter.type.name == "type" else "binding",
                                 source.path, *source.name_range(
                    parameter.span, parameter.name, after=parameter.type.span.end_offset))
                for parameter in [*(owner_parameters if owner is not None else []), *parameters]
                if parameter.comptime
            }
            key = (source.path, *source.name_range(function.span, function.name))
            signatures[key] = (
                identity(function.return_type, owner, type_parameters),
                tuple((identity(parameter.type, owner, type_parameters),
                       "move" if parameter.passing_mode == "move" else parameter.type.borrow or "copy",
                       "comptime" if parameter.comptime else "runtime") for parameter in parameters),
                tuple(identity(error, owner, type_parameters) for error in function.raises),
                "inferred" if function.raises_inferred else "explicit",
                "unsafe" if function.unsafe else "safe",
                "extern" if function.extern else "jack",
            )
    return signatures


def bootstrap_signatures(dump):
    identity = bootstrap_type_identity(dump)
    records = [line.split("\t") for line in dump.splitlines()]
    signatures = {int(row[1]): row for row in records if row[0] == "signature"}
    parameters = {}
    errors = {}
    for row in records:
        if row[0] == "parameter":
            if row[3] != "known":
                raise AssertionError(f"Non-concrete parameter: {row}")
            parameters.setdefault(int(row[1]), []).append((identity(int(row[4])), row[5], row[6]))
        elif row[0] == "signature-error":
            if row[3] != "known":
                raise AssertionError(f"Non-concrete error: {row}")
            errors.setdefault(int(row[1]), []).append(identity(int(row[4])))
    result = {}
    for row in records:
        if row[0] != "signature-source":
            continue
        index = int(row[1])
        signature = signatures[index]
        if signature[4] != "known":
            raise AssertionError(f"Non-concrete result: {signature}")
        result[(row[2], int(row[3]), int(row[4]))] = (
            identity(int(signature[7])), tuple(parameters.get(index, [])),
            tuple(errors.get(index, [])), signature[6], row[5], row[6],
        )
    return result


def stage0_project_signature_contracts(entry, roots=()):
    """Project every callable contract from original, unrewritten module ASTs."""
    graph = load_source_graph(entry, search_roots=list(roots))
    result = {}
    for module in graph.modules.values():
        source = Source(module.path)
        for declaration in source.nodes:
            functions = ([declaration] if isinstance(declaration, ast.FunctionDeclaration)
                         else getattr(declaration, "methods", []))
            for function in functions:
                after = function.return_type.span.end_offset if function.return_type.span else None
                key = (source.path, *source.name_range(function.span, function.name, after=after))
                parameters = ([function.self_parameter] if function.self_parameter else []) + function.parameters
                result[key] = (
                    tuple(("move" if parameter.passing_mode == "move" else parameter.type.borrow or "copy",
                           "comptime" if parameter.comptime else "runtime") for parameter in parameters),
                    len(function.raises), "inferred" if function.raises_inferred else "explicit",
                    "unsafe" if function.unsafe else "safe", "extern" if function.extern else "jack",
                )
    return result


def bootstrap_signature_contracts(dump):
    records = [line.split("\t") for line in dump.splitlines()]
    signatures = {int(row[1]): row for row in records if row[0] == "signature"}
    parameters = {}
    for row in records:
        if row[0] == "parameter":
            parameters.setdefault(int(row[1]), []).append((row[5], row[6]))
    result = {}
    for row in records:
        if row[0] == "signature-source":
            index = int(row[1])
            signature = signatures[index]
            actual_parameters = tuple(parameters.get(index, []))
            if len(actual_parameters) != int(signature[3]):
                raise AssertionError(f"Missing signature parameters: {signature}")
            key = (row[2], int(row[3]), int(row[4]))
            if key in result:
                raise AssertionError(f"Duplicate source signature: {key}")
            result[key] = (actual_parameters, int(signature[5]), signature[6], row[5], row[6])
    return result
