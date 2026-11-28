"""Definite assignment (D2, D17).

A local declared without a value and a sized `&out` parameter start unassigned.
This analysis follows assignments along control flow and rejects a read of a
place that may be unassigned, and a normal return that leaves an `&out`
parameter unassigned. It owns its states, their joins and reachability; the
semantic pass reports the program points (declarations, writes, reads, raising
operations, returns) and the shape of the control flow.

A place is a symbol's key, optionally with field or constant-index projections.
A struct tracked field by field also records each field as `(key, (field,))`.
Each raising operation records its state with the handler that catches it, so
a handler starts from the states at the points that can reach it.
"""

from dataclasses import dataclass, field
from typing import Callable, Iterable


UNASSIGNED = 'uninitialized'
POSSIBLY_UNASSIGNED = 'possibly-uninitialized'
PARTIAL = 'partial'
ASSIGNED = 'initialized'

Place = tuple[object, str, tuple[str, ...]]


@dataclass
class AssignmentState:
    places: dict[object, str] = field(default_factory=dict)
    # False once every path to this point has returned or raised.
    reachable: bool = True

    def copy(self) -> 'AssignmentState':
        return AssignmentState(dict(self.places), self.reachable)


class TryContext:
    """What a `try` body raises into each of its handlers: the states it raises
    from and the errors, from reachable points only."""

    def __init__(self, handlers: list[frozenset[str] | None]) -> None:
        # Each handler's errors; None catches every error an earlier one does not.
        self.handlers = handlers
        self.raised: list[list[AssignmentState]] = [[] for _ in handlers]
        self.received: list[set[str]] = [set() for _ in handlers]

    def handler_for(self, error: str) -> int | None:
        for index, errors in enumerate(self.handlers):
            if errors is None or error in errors:
                return index
        return None


@dataclass
class Obligation:
    """A sized `&out` parameter the function must assign before returning."""
    key: object
    name: str


class DefiniteAssignment:
    def __init__(self, error: Callable[[str], Exception]) -> None:
        self.error = error
        self.state = AssignmentState()
        self.tries: list[TryContext] = []
        self.obligations: list[Obligation] = []

    # States and control flow.

    def snapshot(self) -> AssignmentState:
        return self.state.copy()

    def restore(self, state: AssignmentState) -> None:
        self.state = state.copy()

    def terminate(self) -> None:
        """Control does not continue past this point: a return or a raise."""
        self.state.reachable = False

    def join(self, outcomes: list[AssignmentState], base: AssignmentState) -> AssignmentState:
        """The state where reachable `outcomes` meet. A place missing from an
        outcome has the state it had in `base`, before the paths diverged."""
        reachable = [outcome for outcome in outcomes if outcome.reachable]
        if not reachable:
            joined = base.copy()
            joined.reachable = False
            return joined
        keys = set(base.places)
        for outcome in reachable:
            keys.update(outcome.places)
        joined = AssignmentState()
        for key in keys:
            default = base.places.get(key, ASSIGNED)
            states = {outcome.places.get(key, default) for outcome in reachable}
            if len(states) == 1:
                joined.places[key] = next(iter(states))
            elif states <= {PARTIAL, ASSIGNED}:
                # Each part joins separately, so uses of the parts stay precise.
                joined.places[key] = PARTIAL
            else:
                joined.places[key] = POSSIBLY_UNASSIGNED
        return joined

    def enter_function(self, obligations: list[Obligation]) -> tuple:
        """Analyze a body on its own: its returns and handlers stay inside it."""
        saved = (self.state, self.tries, self.obligations)
        self.state = AssignmentState(dict(self.state.places))
        self.tries = []
        self.obligations = obligations
        return saved

    def exit_function(self, saved: tuple) -> None:
        self.state, self.tries, self.obligations = saved

    # Places.

    def declare_assigned(self, key: object) -> None:
        self.state.places[key] = ASSIGNED

    def declare_unassigned(self, key: object, fields: list[str] | None) -> None:
        """A place with no value yet: assigned as a whole when `fields` is None,
        otherwise field by field (with no fields it is complete at once)."""
        if fields is None:
            self.state.places[key] = UNASSIGNED
            return
        self.state.places[key] = PARTIAL if fields else ASSIGNED
        for name in fields:
            self.state.places[(key, (name,))] = UNASSIGNED

    def assign(self, place: Place) -> None:
        symbol_id, _, projections = place
        places = self.state.places
        if not projections:
            places[symbol_id] = ASSIGNED
            # Kept rather than removed: joins read a missing part as the state it
            # had before the paths diverged.
            for key in list(places):
                if isinstance(key, tuple) and key[0] == symbol_id:
                    places[key] = ASSIGNED
            return
        places[(symbol_id, projections)] = ASSIGNED
        outstanding = any(
            value != ASSIGNED
            for key, value in places.items()
            if isinstance(key, tuple) and key[0] == symbol_id
        )
        places[symbol_id] = PARTIAL if outstanding else ASSIGNED

    def require(self, place: Place) -> None:
        """Reject a read of `place` unless it is definitely assigned."""
        symbol_id, root, projections = place
        places = self.state.places
        root_state = places.get(symbol_id, ASSIGNED)
        if root_state in {UNASSIGNED, POSSIBLY_UNASSIGNED} or (
            root_state == PARTIAL and not projections
        ):
            raise self.error(f'Cannot use "{root}" because it is {_describe(root_state)}.')
        for length in range(1, len(projections) + 1):
            state = places.get((symbol_id, projections[:length]))
            if state is not None and state != ASSIGNED:
                raise self.error(
                    f'Cannot use "{place_label(root, projections[:length])}" '
                    f'because it is {_describe(state)}.'
                )
        if any(
            isinstance(key, tuple)
            and key[0] == symbol_id
            and key[1][:len(projections)] == projections
            and len(key[1]) > len(projections)
            and state != ASSIGNED
            for key, state in places.items()
        ):
            raise self.error(
                f'Cannot use "{place_label(root, projections)}" because it is {_describe(PARTIAL)}.'
            )

    def require_assignable_part(self, place: Place, whole_required: bool) -> None:
        """Only a whole field of an unassigned value can be assigned; a write
        through a dynamic index needs the whole array assigned first."""
        if whole_required:
            self.require(place)
        symbol_id, root, projections = place
        for length in range(len(projections) + 1):
            state = self.state.places.get((symbol_id, projections[:length]) if length else symbol_id)
            if state in {UNASSIGNED, POSSIBLY_UNASSIGNED}:
                raise self.error(
                    f'Cannot assign part of "{place_label(root, projections[:length])}" '
                    f'because it is {_describe(state)}; initialize it as a whole.'
                )

    def require_obligations_met(self) -> None:
        """A normal return: every sized `&out` parameter must be assigned."""
        for obligation in self.obligations:
            for key, state in self.state.places.items():
                if isinstance(key, tuple) and key[0] == obligation.key and state != ASSIGNED:
                    raise self.error(
                        f'"{place_label(obligation.name, key[1])}" must be initialized before returning.'
                    )
            if self.state.places.get(obligation.key, ASSIGNED) != ASSIGNED:
                raise self.error(f'"{obligation.name}" must be initialized before returning.')

    def unchanged_since(self, before: AssignmentState) -> bool:
        return all(self.state.places.get(key) == state for key, state in before.places.items())

    # Raised errors.

    def enter_try(self, handlers: list[frozenset[str] | None]) -> TryContext:
        context = TryContext(handlers)
        self.tries.append(context)
        return context

    def exit_try(self, context: TryContext) -> None:
        popped = self.tries.pop()
        if popped is not context:
            raise RuntimeError('Unbalanced try contexts in definite assignment.')

    def record_raise(self, errors: Iterable[str]) -> None:
        """A point that may raise `errors`: each reaches the first handler that
        catches it in the innermost `try` with one, with the current state."""
        if not self.state.reachable:
            return
        for error in errors:
            for context in reversed(self.tries):
                handler = context.handler_for(error)
                if handler is not None:
                    context.raised[handler].append(self.snapshot())
                    context.received[handler].add(error)
                    break

    def handler_state(self, context: TryContext, handler: int, base: AssignmentState) -> AssignmentState:
        """Where a handler starts: the join of the states its errors were raised from."""
        return self.join(context.raised[handler], base)


def place_label(root: str, projections: tuple[str, ...]) -> str:
    return root + ''.join(item if item.startswith('[') else f'.{item}' for item in projections)


def _describe(state: str) -> str:
    if state == PARTIAL:
        return 'partially initialized'
    return state.replace('-', ' ')
