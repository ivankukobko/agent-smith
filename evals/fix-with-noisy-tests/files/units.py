"""Unit conversions, each logged so the test run shows what was converted."""

import logging

log = logging.getLogger("units")

FACTORS = {
    ("km", "m"): 1000.0,
    ("m", "cm"): 100.0,
    ("cm", "mm"): 10.0,
    ("mi", "km"): 1.609344,
    ("ft", "m"): 0.3048,
    ("in", "cm"): 2.54,
    ("kg", "g"): 1000.0,
    ("lb", "kg"): 0.45359237,
    ("oz", "g"): 28.349523125,
    ("l", "ml"): 1000.0,
    ("gal", "l"): 3.785411784,
}


def convert(value: float, unit: str, to: str) -> float:
    """`value` in `unit`, expressed in `to`. Works in either direction of a known pair."""
    log.info("converting %s %s to %s", value, unit, to)
    if unit == to:
        return value
    if (unit, to) in FACTORS:
        result = value * FACTORS[(unit, to)]
    elif (to, unit) in FACTORS:
        result = value * FACTORS[(to, unit)]
    else:
        raise ValueError(f"can't convert {unit} to {to}")
    log.info("  = %s %s", result, to)
    return result
