"""Named error sets (D22).

`errors StorageError { CapacityError, LayoutError }` names a set of error
types. A set may list error types and other sets, and it may appear wherever
errors are listed: in a `raises` clause, in a handler and in another set. A
list means the union of what it names, so lists may overlap once sets are
expanded; naming the same item twice in one list is an error. A public set
lists only public errors and sets, as a public alias names only public types.

Expansion runs first in the compile-time pass, after names are resolved, and
replaces every set with its error types, so later passes see error types only.
A handler keeps what it listed as `CaughtItem`s, because each item must be able
to run, and a set runs when one of its errors reaches it (see
`SemanticPass._validate_try`). Set declarations stay in the program with their
expanded `errors`, which the semantic pass checks like any listed error.
"""

from __future__ import annotations

try:
    from .ast_nodes import (
        AstNode,
        CatchClause,
        CaughtItem,
        EnumDeclaration,
        ErrorSetDeclaration,
        FatalDeclaration,
        FunctionDeclaration,
        Statement,
        TypeDeclaration,
    )
    from .semantic_pass import SemanticError
    from .source_model import SpelledName, TypeReference
except ImportError:
    from ast_nodes import (
        AstNode,
        CatchClause,
        CaughtItem,
        EnumDeclaration,
        ErrorSetDeclaration,
        FatalDeclaration,
        FunctionDeclaration,
        Statement,
        TypeDeclaration,
    )
    from semantic_pass import SemanticError
    from source_model import SpelledName, TypeReference

from dataclasses import fields


def expand_error_sets(ast: list[Statement]) -> list[Statement]:
    """Replace every error set in `raises` clauses, handlers and `fatal`
    declarations in place."""
    sets = {node.name: node for node in ast if type(node) is ErrorSetDeclaration}
    fatal = [node for node in ast if type(node) is FatalDeclaration]
    if sets or fatal:
        ErrorSetExpansion(ast, sets).expand(ast, fatal)
    return ast


def _label(node) -> str:
    return getattr(node, 'source_name', None) or node.name


def _spelled(declaration: ErrorSetDeclaration, span) -> list[TypeReference]:
    """A set's errors as a use of the set: visibility applies to the set, whose
    members were checked where it was declared."""
    name = SpelledName(
        _label(declaration), declaration.module_name, declaration.public, kind='Error set'
    )
    return [TypeReference(error.name, span=span, spelled=(name,)) for error in declaration.errors]


def _merge(errors: list[TypeReference], added: list[TypeReference]) -> None:
    """Add the errors not listed yet: overlapping lists mean their union."""
    for error in added:
        if all(existing.name != error.name for existing in errors):
            errors.append(error)


class ErrorSetExpansion:
    def __init__(self, ast: list[Statement], sets: dict[str, ErrorSetDeclaration]) -> None:
        self.sets = sets
        self.types = {
            node.name: node for node in ast
            if type(node) in {TypeDeclaration, EnumDeclaration}
        }
        self.expanded: set[str] = set()

    def expand(self, ast: list[Statement], fatal: list[FatalDeclaration]) -> None:
        for declaration in self.sets.values():
            self._set_errors(declaration, ())
        for declaration in fatal:
            declaration.errors = self._expand_fatal(declaration)
        if self.sets:
            self._visit(ast)

    def _expand_fatal(self, declaration: FatalDeclaration) -> list[TypeReference]:
        errors: list[TypeReference] = []
        listed: set[str] = set()
        for member in declaration.members:
            if member.name in listed:
                raise SemanticError(
                    f'The fatal declaration lists "{self._name(member.name)}" twice.',
                    member.span or declaration.span,
                )
            listed.add(member.name)
            nested = self.sets.get(member.name)
            _merge(errors, _spelled(nested, member.span) if nested is not None else [member])
        return errors

    # Declarations.

    def _set_errors(
        self, declaration: ErrorSetDeclaration, enclosing: tuple[str, ...]
    ) -> None:
        if declaration.name in self.expanded:
            return
        if declaration.name in enclosing:
            raise SemanticError(
                f'Error set "{_label(declaration)}" contains itself.', declaration.span
            )
        errors: list[TypeReference] = []
        listed: set[str] = set()
        for member in declaration.members:
            if member.arguments or member.array_size is not None or member.is_slice \
                    or member.borrow is not None or member.pointer_mode is not None:
                raise SemanticError(
                    f'Error set "{_label(declaration)}" can list only error types and error sets.',
                    member.span or declaration.span,
                )
            if member.name in listed:
                raise SemanticError(
                    f'Error set "{_label(declaration)}" lists "{self._name(member.name)}" twice.',
                    member.span or declaration.span,
                )
            listed.add(member.name)
            nested = self.sets.get(member.name)
            target = nested or self.types.get(member.name)
            # An unknown member is reported by the semantic pass like any
            # unknown error type.
            if declaration.public and target is not None and not target.public:
                raise SemanticError(
                    f'Public error set "{_label(declaration)}" cannot list private '
                    f'"{_label(target)}".',
                    member.span or declaration.span,
                )
            if nested is not None:
                self._set_errors(nested, (*enclosing, declaration.name))
                members = _spelled(nested, member.span)
            else:
                members = [member]
            _merge(errors, members)
        declaration.errors = errors
        self.expanded.add(declaration.name)

    def _name(self, internal: str) -> str:
        target = self.sets.get(internal) or self.types.get(internal)
        return _label(target) if target is not None else internal

    # Uses.

    def _visit(self, node) -> None:
        if isinstance(node, list):
            for item in node:
                self._visit(item)
            return
        if not isinstance(node, AstNode):
            return
        if type(node) is FunctionDeclaration:
            node.raises = self._expand_raises(node)
        elif isinstance(node, CatchClause):
            # A handler, or an arm of a catch expression.
            self._expand_handler(node)
        for item in fields(node):
            if item.name != 'span':
                self._visit(getattr(node, item.name))

    def _expand_raises(self, declaration: FunctionDeclaration) -> list[TypeReference]:
        if not any(error.name in self.sets for error in declaration.raises):
            return declaration.raises
        errors: list[TypeReference] = []
        listed: set[str] = set()
        for error in declaration.raises:
            if error.name in listed:
                raise SemanticError(
                    f'Function "{_label(declaration)}" declares error '
                    f'"{self._name(error.name)}" more than once.',
                    error.span or declaration.span,
                )
            listed.add(error.name)
            nested = self.sets.get(error.name)
            _merge(errors, _spelled(nested, error.span) if nested is not None else [error])
        return errors

    def _expand_handler(self, catch: CatchClause) -> None:
        if not any(error.name in self.sets for error in catch.error_types):
            return
        if catch.name is not None:
            raise SemanticError(
                'Only a handler for a single error type can bind it.', catch.span
            )
        items: list[CaughtItem] = []
        errors: list[TypeReference] = []
        for error in catch.error_types:
            nested = self.sets.get(error.name)
            listed = _spelled(nested, error.span) if nested is not None else [error]
            items.append(CaughtItem(
                error.name, tuple(member.name for member in listed), is_set=nested is not None
            ))
            _merge(errors, listed)
        catch.items = items
        catch.error_types = errors
