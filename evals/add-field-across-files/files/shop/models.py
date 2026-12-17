"""Invoices and their lines."""

from dataclasses import dataclass, field


@dataclass
class Line:
    description: str
    quantity: int
    unit_price: float

    def amount(self) -> float:
        return round(self.quantity * self.unit_price, 2)


@dataclass
class Invoice:
    number: str
    customer: str
    lines: list[Line] = field(default_factory=list)

    def total(self) -> float:
        return round(sum(line.amount() for line in self.lines), 2)
