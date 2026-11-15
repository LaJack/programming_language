"""Borrow access modes (D16).

`&in` reads, `&inout` reads and writes, and `&out` writes. A caller may pass an
unassigned place to an `&out` parameter of sized type; the callee assigns it
before every normal return and may read it once definite assignment proves it
assigned. Definite assignment cannot track the elements of a slice, so an
`&out T[]` is write-only and carries no duty to assign.
"""

BORROW_MODES = {'in', 'out', 'inout'}


def borrow_mode_can_read(mode: str | None, *, sized: bool = False) -> bool:
    """Reads a mode permits. Through a sized referent `&out` permits them too;
    definite assignment decides when."""
    return mode in {'in', 'inout'} or (sized and mode == 'out')


def borrow_mode_can_write(mode: str | None) -> bool:
    return mode in {'out', 'inout'}


def borrow_assigns_referent(type_ref) -> bool:
    """Whether a borrow of this type is an `&out` of a sized referent."""
    return type_ref.borrow == 'out' and not type_ref.is_slice


def borrow_can_read(type_ref) -> bool:
    """Reads a borrow of this type permits; definite assignment decides when."""
    return borrow_mode_can_read(type_ref.borrow, sized=not type_ref.is_slice)


def borrow_mode_compatible(expected: str | None, actual: str | None) -> bool:
    if expected not in BORROW_MODES or actual not in BORROW_MODES:
        return False
    if expected == 'in':
        return borrow_mode_can_read(actual)
    if expected == 'out':
        return borrow_mode_can_write(actual)
    return actual == 'inout'
