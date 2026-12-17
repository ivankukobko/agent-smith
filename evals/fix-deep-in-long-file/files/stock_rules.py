"""Stock rules for each product category of the warehouse."""

from dataclasses import dataclass


@dataclass
class Item:
    sku: str
    on_hand: int
    weekly_sales: int
    unit_cost: float


# --- fasteners_00 ---------------------------------------------------------------

FASTENERS_00_LEAD_WEEKS = 1
FASTENERS_00_SAFETY_WEEKS = 3
FASTENERS_00_BULK_UNITS = 50
FASTENERS_00_BULK_DISCOUNT = 0.05


def fasteners_00_reorder_point(item: Item) -> int:
    """Units on hand at which fasteners stock (rule 00) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = FASTENERS_00_LEAD_WEEKS + FASTENERS_00_SAFETY_WEEKS
    return item.weekly_sales * weeks


def fasteners_00_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= fasteners_00_reorder_point(item)


def fasteners_00_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not fasteners_00_needs_reorder(item):
        return 0
    wanted = 2 * fasteners_00_reorder_point(item) - item.on_hand
    packs = -(-wanted // FASTENERS_00_BULK_UNITS)
    return packs * FASTENERS_00_BULK_UNITS


def fasteners_00_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = fasteners_00_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * FASTENERS_00_BULK_UNITS:
        cost *= 1 - FASTENERS_00_BULK_DISCOUNT
    return round(cost, 2)


def fasteners_00_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- paint_01 ---------------------------------------------------------------

PAINT_01_LEAD_WEEKS = 3
PAINT_01_SAFETY_WEEKS = 4
PAINT_01_BULK_UNITS = 20
PAINT_01_BULK_DISCOUNT = 0.05


def paint_01_reorder_point(item: Item) -> int:
    """Units on hand at which paint stock (rule 01) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = PAINT_01_LEAD_WEEKS + PAINT_01_SAFETY_WEEKS
    return item.weekly_sales * weeks


def paint_01_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= paint_01_reorder_point(item)


def paint_01_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not paint_01_needs_reorder(item):
        return 0
    wanted = 2 * paint_01_reorder_point(item) - item.on_hand
    packs = -(-wanted // PAINT_01_BULK_UNITS)
    return packs * PAINT_01_BULK_UNITS


def paint_01_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = paint_01_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * PAINT_01_BULK_UNITS:
        cost *= 1 - PAINT_01_BULK_DISCOUNT
    return round(cost, 2)


def paint_01_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- lumber_02 ---------------------------------------------------------------

LUMBER_02_LEAD_WEEKS = 3
LUMBER_02_SAFETY_WEEKS = 1
LUMBER_02_BULK_UNITS = 10
LUMBER_02_BULK_DISCOUNT = 0.1


def lumber_02_reorder_point(item: Item) -> int:
    """Units on hand at which lumber stock (rule 02) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = LUMBER_02_LEAD_WEEKS + LUMBER_02_SAFETY_WEEKS
    return item.weekly_sales * weeks


def lumber_02_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= lumber_02_reorder_point(item)


def lumber_02_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not lumber_02_needs_reorder(item):
        return 0
    wanted = 2 * lumber_02_reorder_point(item) - item.on_hand
    packs = -(-wanted // LUMBER_02_BULK_UNITS)
    return packs * LUMBER_02_BULK_UNITS


def lumber_02_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = lumber_02_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * LUMBER_02_BULK_UNITS:
        cost *= 1 - LUMBER_02_BULK_DISCOUNT
    return round(cost, 2)


def lumber_02_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- plumbing_03 ---------------------------------------------------------------

PLUMBING_03_LEAD_WEEKS = 4
PLUMBING_03_SAFETY_WEEKS = 4
PLUMBING_03_BULK_UNITS = 100
PLUMBING_03_BULK_DISCOUNT = 0.15


def plumbing_03_reorder_point(item: Item) -> int:
    """Units on hand at which plumbing stock (rule 03) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = PLUMBING_03_LEAD_WEEKS + PLUMBING_03_SAFETY_WEEKS
    return item.weekly_sales * weeks


def plumbing_03_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= plumbing_03_reorder_point(item)


def plumbing_03_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not plumbing_03_needs_reorder(item):
        return 0
    wanted = 2 * plumbing_03_reorder_point(item) - item.on_hand
    packs = -(-wanted // PLUMBING_03_BULK_UNITS)
    return packs * PLUMBING_03_BULK_UNITS


def plumbing_03_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = plumbing_03_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * PLUMBING_03_BULK_UNITS:
        cost *= 1 - PLUMBING_03_BULK_DISCOUNT
    return round(cost, 2)


def plumbing_03_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- electrical_04 ---------------------------------------------------------------

ELECTRICAL_04_LEAD_WEEKS = 3
ELECTRICAL_04_SAFETY_WEEKS = 2
ELECTRICAL_04_BULK_UNITS = 10
ELECTRICAL_04_BULK_DISCOUNT = 0.12


def electrical_04_reorder_point(item: Item) -> int:
    """Units on hand at which electrical stock (rule 04) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = ELECTRICAL_04_LEAD_WEEKS + ELECTRICAL_04_SAFETY_WEEKS
    return item.weekly_sales * weeks


def electrical_04_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= electrical_04_reorder_point(item)


def electrical_04_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not electrical_04_needs_reorder(item):
        return 0
    wanted = 2 * electrical_04_reorder_point(item) - item.on_hand
    packs = -(-wanted // ELECTRICAL_04_BULK_UNITS)
    return packs * ELECTRICAL_04_BULK_UNITS


def electrical_04_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = electrical_04_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * ELECTRICAL_04_BULK_UNITS:
        cost *= 1 - ELECTRICAL_04_BULK_DISCOUNT
    return round(cost, 2)


def electrical_04_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- garden_05 ---------------------------------------------------------------

GARDEN_05_LEAD_WEEKS = 4
GARDEN_05_SAFETY_WEEKS = 1
GARDEN_05_BULK_UNITS = 25
GARDEN_05_BULK_DISCOUNT = 0.08


def garden_05_reorder_point(item: Item) -> int:
    """Units on hand at which garden stock (rule 05) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = GARDEN_05_LEAD_WEEKS + GARDEN_05_SAFETY_WEEKS
    return item.weekly_sales * weeks


def garden_05_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= garden_05_reorder_point(item)


def garden_05_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not garden_05_needs_reorder(item):
        return 0
    wanted = 2 * garden_05_reorder_point(item) - item.on_hand
    packs = -(-wanted // GARDEN_05_BULK_UNITS)
    return packs * GARDEN_05_BULK_UNITS


def garden_05_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = garden_05_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * GARDEN_05_BULK_UNITS:
        cost *= 1 - GARDEN_05_BULK_DISCOUNT
    return round(cost, 2)


def garden_05_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- tools_06 ---------------------------------------------------------------

TOOLS_06_LEAD_WEEKS = 2
TOOLS_06_SAFETY_WEEKS = 2
TOOLS_06_BULK_UNITS = 25
TOOLS_06_BULK_DISCOUNT = 0.15


def tools_06_reorder_point(item: Item) -> int:
    """Units on hand at which tools stock (rule 06) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = TOOLS_06_LEAD_WEEKS + TOOLS_06_SAFETY_WEEKS
    return item.weekly_sales * weeks


def tools_06_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= tools_06_reorder_point(item)


def tools_06_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not tools_06_needs_reorder(item):
        return 0
    wanted = 2 * tools_06_reorder_point(item) - item.on_hand
    packs = -(-wanted // TOOLS_06_BULK_UNITS)
    return packs * TOOLS_06_BULK_UNITS


def tools_06_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = tools_06_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * TOOLS_06_BULK_UNITS:
        cost *= 1 - TOOLS_06_BULK_DISCOUNT
    return round(cost, 2)


def tools_06_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- lighting_07 ---------------------------------------------------------------

LIGHTING_07_LEAD_WEEKS = 6
LIGHTING_07_SAFETY_WEEKS = 1
LIGHTING_07_BULK_UNITS = 100
LIGHTING_07_BULK_DISCOUNT = 0.08


def lighting_07_reorder_point(item: Item) -> int:
    """Units on hand at which lighting stock (rule 07) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = LIGHTING_07_LEAD_WEEKS + LIGHTING_07_SAFETY_WEEKS
    return item.weekly_sales * weeks


def lighting_07_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= lighting_07_reorder_point(item)


def lighting_07_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not lighting_07_needs_reorder(item):
        return 0
    wanted = 2 * lighting_07_reorder_point(item) - item.on_hand
    packs = -(-wanted // LIGHTING_07_BULK_UNITS)
    return packs * LIGHTING_07_BULK_UNITS


def lighting_07_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = lighting_07_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * LIGHTING_07_BULK_UNITS:
        cost *= 1 - LIGHTING_07_BULK_DISCOUNT
    return round(cost, 2)


def lighting_07_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- flooring_08 ---------------------------------------------------------------

FLOORING_08_LEAD_WEEKS = 1
FLOORING_08_SAFETY_WEEKS = 1
FLOORING_08_BULK_UNITS = 50
FLOORING_08_BULK_DISCOUNT = 0.08


def flooring_08_reorder_point(item: Item) -> int:
    """Units on hand at which flooring stock (rule 08) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = FLOORING_08_LEAD_WEEKS + FLOORING_08_SAFETY_WEEKS
    return item.weekly_sales * weeks


def flooring_08_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= flooring_08_reorder_point(item)


def flooring_08_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not flooring_08_needs_reorder(item):
        return 0
    wanted = 2 * flooring_08_reorder_point(item) - item.on_hand
    packs = -(-wanted // FLOORING_08_BULK_UNITS)
    return packs * FLOORING_08_BULK_UNITS


def flooring_08_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = flooring_08_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * FLOORING_08_BULK_UNITS:
        cost *= 1 - FLOORING_08_BULK_DISCOUNT
    return round(cost, 2)


def flooring_08_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- hardware_09 ---------------------------------------------------------------

HARDWARE_09_LEAD_WEEKS = 5
HARDWARE_09_SAFETY_WEEKS = 1
HARDWARE_09_BULK_UNITS = 25
HARDWARE_09_BULK_DISCOUNT = 0.12


def hardware_09_reorder_point(item: Item) -> int:
    """Units on hand at which hardware stock (rule 09) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = HARDWARE_09_LEAD_WEEKS + HARDWARE_09_SAFETY_WEEKS
    return item.weekly_sales * weeks


def hardware_09_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= hardware_09_reorder_point(item)


def hardware_09_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not hardware_09_needs_reorder(item):
        return 0
    wanted = 2 * hardware_09_reorder_point(item) - item.on_hand
    packs = -(-wanted // HARDWARE_09_BULK_UNITS)
    return packs * HARDWARE_09_BULK_UNITS


def hardware_09_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = hardware_09_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * HARDWARE_09_BULK_UNITS:
        cost *= 1 - HARDWARE_09_BULK_DISCOUNT
    return round(cost, 2)


def hardware_09_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- adhesives_10 ---------------------------------------------------------------

ADHESIVES_10_LEAD_WEEKS = 1
ADHESIVES_10_SAFETY_WEEKS = 4
ADHESIVES_10_BULK_UNITS = 10
ADHESIVES_10_BULK_DISCOUNT = 0.15


def adhesives_10_reorder_point(item: Item) -> int:
    """Units on hand at which adhesives stock (rule 10) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = ADHESIVES_10_LEAD_WEEKS + ADHESIVES_10_SAFETY_WEEKS
    return item.weekly_sales * weeks


def adhesives_10_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= adhesives_10_reorder_point(item)


def adhesives_10_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not adhesives_10_needs_reorder(item):
        return 0
    wanted = 2 * adhesives_10_reorder_point(item) - item.on_hand
    packs = -(-wanted // ADHESIVES_10_BULK_UNITS)
    return packs * ADHESIVES_10_BULK_UNITS


def adhesives_10_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = adhesives_10_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * ADHESIVES_10_BULK_UNITS:
        cost *= 1 - ADHESIVES_10_BULK_DISCOUNT
    return round(cost, 2)


def adhesives_10_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- safety_11 ---------------------------------------------------------------

SAFETY_11_LEAD_WEEKS = 5
SAFETY_11_SAFETY_WEEKS = 3
SAFETY_11_BULK_UNITS = 100
SAFETY_11_BULK_DISCOUNT = 0.12


def safety_11_reorder_point(item: Item) -> int:
    """Units on hand at which safety stock (rule 11) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = SAFETY_11_LEAD_WEEKS + SAFETY_11_SAFETY_WEEKS
    return item.weekly_sales * weeks


def safety_11_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= safety_11_reorder_point(item)


def safety_11_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not safety_11_needs_reorder(item):
        return 0
    wanted = 2 * safety_11_reorder_point(item) - item.on_hand
    packs = -(-wanted // SAFETY_11_BULK_UNITS)
    return packs * SAFETY_11_BULK_UNITS


def safety_11_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = safety_11_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * SAFETY_11_BULK_UNITS:
        cost *= 1 - SAFETY_11_BULK_DISCOUNT
    return round(cost, 2)


def safety_11_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- fasteners_12 ---------------------------------------------------------------

FASTENERS_12_LEAD_WEEKS = 6
FASTENERS_12_SAFETY_WEEKS = 1
FASTENERS_12_BULK_UNITS = 50
FASTENERS_12_BULK_DISCOUNT = 0.12


def fasteners_12_reorder_point(item: Item) -> int:
    """Units on hand at which fasteners stock (rule 12) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = FASTENERS_12_LEAD_WEEKS + FASTENERS_12_SAFETY_WEEKS
    return item.weekly_sales * weeks


def fasteners_12_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= fasteners_12_reorder_point(item)


def fasteners_12_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not fasteners_12_needs_reorder(item):
        return 0
    wanted = 2 * fasteners_12_reorder_point(item) - item.on_hand
    packs = -(-wanted // FASTENERS_12_BULK_UNITS)
    return packs * FASTENERS_12_BULK_UNITS


def fasteners_12_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = fasteners_12_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * FASTENERS_12_BULK_UNITS:
        cost *= 1 - FASTENERS_12_BULK_DISCOUNT
    return round(cost, 2)


def fasteners_12_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- paint_13 ---------------------------------------------------------------

PAINT_13_LEAD_WEEKS = 4
PAINT_13_SAFETY_WEEKS = 4
PAINT_13_BULK_UNITS = 100
PAINT_13_BULK_DISCOUNT = 0.15


def paint_13_reorder_point(item: Item) -> int:
    """Units on hand at which paint stock (rule 13) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = PAINT_13_LEAD_WEEKS + PAINT_13_SAFETY_WEEKS
    return item.weekly_sales * weeks


def paint_13_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= paint_13_reorder_point(item)


def paint_13_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not paint_13_needs_reorder(item):
        return 0
    wanted = 2 * paint_13_reorder_point(item) - item.on_hand
    packs = -(-wanted // PAINT_13_BULK_UNITS)
    return packs * PAINT_13_BULK_UNITS


def paint_13_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = paint_13_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * PAINT_13_BULK_UNITS:
        cost *= 1 - PAINT_13_BULK_DISCOUNT
    return round(cost, 2)


def paint_13_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- lumber_14 ---------------------------------------------------------------

LUMBER_14_LEAD_WEEKS = 1
LUMBER_14_SAFETY_WEEKS = 4
LUMBER_14_BULK_UNITS = 20
LUMBER_14_BULK_DISCOUNT = 0.12


def lumber_14_reorder_point(item: Item) -> int:
    """Units on hand at which lumber stock (rule 14) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = LUMBER_14_LEAD_WEEKS + LUMBER_14_SAFETY_WEEKS
    return item.weekly_sales * weeks


def lumber_14_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= lumber_14_reorder_point(item)


def lumber_14_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not lumber_14_needs_reorder(item):
        return 0
    wanted = 2 * lumber_14_reorder_point(item) - item.on_hand
    packs = -(-wanted // LUMBER_14_BULK_UNITS)
    return packs * LUMBER_14_BULK_UNITS


def lumber_14_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = lumber_14_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * LUMBER_14_BULK_UNITS:
        cost *= 1 - LUMBER_14_BULK_DISCOUNT
    return round(cost, 2)


def lumber_14_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- plumbing_15 ---------------------------------------------------------------

PLUMBING_15_LEAD_WEEKS = 6
PLUMBING_15_SAFETY_WEEKS = 3
PLUMBING_15_BULK_UNITS = 100
PLUMBING_15_BULK_DISCOUNT = 0.1


def plumbing_15_reorder_point(item: Item) -> int:
    """Units on hand at which plumbing stock (rule 15) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = PLUMBING_15_LEAD_WEEKS + PLUMBING_15_SAFETY_WEEKS
    return item.weekly_sales * weeks


def plumbing_15_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= plumbing_15_reorder_point(item)


def plumbing_15_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not plumbing_15_needs_reorder(item):
        return 0
    wanted = 2 * plumbing_15_reorder_point(item) - item.on_hand
    packs = -(-wanted // PLUMBING_15_BULK_UNITS)
    return packs * PLUMBING_15_BULK_UNITS


def plumbing_15_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = plumbing_15_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * PLUMBING_15_BULK_UNITS:
        cost *= 1 - PLUMBING_15_BULK_DISCOUNT
    return round(cost, 2)


def plumbing_15_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- electrical_16 ---------------------------------------------------------------

ELECTRICAL_16_LEAD_WEEKS = 6
ELECTRICAL_16_SAFETY_WEEKS = 3
ELECTRICAL_16_BULK_UNITS = 50
ELECTRICAL_16_BULK_DISCOUNT = 0.1


def electrical_16_reorder_point(item: Item) -> int:
    """Units on hand at which electrical stock (rule 16) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = ELECTRICAL_16_LEAD_WEEKS + ELECTRICAL_16_SAFETY_WEEKS
    return item.weekly_sales * weeks


def electrical_16_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= electrical_16_reorder_point(item)


def electrical_16_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not electrical_16_needs_reorder(item):
        return 0
    wanted = 2 * electrical_16_reorder_point(item) - item.on_hand
    packs = -(-wanted // ELECTRICAL_16_BULK_UNITS)
    return packs * ELECTRICAL_16_BULK_UNITS


def electrical_16_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = electrical_16_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * ELECTRICAL_16_BULK_UNITS:
        cost *= 1 - ELECTRICAL_16_BULK_DISCOUNT
    return round(cost, 2)


def electrical_16_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- garden_17 ---------------------------------------------------------------

GARDEN_17_LEAD_WEEKS = 4
GARDEN_17_SAFETY_WEEKS = 2
GARDEN_17_BULK_UNITS = 100
GARDEN_17_BULK_DISCOUNT = 0.05


def garden_17_reorder_point(item: Item) -> int:
    """Units on hand at which garden stock (rule 17) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = GARDEN_17_LEAD_WEEKS + GARDEN_17_SAFETY_WEEKS
    return item.weekly_sales * weeks


def garden_17_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= garden_17_reorder_point(item)


def garden_17_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not garden_17_needs_reorder(item):
        return 0
    wanted = 2 * garden_17_reorder_point(item) - item.on_hand
    packs = -(-wanted // GARDEN_17_BULK_UNITS)
    return packs * GARDEN_17_BULK_UNITS


def garden_17_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = garden_17_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * GARDEN_17_BULK_UNITS:
        cost *= 1 - GARDEN_17_BULK_DISCOUNT
    return round(cost, 2)


def garden_17_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- tools_18 ---------------------------------------------------------------

TOOLS_18_LEAD_WEEKS = 2
TOOLS_18_SAFETY_WEEKS = 4
TOOLS_18_BULK_UNITS = 25
TOOLS_18_BULK_DISCOUNT = 0.05


def tools_18_reorder_point(item: Item) -> int:
    """Units on hand at which tools stock (rule 18) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = TOOLS_18_LEAD_WEEKS + TOOLS_18_SAFETY_WEEKS
    return item.weekly_sales * weeks


def tools_18_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= tools_18_reorder_point(item)


def tools_18_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not tools_18_needs_reorder(item):
        return 0
    wanted = 2 * tools_18_reorder_point(item) - item.on_hand
    packs = -(-wanted // TOOLS_18_BULK_UNITS)
    return packs * TOOLS_18_BULK_UNITS


def tools_18_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = tools_18_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * TOOLS_18_BULK_UNITS:
        cost *= 1 - TOOLS_18_BULK_DISCOUNT
    return round(cost, 2)


def tools_18_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- lighting_19 ---------------------------------------------------------------

LIGHTING_19_LEAD_WEEKS = 1
LIGHTING_19_SAFETY_WEEKS = 4
LIGHTING_19_BULK_UNITS = 20
LIGHTING_19_BULK_DISCOUNT = 0.05


def lighting_19_reorder_point(item: Item) -> int:
    """Units on hand at which lighting stock (rule 19) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = LIGHTING_19_LEAD_WEEKS + LIGHTING_19_SAFETY_WEEKS
    return item.weekly_sales * weeks


def lighting_19_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= lighting_19_reorder_point(item)


def lighting_19_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not lighting_19_needs_reorder(item):
        return 0
    wanted = 2 * lighting_19_reorder_point(item) - item.on_hand
    packs = -(-wanted // LIGHTING_19_BULK_UNITS)
    return packs * LIGHTING_19_BULK_UNITS


def lighting_19_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = lighting_19_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * LIGHTING_19_BULK_UNITS:
        cost *= 1 - LIGHTING_19_BULK_DISCOUNT
    return round(cost, 2)


def lighting_19_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- flooring_20 ---------------------------------------------------------------

FLOORING_20_LEAD_WEEKS = 5
FLOORING_20_SAFETY_WEEKS = 1
FLOORING_20_BULK_UNITS = 10
FLOORING_20_BULK_DISCOUNT = 0.15


def flooring_20_reorder_point(item: Item) -> int:
    """Units on hand at which flooring stock (rule 20) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = FLOORING_20_LEAD_WEEKS + FLOORING_20_SAFETY_WEEKS
    return item.weekly_sales * weeks


def flooring_20_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= flooring_20_reorder_point(item)


def flooring_20_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not flooring_20_needs_reorder(item):
        return 0
    wanted = 2 * flooring_20_reorder_point(item) - item.on_hand
    packs = -(-wanted // FLOORING_20_BULK_UNITS)
    return packs * FLOORING_20_BULK_UNITS


def flooring_20_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = flooring_20_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * FLOORING_20_BULK_UNITS:
        cost *= 1 - FLOORING_20_BULK_DISCOUNT
    return round(cost, 2)


def flooring_20_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- hardware_21 ---------------------------------------------------------------

HARDWARE_21_LEAD_WEEKS = 2
HARDWARE_21_SAFETY_WEEKS = 1
HARDWARE_21_BULK_UNITS = 10
HARDWARE_21_BULK_DISCOUNT = 0.15


def hardware_21_reorder_point(item: Item) -> int:
    """Units on hand at which hardware stock (rule 21) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = HARDWARE_21_LEAD_WEEKS + HARDWARE_21_SAFETY_WEEKS
    return item.weekly_sales * weeks


def hardware_21_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= hardware_21_reorder_point(item)


def hardware_21_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not hardware_21_needs_reorder(item):
        return 0
    wanted = 2 * hardware_21_reorder_point(item) - item.on_hand
    packs = -(-wanted // HARDWARE_21_BULK_UNITS)
    return packs * HARDWARE_21_BULK_UNITS


def hardware_21_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = hardware_21_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * HARDWARE_21_BULK_UNITS:
        cost *= 1 - HARDWARE_21_BULK_DISCOUNT
    return round(cost, 2)


def hardware_21_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- adhesives_22 ---------------------------------------------------------------

ADHESIVES_22_LEAD_WEEKS = 5
ADHESIVES_22_SAFETY_WEEKS = 4
ADHESIVES_22_BULK_UNITS = 50
ADHESIVES_22_BULK_DISCOUNT = 0.1


def adhesives_22_reorder_point(item: Item) -> int:
    """Units on hand at which adhesives stock (rule 22) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = ADHESIVES_22_LEAD_WEEKS + ADHESIVES_22_SAFETY_WEEKS
    return item.weekly_sales * weeks


def adhesives_22_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= adhesives_22_reorder_point(item)


def adhesives_22_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not adhesives_22_needs_reorder(item):
        return 0
    wanted = 2 * adhesives_22_reorder_point(item) - item.on_hand
    packs = -(-wanted // ADHESIVES_22_BULK_UNITS)
    return packs * ADHESIVES_22_BULK_UNITS


def adhesives_22_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = adhesives_22_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * ADHESIVES_22_BULK_UNITS:
        cost *= 1 - ADHESIVES_22_BULK_DISCOUNT
    return round(cost, 2)


def adhesives_22_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- safety_23 ---------------------------------------------------------------

SAFETY_23_LEAD_WEEKS = 6
SAFETY_23_SAFETY_WEEKS = 4
SAFETY_23_BULK_UNITS = 20
SAFETY_23_BULK_DISCOUNT = 0.15


def safety_23_reorder_point(item: Item) -> int:
    """Units on hand at which safety stock (rule 23) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = SAFETY_23_LEAD_WEEKS + SAFETY_23_SAFETY_WEEKS
    return item.weekly_sales * weeks


def safety_23_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= safety_23_reorder_point(item)


def safety_23_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not safety_23_needs_reorder(item):
        return 0
    wanted = 2 * safety_23_reorder_point(item) - item.on_hand
    packs = -(-wanted // SAFETY_23_BULK_UNITS)
    return packs * SAFETY_23_BULK_UNITS


def safety_23_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = safety_23_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * SAFETY_23_BULK_UNITS:
        cost *= 1 - SAFETY_23_BULK_DISCOUNT
    return round(cost, 2)


def safety_23_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- fasteners_24 ---------------------------------------------------------------

FASTENERS_24_LEAD_WEEKS = 2
FASTENERS_24_SAFETY_WEEKS = 3
FASTENERS_24_BULK_UNITS = 25
FASTENERS_24_BULK_DISCOUNT = 0.1


def fasteners_24_reorder_point(item: Item) -> int:
    """Units on hand at which fasteners stock (rule 24) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = FASTENERS_24_LEAD_WEEKS + FASTENERS_24_SAFETY_WEEKS
    return item.weekly_sales * weeks


def fasteners_24_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= fasteners_24_reorder_point(item)


def fasteners_24_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not fasteners_24_needs_reorder(item):
        return 0
    wanted = 2 * fasteners_24_reorder_point(item) - item.on_hand
    packs = -(-wanted // FASTENERS_24_BULK_UNITS)
    return packs * FASTENERS_24_BULK_UNITS


def fasteners_24_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = fasteners_24_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * FASTENERS_24_BULK_UNITS:
        cost *= 1 - FASTENERS_24_BULK_DISCOUNT
    return round(cost, 2)


def fasteners_24_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- paint_25 ---------------------------------------------------------------

PAINT_25_LEAD_WEEKS = 1
PAINT_25_SAFETY_WEEKS = 4
PAINT_25_BULK_UNITS = 50
PAINT_25_BULK_DISCOUNT = 0.12


def paint_25_reorder_point(item: Item) -> int:
    """Units on hand at which paint stock (rule 25) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = PAINT_25_LEAD_WEEKS + PAINT_25_SAFETY_WEEKS
    return item.weekly_sales * weeks


def paint_25_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= paint_25_reorder_point(item)


def paint_25_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not paint_25_needs_reorder(item):
        return 0
    wanted = 2 * paint_25_reorder_point(item) - item.on_hand
    packs = -(-wanted // PAINT_25_BULK_UNITS)
    return packs * PAINT_25_BULK_UNITS


def paint_25_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = paint_25_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * PAINT_25_BULK_UNITS:
        cost *= 1 - PAINT_25_BULK_DISCOUNT
    return round(cost, 2)


def paint_25_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- lumber_26 ---------------------------------------------------------------

LUMBER_26_LEAD_WEEKS = 4
LUMBER_26_SAFETY_WEEKS = 3
LUMBER_26_BULK_UNITS = 25
LUMBER_26_BULK_DISCOUNT = 0.15


def lumber_26_reorder_point(item: Item) -> int:
    """Units on hand at which lumber stock (rule 26) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = LUMBER_26_LEAD_WEEKS + LUMBER_26_SAFETY_WEEKS
    return item.weekly_sales * weeks


def lumber_26_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= lumber_26_reorder_point(item)


def lumber_26_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not lumber_26_needs_reorder(item):
        return 0
    wanted = 2 * lumber_26_reorder_point(item) - item.on_hand
    packs = -(-wanted // LUMBER_26_BULK_UNITS)
    return packs * LUMBER_26_BULK_UNITS


def lumber_26_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = lumber_26_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * LUMBER_26_BULK_UNITS:
        cost *= 1 - LUMBER_26_BULK_DISCOUNT
    return round(cost, 2)


def lumber_26_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- plumbing_27 ---------------------------------------------------------------

PLUMBING_27_LEAD_WEEKS = 3
PLUMBING_27_SAFETY_WEEKS = 2
PLUMBING_27_BULK_UNITS = 50
PLUMBING_27_BULK_DISCOUNT = 0.08


def plumbing_27_reorder_point(item: Item) -> int:
    """Units on hand at which plumbing stock (rule 27) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = PLUMBING_27_LEAD_WEEKS + PLUMBING_27_SAFETY_WEEKS
    return item.weekly_sales * weeks


def plumbing_27_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= plumbing_27_reorder_point(item)


def plumbing_27_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not plumbing_27_needs_reorder(item):
        return 0
    wanted = 2 * plumbing_27_reorder_point(item) - item.on_hand
    packs = -(-wanted // PLUMBING_27_BULK_UNITS)
    return packs * PLUMBING_27_BULK_UNITS


def plumbing_27_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = plumbing_27_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * PLUMBING_27_BULK_UNITS:
        cost *= 1 - PLUMBING_27_BULK_DISCOUNT
    return round(cost, 2)


def plumbing_27_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- electrical_28 ---------------------------------------------------------------

ELECTRICAL_28_LEAD_WEEKS = 3
ELECTRICAL_28_SAFETY_WEEKS = 1
ELECTRICAL_28_BULK_UNITS = 100
ELECTRICAL_28_BULK_DISCOUNT = 0.05


def electrical_28_reorder_point(item: Item) -> int:
    """Units on hand at which electrical stock (rule 28) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = ELECTRICAL_28_LEAD_WEEKS + ELECTRICAL_28_SAFETY_WEEKS
    return item.weekly_sales * weeks


def electrical_28_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= electrical_28_reorder_point(item)


def electrical_28_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not electrical_28_needs_reorder(item):
        return 0
    wanted = 2 * electrical_28_reorder_point(item) - item.on_hand
    packs = -(-wanted // ELECTRICAL_28_BULK_UNITS)
    return packs * ELECTRICAL_28_BULK_UNITS


def electrical_28_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = electrical_28_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * ELECTRICAL_28_BULK_UNITS:
        cost *= 1 - ELECTRICAL_28_BULK_DISCOUNT
    return round(cost, 2)


def electrical_28_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- garden_29 ---------------------------------------------------------------

GARDEN_29_LEAD_WEEKS = 5
GARDEN_29_SAFETY_WEEKS = 3
GARDEN_29_BULK_UNITS = 20
GARDEN_29_BULK_DISCOUNT = 0.05


def garden_29_reorder_point(item: Item) -> int:
    """Units on hand at which garden stock (rule 29) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = GARDEN_29_LEAD_WEEKS + GARDEN_29_SAFETY_WEEKS
    return item.weekly_sales * weeks


def garden_29_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= garden_29_reorder_point(item)


def garden_29_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not garden_29_needs_reorder(item):
        return 0
    wanted = 2 * garden_29_reorder_point(item) - item.on_hand
    packs = -(-wanted // GARDEN_29_BULK_UNITS)
    return packs * GARDEN_29_BULK_UNITS


def garden_29_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = garden_29_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * GARDEN_29_BULK_UNITS:
        cost *= 1 - GARDEN_29_BULK_DISCOUNT
    return round(cost, 2)


def garden_29_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- tools_30 ---------------------------------------------------------------

TOOLS_30_LEAD_WEEKS = 6
TOOLS_30_SAFETY_WEEKS = 3
TOOLS_30_BULK_UNITS = 10
TOOLS_30_BULK_DISCOUNT = 0.05


def tools_30_reorder_point(item: Item) -> int:
    """Units on hand at which tools stock (rule 30) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = TOOLS_30_LEAD_WEEKS + TOOLS_30_SAFETY_WEEKS
    return item.weekly_sales * weeks


def tools_30_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= tools_30_reorder_point(item)


def tools_30_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not tools_30_needs_reorder(item):
        return 0
    wanted = 2 * tools_30_reorder_point(item) - item.on_hand
    packs = -(-wanted // TOOLS_30_BULK_UNITS)
    return packs * TOOLS_30_BULK_UNITS


def tools_30_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = tools_30_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * TOOLS_30_BULK_UNITS:
        cost *= 1 - TOOLS_30_BULK_DISCOUNT
    return round(cost, 2)


def tools_30_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- lighting_31 ---------------------------------------------------------------

LIGHTING_31_LEAD_WEEKS = 1
LIGHTING_31_SAFETY_WEEKS = 4
LIGHTING_31_BULK_UNITS = 25
LIGHTING_31_BULK_DISCOUNT = 0.15


def lighting_31_reorder_point(item: Item) -> int:
    """Units on hand at which lighting stock (rule 31) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = LIGHTING_31_LEAD_WEEKS + LIGHTING_31_SAFETY_WEEKS
    return item.weekly_sales * weeks


def lighting_31_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= lighting_31_reorder_point(item)


def lighting_31_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not lighting_31_needs_reorder(item):
        return 0
    wanted = 2 * lighting_31_reorder_point(item) - item.on_hand
    packs = -(-wanted // LIGHTING_31_BULK_UNITS)
    return packs * LIGHTING_31_BULK_UNITS


def lighting_31_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = lighting_31_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * LIGHTING_31_BULK_UNITS:
        cost *= 1 - LIGHTING_31_BULK_DISCOUNT
    return round(cost, 2)


def lighting_31_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- flooring_32 ---------------------------------------------------------------

FLOORING_32_LEAD_WEEKS = 6
FLOORING_32_SAFETY_WEEKS = 1
FLOORING_32_BULK_UNITS = 100
FLOORING_32_BULK_DISCOUNT = 0.12


def flooring_32_reorder_point(item: Item) -> int:
    """Units on hand at which flooring stock (rule 32) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = FLOORING_32_LEAD_WEEKS + FLOORING_32_SAFETY_WEEKS
    return item.weekly_sales * weeks


def flooring_32_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= flooring_32_reorder_point(item)


def flooring_32_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not flooring_32_needs_reorder(item):
        return 0
    wanted = 2 * flooring_32_reorder_point(item) - item.on_hand
    packs = -(-wanted // FLOORING_32_BULK_UNITS)
    return packs * FLOORING_32_BULK_UNITS


def flooring_32_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = flooring_32_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * FLOORING_32_BULK_UNITS:
        cost *= 1 - FLOORING_32_BULK_DISCOUNT
    return round(cost, 2)


def flooring_32_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- hardware_33 ---------------------------------------------------------------

HARDWARE_33_LEAD_WEEKS = 3
HARDWARE_33_SAFETY_WEEKS = 3
HARDWARE_33_BULK_UNITS = 100
HARDWARE_33_BULK_DISCOUNT = 0.08


def hardware_33_reorder_point(item: Item) -> int:
    """Units on hand at which hardware stock (rule 33) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = HARDWARE_33_LEAD_WEEKS + HARDWARE_33_SAFETY_WEEKS
    return item.weekly_sales * weeks


def hardware_33_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= hardware_33_reorder_point(item)


def hardware_33_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not hardware_33_needs_reorder(item):
        return 0
    wanted = 2 * hardware_33_reorder_point(item) - item.on_hand
    packs = -(-wanted // HARDWARE_33_BULK_UNITS)
    return packs * HARDWARE_33_BULK_UNITS


def hardware_33_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = hardware_33_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * HARDWARE_33_BULK_UNITS:
        cost *= 1 - HARDWARE_33_BULK_DISCOUNT
    return round(cost, 2)


def hardware_33_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- adhesives_34 ---------------------------------------------------------------

ADHESIVES_34_LEAD_WEEKS = 1
ADHESIVES_34_SAFETY_WEEKS = 3
ADHESIVES_34_BULK_UNITS = 50
ADHESIVES_34_BULK_DISCOUNT = 0.05


def adhesives_34_reorder_point(item: Item) -> int:
    """Units on hand at which adhesives stock (rule 34) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = ADHESIVES_34_LEAD_WEEKS + ADHESIVES_34_SAFETY_WEEKS
    return item.weekly_sales * weeks


def adhesives_34_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= adhesives_34_reorder_point(item)


def adhesives_34_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not adhesives_34_needs_reorder(item):
        return 0
    wanted = 2 * adhesives_34_reorder_point(item) - item.on_hand
    packs = -(-wanted // ADHESIVES_34_BULK_UNITS)
    return packs * ADHESIVES_34_BULK_UNITS


def adhesives_34_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = adhesives_34_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * ADHESIVES_34_BULK_UNITS:
        cost *= 1 - ADHESIVES_34_BULK_DISCOUNT
    return round(cost, 2)


def adhesives_34_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- safety_35 ---------------------------------------------------------------

SAFETY_35_LEAD_WEEKS = 4
SAFETY_35_SAFETY_WEEKS = 4
SAFETY_35_BULK_UNITS = 50
SAFETY_35_BULK_DISCOUNT = 0.08


def safety_35_reorder_point(item: Item) -> int:
    """Units on hand at which safety stock (rule 35) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = SAFETY_35_LEAD_WEEKS + SAFETY_35_SAFETY_WEEKS
    return item.weekly_sales * weeks


def safety_35_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= safety_35_reorder_point(item)


def safety_35_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not safety_35_needs_reorder(item):
        return 0
    wanted = 2 * safety_35_reorder_point(item) - item.on_hand
    packs = -(-wanted // SAFETY_35_BULK_UNITS)
    return packs * SAFETY_35_BULK_UNITS


def safety_35_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = safety_35_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * SAFETY_35_BULK_UNITS:
        cost *= 1 - SAFETY_35_BULK_DISCOUNT
    return round(cost, 2)


def safety_35_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- fasteners_36 ---------------------------------------------------------------

FASTENERS_36_LEAD_WEEKS = 5
FASTENERS_36_SAFETY_WEEKS = 4
FASTENERS_36_BULK_UNITS = 25
FASTENERS_36_BULK_DISCOUNT = 0.1


def fasteners_36_reorder_point(item: Item) -> int:
    """Units on hand at which fasteners stock (rule 36) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = FASTENERS_36_LEAD_WEEKS + FASTENERS_36_SAFETY_WEEKS
    return item.weekly_sales * weeks


def fasteners_36_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= fasteners_36_reorder_point(item)


def fasteners_36_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not fasteners_36_needs_reorder(item):
        return 0
    wanted = 2 * fasteners_36_reorder_point(item) - item.on_hand
    packs = -(-wanted // FASTENERS_36_BULK_UNITS)
    return packs * FASTENERS_36_BULK_UNITS


def fasteners_36_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = fasteners_36_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * FASTENERS_36_BULK_UNITS:
        cost *= 1 - FASTENERS_36_BULK_DISCOUNT
    return round(cost, 2)


def fasteners_36_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- paint_37 ---------------------------------------------------------------

PAINT_37_LEAD_WEEKS = 3
PAINT_37_SAFETY_WEEKS = 2
PAINT_37_BULK_UNITS = 50
PAINT_37_BULK_DISCOUNT = 0.1


def paint_37_reorder_point(item: Item) -> int:
    """Units on hand at which paint stock (rule 37) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = PAINT_37_LEAD_WEEKS + PAINT_37_SAFETY_WEEKS
    return item.weekly_sales * weeks


def paint_37_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= paint_37_reorder_point(item)


def paint_37_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not paint_37_needs_reorder(item):
        return 0
    wanted = 2 * paint_37_reorder_point(item) - item.on_hand
    packs = -(-wanted // PAINT_37_BULK_UNITS)
    return packs * PAINT_37_BULK_UNITS


def paint_37_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = paint_37_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * PAINT_37_BULK_UNITS:
        cost *= 1 - PAINT_37_BULK_DISCOUNT
    return round(cost, 2)


def paint_37_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- lumber_38 ---------------------------------------------------------------

LUMBER_38_LEAD_WEEKS = 1
LUMBER_38_SAFETY_WEEKS = 1
LUMBER_38_BULK_UNITS = 100
LUMBER_38_BULK_DISCOUNT = 0.08


def lumber_38_reorder_point(item: Item) -> int:
    """Units on hand at which lumber stock (rule 38) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = LUMBER_38_LEAD_WEEKS + LUMBER_38_SAFETY_WEEKS
    return item.weekly_sales * weeks


def lumber_38_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= lumber_38_reorder_point(item)


def lumber_38_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not lumber_38_needs_reorder(item):
        return 0
    wanted = 2 * lumber_38_reorder_point(item) - item.on_hand
    packs = -(-wanted // LUMBER_38_BULK_UNITS)
    return packs * LUMBER_38_BULK_UNITS


def lumber_38_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = lumber_38_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * LUMBER_38_BULK_UNITS:
        cost *= 1 - LUMBER_38_BULK_DISCOUNT
    return round(cost, 2)


def lumber_38_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- plumbing_39 ---------------------------------------------------------------

PLUMBING_39_LEAD_WEEKS = 2
PLUMBING_39_SAFETY_WEEKS = 1
PLUMBING_39_BULK_UNITS = 50
PLUMBING_39_BULK_DISCOUNT = 0.15


def plumbing_39_reorder_point(item: Item) -> int:
    """Units on hand at which plumbing stock (rule 39) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = PLUMBING_39_LEAD_WEEKS + PLUMBING_39_SAFETY_WEEKS
    return item.weekly_sales * weeks


def plumbing_39_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= plumbing_39_reorder_point(item)


def plumbing_39_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not plumbing_39_needs_reorder(item):
        return 0
    wanted = 2 * plumbing_39_reorder_point(item) - item.on_hand
    packs = -(-wanted // PLUMBING_39_BULK_UNITS)
    return packs * PLUMBING_39_BULK_UNITS


def plumbing_39_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = plumbing_39_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * PLUMBING_39_BULK_UNITS:
        cost *= 1 - PLUMBING_39_BULK_DISCOUNT
    return round(cost, 2)


def plumbing_39_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- electrical_40 ---------------------------------------------------------------

ELECTRICAL_40_LEAD_WEEKS = 1
ELECTRICAL_40_SAFETY_WEEKS = 3
ELECTRICAL_40_BULK_UNITS = 20
ELECTRICAL_40_BULK_DISCOUNT = 0.12


def electrical_40_reorder_point(item: Item) -> int:
    """Units on hand at which electrical stock (rule 40) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = ELECTRICAL_40_LEAD_WEEKS + ELECTRICAL_40_SAFETY_WEEKS
    return item.weekly_sales * weeks


def electrical_40_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= electrical_40_reorder_point(item)


def electrical_40_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not electrical_40_needs_reorder(item):
        return 0
    wanted = 2 * electrical_40_reorder_point(item) - item.on_hand
    packs = -(-wanted // ELECTRICAL_40_BULK_UNITS)
    return packs * ELECTRICAL_40_BULK_UNITS


def electrical_40_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = electrical_40_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * ELECTRICAL_40_BULK_UNITS:
        cost *= 1 - ELECTRICAL_40_BULK_DISCOUNT
    return round(cost, 2)


def electrical_40_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- garden_41 ---------------------------------------------------------------

GARDEN_41_LEAD_WEEKS = 5
GARDEN_41_SAFETY_WEEKS = 2
GARDEN_41_BULK_UNITS = 20
GARDEN_41_BULK_DISCOUNT = 0.05


def garden_41_reorder_point(item: Item) -> int:
    """Units on hand at which garden stock (rule 41) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = GARDEN_41_LEAD_WEEKS + GARDEN_41_SAFETY_WEEKS
    return item.weekly_sales * weeks


def garden_41_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= garden_41_reorder_point(item)


def garden_41_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not garden_41_needs_reorder(item):
        return 0
    wanted = 2 * garden_41_reorder_point(item) - item.on_hand
    packs = -(-wanted // GARDEN_41_BULK_UNITS)
    return packs * GARDEN_41_BULK_UNITS


def garden_41_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = garden_41_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * GARDEN_41_BULK_UNITS:
        cost *= 1 - GARDEN_41_BULK_DISCOUNT
    return round(cost, 2)


def garden_41_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- tools_42 ---------------------------------------------------------------

TOOLS_42_LEAD_WEEKS = 4
TOOLS_42_SAFETY_WEEKS = 4
TOOLS_42_BULK_UNITS = 100
TOOLS_42_BULK_DISCOUNT = 0.15


def tools_42_reorder_point(item: Item) -> int:
    """Units on hand at which tools stock (rule 42) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = TOOLS_42_LEAD_WEEKS + TOOLS_42_SAFETY_WEEKS
    return item.weekly_sales * weeks


def tools_42_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= tools_42_reorder_point(item)


def tools_42_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not tools_42_needs_reorder(item):
        return 0
    wanted = 2 * tools_42_reorder_point(item) - item.on_hand
    packs = -(-wanted // TOOLS_42_BULK_UNITS)
    return packs * TOOLS_42_BULK_UNITS


def tools_42_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = tools_42_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * TOOLS_42_BULK_UNITS:
        cost *= 1 - TOOLS_42_BULK_DISCOUNT
    return round(cost, 2)


def tools_42_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- lighting_43 ---------------------------------------------------------------

LIGHTING_43_LEAD_WEEKS = 6
LIGHTING_43_SAFETY_WEEKS = 1
LIGHTING_43_BULK_UNITS = 10
LIGHTING_43_BULK_DISCOUNT = 0.15


def lighting_43_reorder_point(item: Item) -> int:
    """Units on hand at which lighting stock (rule 43) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = LIGHTING_43_LEAD_WEEKS + LIGHTING_43_SAFETY_WEEKS
    return item.weekly_sales * weeks


def lighting_43_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= lighting_43_reorder_point(item)


def lighting_43_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not lighting_43_needs_reorder(item):
        return 0
    wanted = 2 * lighting_43_reorder_point(item) - item.on_hand
    packs = -(-wanted // LIGHTING_43_BULK_UNITS)
    return packs * LIGHTING_43_BULK_UNITS


def lighting_43_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = lighting_43_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * LIGHTING_43_BULK_UNITS:
        cost *= 1 - LIGHTING_43_BULK_DISCOUNT
    return round(cost, 2)


def lighting_43_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- flooring_44 ---------------------------------------------------------------

FLOORING_44_LEAD_WEEKS = 1
FLOORING_44_SAFETY_WEEKS = 2
FLOORING_44_BULK_UNITS = 25
FLOORING_44_BULK_DISCOUNT = 0.1


def flooring_44_reorder_point(item: Item) -> int:
    """Units on hand at which flooring stock (rule 44) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = FLOORING_44_LEAD_WEEKS + FLOORING_44_SAFETY_WEEKS
    return item.weekly_sales * weeks


def flooring_44_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= flooring_44_reorder_point(item)


def flooring_44_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not flooring_44_needs_reorder(item):
        return 0
    wanted = 2 * flooring_44_reorder_point(item) - item.on_hand
    packs = -(-wanted // FLOORING_44_BULK_UNITS)
    return packs * FLOORING_44_BULK_UNITS


def flooring_44_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = flooring_44_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * FLOORING_44_BULK_UNITS:
        cost *= 1 - FLOORING_44_BULK_DISCOUNT
    return round(cost, 2)


def flooring_44_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- hardware_45 ---------------------------------------------------------------

HARDWARE_45_LEAD_WEEKS = 5
HARDWARE_45_SAFETY_WEEKS = 2
HARDWARE_45_BULK_UNITS = 50
HARDWARE_45_BULK_DISCOUNT = 0.08


def hardware_45_reorder_point(item: Item) -> int:
    """Units on hand at which hardware stock (rule 45) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = HARDWARE_45_LEAD_WEEKS + HARDWARE_45_SAFETY_WEEKS
    return item.weekly_sales * weeks


def hardware_45_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= hardware_45_reorder_point(item)


def hardware_45_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not hardware_45_needs_reorder(item):
        return 0
    wanted = 2 * hardware_45_reorder_point(item) - item.on_hand
    packs = -(-wanted // HARDWARE_45_BULK_UNITS)
    return packs * HARDWARE_45_BULK_UNITS


def hardware_45_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = hardware_45_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * HARDWARE_45_BULK_UNITS:
        cost *= 1 - HARDWARE_45_BULK_DISCOUNT
    return round(cost, 2)


def hardware_45_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- adhesives_46 ---------------------------------------------------------------

ADHESIVES_46_LEAD_WEEKS = 4
ADHESIVES_46_SAFETY_WEEKS = 3
ADHESIVES_46_BULK_UNITS = 25
ADHESIVES_46_BULK_DISCOUNT = 0.08


def adhesives_46_reorder_point(item: Item) -> int:
    """Units on hand at which adhesives stock (rule 46) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = ADHESIVES_46_LEAD_WEEKS + ADHESIVES_46_SAFETY_WEEKS
    return item.weekly_sales * weeks


def adhesives_46_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= adhesives_46_reorder_point(item)


def adhesives_46_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not adhesives_46_needs_reorder(item):
        return 0
    wanted = 2 * adhesives_46_reorder_point(item) - item.on_hand
    packs = -(-wanted // ADHESIVES_46_BULK_UNITS)
    return packs * ADHESIVES_46_BULK_UNITS


def adhesives_46_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = adhesives_46_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * ADHESIVES_46_BULK_UNITS:
        cost *= 1 - ADHESIVES_46_BULK_DISCOUNT
    return round(cost, 2)


def adhesives_46_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- safety_47 ---------------------------------------------------------------

SAFETY_47_LEAD_WEEKS = 6
SAFETY_47_SAFETY_WEEKS = 4
SAFETY_47_BULK_UNITS = 20
SAFETY_47_BULK_DISCOUNT = 0.12


def safety_47_reorder_point(item: Item) -> int:
    """Units on hand at which safety stock (rule 47) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = SAFETY_47_LEAD_WEEKS + SAFETY_47_SAFETY_WEEKS
    return item.weekly_sales * weeks


def safety_47_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand < safety_47_reorder_point(item)


def safety_47_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not safety_47_needs_reorder(item):
        return 0
    wanted = 2 * safety_47_reorder_point(item) - item.on_hand
    packs = -(-wanted // SAFETY_47_BULK_UNITS)
    return packs * SAFETY_47_BULK_UNITS


def safety_47_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = safety_47_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * SAFETY_47_BULK_UNITS:
        cost *= 1 - SAFETY_47_BULK_DISCOUNT
    return round(cost, 2)


def safety_47_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- fasteners_48 ---------------------------------------------------------------

FASTENERS_48_LEAD_WEEKS = 3
FASTENERS_48_SAFETY_WEEKS = 4
FASTENERS_48_BULK_UNITS = 10
FASTENERS_48_BULK_DISCOUNT = 0.12


def fasteners_48_reorder_point(item: Item) -> int:
    """Units on hand at which fasteners stock (rule 48) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = FASTENERS_48_LEAD_WEEKS + FASTENERS_48_SAFETY_WEEKS
    return item.weekly_sales * weeks


def fasteners_48_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= fasteners_48_reorder_point(item)


def fasteners_48_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not fasteners_48_needs_reorder(item):
        return 0
    wanted = 2 * fasteners_48_reorder_point(item) - item.on_hand
    packs = -(-wanted // FASTENERS_48_BULK_UNITS)
    return packs * FASTENERS_48_BULK_UNITS


def fasteners_48_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = fasteners_48_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * FASTENERS_48_BULK_UNITS:
        cost *= 1 - FASTENERS_48_BULK_DISCOUNT
    return round(cost, 2)


def fasteners_48_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- paint_49 ---------------------------------------------------------------

PAINT_49_LEAD_WEEKS = 4
PAINT_49_SAFETY_WEEKS = 3
PAINT_49_BULK_UNITS = 50
PAINT_49_BULK_DISCOUNT = 0.1


def paint_49_reorder_point(item: Item) -> int:
    """Units on hand at which paint stock (rule 49) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = PAINT_49_LEAD_WEEKS + PAINT_49_SAFETY_WEEKS
    return item.weekly_sales * weeks


def paint_49_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= paint_49_reorder_point(item)


def paint_49_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not paint_49_needs_reorder(item):
        return 0
    wanted = 2 * paint_49_reorder_point(item) - item.on_hand
    packs = -(-wanted // PAINT_49_BULK_UNITS)
    return packs * PAINT_49_BULK_UNITS


def paint_49_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = paint_49_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * PAINT_49_BULK_UNITS:
        cost *= 1 - PAINT_49_BULK_DISCOUNT
    return round(cost, 2)


def paint_49_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- lumber_50 ---------------------------------------------------------------

LUMBER_50_LEAD_WEEKS = 2
LUMBER_50_SAFETY_WEEKS = 2
LUMBER_50_BULK_UNITS = 25
LUMBER_50_BULK_DISCOUNT = 0.05


def lumber_50_reorder_point(item: Item) -> int:
    """Units on hand at which lumber stock (rule 50) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = LUMBER_50_LEAD_WEEKS + LUMBER_50_SAFETY_WEEKS
    return item.weekly_sales * weeks


def lumber_50_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= lumber_50_reorder_point(item)


def lumber_50_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not lumber_50_needs_reorder(item):
        return 0
    wanted = 2 * lumber_50_reorder_point(item) - item.on_hand
    packs = -(-wanted // LUMBER_50_BULK_UNITS)
    return packs * LUMBER_50_BULK_UNITS


def lumber_50_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = lumber_50_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * LUMBER_50_BULK_UNITS:
        cost *= 1 - LUMBER_50_BULK_DISCOUNT
    return round(cost, 2)


def lumber_50_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- plumbing_51 ---------------------------------------------------------------

PLUMBING_51_LEAD_WEEKS = 2
PLUMBING_51_SAFETY_WEEKS = 1
PLUMBING_51_BULK_UNITS = 25
PLUMBING_51_BULK_DISCOUNT = 0.1


def plumbing_51_reorder_point(item: Item) -> int:
    """Units on hand at which plumbing stock (rule 51) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = PLUMBING_51_LEAD_WEEKS + PLUMBING_51_SAFETY_WEEKS
    return item.weekly_sales * weeks


def plumbing_51_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= plumbing_51_reorder_point(item)


def plumbing_51_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not plumbing_51_needs_reorder(item):
        return 0
    wanted = 2 * plumbing_51_reorder_point(item) - item.on_hand
    packs = -(-wanted // PLUMBING_51_BULK_UNITS)
    return packs * PLUMBING_51_BULK_UNITS


def plumbing_51_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = plumbing_51_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * PLUMBING_51_BULK_UNITS:
        cost *= 1 - PLUMBING_51_BULK_DISCOUNT
    return round(cost, 2)


def plumbing_51_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- electrical_52 ---------------------------------------------------------------

ELECTRICAL_52_LEAD_WEEKS = 3
ELECTRICAL_52_SAFETY_WEEKS = 1
ELECTRICAL_52_BULK_UNITS = 50
ELECTRICAL_52_BULK_DISCOUNT = 0.12


def electrical_52_reorder_point(item: Item) -> int:
    """Units on hand at which electrical stock (rule 52) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = ELECTRICAL_52_LEAD_WEEKS + ELECTRICAL_52_SAFETY_WEEKS
    return item.weekly_sales * weeks


def electrical_52_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= electrical_52_reorder_point(item)


def electrical_52_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not electrical_52_needs_reorder(item):
        return 0
    wanted = 2 * electrical_52_reorder_point(item) - item.on_hand
    packs = -(-wanted // ELECTRICAL_52_BULK_UNITS)
    return packs * ELECTRICAL_52_BULK_UNITS


def electrical_52_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = electrical_52_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * ELECTRICAL_52_BULK_UNITS:
        cost *= 1 - ELECTRICAL_52_BULK_DISCOUNT
    return round(cost, 2)


def electrical_52_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- garden_53 ---------------------------------------------------------------

GARDEN_53_LEAD_WEEKS = 5
GARDEN_53_SAFETY_WEEKS = 2
GARDEN_53_BULK_UNITS = 100
GARDEN_53_BULK_DISCOUNT = 0.1


def garden_53_reorder_point(item: Item) -> int:
    """Units on hand at which garden stock (rule 53) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = GARDEN_53_LEAD_WEEKS + GARDEN_53_SAFETY_WEEKS
    return item.weekly_sales * weeks


def garden_53_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= garden_53_reorder_point(item)


def garden_53_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not garden_53_needs_reorder(item):
        return 0
    wanted = 2 * garden_53_reorder_point(item) - item.on_hand
    packs = -(-wanted // GARDEN_53_BULK_UNITS)
    return packs * GARDEN_53_BULK_UNITS


def garden_53_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = garden_53_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * GARDEN_53_BULK_UNITS:
        cost *= 1 - GARDEN_53_BULK_DISCOUNT
    return round(cost, 2)


def garden_53_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- tools_54 ---------------------------------------------------------------

TOOLS_54_LEAD_WEEKS = 5
TOOLS_54_SAFETY_WEEKS = 3
TOOLS_54_BULK_UNITS = 10
TOOLS_54_BULK_DISCOUNT = 0.08


def tools_54_reorder_point(item: Item) -> int:
    """Units on hand at which tools stock (rule 54) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = TOOLS_54_LEAD_WEEKS + TOOLS_54_SAFETY_WEEKS
    return item.weekly_sales * weeks


def tools_54_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= tools_54_reorder_point(item)


def tools_54_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not tools_54_needs_reorder(item):
        return 0
    wanted = 2 * tools_54_reorder_point(item) - item.on_hand
    packs = -(-wanted // TOOLS_54_BULK_UNITS)
    return packs * TOOLS_54_BULK_UNITS


def tools_54_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = tools_54_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * TOOLS_54_BULK_UNITS:
        cost *= 1 - TOOLS_54_BULK_DISCOUNT
    return round(cost, 2)


def tools_54_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- lighting_55 ---------------------------------------------------------------

LIGHTING_55_LEAD_WEEKS = 5
LIGHTING_55_SAFETY_WEEKS = 2
LIGHTING_55_BULK_UNITS = 25
LIGHTING_55_BULK_DISCOUNT = 0.15


def lighting_55_reorder_point(item: Item) -> int:
    """Units on hand at which lighting stock (rule 55) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = LIGHTING_55_LEAD_WEEKS + LIGHTING_55_SAFETY_WEEKS
    return item.weekly_sales * weeks


def lighting_55_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= lighting_55_reorder_point(item)


def lighting_55_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not lighting_55_needs_reorder(item):
        return 0
    wanted = 2 * lighting_55_reorder_point(item) - item.on_hand
    packs = -(-wanted // LIGHTING_55_BULK_UNITS)
    return packs * LIGHTING_55_BULK_UNITS


def lighting_55_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = lighting_55_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * LIGHTING_55_BULK_UNITS:
        cost *= 1 - LIGHTING_55_BULK_DISCOUNT
    return round(cost, 2)


def lighting_55_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- flooring_56 ---------------------------------------------------------------

FLOORING_56_LEAD_WEEKS = 5
FLOORING_56_SAFETY_WEEKS = 4
FLOORING_56_BULK_UNITS = 10
FLOORING_56_BULK_DISCOUNT = 0.1


def flooring_56_reorder_point(item: Item) -> int:
    """Units on hand at which flooring stock (rule 56) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = FLOORING_56_LEAD_WEEKS + FLOORING_56_SAFETY_WEEKS
    return item.weekly_sales * weeks


def flooring_56_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= flooring_56_reorder_point(item)


def flooring_56_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not flooring_56_needs_reorder(item):
        return 0
    wanted = 2 * flooring_56_reorder_point(item) - item.on_hand
    packs = -(-wanted // FLOORING_56_BULK_UNITS)
    return packs * FLOORING_56_BULK_UNITS


def flooring_56_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = flooring_56_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * FLOORING_56_BULK_UNITS:
        cost *= 1 - FLOORING_56_BULK_DISCOUNT
    return round(cost, 2)


def flooring_56_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- hardware_57 ---------------------------------------------------------------

HARDWARE_57_LEAD_WEEKS = 2
HARDWARE_57_SAFETY_WEEKS = 3
HARDWARE_57_BULK_UNITS = 100
HARDWARE_57_BULK_DISCOUNT = 0.15


def hardware_57_reorder_point(item: Item) -> int:
    """Units on hand at which hardware stock (rule 57) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = HARDWARE_57_LEAD_WEEKS + HARDWARE_57_SAFETY_WEEKS
    return item.weekly_sales * weeks


def hardware_57_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= hardware_57_reorder_point(item)


def hardware_57_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not hardware_57_needs_reorder(item):
        return 0
    wanted = 2 * hardware_57_reorder_point(item) - item.on_hand
    packs = -(-wanted // HARDWARE_57_BULK_UNITS)
    return packs * HARDWARE_57_BULK_UNITS


def hardware_57_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = hardware_57_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * HARDWARE_57_BULK_UNITS:
        cost *= 1 - HARDWARE_57_BULK_DISCOUNT
    return round(cost, 2)


def hardware_57_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- adhesives_58 ---------------------------------------------------------------

ADHESIVES_58_LEAD_WEEKS = 4
ADHESIVES_58_SAFETY_WEEKS = 2
ADHESIVES_58_BULK_UNITS = 50
ADHESIVES_58_BULK_DISCOUNT = 0.08


def adhesives_58_reorder_point(item: Item) -> int:
    """Units on hand at which adhesives stock (rule 58) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = ADHESIVES_58_LEAD_WEEKS + ADHESIVES_58_SAFETY_WEEKS
    return item.weekly_sales * weeks


def adhesives_58_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= adhesives_58_reorder_point(item)


def adhesives_58_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not adhesives_58_needs_reorder(item):
        return 0
    wanted = 2 * adhesives_58_reorder_point(item) - item.on_hand
    packs = -(-wanted // ADHESIVES_58_BULK_UNITS)
    return packs * ADHESIVES_58_BULK_UNITS


def adhesives_58_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = adhesives_58_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * ADHESIVES_58_BULK_UNITS:
        cost *= 1 - ADHESIVES_58_BULK_DISCOUNT
    return round(cost, 2)


def adhesives_58_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)


# --- safety_59 ---------------------------------------------------------------

SAFETY_59_LEAD_WEEKS = 3
SAFETY_59_SAFETY_WEEKS = 4
SAFETY_59_BULK_UNITS = 20
SAFETY_59_BULK_DISCOUNT = 0.05


def safety_59_reorder_point(item: Item) -> int:
    """Units on hand at which safety stock (rule 59) is reordered: sales over the lead time plus a
    safety margin."""
    weeks = SAFETY_59_LEAD_WEEKS + SAFETY_59_SAFETY_WEEKS
    return item.weekly_sales * weeks


def safety_59_needs_reorder(item: Item) -> bool:
    """Whether the item has reached its reorder point (at or below it)."""
    return item.on_hand <= safety_59_reorder_point(item)


def safety_59_order_quantity(item: Item) -> int:
    """Units to order: enough to cover twice the reorder point, rounded up to whole bulk packs."""
    if not safety_59_needs_reorder(item):
        return 0
    wanted = 2 * safety_59_reorder_point(item) - item.on_hand
    packs = -(-wanted // SAFETY_59_BULK_UNITS)
    return packs * SAFETY_59_BULK_UNITS


def safety_59_order_cost(item: Item) -> float:
    """Cost of the order, with the bulk discount applied to orders of four packs or more."""
    units = safety_59_order_quantity(item)
    cost = units * item.unit_cost
    if units >= 4 * SAFETY_59_BULK_UNITS:
        cost *= 1 - SAFETY_59_BULK_DISCOUNT
    return round(cost, 2)


def safety_59_weeks_of_cover(item: Item) -> float:
    """How many weeks the stock on hand lasts at the current rate of sales."""
    if item.weekly_sales == 0:
        return float("inf")
    return round(item.on_hand / item.weekly_sales, 1)
